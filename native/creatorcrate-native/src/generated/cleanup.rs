//! The cleanup of a generated operation after its registration, shared by
//! the live execution's registration ([`Cleanup::live`]) and by the
//! registration of a recovered operation ([`Cleanup::recovered`]): one
//! continuation that carries out, from the authoritative records alone and
//! through the session's write owner, the restorations, removals, disposals,
//! protection reconciliation, directory removal and final settlement the
//! records authorize, in the dependency order of the synchronous recovery
//! pass (`crate::recovery`), whose decisions it shares.
//!
//! **Inputs.** The live entry hands over what its execution holds: the
//! operation's scope grant, its private directory where it is still held, the
//! job's ownership and the outputs' results, which the final result reports
//! unchanged. The recovered entry hands over only the job's ownership and what
//! its registration established; its caller supplies the scope grant the
//! operation is recorded under. No issue history, output result or held
//! directory is made up for a recovered operation: the directory is reopened
//! from the record for each action. Both entries carry the database request
//! unit and the outcome capacity, and both are then the same continuation.
//! Both also carry the execution structure (`Resource::Structures`): the
//! live entry the reservation of its outputs and successors
//! (`super::resumable::needs`), a recovered entry its own, from the protected
//! share (`super::registration::needs`), never by a later ordinary grant. It
//! goes with the result ([`Cleaned::structure`]) to its report, which keeps
//! only the part covering what survives in an owned result
//! (`super::result`) and releases the rest.
//!
//! **Authority.** Every step decides from the records read in the write
//! owner's transaction under the job's ownership. Destructive authority over a
//! round's members comes only from [`Standings::authority`] of the standings
//! read in that transaction, restricted, never widened, by what the preceding
//! registration established (`super::registration::established`,
//! [`Standings::restricted_by`]): an earlier result of the session never
//! overwrites fresh contradictory evidence or raises a round the records do
//! not hold committed. An earlier committed round authorizes its own members
//! while a later round is merely unresolved, and a contradiction or a lack of
//! authority anywhere withholds every action. An
//! operation of another generation, of another kind, not of native origin, or
//! whose execution is not over is withheld unchanged.
//!
//! **Order.** Restorations of originals whose replacement definitely did not
//! publish or whose removal round was closed; the removal of candidate stages
//! they make unneeded; the disposals the composition's business dispositions
//! authorize ([`Disposals`]) for originals whose round committed; the
//! empty-only removal of withdrawn slots; the empty-only compensation of a
//! directory an exclusive creation made whose round was closed (L3-D1),
//! claimed as a restoration is and released only by its recorded result;
//! then protection reconciliation
//! (`recovery::protection`), the empty-only removal of the operation
//! directory and the settlement. Each action is planned on the records read
//! again after the previous one was recorded, from a cursor that never
//! revisits an action, so a refused action is not attempted again here. A
//! committed round whose operation has further eligible effects is handed to
//! the shared registration (`super::registration::Register::recovered`),
//! whose result returns here; no other registration is made. Within the same
//! job, what the cleanup holds moves to the cleanup after that round
//! (`Cleanup::register`): a live execution stays live, its outputs, held
//! directory, outcome units, counters, conditions, observations and
//! structural reservation carried, never rebuilt from the records.
//!
//! **Exact action authority (durable interruption safety).** The write that
//! plans an action also records, in the same transaction, the existing
//! pre-issue transition that makes an interruption safe: the protection of a
//! restored original's path (admitted against every other operation's
//! pending effects), the withdrawal of a disposed original's kind, the
//! withdrawal of a candidate stage's length. An interrupted disposal or stage
//! removal is therefore never issued again (only its empty slot or workspace
//! is later removed), and a restoration is a no-replace move whose repetition
//! finds nothing and records it uncertain. The action is then issued only
//! under the job's permit for exactly that action, item, target and evidence
//! (`jobs::IssueAction::Cleanup`), refused once retirement began or the
//! recording authority was found invalid; a refused permit issued nothing, and
//! its pre-issue transition is reversed where it withdrew something.
//!
//! **Recording.** What an action established is recorded as an exact
//! transition from the facts it was admitted with to its result
//! (`Write::transition_item`): exactly the result already recorded is a lost
//! confirmation replayed, never an action issued again; any third state is a
//! contradiction, never overwritten. The settlement is recorded the same way
//! (`Write::settle_exact`). Recoverable failures are the write owner's to wait
//! out; a recording it hands back without a commit ends the job with the
//! action's actual outcome typed beside the recording's settlement (SET-01,
//! [`End::Unrecorded`]): the records keep the action admitted and protected,
//! and the job's ownership and reservations are released. A compensation's
//! own result, and whether it was recorded, are reported apart from how the
//! cleanup ended ([`Cleaned::compensation`]), as is the phase the last
//! committed write left ([`Cleaned::phase`]): a permit is authority to
//! attempt an action, not evidence of what it did, and a later step's
//! failure changes neither what the action did nor what was committed.
//!
//! **Lost planning confirmation.** The write owner attempts a planning write
//! again when its commit's confirmation was lost, and the records then show
//! an admitted action's pre-issue transition, which alone reads as an
//! interrupted action never to be issued again. The continuation therefore
//! keeps, until the plan's decision is received, the exact transition each
//! attempt admitted (its own evidence under the job's continuous ownership).
//! An attempt that finds the item holding exactly that transition, different
//! from what was found before it, knows its earlier attempt committed and
//! that the action was never issued (an action is issued only once the
//! decision is received), and resumes that action, its authority read again,
//! rather than leaving it as permanent residue. A planning write handed back
//! uncommitted ends the job ([`End::PlanUnrecorded`]) and is not reconciled
//! here; an interruption of the process leaves no such evidence, and the
//! records' conservative reading stands.
//!
//! **Storage.** A missing private directory is not storage that did not
//! answer: an unavailable share establishes nothing, ends the actions, and
//! leaves the operation unsettled ([`End::Unavailable`], also where the
//! records then leave items unresolved); a confirmed absence
//! settles only what absence settles (candidates), and reports retained data
//! as missing.
//!
//! **Resources.** Besides its started-continuation unit, the job holds the
//! database request unit and the outcome capacity it was handed. One outcome
//! is all it ever has issued and unrecorded: an action concerns at most one
//! item, and the next is planned only once the last one's outcome is
//! committed, whatever the operation records. A recovered entry is therefore
//! given exactly that (`super::registration::RECOVERED_OUTCOMES`), and an
//! operation with no retained incumbent still needs it, for a candidate, a
//! slot or the settlement. A live execution hands over at least one
//! (`super::resumable::needs`), so its cleanup asks for nothing however
//! saturated or closed ordinary admission is. A capacity short of it (only an entry that sized nothing)
//! is reserved as protected capacity before anything is issued, holding
//! nothing partial, and carried across further rounds, which use it rather
//! than reserving another; one that could never be reserved ends the job with its
//! shortfall ([`End::Unreserved`]), the records unchanged. The held directory
//! capability is one per job, bounded by its continuation unit.
//!
//! **Storage after an effect (R5).** Before each action's permit the
//! continuation reserves the storage of everything that action can establish
//! ([`Storage`]): the item's outcome with every text at its column's bounded
//! capacity, the diagnostic texts of a condition and of unavailable storage,
//! and the item's path for a refused restoration. What the issued action
//! returned is then written into that storage (`durable::write_within`),
//! never allocated; a diagnostic that does not fit is cut, never what fails.
//! Storage that cannot be reserved issues nothing and ends the actions as a
//! stop does. The conditions are kept in storage made with the continuation,
//! for [`MAX_CONDITIONS`] of them, and its result's hand-back (the last step
//! and its report, [`Ending`]) is allocated with it, so recording an outcome,
//! handing back an unrecorded one (SET-01) and delivering the result to the
//! report ([`Report`]) allocate nothing after an effect. What the write owner
//! and the engine allocate to accept a request is theirs (E2C1-C1).
//!
//! **Interrupted phases (recovered only).** A recovered operation left in
//! `executing` is first classified in the planning write, as the
//! synchronous pass classifies one (`durable::statuses`): the call that may
//! have been in flight becomes `uncertain` and stays protected, the
//! never-attempted rest `not_applied`, and the operation's next round is
//! issued for the shared registration or it moves to `attention`. One left in
//! `preparing` records no item and changed nothing public: its directory, if
//! present, is cleared under its own permit only where empty or bound to it
//! by its marker (`durable::clear_preparation`), and the preparation settles
//! `abandoned`; a directory holding unbound data is kept
//! ([`Condition::UnadoptedDirectory`]), one recording items is left as it is,
//! and storage that does not answer establishes nothing. A live cleanup sees
//! neither phase but one: a live execution that staged nothing
//! (`Physical::Unbegun`) leaves its operation `preparing` with no item and
//! its directory held, and its preparation is cleared the same way, the held
//! handle closed first; nothing physical is made up for it.
//!
//! **Targeted disposal.** The explicit disposal of one retained original
//! ([`Cleanup::targeted`]) is this continuation restricted to that one
//! action: the same withholding, eligibility (its round committed, the
//! composition's disposition), pre-issue withdrawal, permit, recording and
//! replay, and nothing else: no registration, restoration, protection
//! reconciliation, directory removal or settlement.
//!
//! The live entry ([`Cleanup::live`]) is not activated: no live composition
//! submits it.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::durable::Names;
use crate::jobs::{Binding, Engaged, Footprint};

use super::registration::{self, Recovered, Recovering, Registration, Settlement, Shortfall};
use super::{Kind, OutputResult};
use crate::durable::{
    ABANDONED, Cleared, HeldDir, MAX_DETAIL_BYTES, MAX_STAGE_NAME_BYTES, OperationDir, RECORDED_ITEM_BYTES, Scope,
    clear_preparation, reattach, reopen_operation, reserved_outcome, reserved_text, restoration_conflict,
    write_within,
};
use crate::filesystem::movement::{Disposal, DisposalMode, Restoration};
use crate::filesystem::removal::{self, Outcome};
use crate::filesystem::workspace::{ContainedRoot, Flow, FsError, FsErrorKind, MAX_PATH_BYTES, classify};
use crate::jobs::{
    self, CleanupAction, Class, Completion, Continuation, Decision, Execution, Identity, IssueAction, IssueRefused,
    IssueScope, Need, Next, Reservation, Resource, Unrecorded, Wait, WriteClass, Written,
};
use crate::persistence::PersistenceError;
use crate::persistence::records::{
    At, Effect, ItemOutcome, ItemRecord, ItemState, Kept as Projection, OperationId, OperationRecord, Origin, Phase, Transition,
    Write,
};
use crate::persistence::registration::{RoundStanding, Standings};
use crate::recovery::{self, Condition, RESOLVED, RESOLVED_WITH_RESIDUE, RESTORED_CANDIDATE_REMOVED, facts, withholding};
use crate::durable::DurableError;

/// The bytes one diagnostic text keeps: an item's detail column's limit.
pub(crate) const DIAGNOSTIC_BYTES: usize = MAX_DETAIL_BYTES;
/// The bytes of the reason a failed job reports ("cleanup of <id> ended
/// <end>").
const FAILURE_BYTES: usize = 96;

/// What one allocation of `bytes` occupies in the allocation model of
/// `crate::specification::allocation`, usable in a constant.
pub(crate) const fn allocated(bytes: usize) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes as u64 + crate::specification::ALLOCATION_OVERHEAD
    }
}

/// The fixed storage the registration and cleanup successors of a live
/// execution, or of a recovered entry, hold at once, as the execution
/// structure accounts for it (`super::resumable::structure_bytes`,
/// `super::registration::RECOVERED_STRUCTURE_BYTES`): the registration and
/// the cleanup continuation (the one handing over to the other is held
/// beside it), its last step, a further round's successor ([`Further`]), its
/// conditions' vector and failure text, one action's [`Storage`] (an outcome
/// at its columns' capacity, two diagnostic texts, a path of at most
/// `MAX_PATH_BYTES`), one admitted action with its item and operation
/// records, and the texts of its conditions. Derived from the types' sizes
/// and the texts' bounds, not measured. A planning write's records are held
/// within the admitted action's item part ([`PLANNING_BYTES`]).
pub(crate) const SUCCESSOR_BYTES: u64 = allocated(std::mem::size_of::<registration::Register>())
    + allocated(std::mem::size_of::<Cleanup>())
    + allocated(std::mem::size_of::<Ending>())
    + allocated(std::mem::size_of::<Further>())
    + allocated(MAX_CONDITIONS * std::mem::size_of::<Condition>())
    + MAX_CONDITIONS as u64 * allocated(CONDITION_TEXT_BYTES)
    + allocated(FAILURE_BYTES)
    + 2 * allocated(MAX_STAGE_NAME_BYTES)
    + allocated(MAX_DETAIL_BYTES)
    + 2 * allocated(DIAGNOSTIC_BYTES)
    + allocated(crate::filesystem::workspace::MAX_PATH_BYTES)
    + allocated(std::mem::size_of::<Admitted>())
    + ADMITTED_RECORD_BYTES
    + RESTORING_BYTES;

/// The texts one kept condition can hold: a path of a recorded item (at most
/// 4 096 characters of 4 bytes, `schema/effects.sql`) and a diagnostic.
pub(crate) const CONDITION_TEXT_BYTES: usize = 4 * 4096 + DIAGNOSTIC_BYTES;

/// The texts an admitted action's records hold: its item's path, source
/// path, stage and slot names, detail and registration context, and its
/// operation's label, phase, context and outcome (`schema/effects.sql`).
const ADMITTED_RECORD_BYTES: u64 = ADMITTED_ITEM_BYTES + 2 * allocated(64 << 10) + 4 * allocated(800);

/// The item part of [`ADMITTED_RECORD_BYTES`], at the columns' limits.
pub(crate) const ADMITTED_ITEM_BYTES: u64 = 2 * allocated(4 * 4096)
    + 2 * allocated(MAX_STAGE_NAME_BYTES)
    + allocated(MAX_DETAIL_BYTES)
    + allocated(16 << 10);

/// The texts of an item as a planning write reads it whole
/// (`Write::planning_item`): its operation's id, paths within
/// `MAX_PATH_BYTES`, stage and slot names, detail, and a registration
/// context only where it is the superseded marker.
const PLANNED_ITEM_BYTES: u64 = allocated(32)
    + 2 * allocated(MAX_PATH_BYTES)
    + 2 * allocated(MAX_STAGE_NAME_BYTES)
    + allocated(MAX_DETAIL_BYTES)
    + allocated(super::SUPERSEDED.len());

/// What a planning write holds of the operation's items, whatever its size
/// (D2-READ01): the window of [`walk`] (its vector, the item read whole, and
/// at most three neighbours' ids and paths, one of them being replaced), the
/// conditions it keeps for the cleanup ([`Collected`]), one condition met
/// past their room (a path and a diagnostic), and the attempted action it
/// remembers (two outcomes' texts). The operation record it reads is the one
/// an admitted action holds.
const PLANNING_BYTES: u64 = PLANNED_ITEM_BYTES
    + allocated(3 * std::mem::size_of::<ItemRecord>())
    + 3 * (allocated(32) + allocated(MAX_PATH_BYTES))
    + allocated(MAX_CONDITIONS * std::mem::size_of::<Condition>())
    + allocated(MAX_PATH_BYTES)
    + allocated(DIAGNOSTIC_BYTES)
    + 2 * (2 * allocated(MAX_STAGE_NAME_BYTES) + allocated(MAX_DETAIL_BYTES));

// A planning write and an admitted action never overlap: planning holds no
// admitted item, and what it reads of the items stays within the item part
// that [`SUCCESSOR_BYTES`] keeps for one at the columns' limits, so bounded
// planning needs no storage beyond it.
const _: () = assert!(PLANNING_BYTES <= ADMITTED_ITEM_BYTES);

/// The composition's business disposition of a retained original whose
/// registration committed, as `recovery::Dispositions` gives it: the removal
/// it authorizes, if any. Nothing else is ever disposed of.
pub type Disposals = Arc<dyn Fn(&OperationRecord, &ItemRecord) -> Option<DisposalMode> + Send + Sync>;

/// Receives the cleanup's result as the job ends; an error it returns fails
/// the job, as a failure of the cleanup's own does.
pub type Report = Box<dyn FnOnce(&Execution<'_>, Cleaned) -> Result<(), String> + Send>;

/// The most conditions a result keeps; the rest are counted.
const MAX_CONDITIONS: usize = 16;

/// The cleanup's result (see the module documentation). Its job holds
/// nothing of the operation any more.
pub struct Cleaned {
    pub kind: &'static Kind,
    pub operation: OperationId,
    /// What the preceding registration established, as it was handed on.
    pub registration: Settlement,
    /// The live execution's outputs, as it left them; `None` for a recovered
    /// operation, which has none.
    pub outputs: Option<Vec<OutputResult>>,
    pub end: End,
    /// Cleanup actions issued under their permit, whatever each then
    /// established, and transitions found already recorded.
    pub issued: usize,
    pub replayed: usize,
    /// What the records leave unresolved or the actions met, the first
    /// [`MAX_CONDITIONS`] of them; `more` counts the others.
    pub conditions: Vec<Condition>,
    pub more: usize,
    /// Whether storage answered an observation of the operation's private
    /// directory: found present or absent.
    pub observed: bool,
    /// Whether the last registration submitted its round's transaction, so
    /// that a conflict it met is told from a contradiction the records
    /// already held.
    pub submitted: bool,
    /// The registration rounds the job's registrations attempted, and how
    /// many of them committed, across every round it registered.
    pub rounds: Rounds,
    /// What the job's empty-only compensation of a created directory
    /// established, apart from `end`.
    pub compensation: Compensation,
    /// The operation's phase as the last write of this job that committed
    /// and read or moved it left it (a planning write, the settlement);
    /// `None` where none did. A later write handed back unrecorded (`end`)
    /// may have moved it where its commit is uncertain.
    pub phase: Option<Phase>,
    /// The execution structure (`Resource::Structures`) of a live
    /// execution's `outputs` and of the result's conditions, moved from the
    /// execution through every successor (`super::resumable::needs`), or a
    /// recovered entry's, from the protected share
    /// (`super::registration::needs`); `None` only where none was handed
    /// over. Its receiver owns it with them, and since a field is dropped in
    /// declaration order, dropping the result frees what it covers first. An
    /// owned result keeps only its surviving part (`super::result::report`).
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the live composition's result, which is not activated"))]
    pub structure: Option<Reservation>,
}

/// What a job's empty-only compensation of the directory an exclusive
/// creation made (L3-D1) established, from the removal's own result and the
/// recording of it, never inferred from its permit, the absence of a
/// condition or what a later step did. A category creation has one such
/// directory; for an operation with more, the last one acted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compensation {
    /// The job issued none.
    NotIssued,
    /// Issued and definitively not applied: the entry was not an empty
    /// directory, or its removal was refused, so it is kept exactly as it
    /// is, its item unchanged and still protected.
    NotApplied,
    /// Issued, and storage did not answer: nothing is established of it; its
    /// item is unchanged and still protected.
    Unanswered,
    /// The directory was removed, or nothing was left at its path;
    /// `recorded` once that compensated, released transition committed.
    Removed { recorded: bool },
    /// The removal's outcome is not known; `recorded` once that uncertain,
    /// still protected transition committed.
    Uncertain { recorded: bool },
}

/// Registration rounds attempted by a job's registrations, and committed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rounds {
    pub delivered: usize,
    pub committed: usize,
}

impl Rounds {
    /// `self` with the registration that ended in `settlement` counted:
    /// one that attempted a round's transaction (its outcome known or not).
    fn with(mut self, settlement: &Settlement) -> Rounds {
        match settlement {
            Settlement::Committed { .. } => {
                self.delivered += 1;
                self.committed += 1;
            }
            Settlement::Refused { .. }
            | Settlement::Unresolved { .. }
            | Settlement::Uncertain { .. }
            | Settlement::Persistent { .. } => self.delivered += 1,
            Settlement::NotRequired
            | Settlement::Unconfirmed
            | Settlement::Unauthorized { .. }
            | Settlement::Contradicted(_)
            | Settlement::Ineligible(_)
            | Settlement::Unreserved(_) => {}
        }
        self
    }

    /// `self` with a recovered registration counted: one is delivered only
    /// where it submitted its round's transaction, since a recovered round
    /// can be established from its records without one.
    fn recovered(mut self, submitted: bool, settlement: &Settlement) -> Rounds {
        if submitted {
            self.delivered += 1;
            if matches!(settlement, Settlement::Committed { .. }) {
                self.committed += 1;
            }
        }
        self
    }
}

/// How the cleanup ended.
#[derive(Debug)]
pub enum End {
    /// The settlement committed with this outcome, or (`replayed`) exactly
    /// it was already recorded.
    Settled { outcome: &'static str, replayed: bool },
    /// The operation was already settled when the records were read.
    AlreadySettled(Option<String>),
    /// Nothing further is authorized now: the operation stays unsettled and
    /// protected as its records hold it ([`Cleaned::conditions`]).
    Unresolved,
    /// Storage did not answer: nothing was concluded from it, the actions
    /// ended, and the operation stays unsettled, in `attention` where its
    /// records leave anything unresolved ([`Condition::Unavailable`] among
    /// [`Cleaned::conditions`]).
    Unavailable(String),
    /// The records or the job's authority withhold every action; nothing
    /// was changed.
    Withheld(String),
    /// The capacity cleanup needs could never be reserved; nothing was
    /// changed. Not a refusal and not a loss of authority.
    Unreserved(Shortfall),
    /// A stop or the session's retirement ended it between actions; every
    /// record is as accurate as before.
    Stopped,
    /// The action's permit was refused, so it was never issued; `recording`
    /// is the settlement of reversing its pre-issue transition where that
    /// did not commit.
    NotIssued {
        action: CleanupAction,
        refused: IssueRefused,
        recording: Option<Unrecorded>,
    },
    /// A write planning an action, before anything was issued, did not
    /// commit; the records decide what an uncertain one did.
    PlanUnrecorded(Unrecorded),
    /// The outcome of an issued action is not recorded (SET-01): the item's
    /// actual outcome (`None` for the directory, whose actual result is
    /// `directory`), the action, and the recording's settlement, apart.
    Unrecorded {
        action: CleanupAction,
        ordinal: Option<u32>,
        outcome: Option<ItemOutcome>,
        directory: Option<&'static str>,
        recording: Unrecorded,
    },
    /// The one action a targeted cleanup was restricted to was planned,
    /// issued or refused as its [`Cleaned::conditions`] say, and recorded;
    /// nothing else was done ([`Cleanup::targeted`]).
    Acted,
}

impl End {
    pub fn name(&self) -> &'static str {
        match self {
            End::Acted => "acted",
            End::Settled { .. } => "settled",
            End::AlreadySettled(_) => "already_settled",
            End::Unresolved => "unresolved",
            End::Unavailable(_) => "unavailable",
            End::Withheld(_) => "withheld",
            End::Unreserved(_) => "unreserved",
            End::Stopped => "stopped",
            End::NotIssued { .. } => "not_issued",
            End::PlanUnrecorded(_) => "plan_unrecorded",
            End::Unrecorded { .. } => "unrecorded",
        }
    }

    /// What it carries, as text for a report.
    pub fn detail(&self) -> String {
        match self {
            End::Settled { outcome, replayed } => format!("{outcome} (replayed: {replayed})"),
            End::AlreadySettled(outcome) => format!("{outcome:?}"),
            End::Unresolved | End::Stopped | End::Acted => String::new(),
            End::Unavailable(why) | End::Withheld(why) => why.clone(),
            End::Unreserved(shortfall) => format!(
                "{}: {} units and {} bytes needed, {} and {} held",
                shortfall.resource.name(),
                shortfall.needed.count,
                shortfall.needed.bytes,
                shortfall.held.count,
                shortfall.held.bytes
            ),
            End::NotIssued {
                action,
                refused,
                recording,
            } => format!("{action:?}: {} ({:?})", refused.reason(), recording.as_ref().map(|r| r.unresolved)),
            End::PlanUnrecorded(recording) => format!("{:?} {}", recording.unresolved, recording.detail),
            End::Unrecorded {
                action,
                ordinal,
                outcome,
                directory,
                recording,
            } => format!(
                "{action:?} {ordinal:?}: {:?} {directory:?}; {:?} {:?} {}",
                outcome.as_ref().map(|outcome| outcome.state),
                recording.unresolved,
                recording.failure,
                recording.detail
            ),
        }
    }

    /// Whether the job ends failed: an authoritative write it needed did
    /// not commit.
    fn failed(&self) -> bool {
        matches!(
            self,
            End::PlanUnrecorded(_) | End::Unrecorded { .. } | End::NotIssued { recording: Some(_), .. }
        )
    }
}

/// One action the plan admitted, with the facts it was admitted with.
struct Admitted {
    action: CleanupAction,
    /// The item as read before its pre-issue transition; `None` for the
    /// directory.
    item: Option<ItemRecord>,
    /// The facts recorded once it was admitted, from which its result is
    /// recorded.
    before: Option<ItemOutcome>,
    mode: Option<DisposalMode>,
    record: OperationRecord,
    /// Where planning goes on once it is recorded.
    cursor: (u8, u32),
}

/// The pre-issue transition an attempt of the planning write recorded for
/// the action it admitted: the continuation's own evidence, under the job's
/// continuous ownership, of what that attempt may have committed.
#[derive(Clone)]
struct Attempted {
    action: CleanupAction,
    ordinal: u32,
    prior: ItemOutcome,
    before: ItemOutcome,
    mode: Option<DisposalMode>,
    cursor: (u8, u32),
}

/// What a planning write decided.
enum Planned {
    Act(Box<Admitted>),
    /// Nothing is unresolved and the operation is in `cleanup`: its
    /// directory is removed next.
    Directory(Box<OperationRecord>),
    /// A recovered preparation that records no item: its directory is
    /// cleared next, then it settles `abandoned`.
    Preparation(Box<OperationRecord>),
    /// A targeted cleanup's one action is over.
    Targeted,
    Unresolved,
    Settled(Option<String>),
    Withheld(String),
    /// A further registration round was issued.
    Register,
    /// Only protection was reconciled, after storage did not answer.
    Unavailable,
    /// Only protection was reconciled, after a stop.
    Stopped,
}

/// A planning write's result and the conditions it met, as [`Collected`]
/// keeps them.
struct Plan {
    planned: Planned,
    conditions: Vec<Condition>,
    /// The conditions met past the room the kept ones leave.
    more: usize,
    /// Whether a residue condition was met, kept or not.
    residue: bool,
    /// The operation's phase as this planning transaction read or left it,
    /// where it read the operation as one this cleanup acts on.
    phase: Option<Phase>,
}

impl Plan {
    fn at(mut self, phase: Phase) -> Plan {
        self.phase = Some(phase);
        self
    }
}

impl From<Planned> for Plan {
    fn from(planned: Planned) -> Plan {
        Plan {
            planned,
            conditions: Vec::new(),
            more: 0,
            residue: false,
            phase: None,
        }
    }
}

/// The write the continuation waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiting {
    Plan,
    /// The result of the action `pending` holds.
    Record,
    /// The settlement `settling` names.
    Settle,
}

/// The action whose result is being recorded.
struct Recording {
    action: CleanupAction,
    ordinal: u32,
    before: ItemOutcome,
    after: ItemOutcome,
    /// Whether it was issued (otherwise its pre-issue transition is being
    /// reversed after a refused permit).
    issued: Option<IssueRefused>,
    cursor: (u8, u32),
}

/// The shared cleanup continuation (see the module documentation).
pub struct Cleanup {
    kind: &'static Kind,
    operation: OperationId,
    /// The operation's generation and identifier, shared with every request.
    ids: (Arc<str>, Arc<str>),
    authority: Option<jobs::Authority>,
    scope: Arc<Scope>,
    workspace_bytes: u64,
    dir: Option<HeldDir>,
    /// What the preceding registration established about the then current
    /// round, beyond the records.
    established: Option<RoundStanding>,
    /// The round that standing is about.
    established_round: Option<u32>,
    registration: Option<Settlement>,
    outputs: Option<Vec<OutputResult>>,
    request: Option<Reservation>,
    outcomes: Option<Reservation>,
    /// A protected outcome unit reserved here, where the outcome capacity
    /// handed over held none.
    unit: Option<Reservation>,
    dispositions: Disposals,
    /// The last step, holding the report, allocated with the continuation so
    /// handing the result back allocates nothing after an effect.
    ending: Option<Box<Ending>>,
    /// The reason a failed job reports, written into storage made with the
    /// continuation.
    failure: String,
    /// Whether the operation was recovered from its records (not a live
    /// execution's): only then are interrupted phases handled.
    recovered: bool,
    /// The one disposal a targeted cleanup is restricted to.
    target: Option<(u32, DisposalMode)>,
    waiting: Option<Waiting>,
    started: bool,
    cursor: (u8, u32),
    /// The transition the latest planning attempt admitted, until the plan's
    /// decision is received (see "Lost planning confirmation").
    attempted: Mutex<Option<Attempted>>,
    pending: Option<Recording>,
    /// The phase the settlement leaves and the outcome it records.
    settling: Option<(Phase, &'static str)>,
    stopped: bool,
    unavailable: Option<String>,
    dir_absent: bool,
    observed: bool,
    submitted: bool,
    residue: bool,
    issued: usize,
    replayed: usize,
    rounds: Rounds,
    compensation: Compensation,
    /// The phase the last committed planning write or settlement left.
    phase: Option<Phase>,
    conditions: Vec<Condition>,
    more: usize,
    /// Whether the live execution staged nothing (`Physical::Unbegun`): its
    /// operation is still recorded `preparing`, with no item, and its
    /// execution is over, so its preparation is cleared as a recovered one's
    /// is. Never set for an operation whose execution may still be under
    /// way.
    unbegun: bool,
    /// The failures a test makes the first further round's registration
    /// attempts end with ([`Cleanup::injecting_further`]).
    #[cfg(test)]
    further: Option<registration::Injected>,
    /// An admitted restoration waiting for, then acting under, the live write
    /// claim of its path ([`Restoring`]): the one admitted action the
    /// successors' storage counts, its path moved into the claim.
    restoring: Option<(Box<Admitted>, Arc<Restoring>)>,
    /// The structural reservation of a live execution's outputs and of its
    /// successors; declared last, so it is released after them.
    structure: Option<Reservation>,
}

/// The one write a restoration claims before it is issued (F2-B, EA-14):
/// the recreation of its item's path, in the storage binding of the
/// operation's scope, as the job's live exact authority. Derived from the
/// operation's records (the admitted item's path, the scope granted for the
/// operation's recorded project and root label), never from another
/// mutable path. It reads nothing, and is held from its grant until the
/// restoration has returned ([`Execution::release_recovered`]); the
/// restoration's durable protection (its pending item) covers it from its
/// admission until its outcome is recorded.
pub(crate) struct Restoring {
    /// The operation's scope, whose root label, project directory and names
    /// are the binding: shared, never copied.
    scope: Arc<Scope>,
    /// The admitted item's path. A restoration's item is a capture, which
    /// records no source path, so this copy stays within the admitted
    /// record's counted texts (its unused source path's bound).
    path: String,
    held: AtomicBool,
}

impl Restoring {
    pub(crate) fn of(scope: &Arc<Scope>, path: String) -> Restoring {
        Restoring {
            scope: Arc::clone(scope),
            path,
            held: AtomicBool::new(false),
        }
    }
}

impl Footprint for Restoring {
    fn binding(&self) -> Binding<'_> {
        Binding {
            // Not compared for a claim: the engine judges a claim against
            // the job's own project grant.
            project: "",
            root: self.scope.root_label(),
            directory: self.scope.directory().unwrap_or_default(),
            names: self.scope.names(),
        }
    }

    fn reads(&self, _: &str, _: bool, _: Names) -> bool {
        false
    }

    fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        self.held.load(Ordering::Acquire) && visit(&self.path, false)
    }

    fn planned(&self, index: usize) -> Option<(&str, bool)> {
        (index == 0).then_some((self.path.as_str(), false))
    }

    fn hold_write(&self, _: &Engaged, index: usize, held: bool) {
        if index == 0 {
            self.held.store(held, Ordering::Release);
        }
    }

    fn release_reads(&self, _: &Engaged) {}
}

/// The storage a restoration's claim adds ([`Restoring`]): its shared
/// allocation (its path within the admitted record's counted texts) and the
/// project directory its scope records for the binding
/// (`durable::Scope::directory`), within a path's bound. Counted in
/// [`SUCCESSOR_BYTES`] beside the one admitted action.
pub(crate) const RESTORING_BYTES: u64 = allocated(2 * std::mem::size_of::<usize>() + std::mem::size_of::<Restoring>())
    + allocated(crate::filesystem::workspace::MAX_PATH_BYTES);

/// What a cleanup carries across a further registration round, moved rather
/// than made again: the execution's outputs and the directory it holds, the
/// protected outcome unit it reserved, the counters, conditions and
/// observations made so far, and the storage of its conditions and failure
/// text, which the cleanup after the round is made with. The execution
/// structure goes with the round's registration
/// (`registration::Recovering::structure`), which holds it while this is
/// held. The planning cursor is not carried (see [`Cleanup::register`]).
struct Carried {
    outputs: Option<Vec<OutputResult>>,
    dir: Option<HeldDir>,
    unit: Option<Reservation>,
    recovered: bool,
    issued: usize,
    replayed: usize,
    compensation: Compensation,
    phase: Option<Phase>,
    observed: bool,
    dir_absent: bool,
    residue: bool,
    more: usize,
    kept: Kept,
}

/// The storage a cleanup keeps its conditions and its failure text in,
/// made once with the first cleanup of a job and carried across its further
/// rounds ([`Carried`]).
struct Kept {
    conditions: Vec<Condition>,
    failure: String,
}

impl Kept {
    fn new() -> Kept {
        Kept {
            conditions: Vec::with_capacity(MAX_CONDITIONS),
            failure: String::with_capacity(FAILURE_BYTES),
        }
    }
}

/// The successor a cleanup hands a further round's registration: what the
/// cleanup after the round is made with. Its size is what the successor's
/// closure holds (`SUCCESSOR_BYTES`).
struct Further {
    scope: Arc<Scope>,
    workspace_bytes: u64,
    dispositions: Disposals,
    ending: Box<Ending>,
    rounds: Rounds,
    carried: Carried,
}

impl Further {
    fn cleanup(self, recovered: Recovered) -> Cleanup {
        let Further {
            scope,
            workspace_bytes,
            dispositions,
            ending,
            rounds,
            carried,
        } = self;
        let Carried {
            outputs,
            dir,
            unit,
            recovered: was_recovered,
            issued,
            replayed,
            compensation,
            phase,
            observed,
            dir_absent,
            residue,
            more,
            kept,
        } = carried;
        let mut cleanup =
            Cleanup::recovered_with(recovered, scope, workspace_bytes, dispositions, (ending, rounds), kept);
        cleanup.outputs = outputs;
        cleanup.dir = dir;
        cleanup.unit = unit;
        cleanup.recovered = was_recovered;
        (cleanup.compensation, cleanup.phase) = (compensation, phase);
        (cleanup.issued, cleanup.replayed, cleanup.observed) = (issued, replayed, observed);
        (cleanup.dir_absent, cleanup.residue, cleanup.more) = (dir_absent, residue, more);
        cleanup
    }
}

/// The storage of what one action can establish once issued, reserved
/// before its permit (see "Storage after an effect"): the item's outcome
/// with its texts at their columns' capacity, two diagnostic texts and the
/// item's path. Writing into it never allocates; a text past its storage is
/// cut.
pub(crate) struct Storage {
    outcome: Option<ItemOutcome>,
    texts: [String; 2],
    path: String,
}

impl Storage {
    /// The storage of an action on the item at `path` (empty for the
    /// directory), or `None` where it cannot be allocated.
    pub(crate) fn reserve(path: &str) -> Option<Storage> {
        Some(Storage {
            outcome: Some(reserved_outcome()?),
            texts: [reserved_text(DIAGNOSTIC_BYTES)?, reserved_text(DIAGNOSTIC_BYTES)?],
            path: reserved_text(path.len())?,
        })
    }

    /// `text` in the first diagnostic storage left; an empty text, which
    /// holds nothing, once both are used.
    pub(crate) fn text(&mut self, text: fmt::Arguments<'_>) -> String {
        let Some(storage) = self.texts.iter_mut().find(|storage| storage.capacity() > 0) else {
            return String::new();
        };
        let mut written = std::mem::take(storage);
        write_within(&mut written, DIAGNOSTIC_BYTES, text);
        written
    }

    /// The item's path in its storage.
    pub(crate) fn path(&mut self, path: &str) -> String {
        let mut written = std::mem::take(&mut self.path);
        write_within(&mut written, path.len(), format_args!("{path}"));
        written
    }

    /// The facts `from` holds, with `detail` as its detail where given and
    /// `change` applied, written into the reserved outcome. One action makes
    /// one outcome; only a second one, which none makes, would allocate.
    pub(crate) fn made(&mut self, from: Facts<'_>, detail: Option<fmt::Arguments<'_>>, change: impl FnOnce(&mut ItemOutcome)) -> ItemOutcome {
        let mut outcome = self.outcome.take().unwrap_or_else(|| ItemOutcome {
            state: ItemState::NotApplied,
            stage_name: Some(String::with_capacity(MAX_STAGE_NAME_BYTES)),
            stage_length: None,
            retained_slot: Some(String::with_capacity(MAX_STAGE_NAME_BYTES)),
            retained_kind: None,
            pending: false,
            detail: Some(String::with_capacity(MAX_DETAIL_BYTES)),
        });
        outcome.state = from.state;
        copy_within(&mut outcome.stage_name, from.stage_name, MAX_STAGE_NAME_BYTES);
        outcome.stage_length = from.stage_length;
        copy_within(&mut outcome.retained_slot, from.retained_slot, MAX_STAGE_NAME_BYTES);
        outcome.retained_kind = from.retained_kind;
        outcome.pending = from.pending;
        match detail {
            Some(detail) => {
                if let Some(text) = outcome.detail.as_mut() {
                    write_within(text, MAX_DETAIL_BYTES, detail);
                }
            }
            None => copy_within(&mut outcome.detail, from.detail, MAX_DETAIL_BYTES),
        }
        change(&mut outcome);
        outcome
    }
}

/// The recorded facts an outcome is made from, borrowed.
#[derive(Clone, Copy)]
pub(crate) struct Facts<'f> {
    state: ItemState,
    stage_name: Option<&'f str>,
    stage_length: Option<u64>,
    retained_slot: Option<&'f str>,
    retained_kind: Option<crate::persistence::records::RetainedKind>,
    pending: bool,
    detail: Option<&'f str>,
}

impl<'f> Facts<'f> {
    pub(crate) fn of(outcome: &'f ItemOutcome) -> Facts<'f> {
        Facts {
            state: outcome.state,
            stage_name: outcome.stage_name.as_deref(),
            stage_length: outcome.stage_length,
            retained_slot: outcome.retained_slot.as_deref(),
            retained_kind: outcome.retained_kind,
            pending: outcome.pending,
            detail: outcome.detail.as_deref(),
        }
    }

    pub(crate) fn of_item(item: &'f ItemRecord) -> Facts<'f> {
        Facts {
            state: item.state,
            stage_name: item.stage_name.as_deref(),
            stage_length: item.stage_length,
            retained_slot: item.retained_slot.as_deref(),
            retained_kind: item.retained_kind,
            pending: item.pending,
            detail: item.detail.as_deref(),
        }
    }
}

/// `from` written into `storage`'s reserved text, or no text.
fn copy_within(storage: &mut Option<String>, from: Option<&str>, limit: usize) {
    match (from, storage.as_mut()) {
        (Some(from), Some(text)) => {
            text.clear();
            write_within(text, limit, format_args!("{from}"));
        }
        _ => *storage = None,
    }
}

impl Cleanup {
    /// The cleanup after a live execution's registration: its operation's
    /// scope grant, directory and ownership, and its outputs' results.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the live Archive and Watermark composition that submits it is not activated")
    )]
    pub fn live(registration: Registration, dispositions: Disposals, report: Report) -> Cleanup {
        let Registration {
            kind,
            operation,
            physical,
            settlement,
            outputs,
            request,
            retained,
            structure,
        } = registration;
        let id = operation.id().clone();
        let generation = operation.generation().to_owned();
        let round = match &physical {
            super::resumable::Physical::Finished {
                registration: Some(request),
                ..
            } => Some(request.round),
            _ => None,
        };
        let unbegun = physical == super::resumable::Physical::Unbegun;
        let (scope, workspace_bytes, dir, authority) = operation.into_cleanup();
        let rounds = Rounds::default().with(&settlement);
        let mut cleanup = Cleanup::of(
            kind,
            id,
            &generation,
            authority,
            (scope, workspace_bytes, dir),
            (registration::established(&settlement), round, settlement),
            Some(outputs),
            (request, retained),
            dispositions,
            (Ending::new(kind, report), rounds),
            Kept::new(),
        );
        cleanup.unbegun = unbegun;
        cleanup.structure = Some(structure);
        cleanup
    }

    /// The cleanup after a recovered operation's registration, under the
    /// scope grant `scope` its caller holds for the operation's project and
    /// root, staging at most `workspace_bytes` in a workspace of its area.
    pub fn recovered(
        recovered: Recovered,
        scope: Arc<Scope>,
        workspace_bytes: u64,
        dispositions: Disposals,
        report: Report,
    ) -> Cleanup {
        let ending = Ending::new(recovered.kind, report);
        Cleanup::recovered_with(
            recovered,
            scope,
            workspace_bytes,
            dispositions,
            (ending, Rounds::default()),
            Kept::new(),
        )
    }

    /// The explicit disposal of the retained original of item `ordinal` of
    /// the recovered operation `operation` as `mode` (see "Targeted
    /// disposal"), under the job's ownership `authority` and the scope grant
    /// `scope`, with the database request unit and the outcome capacity of
    /// one outcome.
    #[allow(clippy::too_many_arguments)]
    pub fn targeted(
        kind: &'static Kind,
        operation: OperationId,
        authority: jobs::Authority,
        scope: Arc<Scope>,
        workspace_bytes: u64,
        (ordinal, mode): (u32, DisposalMode),
        (request, outcomes): (Reservation, Reservation),
        dispositions: Disposals,
        report: Report,
    ) -> Cleanup {
        let generation = authority.generation().to_owned();
        let mut cleanup = Cleanup::of(
            kind,
            operation,
            &generation,
            authority,
            (scope, workspace_bytes, None),
            (None, None, Settlement::NotRequired),
            None,
            (request, outcomes),
            dispositions,
            (Ending::new(kind, report), Rounds::default()),
            Kept::new(),
        );
        cleanup.recovered = true;
        cleanup.target = Some((ordinal, mode));
        cleanup
    }

    fn recovered_with(
        recovered: Recovered,
        scope: Arc<Scope>,
        workspace_bytes: u64,
        dispositions: Disposals,
        (ending, rounds): (Box<Ending>, Rounds),
        kept: Kept,
    ) -> Cleanup {
        let Recovered {
            kind,
            operation,
            authority,
            round,
            settlement,
            standings,
            attempted: submitted,
            request,
            retained,
            structure,
            ..
        } = recovered;
        let generation = authority.generation().to_owned();
        let current = round
            .as_ref()
            .map(|round| round.request.round)
            .or(standings.as_ref().map(|standings| standings.current));
        let rounds = rounds.recovered(submitted, &settlement);
        let mut cleanup = Cleanup::of(
            kind,
            operation,
            &generation,
            authority,
            (scope, workspace_bytes, None),
            (registration::established(&settlement), current, settlement),
            None,
            (request, retained),
            dispositions,
            (ending, rounds),
            kept,
        );
        cleanup.recovered = true;
        cleanup.submitted = submitted;
        if structure.is_some() {
            cleanup.structure = structure;
        }
        cleanup
    }

    #[allow(clippy::too_many_arguments)]
    fn of(
        kind: &'static Kind,
        operation: OperationId,
        generation: &str,
        authority: jobs::Authority,
        (scope, workspace_bytes, dir): (Arc<Scope>, u64, Option<HeldDir>),
        (established, established_round, settlement): (Option<RoundStanding>, Option<u32>, Settlement),
        outputs: Option<Vec<OutputResult>>,
        (request, mut outcomes): (Reservation, Reservation),
        dispositions: Disposals,
        (ending, rounds): (Box<Ending>, Rounds),
        Kept { conditions, failure }: Kept,
    ) -> Cleanup {
        // Execution structure reserved with the outcome capacity (a
        // targeted disposal's) is kept apart from it and released last.
        let held = outcomes.holds(Resource::Structures);
        let structure = (!held.is_zero()).then(|| outcomes.split(Resource::Structures, held).ok()).flatten();
        Cleanup {
            kind,
            ids: (Arc::from(generation), Arc::from(operation.as_str())),
            operation,
            authority: Some(authority),
            scope,
            workspace_bytes,
            dir,
            established,
            established_round,
            registration: Some(settlement),
            outputs,
            request: Some(request),
            outcomes: Some(outcomes),
            unit: None,
            dispositions,
            ending: Some(ending),
            failure,
            recovered: false,
            target: None,
            waiting: None,
            started: false,
            cursor: (0, 0),
            attempted: Mutex::new(None),
            pending: None,
            settling: None,
            stopped: false,
            unavailable: None,
            dir_absent: false,
            observed: false,
            submitted: false,
            residue: false,
            issued: 0,
            replayed: 0,
            rounds,
            compensation: Compensation::NotIssued,
            phase: None,
            conditions,
            more: 0,
            unbegun: false,
            restoring: None,
            #[cfg(test)]
            further: None,
            structure,
        }
    }

    /// `self`, whose first further round's registration attempts (not the
    /// write establishing the round) fail as `injected` decides.
    #[cfg(test)]
    pub(crate) fn injecting_further(mut self, injected: registration::Injected) -> Cleanup {
        self.further = Some(injected);
        self
    }

    fn condition(&mut self, condition: Condition) {
        if matches!(condition, Condition::Residue(_)) {
            self.residue = true;
        }
        if self.conditions.contains(&condition) {
            return;
        }
        if self.conditions.len() < MAX_CONDITIONS {
            self.conditions.push(condition);
        } else {
            self.more += 1;
        }
    }

    /// Whether actions may still be planned: nothing stopped them, and
    /// storage answered.
    fn acting(&self) -> bool {
        !self.stopped && self.unavailable.is_none()
    }

    /// The outcome capacity the cleanup holds: what was handed over and the
    /// protected unit it reserved itself, which a further round carries.
    fn outcome_capacity(&self) -> Need {
        let holds = |reservation: &Option<Reservation>| {
            reservation
                .as_ref()
                .map_or(Need::default(), |reservation| reservation.holds(Resource::Outcomes))
        };
        let (handed, unit) = (holds(&self.outcomes), holds(&self.unit));
        Need::new(handed.count.saturating_add(unit.count), handed.bytes.saturating_add(unit.bytes))
    }

    /// The first step: the capacity one action records, then the plan. A
    /// unit it already holds, handed over or carried across a further round,
    /// is used; only a cleanup holding none reserves one.
    fn begin(self: Box<Self>) -> Next {
        if let Some(Settlement::Unreserved(shortfall)) = &self.registration {
            let shortfall = *shortfall;
            return self.end(End::Unreserved(shortfall));
        }
        let held = self.outcome_capacity();
        if held.count >= 1 && held.bytes >= RECORDED_ITEM_BYTES {
            return self.send(Waiting::Plan);
        }
        let needs = vec![(Resource::Outcomes, Need::new(1, RECORDED_ITEM_BYTES))];
        Next::Await(
            self,
            Wait::Reserve {
                class: Class::Protected,
                needs,
            },
        )
    }

    fn send(mut self: Box<Self>, waiting: Waiting) -> Next {
        let Some(reservation) = self.request.take() else {
            return self.end(End::Withheld("the cleanup holds no database request unit".to_owned()));
        };
        self.waiting = Some(waiting);
        Next::Await(
            self,
            Wait::Write {
                class: WriteClass::Settlement,
                reservation,
            },
        )
    }

    /// The records' standings, read in this transaction under the job's
    /// ownership, restricted by what the preceding registration established
    /// about its round and never widened by it ([`Standings::restricted_by`]):
    /// these records postdate that registration, so its result can only add
    /// a restriction or an uncertainty, never authority.
    fn standings(&self, w: &Write<'_>) -> Result<Standings, PersistenceError> {
        let standings = w.standings(&self.operation)?;
        Ok(match (&self.established, self.established_round) {
            (Some(established), Some(round)) => standings.restricted_by(round, established.clone()),
            _ => standings,
        })
    }

    /// Keeps `attempted` as the transition the current planning attempt
    /// admitted (`None`: it admitted none).
    fn remember(&self, attempted: Option<Attempted>) {
        // A poisoned lock means an attempt panicked; its evidence is not
        // relied on, so nothing is resumed from it.
        match self.attempted.lock() {
            Ok(mut kept) => *kept = attempted,
            Err(poisoned) => *poisoned.into_inner() = None,
        }
    }

    /// The action an earlier attempt of this planning write admitted, where
    /// that attempt committed and its confirmation was lost (see "Lost
    /// planning confirmation" in the module documentation): the item's
    /// recorded facts are exactly the transition the attempt recorded, which
    /// differs from what it found, and the records read now still authorize
    /// the action. Under the job's continuous ownership nothing else writes
    /// the item, and an admitted action is issued only once this planning
    /// write's decision is received, so such an action was never issued.
    /// Returns the item as that attempt read it, before its transition.
    fn resumable(&self, w: &Write<'_>, standings: &Standings) -> Result<Option<(ItemRecord, Attempted)>, PersistenceError> {
        let Some(attempted) = self.attempted.lock().ok().and_then(|attempted| attempted.clone()) else {
            return Ok(None);
        };
        if !self.acting() || self.dir_absent || attempted.before == attempted.prior {
            return Ok(None);
        }
        let Some(mut item) = item_at(w, &self.operation, attempted.ordinal)? else {
            return Ok(None);
        };
        if facts(&item) != attempted.before {
            return Ok(None);
        }
        // The disposal's authority is its round's committed registration,
        // read again now; the withholding of the whole operation was decided
        // before this.
        if attempted.action == CleanupAction::Dispose
            && !item.registered_round.is_some_and(|round| standings.committed(round))
        {
            return Ok(None);
        }
        with_facts(&mut item, &attempted.prior);
        Ok(Some((item, attempted)))
    }

    /// The planning write (see "Order" and "Exact action authority" in the
    /// module documentation).
    fn plan(&self, w: &Write<'_>) -> Result<Plan, PersistenceError> {
        let id = &self.operation;
        let mut conditions = Collected::new(&self.conditions);
        let withheld = |why: String| Ok(Plan::from(Planned::Withheld(why)));
        let Some(mut record) = w.operation(id)? else {
            return withheld(format!("{}: no such operation", id.as_str()));
        };
        if record.origin != Origin::Native || record.generation != *self.ids.0 {
            return withheld(format!("{}: not a native operation of this database generation", id.as_str()));
        }
        if record.label != self.kind.label {
            return withheld(format!("{}: an operation of another kind ({})", id.as_str(), record.label));
        }
        // Malformed category evidence anywhere in the operation is never
        // acted on, neither on the category's authority nor on the generic
        // one (RC-02 Finding 3); a bounded query decides it.
        if let Some(crate::persistence::category::Identified::Malformed(why)) = w.identified(id)? {
            return withheld(format!("{}: {why}", id.as_str()));
        }
        match record.phase {
            Phase::Settled => {
                return Ok(conditions.plan(Planned::Settled(record.outcome.clone())).at(Phase::Settled));
            }
            // A live execution that staged nothing (`Physical::Unbegun`) is
            // over while still `preparing`; any other live operation in
            // either phase may still be under way.
            Phase::Preparing | Phase::Executing if !self.recovered && !(self.unbegun && record.phase == Phase::Preparing) => {
                return withheld(format!(
                    "{}: its execution is not over ({})",
                    id.as_str(),
                    record.phase.as_str()
                ));
            }
            // A preparation that records no item (recovered, or a live
            // execution that staged nothing) changed nothing public; one that
            // records items is left as it is, as the synchronous pass leaves
            // it.
            Phase::Preparing if self.target.is_none() => {
                let first = w.planning_item(id, At::From(0), Projection::Neighbour, "", MAX_PATH_BYTES)?;
                if first.is_some() {
                    conditions.push(Condition::Refused(
                        "a preparing operation records items, so its directory is left as it is".to_owned(),
                    ));
                    return Ok(conditions.plan(Planned::Unresolved).at(Phase::Preparing));
                }
                let planned = if self.acting() {
                    Planned::Preparation(Box::new(record))
                } else if self.unavailable.is_some() {
                    Planned::Unavailable
                } else {
                    Planned::Stopped
                };
                return Ok(conditions.plan(planned).at(Phase::Preparing));
            }
            Phase::Executing if self.target.is_none() => {
                if recovery::classify_interrupted(w, id)? {
                    return Ok(conditions.plan(Planned::Register).at(Phase::Registering));
                }
                // One operation record is held at a time.
                drop(record);
                record = w
                    .operation(id)?
                    .ok_or_else(|| PersistenceError::Conflict(format!("{} is gone", id.as_str())))?;
            }
            Phase::Preparing | Phase::Executing | Phase::Registering | Phase::Attention | Phase::Cleanup => {}
        }
        let mut standings = self.standings(w)?;
        if let Some(why) = withholding(&standings) {
            return withheld(why);
        }
        if let Some((ordinal, mode)) = self.target {
            return self.plan_target(w, record, &standings, ordinal, mode);
        }
        let round = record.registration_round;
        // A removal round awaiting its decision is closed, never requested
        // again, and what it captured is then restored.
        if record.phase == Phase::Attention
            && round > 0
            && !record.registration_closed()
            && matches!(standings.authority(round), RoundStanding::Unconfirmed | RoundStanding::Refused)
            && w.removal_round(id, round)?
        {
            w.close_registration(id, round)?;
            drop(record);
            record = w
                .operation(id)?
                .ok_or_else(|| PersistenceError::Conflict(format!("{} is gone", id.as_str())))?;
            standings = self.standings(w)?;
        }
        // A category deletion's one round is issued only by its eligibility
        // transition (`Write::complete_category`), before its cleanup.
        if self.acting()
            && !self.kind.single_round
            && record.phase == Phase::Attention
            && !record.registration_closed()
            && (round == 0 || standings.committed(round))
            && w.issue_registration(id)?.is_some()
        {
            return Ok(conditions.plan(Planned::Register).at(Phase::Registering));
        }
        let closed = record.registration_closed();
        let reversed = closed.then_some(round);
        if round > 0 && !closed && record.phase == Phase::Attention && !standings.committed(round) {
            conditions.push(Condition::RegistrationRefused { round });
        }
        let read = record.phase;
        if let Some((item, attempted)) = self.resumable(w, &standings)? {
            let planned = Planned::Act(Box::new(Admitted {
                action: attempted.action,
                item: Some(item),
                before: Some(attempted.before),
                mode: attempted.mode,
                record,
                cursor: attempted.cursor,
            }));
            return Ok(conditions.plan(planned).at(read));
        }
        self.remember(None);
        let committed = |round: u32| standings.committed(round);
        if self.dir_absent {
            // A confirmed absence of the directory settles the candidates of
            // restored originals; nothing else is acted on. Each is decided
            // on the items as they were before any of them was settled: the
            // window keeps the visited item as it was read.
            walk(w, id, 0, &mut |window, index| {
                if recovery::unneeded_candidate(window, index) {
                    let item = &window[index];
                    let cleared = recovery::stage_cleared(item, RESTORED_CANDIDATE_REMOVED).released();
                    w.transition_item(id, item.ordinal, &facts(item), &cleared)?;
                }
                Ok(Walk::Next)
            })?;
        } else if self.acting() {
            let (first, from) = self.cursor;
            let mut admitted = None;
            for step in first..ACTION_STEPS {
                let from = if step == first { from } else { 0 };
                walk(w, id, from, &mut |window, index| {
                    let Some(mode) = due(step, &record, window, index, reversed, &committed, &self.dispositions) else {
                        return Ok(Walk::Next);
                    };
                    let cursor = (step, window[index].ordinal.saturating_add(1));
                    // One refused at admission (a conflicting pending effect)
                    // changed nothing; planning goes on after it.
                    let Some((action, before)) = admit(w, &self.scope, window, index, step, mode, &mut conditions)? else {
                        return Ok(Walk::Next);
                    };
                    let prior = facts(&window[index]);
                    admitted = Some((action, window.swap_remove(index), prior, before, mode, cursor));
                    Ok(Walk::Stop)
                })?;
                if admitted.is_some() {
                    break;
                }
            }
            if let Some((action, item, prior, before, mode, cursor)) = admitted {
                self.remember(Some(Attempted {
                    action,
                    ordinal: item.ordinal,
                    prior,
                    before: before.clone(),
                    mode,
                    cursor,
                }));
                let planned = Planned::Act(Box::new(Admitted {
                    action,
                    item: Some(item),
                    before: Some(before),
                    mode,
                    record,
                    cursor,
                }));
                return Ok(conditions.plan(planned).at(read));
            }
        }
        // Protection changes only the item's own `pending`, which no
        // neighbour rule reads, so applying it item by item decides as the
        // whole set decided at once.
        let mut unresolved = false;
        walk(w, id, 0, &mut |window, index| {
            let (keeps, pending) =
                recovery::protect_one(window, index, &committed, reversed, self.dir_absent, &mut |c| conditions.push(c));
            unresolved |= keeps;
            if let Some(pending) = pending {
                let item = &window[index];
                let mut protected = facts(item);
                protected.pending = pending;
                w.transition_item(id, item.ordinal, &facts(item), &protected)?;
            }
            Ok(Walk::Next)
        })?;
        let phase = record.phase;
        if unresolved || phase == Phase::Registering {
            let left = if phase == Phase::Cleanup {
                w.advance(id, Phase::Cleanup, Phase::Attention)?;
                Phase::Attention
            } else {
                phase
            };
            return Ok(conditions.plan(Planned::Unresolved).at(left));
        }
        if phase == Phase::Attention {
            w.advance(id, Phase::Attention, Phase::Cleanup)?;
            record.phase = Phase::Cleanup;
        }
        let left = record.phase;
        let planned = if self.unavailable.is_some() {
            Planned::Unavailable
        } else if self.stopped {
            Planned::Stopped
        } else {
            Planned::Directory(Box::new(record))
        };
        Ok(conditions.plan(planned).at(left))
    }

    /// The planning write of a targeted disposal (see "Targeted disposal"):
    /// the explicit disposal's own refusals, as the synchronous
    /// `recovery::dispose` decided them, then its one admission, once.
    fn plan_target(
        &self,
        w: &Write<'_>,
        record: OperationRecord,
        standings: &Standings,
        ordinal: u32,
        mode: DisposalMode,
    ) -> Result<Plan, PersistenceError> {
        let id = &self.operation;
        let mut conditions = Collected::new(&self.conditions);
        if let Some((item, attempted)) = self.resumable(w, standings)? {
            return Ok(conditions.plan(Planned::Act(Box::new(Admitted {
                action: attempted.action,
                item: Some(item),
                before: Some(attempted.before),
                mode: attempted.mode,
                record,
                cursor: attempted.cursor,
            }))));
        }
        self.remember(None);
        // Over once its one action was planned, whatever then became of it.
        if self.cursor > (2, ordinal) || !self.acting() || self.dir_absent {
            if self.dir_absent {
                conditions.push(Condition::PrivateDataMissing);
            }
            let planned = if self.unavailable.is_some() {
                Planned::Unavailable
            } else if self.stopped {
                Planned::Stopped
            } else {
                Planned::Targeted
            };
            return Ok(conditions.plan(planned));
        }
        let refused = |why: &str| Ok(Plan::from(Planned::Withheld(format!("{} item {ordinal}: {why}", id.as_str()))));
        // Its disposal reads nothing of the item's neighbours.
        let Some(item) = item_at(w, id, ordinal)? else {
            return refused("no such item");
        };
        if !recovery::disposable_under(&item, &|round| standings.committed(round)) {
            return refused("only a retained original whose registration committed can be disposed of");
        }
        if let Some(authorized) = (self.dispositions)(&record, &item)
            && authorized != mode
        {
            return refused(&format!("its operation authorizes only {authorized:?} disposal, not {mode:?}"));
        }
        let cursor = (2, ordinal.saturating_add(1));
        let items = std::slice::from_ref(&item);
        let Some((action, before)) = admit(w, &self.scope, items, 0, 2, Some(mode), &mut conditions)? else {
            return refused("its disposal was not admitted");
        };
        self.remember(Some(Attempted {
            action,
            ordinal,
            prior: facts(&item),
            before: before.clone(),
            mode: Some(mode),
            cursor,
        }));
        Ok(conditions.plan(Planned::Act(Box::new(Admitted {
            action,
            item: Some(item),
            before: Some(before),
            mode: Some(mode),
            record,
            cursor,
        }))))
    }

    fn planned(mut self: Box<Self>, execution: &Execution<'_>, plan: Plan) -> Next {
        if plan.phase.is_some() {
            self.phase = plan.phase;
        }
        for condition in plan.conditions {
            self.condition(condition);
        }
        self.more += plan.more;
        self.residue |= plan.residue;
        match plan.planned {
            Planned::Act(admitted)
                if matches!(admitted.action, CleanupAction::Restore | CleanupAction::Compensate) && admitted.item.is_some() =>
            {
                self.claim_restoration(admitted)
            }
            Planned::Act(admitted) => self.act(execution, *admitted),
            Planned::Directory(record) => self.directory(execution, &record),
            Planned::Preparation(record) => self.preparation(execution, &record),
            Planned::Targeted => self.end(End::Acted),
            // Storage that did not answer is what ended the actions, whatever
            // the records then leave unresolved.
            Planned::Unresolved if self.unavailable.is_some() => {
                let why = self.unavailable.take().unwrap_or_default();
                self.end(End::Unavailable(why))
            }
            Planned::Unresolved => self.end(End::Unresolved),
            Planned::Settled(outcome) => self.end(End::AlreadySettled(outcome)),
            Planned::Withheld(why) => self.end(End::Withheld(why)),
            Planned::Register => self.register(),
            Planned::Unavailable => {
                let why = self.unavailable.take().unwrap_or_default();
                self.end(End::Unavailable(why))
            }
            Planned::Stopped => self.end(End::Stopped),
        }
    }

    /// The directory the actions act in: the held one, or the record's,
    /// reopened.
    fn open<'s>(
        dir: &mut Option<HeldDir>,
        scope: &'s Scope,
        generation: &str,
        record: &OperationRecord,
        workspace_bytes: u64,
    ) -> Result<OperationDir<'s>, DurableError> {
        if let Some(held) = dir.take() {
            match held.attach(scope) {
                Ok(dir) => return Ok(dir),
                Err(held) => drop(held),
            }
        }
        reopen_operation(scope, generation, record, workspace_bytes)
    }

    /// An admitted restoration waits for the live write claim of its path
    /// before it is issued (F2-B, EA-14): its admission made the item
    /// pending, so a reader granted after it finds the durable obligation
    /// and waits for its settlement; a reader granted before it holds its
    /// read until it releases it, and the restoration waits ([`Wait::Claim`])
    /// holding its operation's ownership and protected reservation only,
    /// neither of which a reader waits for. A job holding its project's
    /// grant, or a claim of the path already (a live restoration under the
    /// write it claimed), is ready at once. A scope granted without its
    /// project directory has no binding to claim in: the restoration is then
    /// not issued.
    fn claim_restoration(mut self: Box<Self>, admitted: Box<Admitted>) -> Next {
        // A compensation removes the created directory from its path, so it
        // is claimed exactly as a restoration that recreates an entry is.
        let path = admitted
            .item
            .as_ref()
            .filter(|item| {
                (item.effect == Effect::Capture && item.source_path.is_none()) || item.effect == Effect::CreateDirectory
            })
            .map(|item| item.path.clone());
        let (Some(path), Some(_)) = (path, self.scope.directory()) else {
            let Admitted { action, item, before, cursor, .. } = *admitted;
            let (Some(item), Some(before)) = (item, before) else {
                return self.end(End::Withheld("the admitted restoration names no item".to_owned()));
            };
            return self.reverse(action, &item, before, Some(IssueRefused::NotOwned), cursor, None);
        };
        let restoring = Arc::new(Restoring::of(&self.scope, path));
        let footprint: Arc<dyn Footprint> = restoring.clone();
        self.restoring = Some((admitted, restoring));
        Next::Await(self, Wait::Claim { index: 0, footprint: Some(footprint) })
    }

    /// What the restoration's claim wait ended with: granted, it is issued;
    /// otherwise it is not, its protection staying with its pending item.
    fn restoration_claimed(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        let Some((admitted, restoring)) = self.restoring.take() else {
            return self.end(End::Withheld("no restoration waited for its claim".to_owned()));
        };
        let refused = match completion {
            Completion::Claimed => return self.act_restoring(execution, *admitted, Some(restoring)),
            Completion::Retired => IssueRefused::Retiring,
            _ => IssueRefused::NotOwned,
        };
        drop(restoring);
        let Admitted { action, item, before, cursor, .. } = *admitted;
        let (Some(item), Some(before)) = (item, before) else {
            return self.end(End::Withheld("the admitted restoration names no item".to_owned()));
        };
        self.reverse(action, &item, before, Some(refused), cursor, None)
    }

    /// Issues one admitted action and returns to record its result.
    fn act(self: Box<Self>, execution: &Execution<'_>, admitted: Admitted) -> Next {
        self.act_restoring(execution, admitted, None)
    }

    /// [`Cleanup::act`], for a restoration under its claim `restoring`,
    /// whose path it holds until the claim is given up.
    fn act_restoring(mut self: Box<Self>, execution: &Execution<'_>, admitted: Admitted, restoring: Option<Arc<Restoring>>) -> Next {
        let Admitted {
            action,
            item,
            before,
            mode,
            record,
            cursor,
        } = admitted;
        let (Some(item), Some(before)) = (item, before) else {
            // Refused at admission: nothing changed.
            self.cursor = cursor;
            return self.send(Waiting::Plan);
        };
        // Everything the action can establish once issued, reserved before
        // its permit (see "Storage after an effect"): without it nothing is
        // issued.
        let Some(mut storage) = Storage::reserve(&item.path) else {
            self.stopped = true;
            Self::unclaim(execution, restoring);
            return self.reverse(action, &item, before, None, cursor, None);
        };
        let scope = Arc::clone(&self.scope);
        let generation = Arc::clone(&self.ids.0);
        let dir = match Cleanup::open(&mut self.dir, &scope, &generation, &record, self.workspace_bytes) {
            Ok(dir) => {
                self.observed = true;
                dir
            }
            Err(DurableError::Filesystem(error)) if error.kind == FsErrorKind::Missing => {
                self.observed = true;
                self.dir_absent = true;
                Self::unclaim(execution, restoring);
                return self.reverse(action, &item, before, None, cursor, Some(storage));
            }
            Err(DurableError::Filesystem(error)) => {
                self.not_answering(&error, &mut storage);
                Self::unclaim(execution, restoring);
                return self.reverse(action, &item, before, None, cursor, Some(storage));
            }
            Err(error) => {
                let refused = storage.text(format_args!("{error}"));
                self.condition(Condition::Refused(refused));
                Self::unclaim(execution, restoring);
                return self.reverse(action, &item, before, None, cursor, Some(storage));
            }
        };
        let stop = || {
            if execution.stop_requested() {
                Flow::Stop
            } else {
                Flow::Continue
            }
        };
        let acted = match action {
            CleanupAction::Restore => self.restore(execution, &dir, &item, &before, &mut storage, stop),
            CleanupAction::RemoveCandidate => self.remove_candidate(execution, &dir, &item, &before, &mut storage, stop),
            CleanupAction::Dispose => match mode {
                Some(mode) => self.dispose(execution, &dir, &item, &before, mode, &mut storage, stop),
                None => Acted::revert(),
            },
            CleanupAction::RemoveSlot => self.remove_slot(execution, &dir, &item, &before, &mut storage),
            CleanupAction::Compensate => self.compensate(execution, &item, &before, &mut storage),
            CleanupAction::RemoveDirectory | CleanupAction::ClearPreparation => Acted::revert(),
        };
        // The call returned: its pending item protects the path until its
        // outcome is recorded, so the live claim is given up now.
        Self::unclaim(execution, restoring);
        if let Ok(held) = dir.held() {
            self.dir = Some(held);
        }
        match acted {
            Acted::Refused(refused) => self.reverse(action, &item, before, Some(refused), cursor, Some(storage)),
            Acted::Revert => self.reverse(action, &item, before, None, cursor, Some(storage)),
            Acted::Issued(after) => self.record(action, item.ordinal, before, after, None, cursor),
        }
    }

    /// Gives up a restoration's claim, if it acted under one; this copy is
    /// dropped after the engine's, outside its lock.
    fn unclaim(execution: &Execution<'_>, restoring: Option<Arc<Restoring>>) {
        if restoring.is_some() {
            execution.release_recovered();
        }
        drop(restoring);
    }

    /// Records that `action` was not issued: its pre-issue transition is
    /// reversed where it withdrew something (a disposal's kind, a candidate
    /// stage's length; a restoration's protection stays, as the path is
    /// still the original's), written into the action's reserved `storage`
    /// where it has one, and planning goes on, or ends after a refused
    /// permit.
    fn reverse(
        mut self: Box<Self>,
        action: CleanupAction,
        item: &ItemRecord,
        before: ItemOutcome,
        refused: Option<IssueRefused>,
        cursor: (u8, u32),
        storage: Option<Storage>,
    ) -> Next {
        let reversed = match action {
            CleanupAction::Dispose | CleanupAction::RemoveCandidate => {
                let prior = match storage {
                    Some(mut storage) => storage.made(Facts::of_item(item), None, |outcome| outcome.pending = false),
                    None => facts(item).released(),
                };
                (prior != before).then_some(prior)
            }
            CleanupAction::Restore
            | CleanupAction::RemoveSlot
            | CleanupAction::Compensate
            | CleanupAction::RemoveDirectory
            | CleanupAction::ClearPreparation => None,
        };
        let Some(prior) = reversed else {
            self.cursor = cursor;
            return match refused {
                Some(refused) => self.end(End::NotIssued {
                    action,
                    refused,
                    recording: None,
                }),
                None => self.send(Waiting::Plan),
            };
        };
        self.record(action, item.ordinal, before, prior, refused, cursor)
    }

    fn record(
        mut self: Box<Self>,
        action: CleanupAction,
        ordinal: u32,
        before: ItemOutcome,
        after: ItemOutcome,
        issued: Option<IssueRefused>,
        cursor: (u8, u32),
    ) -> Next {
        self.pending = Some(Recording {
            action,
            ordinal,
            before,
            after,
            issued,
            cursor,
        });
        self.send(Waiting::Record)
    }

    /// Storage did not answer: the actions end, nothing concluded from it,
    /// both texts written into the action's reserved `storage`.
    fn not_answering(&mut self, error: &FsError, storage: &mut Storage) {
        let why = storage.text(format_args!("{error}"));
        let condition = storage.text(format_args!("{error}"));
        self.unavailable = Some(why);
        self.condition(Condition::Unavailable(condition));
    }

    /// The permit for exactly `action` on `target` with `evidence`.
    fn scope_of(&self, action: CleanupAction, ordinal: Option<u32>, target: &str, evidence: String) -> IssueScope {
        IssueScope {
            generation: self.ids.0.to_string(),
            operation: self.ids.1.to_string(),
            first: ordinal.map_or(0, |ordinal| ordinal as usize),
            count: usize::from(ordinal.is_some()),
            action: IssueAction::Cleanup {
                action,
                target: target.to_owned(),
                evidence,
            },
        }
    }

    /// The restoration of `item`'s original to its path, never replacing
    /// anything there (as `recovery`'s pass restores one).
    fn restore(
        &mut self,
        execution: &Execution<'_>,
        dir: &OperationDir<'_>,
        item: &ItemRecord,
        before: &ItemOutcome,
        storage: &mut Storage,
        stop: impl Fn() -> Flow,
    ) -> Acted {
        let retained = match reattach(dir, item) {
            Ok(retained) => retained,
            Err(DurableError::Filesystem(error)) if error.kind == FsErrorKind::Missing => {
                // Where the original is now is not established: it may have
                // been restored by an interrupted cleanup.
                return Acted::Issued(storage.made(
                    Facts::of(before),
                    Some(format_args!("the original is not in its recorded slot: {error}")),
                    uncertain,
                ));
            }
            Err(DurableError::Filesystem(error)) => {
                self.not_answering(&error, storage);
                return Acted::Revert;
            }
            Err(error) => {
                let refused = storage.text(format_args!("{error}"));
                self.condition(Condition::Refused(refused));
                return Acted::Revert;
            }
        };
        let evidence = format!(
            "slot {} kind {:?}",
            item.retained_slot.as_deref().unwrap_or_default(),
            item.retained_kind
        );
        let scope = self.scope_of(CleanupAction::Restore, Some(item.ordinal), &item.path, evidence);
        let issue = match self.permit(execution, &scope) {
            Ok(issue) => issue,
            Err(refused) => return Acted::Refused(refused),
        };
        let restored = |outcome: &mut ItemOutcome| {
            outcome.pending = false;
            outcome.retained_kind = None;
        };
        let outcome = match retained.restore(self.scope.root(), &item.path, stop) {
            Restoration::Restored { cleanup: Some(error), .. } => Acted::Issued(storage.made(
                Facts::of(before),
                Some(format_args!("restored to its path; {error}")),
                restored,
            )),
            Restoration::Restored { cleanup: None, .. } => {
                Acted::Issued(storage.made(Facts::of(before), Some(format_args!("restored to its path")), |outcome| {
                    restored(outcome);
                    outcome.retained_slot = None;
                }))
            }
            Restoration::Stopped(_) => {
                self.stopped = true;
                Acted::Revert
            }
            Restoration::Refused { error, .. } if error.kind == FsErrorKind::Unavailable => {
                self.not_answering(&error, storage);
                Acted::Revert
            }
            Restoration::Refused { error, .. } => {
                let path = storage.path(&item.path);
                let error = storage.text(format_args!("{error}"));
                self.condition(Condition::RestorationRefused {
                    ordinal: item.ordinal,
                    path,
                    error,
                });
                Acted::Revert
            }
            Restoration::Absent { error, .. } => Acted::Issued(storage.made(
                Facts::of(before),
                Some(format_args!("the original is not in its recorded slot: {error}")),
                uncertain,
            )),
            Restoration::Uncertain { error, .. } => {
                Acted::Issued(storage.made(Facts::of(before), Some(format_args!("{error}")), uncertain))
            }
        };
        drop(issue);
        outcome
    }

    /// The removal of the unneeded candidate stage of a restored original,
    /// at most once, then of its workspace while empty.
    #[allow(clippy::too_many_arguments)]
    fn remove_candidate(
        &mut self,
        execution: &Execution<'_>,
        dir: &OperationDir<'_>,
        item: &ItemRecord,
        before: &ItemOutcome,
        storage: &mut Storage,
        stop: impl Fn() -> Flow,
    ) -> Acted {
        let Some((workspace, stage)) = item.stage_name.as_deref().and_then(|s| s.split_once('/')) else {
            return Acted::Revert;
        };
        // Made before the permit, so its recording allocates nothing after.
        let cleared = recovery::stage_cleared(item, RESTORED_CANDIDATE_REMOVED).released();
        let candidate = match dir.area().reopen_recorded(workspace) {
            Ok(candidate) => candidate,
            Err(error) if error.kind == FsErrorKind::Missing => return Acted::Issued(cleared),
            Err(error) => {
                self.not_answering(&error, storage);
                return Acted::Revert;
            }
        };
        let evidence = format!("stage {} length {:?}", item.stage_name.as_deref().unwrap_or_default(), item.stage_length);
        let scope = self.scope_of(CleanupAction::RemoveCandidate, Some(item.ordinal), &item.path, evidence);
        let issue = match self.permit(execution, &scope) {
            Ok(issue) => issue,
            Err(refused) => return Acted::Refused(refused),
        };
        let removing = item.stage_length.is_some();
        if removing {
            let root = match candidate.dir().try_clone() {
                Ok(dir) => ContainedRoot::from_dir(dir),
                Err(error) => {
                    self.not_answering(&classify("open candidate workspace", error), storage);
                    return Acted::Revert;
                }
            };
            let removal = removal::remove_file_checked(&root, stage, |_| Ok(()), stop);
            drop(root);
            match removal.outcome {
                Outcome::Complete | Outcome::Absent(_) => {}
                Outcome::Stopped => {
                    self.stopped = true;
                    return Acted::Revert;
                }
                Outcome::Failed(error) if error.kind == FsErrorKind::Uncertain => {
                    return Acted::Issued(storage.made(
                        Facts::of(before),
                        Some(format_args!(
                            "the stage's removal had an unknown outcome and is not issued again: {error}"
                        )),
                        |_| {},
                    ));
                }
                Outcome::Failed(error) if error.kind == FsErrorKind::Unavailable => {
                    self.not_answering(&error, storage);
                    return Acted::Revert;
                }
                Outcome::Failed(error) => {
                    let refused = storage.text(format_args!("{error}"));
                    self.condition(Condition::Refused(refused));
                    return Acted::Revert;
                }
            }
        }
        let outcome = match candidate.remove_empty() {
            Ok(()) => Acted::Issued(cleared),
            Err(error) if error.kind == FsErrorKind::Unavailable => {
                self.not_answering(&error, storage);
                if removing {
                    Acted::Issued(storage.made(
                        Facts::of(before),
                        Some(format_args!("the candidate was removed, its workspace not yet: {error}")),
                        |_| {},
                    ))
                } else {
                    Acted::Revert
                }
            }
            Err(error) => {
                let residue = storage.text(format_args!("{error}"));
                self.condition(Condition::Residue(residue));
                if removing { Acted::Issued(cleared) } else { Acted::Revert }
            }
        };
        drop(issue);
        outcome
    }

    /// The disposal of a retained original as `mode` authorizes; its kind
    /// was withdrawn when it was admitted.
    #[allow(clippy::too_many_arguments)]
    fn dispose(
        &mut self,
        execution: &Execution<'_>,
        dir: &OperationDir<'_>,
        item: &ItemRecord,
        before: &ItemOutcome,
        mode: DisposalMode,
        storage: &mut Storage,
        stop: impl Fn() -> Flow,
    ) -> Acted {
        let retained = match reattach(dir, item) {
            Ok(retained) => retained,
            Err(DurableError::Filesystem(error)) if error.kind == FsErrorKind::Missing => {
                // An authorized disposal is satisfied by absence: nothing
                // is removed, and nothing retained remains.
                return Acted::Issued(storage.made(
                    Facts::of(before),
                    Some(format_args!("nothing left to dispose of: {error}")),
                    |outcome| outcome.retained_slot = None,
                ));
            }
            Err(DurableError::Filesystem(error)) => {
                self.not_answering(&error, storage);
                return Acted::Revert;
            }
            Err(error) => {
                let refused = storage.text(format_args!("{error}"));
                self.condition(Condition::Refused(refused));
                return Acted::Revert;
            }
        };
        let evidence = format!(
            "slot {} kind {:?} mode {mode:?}",
            item.retained_slot.as_deref().unwrap_or_default(),
            item.retained_kind
        );
        let scope = self.scope_of(CleanupAction::Dispose, Some(item.ordinal), &item.path, evidence);
        let issue = match self.permit(execution, &scope) {
            Ok(issue) => issue,
            Err(refused) => return Acted::Refused(refused),
        };
        let outcome = match retained.dispose(mode, stop) {
            Disposal::Disposed { cleanup, .. } | Disposal::Absent { cleanup, .. } => match cleanup {
                Some(error) => {
                    Acted::Issued(storage.made(Facts::of(before), Some(format_args!("disposed of; {error}")), |_| {}))
                }
                None => Acted::Issued(storage.made(Facts::of(before), Some(format_args!("disposed of")), |outcome| {
                    outcome.retained_slot = None;
                })),
            },
            Disposal::Kept { removal, retained } => {
                match removal.outcome {
                    Outcome::Stopped => self.stopped = true,
                    Outcome::Failed(error) if error.kind == FsErrorKind::Unavailable => {
                        self.not_answering(&error, storage);
                    }
                    Outcome::Failed(error) => {
                        let refused = storage.text(format_args!("{error}"));
                        self.condition(Condition::Refused(refused));
                    }
                    Outcome::Complete | Outcome::Absent(_) => {}
                }
                if retained.settled() {
                    // Nothing was removed: still the authorized original.
                    Acted::Revert
                } else {
                    Acted::Issued(storage.made(Facts::of(before), None, |_| {}))
                }
            }
        };
        drop(issue);
        outcome
    }

    /// The empty-only removal of a slot that holds no authorized entry.
    fn remove_slot(
        &mut self,
        execution: &Execution<'_>,
        dir: &OperationDir<'_>,
        item: &ItemRecord,
        before: &ItemOutcome,
        storage: &mut Storage,
    ) -> Acted {
        let Some(slot) = &item.retained_slot else {
            return Acted::Revert;
        };
        let scope = self.scope_of(CleanupAction::RemoveSlot, Some(item.ordinal), &item.path, format!("slot {slot}"));
        let issue = match self.permit(execution, &scope) {
            Ok(issue) => issue,
            Err(refused) => return Acted::Refused(refused),
        };
        let removed = match dir.area().reopen_recorded(slot) {
            Ok(workspace) => workspace.remove_empty(),
            Err(error) if error.kind == FsErrorKind::Missing => Ok(()),
            Err(error) => Err(error),
        };
        drop(issue);
        match removed {
            Ok(()) => Acted::Issued(storage.made(Facts::of(before), None, |outcome| outcome.retained_slot = None)),
            Err(error) if error.kind == FsErrorKind::Unavailable => {
                self.not_answering(&error, storage);
                Acted::Revert
            }
            Err(error) => {
                let residue = storage.text(format_args!("{error}"));
                self.condition(Condition::Residue(residue));
                Acted::Revert
            }
        }
    }

    /// The empty-only compensation of the directory an exclusive creation
    /// made, once its round was closed (L3-D1, `recovery::compensable`):
    /// removed only as an empty directory, never recursively and never
    /// following a link. Removed, or found absent, it is recorded
    /// compensated and its protection released; a directory that is no
    /// longer empty, or any entry that is not one, is kept exactly as it is
    /// and stays protected for an explicit decision; an outcome the removal
    /// cannot know is recorded uncertain and stays protected.
    fn compensate(&mut self, execution: &Execution<'_>, item: &ItemRecord, before: &ItemOutcome, storage: &mut Storage) -> Acted {
        let scope = self.scope_of(CleanupAction::Compensate, Some(item.ordinal), &item.path, format!("created directory {}", item.path));
        let issue = match self.permit(execution, &scope) {
            Ok(issue) => issue,
            Err(refused) => return Acted::Refused(refused),
        };
        #[cfg(test)]
        let injected = inject::compensation(&item.path);
        #[cfg(not(test))]
        let injected: Option<FsError> = None;
        let removed = match injected {
            Some(error) => Err(error),
            None => crate::filesystem::directory::remove_empty_child(self.scope.root(), &item.path),
        };
        drop(issue);
        // What the removal itself returned, never what a later step does.
        self.compensation = match &removed {
            Ok(_) => Compensation::Removed { recorded: false },
            Err(error) if error.kind == FsErrorKind::Unavailable => Compensation::Unanswered,
            Err(error) if error.kind == FsErrorKind::Uncertain => Compensation::Uncertain { recorded: false },
            Err(_) => Compensation::NotApplied,
        };
        match removed {
            Ok(true) => Acted::Issued(storage.made(
                Facts::of(before),
                Some(format_args!("compensated: the directory this operation created was removed after its registration was refused")),
                |outcome| outcome.pending = false,
            )),
            Ok(false) => Acted::Issued(storage.made(
                Facts::of(before),
                Some(format_args!("compensated: nothing was left at its path after its registration was refused")),
                |outcome| outcome.pending = false,
            )),
            Err(error) if error.kind == FsErrorKind::Unavailable => {
                self.not_answering(&error, storage);
                Acted::Revert
            }
            Err(error) if error.kind == FsErrorKind::Uncertain => Acted::Issued(storage.made(
                Facts::of(before),
                Some(format_args!("compensation uncertain: {error}")),
                |outcome| {
                    outcome.state = ItemState::Uncertain;
                    outcome.pending = true;
                },
            )),
            Err(error) => {
                let refused = storage.text(format_args!("compensation of {} withheld: {error}", item.path));
                self.condition(Condition::Refused(refused));
                Acted::Revert
            }
        }
    }

    /// The job's permit for exactly `scope`, verified to authorize it; a
    /// refusal ends the actions, nothing of it issued.
    fn permit<'e>(&mut self, execution: &'e Execution<'_>, scope: &IssueScope) -> Result<jobs::Issue<'e>, IssueRefused> {
        let permitted = match self.authority.as_ref() {
            None => Err(IssueRefused::NotOwned),
            Some(authority) => execution.issue(scope.clone()).and_then(|issue| {
                if issue.authorizes(authority, scope) {
                    Ok(issue)
                } else {
                    Err(IssueRefused::NotOwned)
                }
            }),
        };
        match permitted {
            Ok(_) => self.issued += 1,
            Err(_) => self.stopped = true,
        }
        permitted
    }

    /// The empty-only removal of the operation directory, under its own
    /// permit, then the settlement.
    fn directory(mut self: Box<Self>, execution: &Execution<'_>, record: &OperationRecord) -> Next {
        let Some(mut storage) = Storage::reserve("") else {
            return self.end(End::Stopped);
        };
        let scope = Arc::clone(&self.scope);
        let generation = Arc::clone(&self.ids.0);
        let outcome = match Cleanup::open(&mut self.dir, &scope, &generation, record, self.workspace_bytes) {
            Err(DurableError::Filesystem(error)) if error.kind == FsErrorKind::Missing => {
                self.observed = true;
                RESOLVED
            }
            Err(DurableError::Filesystem(error)) => {
                return self.end(End::Unavailable(error.to_string()));
            }
            Err(error) => return self.end(End::Withheld(error.to_string())),
            Ok(dir) => {
                self.observed = true;
                let action = self.scope_of(
                    CleanupAction::RemoveDirectory,
                    None,
                    &record.private_dir,
                    format!("{}/{}", record.generation, record.private_dir),
                );
                let issue = match self.permit(execution, &action) {
                    Ok(issue) => issue,
                    Err(refused) => {
                        drop(dir);
                        return self.end(End::NotIssued {
                            action: CleanupAction::RemoveDirectory,
                            refused,
                            recording: None,
                        });
                    }
                };
                let removed = dir.remove_if_empty();
                drop(issue);
                match removed {
                    Ok(()) => RESOLVED,
                    Err(error) if error.kind == FsErrorKind::Unavailable => {
                        let why = storage.text(format_args!("{error}"));
                        return self.end(End::Unavailable(why));
                    }
                    Err(error) => {
                        let residue = storage.text(format_args!("{error}"));
                        self.condition(Condition::Residue(residue));
                        RESOLVED_WITH_RESIDUE
                    }
                }
            }
        };
        let outcome = if self.residue { RESOLVED_WITH_RESIDUE } else { outcome };
        self.settling = Some((Phase::Cleanup, outcome));
        self.send(Waiting::Settle)
    }

    /// A recovered preparation that records no item (see "Interrupted
    /// phases"): its directory, if storage shows one, is cleared under its
    /// own permit, then the preparation settles `abandoned`.
    fn preparation(mut self: Box<Self>, execution: &Execution<'_>, record: &OperationRecord) -> Next {
        let Some(mut storage) = Storage::reserve("") else {
            return self.end(End::Stopped);
        };
        // A live execution that staged nothing still holds its directory:
        // that handle is closed before the directory is reopened from the
        // record and cleared under the preparation's own permit.
        drop(self.dir.take());
        let scope = Arc::clone(&self.scope);
        let workspace = match scope.native().reopen_recorded(&record.private_dir) {
            Ok(workspace) => workspace,
            // Absent, or not a directory this preparation can have made:
            // nothing of it remains.
            Err(error) if matches!(error.kind, FsErrorKind::Missing | FsErrorKind::WrongType) => {
                self.observed = true;
                self.settling = Some((Phase::Preparing, ABANDONED));
                return self.send(Waiting::Settle);
            }
            Err(error) => return self.end(End::Unavailable(error.to_string())),
        };
        self.observed = true;
        let action = self.scope_of(
            CleanupAction::ClearPreparation,
            None,
            &record.private_dir,
            format!("{}/{}", record.generation, record.private_dir),
        );
        let issue = match self.permit(execution, &action) {
            Ok(issue) => issue,
            Err(refused) => {
                drop(workspace);
                return self.end(End::NotIssued {
                    action: CleanupAction::ClearPreparation,
                    refused,
                    recording: None,
                });
            }
        };
        let mut decide = || {
            if execution.stop_requested() {
                Flow::Stop
            } else {
                Flow::Continue
            }
        };
        let cleared = clear_preparation(&scope, record, workspace, &mut decide);
        drop(issue);
        match cleared {
            Cleared::Removed => {
                self.settling = Some((Phase::Preparing, ABANDONED));
                self.send(Waiting::Settle)
            }
            Cleared::Unbound => {
                self.condition(Condition::UnadoptedDirectory);
                self.end(End::Unresolved)
            }
            Cleared::Stopped => self.end(End::Stopped),
            Cleared::Failed(error) if error.kind == FsErrorKind::Unavailable => {
                let why = storage.text(format_args!("{error}"));
                self.end(End::Unavailable(why))
            }
            // The preparation's own staging stays, unsettled, for a later
            // recovery to clear.
            Cleared::Failed(error) => {
                let residue = storage.text(format_args!("{error}"));
                self.condition(Condition::Residue(residue));
                self.end(End::Unresolved)
            }
        }
    }

    /// Hands the further round the plan issued to the shared registration,
    /// whose result returns to a cleanup of the same operation, with the
    /// same last step and report, within the same job: the job, its
    /// ownership and everything it holds stay with the operation until that
    /// cleanup ends, so nothing becomes terminal while an effect can still
    /// be issued.
    ///
    /// The registration establishes the round from the records under the
    /// job's ownership, as for a recovered operation; nothing of a live
    /// execution is rebuilt from them. What this cleanup holds is moved to
    /// the next one ([`Carried`]): a live execution's outputs, its held
    /// directory, every outcome unit (the protected one it reserved
    /// included, which the next one uses rather than reserving another),
    /// the counters, conditions and observations and their storage; the
    /// execution structure goes with the round's registration and returns
    /// with its result, so it outlives everything it covers. The planning cursor
    /// is deliberately not carried: the round's commit can make members at
    /// any earlier position eligible (a disposal under the new receipt), and
    /// planning again from the start repeats no effect, since every action
    /// already taken is recorded and no longer eligible, and an interrupted
    /// one's pre-issue transition keeps it from being issued again.
    fn register(mut self: Box<Self>) -> Next {
        if self.authority.is_none() || self.request.is_none() || self.outcomes.is_none() || self.ending.is_none() {
            return self.end(End::Withheld("the cleanup's result is incomplete".to_owned()));
        }
        let (Some(authority), Some(request), Some(retained), Some(ending)) =
            (self.authority.take(), self.request.take(), self.outcomes.take(), self.ending.take())
        else {
            unreachable!("checked above");
        };
        let (scope, workspace_bytes, dispositions, rounds) =
            (Arc::clone(&self.scope), self.workspace_bytes, Arc::clone(&self.dispositions), self.rounds);
        let carried = Carried {
            outputs: self.outputs.take(),
            dir: self.dir.take(),
            unit: self.unit.take(),
            recovered: self.recovered,
            issued: self.issued,
            replayed: self.replayed,
            compensation: self.compensation,
            phase: self.phase,
            observed: self.observed,
            dir_absent: self.dir_absent,
            residue: self.residue,
            more: self.more,
            kept: Kept {
                conditions: std::mem::take(&mut self.conditions),
                failure: std::mem::take(&mut self.failure),
            },
        };
        let recovering = Recovering {
            kind: self.kind,
            operation: self.operation.clone(),
            authority,
            request,
            retained,
            extent: None,
            structure: self.structure.take(),
        };
        let further = Further {
            scope,
            workspace_bytes,
            dispositions,
            ending,
            rounds,
            carried,
        };
        let successor: registration::RecoveredSuccessor =
            Box::new(move |recovered| Box::new(further.cleanup(recovered)));
        #[cfg(test)]
        if let Some(injected) = self.further.take() {
            return Next::Await(
                Box::new(registration::Register::recovered_injecting(recovering, successor, injected)),
                Wait::Yield,
            );
        }
        Next::Await(Box::new(registration::Register::recovered(recovering, successor)), Wait::Yield)
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, waiting: Waiting, written: Written) -> Next {
        let disposition = written.disposition();
        let Written {
            outcome,
            reservation,
            uncertain,
            ..
        } = written;
        self.request = Some(reservation);
        let decision = match outcome {
            jobs::WriteOutcome::Committed(decision) => decision,
            outcome => {
                let recording = Unrecorded::new(outcome, disposition, uncertain);
                let Some(recording) = recording else {
                    return self.end(End::Withheld("a committed write was not committed".to_owned()));
                };
                return match waiting {
                    Waiting::Plan => self.end(End::PlanUnrecorded(recording)),
                    Waiting::Record => {
                        let Some(pending) = self.pending.take() else {
                            return self.end(End::PlanUnrecorded(recording));
                        };
                        match pending.issued {
                            Some(refused) => self.end(End::NotIssued {
                                action: pending.action,
                                refused,
                                recording: Some(recording),
                            }),
                            None => self.end(End::Unrecorded {
                                action: pending.action,
                                ordinal: Some(pending.ordinal),
                                outcome: Some(pending.after),
                                directory: None,
                                recording,
                            }),
                        }
                    }
                    Waiting::Settle => {
                        let (phase, directory) = self.settling.take().unwrap_or((Phase::Cleanup, RESOLVED));
                        let action = match phase {
                            Phase::Preparing => CleanupAction::ClearPreparation,
                            _ => CleanupAction::RemoveDirectory,
                        };
                        self.end(End::Unrecorded {
                            action,
                            ordinal: None,
                            outcome: None,
                            directory: Some(directory),
                            recording,
                        })
                    }
                };
            }
        };
        match waiting {
            Waiting::Plan => match decision.take::<Plan>() {
                Some(plan) => {
                    self.remember(None);
                    self.planned(execution, plan)
                }
                None => self.end(End::Withheld("the plan decided nothing".to_owned())),
            },
            Waiting::Record => {
                let transition = decision.take::<Transition>();
                let Some(pending) = self.pending.take() else {
                    return self.end(End::Withheld("no action was being recorded".to_owned()));
                };
                if transition == Some(Transition::Replayed) {
                    self.replayed += 1;
                }
                if matches!(pending.action, CleanupAction::Compensate) && pending.issued.is_none() {
                    self.compensation = match self.compensation {
                        Compensation::Removed { .. } => Compensation::Removed { recorded: true },
                        Compensation::Uncertain { .. } => Compensation::Uncertain { recorded: true },
                        other => other,
                    };
                }
                self.cursor = pending.cursor;
                match pending.issued {
                    Some(refused) => self.end(End::NotIssued {
                        action: pending.action,
                        refused,
                        recording: None,
                    }),
                    None => self.send(Waiting::Plan),
                }
            }
            Waiting::Settle => {
                let outcome = self.settling.take().map_or(RESOLVED, |(_, outcome)| outcome);
                let replayed = decision.take::<Transition>() == Some(Transition::Replayed);
                if replayed {
                    self.replayed += 1;
                }
                self.phase = Some(Phase::Settled);
                self.end(End::Settled { outcome, replayed })
            }
        }
    }

    /// Ends the job with `end`: its ownership, directory and reservations
    /// are released, and the result is handed to the last step made with
    /// the continuation, which reports it. Nothing is allocated here.
    fn end(self: Box<Self>, end: End) -> Next {
        let Cleanup {
            kind,
            operation,
            registration,
            outputs,
            ending,
            mut failure,
            issued,
            replayed,
            conditions,
            more,
            observed,
            submitted,
            rounds,
            compensation,
            phase,
            dir,
            authority,
            request,
            outcomes,
            unit,
            structure,
            ..
        } = *self;
        drop((dir, authority, request, outcomes, unit));
        let failed = end.failed().then(|| {
            write_within(
                &mut failure,
                FAILURE_BYTES,
                format_args!("cleanup of {} ended {}", operation.as_str(), end.name()),
            );
            failure
        });
        let cleaned = Cleaned {
            kind,
            operation,
            registration: registration.unwrap_or(Settlement::NotRequired),
            outputs,
            end,
            issued,
            replayed,
            conditions,
            more,
            observed,
            submitted,
            rounds,
            compensation,
            phase,
            structure,
        };
        let Some(mut ending) = ending else {
            return Next::Done(failed.map_or(Ok(()), Err));
        };
        ending.cleaned = Some(cleaned);
        ending.failed = failed;
        Next::Await(ending, Wait::Yield)
    }
}

/// `outcome` made unknown: it keeps its slot and kind, and its path stays
/// protected.
pub(crate) fn uncertain(outcome: &mut ItemOutcome) {
    outcome.state = ItemState::Uncertain;
    outcome.pending = true;
}

/// The last step, which reports the result under the job's execution. It is
/// made with the continuation, holding the report, and receives the result
/// as the job ends (see "Storage after an effect"); dropped unreported (a
/// panic, the session's end), it drops the report unused.
pub struct Ending {
    report: Option<Report>,
    /// Declared before `cleaned`, whose execution structure covers it:
    /// fields are dropped in declaration order, so an unreported drop frees
    /// it before that structure is released.
    failed: Option<String>,
    cleaned: Option<Cleaned>,
    kind: &'static Kind,
}

impl Ending {
    fn new(kind: &'static Kind, report: Report) -> Box<Ending> {
        Box::new(Ending {
            report: Some(report),
            failed: None,
            cleaned: None,
            kind,
        })
    }
}

impl Continuation for Ending {
    fn kind(&self) -> &'static str {
        self.kind.operation
    }

    fn identity(&self) -> Identity {
        Identity {
            phase: "cleaned",
            ..Identity::default()
        }
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, _: Completion) -> Next {
        // Taken apart in its own scope, which frees this step's box on
        // leaving it, before the report releases the structure that
        // counted it: moving fields out of a box does not free it.
        let (report, failed, cleaned) = {
            let this = self;
            let Ending {
                report,
                failed,
                cleaned,
                ..
            } = *this;
            (report, failed, cleaned)
        };
        let reported = match (report, cleaned) {
            (Some(report), Some(cleaned)) => report(execution, cleaned),
            _ => Ok(()),
        };
        match (failed, reported) {
            // The cleanup's own failure stays first, the report's beside it.
            (Some(failed), Err(reported)) => Next::Done(Err(format!("{failed}; {reported}"))),
            (Some(failed), Ok(())) | (None, Err(failed)) => Next::Done(Err(failed)),
            (None, Ok(())) => Next::Done(Ok(())),
        }
    }
}

/// What issuing one action established.
enum Acted {
    /// Issued: its result, to be recorded.
    Issued(ItemOutcome),
    /// Nothing was issued: its pre-issue transition is reversed where it
    /// withdrew something.
    Revert,
    /// Its permit was refused: never issued.
    Refused(IssueRefused),
}

impl Acted {
    fn revert() -> Acted {
        Acted::Revert
    }
}

/// `item` with the recorded facts `facts`, as it was read when they were its
/// facts.
pub(crate) fn with_facts(item: &mut ItemRecord, facts: &ItemOutcome) {
    item.state = facts.state;
    item.stage_name.clone_from(&facts.stage_name);
    item.stage_length = facts.stage_length;
    item.retained_slot.clone_from(&facts.retained_slot);
    item.retained_kind = facts.retained_kind;
    item.pending = facts.pending;
    item.detail.clone_from(&facts.detail);
}

/// The number of action steps [`due`] distinguishes.
const ACTION_STEPS: u8 = 5;

/// Whether the item at `index` of `items` has the action of `step` due, in
/// dependency order (restorations, candidate removals, disposals, slot
/// removals, then the empty-only compensation of a created directory whose
/// round was closed), and its disposal mode: `None` where it has none.
fn due(
    step: u8,
    record: &OperationRecord,
    items: &[ItemRecord],
    index: usize,
    reversed: Option<u32>,
    committed: &dyn Fn(u32) -> bool,
    dispositions: &Disposals,
) -> Option<Option<DisposalMode>> {
    let item = &items[index];
    match step {
        0 if recovery::restorable(items, index) || recovery::returned(item, reversed) => Some(None),
        1 if recovery::unneeded_candidate(items, index) => Some(None),
        2 if recovery::disposable_under(item, committed) => dispositions(record, item).map(Some),
        3 if recovery::withdrawn(item) => Some(None),
        4 if recovery::compensable(item, reversed) => Some(None),
        _ => None,
    }
}

/// The item of ordinal `ordinal` of `id`, whole as planning reads it.
fn item_at(w: &Write<'_>, id: &OperationId, ordinal: u32) -> Result<Option<ItemRecord>, PersistenceError> {
    Ok(w
        .planning_item(id, At::From(ordinal), Projection::Whole, super::SUPERSEDED, MAX_PATH_BYTES)?
        .filter(|item| item.ordinal == ordinal))
}

/// What a walk's visit decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Walk {
    Next,
    Stop,
}

/// Visits the items of `id` from ordinal `from` on, in ordinal order, as
/// `visit(window, index)`: the item at `index` of `window` read whole, beside
/// the items before and after it as neighbours (`Projection::Neighbour`), which is
/// all the shared recovery rules read of them (`recovery::protect_one`,
/// `recovery::restorable`, `recovery::unneeded_candidate`). At most three
/// records are held, whatever the operation's size ([`PLANNING_BYTES`],
/// D2-READ01), and every read is one row of the items' primary key, inside
/// the planning write's transaction. A visit may take the item out of the
/// window, and then stops the walk.
fn walk(
    w: &Write<'_>,
    id: &OperationId,
    from: u32,
    visit: &mut dyn FnMut(&mut Vec<ItemRecord>, usize) -> Result<Walk, PersistenceError>,
) -> Result<(), PersistenceError> {
    let marker = super::SUPERSEDED;
    let Some(first) = w.planning_item(id, At::From(from), Projection::Whole, marker, MAX_PATH_BYTES)? else {
        return Ok(());
    };
    let mut window = Vec::with_capacity(3);
    if let Some(before) = w.planning_item(id, At::Before(first.ordinal), Projection::Neighbour, marker, MAX_PATH_BYTES)? {
        window.push(before);
    }
    let mut index = window.len();
    window.push(first);
    loop {
        let ordinal = window[index].ordinal;
        if let Some(after) = w.planning_item(id, At::After(ordinal), Projection::Neighbour, marker, MAX_PATH_BYTES)? {
            window.push(after);
        }
        if visit(&mut window, index)? == Walk::Stop || window.len() <= index + 1 {
            return Ok(());
        }
        let following = window[index + 1].ordinal;
        if index == 1 {
            window.remove(0);
        }
        // The visited item is the next one's neighbour: only what a
        // neighbour is read for is kept of it.
        let visited = &mut window[0];
        (visited.source_path, visited.stage_name, visited.retained_slot) = (None, None, None);
        (visited.detail, visited.registration_context, visited.legacy) = (None, None, None);
        match item_at(w, id, following)? {
            Some(whole) => window[1] = whole,
            None => return Ok(()),
        }
        index = 1;
    }
}

/// The conditions one planning write meets, kept within the room the
/// cleanup's own kept conditions leave ([`MAX_CONDITIONS`]), so planning
/// holds no more condition storage than the cleanup keeps: one already kept
/// or already met is not kept again, and one past the room is counted, as
/// [`Cleanup::condition`] counts it, a repeated private-data absence once.
struct Collected<'c> {
    existing: &'c [Condition],
    kept: Vec<Condition>,
    more: usize,
    missing: bool,
    residue: bool,
}

impl<'c> Collected<'c> {
    fn new(existing: &'c [Condition]) -> Collected<'c> {
        Collected {
            existing,
            kept: Vec::new(),
            more: 0,
            missing: false,
            residue: false,
        }
    }

    fn push(&mut self, condition: Condition) {
        if matches!(condition, Condition::Residue(_)) {
            self.residue = true;
        }
        if self.existing.contains(&condition) || self.kept.contains(&condition) {
            return;
        }
        if self.existing.len() + self.kept.len() < MAX_CONDITIONS {
            self.kept.push(condition);
        } else if condition != Condition::PrivateDataMissing || !std::mem::replace(&mut self.missing, true) {
            self.more += 1;
        }
    }

    fn plan(self, planned: Planned) -> Plan {
        Plan {
            planned,
            conditions: self.kept,
            more: self.more,
            residue: self.residue,
            phase: None,
        }
    }
}

/// Admits the action of `step` on `items[index]`, recording its pre-issue
/// transition in this transaction: `None` where it is refused at admission,
/// changing nothing.
fn admit(
    w: &Write<'_>,
    scope: &Scope,
    items: &[ItemRecord],
    index: usize,
    step: u8,
    mode: Option<DisposalMode>,
    conditions: &mut Collected<'_>,
) -> Result<Option<(CleanupAction, ItemOutcome)>, PersistenceError> {
    let item = &items[index];
    let id = &item.operation_id;
    let prior = facts(item);
    let (action, before) = match step {
        0 => {
            // Admitted like any creation: no other operation's pending
            // effect may be incompatible with recreating the entry, and the
            // capture's protection of its path is held while it is issued.
            if let Some(conflict) = restoration_conflict(w, scope, id, &item.path)? {
                conditions.push(Condition::RestorationRefused {
                    ordinal: item.ordinal,
                    path: item.path.clone(),
                    error: conflict.to_string(),
                });
                return Ok(None);
            }
            let mut protected = prior.clone();
            protected.pending = true;
            (CleanupAction::Restore, protected)
        }
        1 => {
            let mut before = prior.clone().released();
            if item.stage_length.is_some() {
                before.stage_length = None;
                before.detail = Some("the stage's removal was issued and is not issued again".to_owned());
            }
            (CleanupAction::RemoveCandidate, before)
        }
        2 if mode.is_some() => {
            let mut withdrawn = prior.clone().released();
            withdrawn.retained_kind = None;
            withdrawn.detail = Some("disposal issued".to_owned());
            (CleanupAction::Dispose, withdrawn)
        }
        // No pre-issue transition: the empty-only removal of the protected
        // path is repeatable (`recovery::compensable`), and its protection
        // is released only by the recorded result.
        4 => (CleanupAction::Compensate, prior.clone()),
        _ => (CleanupAction::RemoveSlot, prior.clone()),
    };
    if before != prior {
        w.transition_item(id, item.ordinal, &prior, &before)?;
    }
    Ok(Some((action, before)))
}

impl Continuation for Cleanup {
    fn kind(&self) -> &'static str {
        self.kind.operation
    }

    fn identity(&self) -> Identity {
        let held = self.authority.is_some();
        Identity {
            generation: held.then(|| Arc::clone(&self.ids.0)),
            operation: held.then(|| Arc::clone(&self.ids.1)),
            phase: match self.waiting {
                Some(Waiting::Plan) | None => "cleanup",
                Some(Waiting::Record) => "cleanup_record",
                Some(Waiting::Settle) => "cleanup_settle",
            },
            item: self.pending.as_ref().map(|pending| u64::from(pending.ordinal)),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        let waiting = self.waiting.take();
        match (waiting, completion) {
            (None, completion) if self.restoring.is_some() => self.restoration_claimed(execution, completion),
            // Handed on by the registration, or the first step of a job of
            // its own.
            (None, Completion::Resumed | Completion::Started) if !self.started => {
                self.started = true;
                self.begin()
            }
            (None, Completion::Reserved(unit)) if self.started && self.unit.is_none() => {
                self.unit = Some(unit);
                self.send(Waiting::Plan)
            }
            (None, Completion::Unreservable(exhausted)) => {
                let held = self
                    .outcomes
                    .as_ref()
                    .map_or(Need::default(), |outcomes| outcomes.holds(Resource::Outcomes));
                self.end(End::Unreserved(Shortfall {
                    resource: exhausted.resource,
                    needed: Need::new(1, RECORDED_ITEM_BYTES),
                    held,
                }))
            }
            (None, Completion::Stopped | Completion::Retired) => self.end(End::Stopped),
            (Some(waiting), Completion::Written(written)) => self.written(execution, waiting, written),
            (waiting, completion) => self.end(End::Withheld(format!(
                "the cleanup waited for {waiting:?} and resumed with {completion:?}"
            ))),
        }
    }

    fn records_outcome(&self) -> bool {
        matches!(self.waiting, Some(Waiting::Record | Waiting::Settle))
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        match self.waiting {
            Some(Waiting::Plan) => self.plan(w).map(Decision::new),
            Some(Waiting::Record) => {
                let Some(pending) = &self.pending else {
                    return Err(PersistenceError::Conflict("no cleanup action is being recorded".to_owned()));
                };
                w.transition_item(&self.operation, pending.ordinal, &pending.before, &pending.after)
                    .map(Decision::new)
            }
            Some(Waiting::Settle) => {
                let (phase, outcome) = self.settling.unwrap_or((Phase::Cleanup, RESOLVED));
                w.settle_exact(&self.operation, phase, outcome).map(Decision::new)
            }
            None => Err(PersistenceError::Conflict("the cleanup has no pending write".to_owned())),
        }
    }
}

/// A test's way to have the empty-only compensation of a path end with an
/// error the storage it runs on cannot be made to return (an uncertain
/// outcome): the removal is then not called, and the entry stays as it is.
#[cfg(test)]
pub(crate) mod inject {
    use super::{FsError, FsErrorKind};
    use std::sync::Mutex;

    static COMPENSATIONS: Mutex<Vec<(String, FsErrorKind)>> = Mutex::new(Vec::new());

    /// The next compensation of `path` ends with an error of `kind`.
    pub(crate) fn compensation_fails(path: &str, kind: FsErrorKind) {
        COMPENSATIONS.lock().unwrap().push((path.to_owned(), kind));
    }

    pub(super) fn compensation(path: &str) -> Option<FsError> {
        let mut injected = COMPENSATIONS.lock().unwrap();
        let index = injected.iter().position(|(p, _)| p == path)?;
        let (_, kind) = injected.remove(index);
        Some(FsError::new(kind, format!("injected for {path}")))
    }
}

#[cfg(test)]
mod storage {
    use super::*;

    /// R5: what an action establishes once issued is written into storage
    /// reserved before its permit. The outcome, its detail and the
    /// diagnostic texts are the very allocations reserved, a text past its
    /// storage is cut rather than grown, and texts asked for once the
    /// reserved ones are used hold nothing rather than allocate.
    #[test]
    fn an_outcome_after_an_effect_is_written_into_storage_reserved_before_it() {
        let mut storage = Storage::reserve("out/a.zip").unwrap();
        let reserved = storage.outcome.as_ref().unwrap().detail.as_ref().unwrap().as_ptr();
        let texts = [storage.texts[0].as_ptr(), storage.texts[1].as_ptr()];
        let path = storage.path.as_ptr();

        let long = "x".repeat(DIAGNOSTIC_BYTES * 2);
        let first = storage.text(format_args!("{long}"));
        assert_eq!((first.as_ptr(), first.len()), (texts[0], DIAGNOSTIC_BYTES));
        let second = storage.text(format_args!("second"));
        assert_eq!((second.as_ptr(), second.as_str()), (texts[1], "second"));
        let none = storage.text(format_args!("third"));
        assert_eq!((none.capacity(), none.as_str()), (0, ""));
        let written = storage.path("out/a.zip");
        assert_eq!((written.as_ptr(), written.as_str()), (path, "out/a.zip"));

        let from = ItemOutcome {
            state: ItemState::Applied,
            stage_name: Some("stage".to_owned()),
            stage_length: Some(3),
            retained_slot: None,
            retained_kind: None,
            pending: true,
            detail: Some("recorded".to_owned()),
        };
        let made = storage.made(Facts::of(&from), Some(format_args!("{long}{long}")), |outcome| outcome.pending = false);
        let detail = made.detail.as_ref().unwrap();
        assert_eq!(detail.as_ptr(), reserved, "the reserved detail is written, not a new one");
        assert!(detail.len() <= MAX_DETAIL_BYTES);
        assert_eq!((made.state, made.stage_name.as_deref(), made.stage_length, made.pending), (ItemState::Applied, Some("stage"), Some(3), false));
        assert!(storage.outcome.is_none(), "one action makes one outcome");
    }
}

#[cfg(test)]
mod planning {
    use super::*;
    use crate::filesystem::workspace::tests::Scratch;
    use crate::persistence::Store;
    use crate::persistence::records::{Effect, NewItem, NewOperation};
    use crate::persistence::tests::database;

    fn operation(w: &Write<'_>, n: char, items: &[(u32, String, String)]) -> Result<OperationId, PersistenceError> {
        let id = OperationId::parse(&n.to_string().repeat(32)).unwrap();
        w.insert_operation(&NewOperation {
            id: id.clone(),
            label: "Archive".to_owned(),
            project_id: Some(7),
            root_label: "projects".to_owned(),
            private_dir: format!("op-{n}"),
            registration_context: None,
        })?;
        for (ordinal, path, context) in items {
            w.insert_item(
                &id,
                &NewItem {
                    ordinal: *ordinal,
                    effect: Effect::Move,
                    path: path.clone(),
                    source_path: Some("from".to_owned()),
                    registration_context: Some(context.clone()),
                },
            )?;
        }
        Ok(id)
    }

    /// D2-READ01: a walk visits each item once, in ordinal order, from any
    /// ordinal, holding at most three records: the visited one whole, with
    /// no registration context but the superseded marker however large the
    /// others are, and its neighbours without their texts; a visit that
    /// stops ends it, and a path no native operation records is refused
    /// rather than read.
    #[test]
    fn a_walk_holds_a_window_of_three_bounded_records() {
        let scratch = Scratch::new();
        let path = database(&scratch, "app.db", Some(include_str!("../../schema/effects.sql")));
        let mut store = Store::open(&path).unwrap();
        let large = "c".repeat(15 << 10);
        let items: Vec<_> = [0, 1, 3, 4, 9]
            .into_iter()
            .map(|ordinal| {
                let context = if ordinal == 3 { super::super::SUPERSEDED.to_owned() } else { large.clone() };
                (ordinal, format!("a/{ordinal}"), context)
            })
            .collect();
        let long = vec![(0, "p".repeat(MAX_PATH_BYTES + 1), large.clone())];
        let (id, oversized) = store
            .write(|w| Ok((operation(w, '1', &items)?, operation(w, '2', &long)?)))
            .unwrap();
        let mut visits = |id: &OperationId, from: u32, stop: Option<u32>| {
            store.write(|w| {
                let mut seen = Vec::new();
                walk(w, id, from, &mut |window, index| {
                    assert!(window.len() <= 3);
                    let item = &window[index];
                    assert_eq!(item.source_path.as_deref(), Some("from"));
                    assert_eq!(item.registration_context.is_some(), item.ordinal == 3);
                    for other in window.iter().enumerate().filter(|(at, _)| *at != index).map(|(_, other)| other) {
                        assert!(other.source_path.is_none() && other.registration_context.is_none());
                    }
                    let ordinal = item.ordinal;
                    seen.push((window.iter().map(|item| item.ordinal).collect::<Vec<_>>(), index));
                    Ok(if Some(ordinal) == stop { Walk::Stop } else { Walk::Next })
                })?;
                Ok(seen)
            })
        };
        let window = |ordinals: &[u32], index: usize| (ordinals.to_vec(), index);
        assert_eq!(
            visits(&id, 0, None).unwrap(),
            [
                window(&[0, 1], 0),
                window(&[0, 1, 3], 1),
                window(&[1, 3, 4], 1),
                window(&[3, 4, 9], 1),
                window(&[4, 9], 1)
            ]
        );
        assert_eq!(visits(&id, 2, None).unwrap(), [window(&[1, 3, 4], 1), window(&[3, 4, 9], 1), window(&[4, 9], 1)]);
        assert_eq!(visits(&id, 0, Some(3)).unwrap(), [window(&[0, 1], 0), window(&[0, 1, 3], 1), window(&[1, 3, 4], 1)]);
        assert!(visits(&id, 10, None).unwrap().is_empty());
        assert!(matches!(visits(&oversized, 0, None), Err(PersistenceError::Conflict(_))));
    }
}
