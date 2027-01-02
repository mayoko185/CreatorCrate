//! The one immutable result of a generated operation, as its result-bearing
//! job owns it (`crate::jobs`, "Owned results"; D3-DEC01 to D3-DEC03,
//! D3-DEC06): the same owner and release lifecycle for every kind of
//! generated output ([`super::Kind`]) and for every way its execution ends.
//!
//! Before its first command the physical execution establishes, with the
//! structure it reserved, the job's authority to install its result
//! (`Execution::authorize_result`), so no installation after an effect is
//! refused, and an authorized job that ends without installing it is a
//! broken invariant (`crate::jobs`). A result keeps only the coverage of
//! what survives in it (D3-DEC03): its surviving storage, measured from the
//! actual capacities of the values it holds ([`structure_bytes`]), is split
//! exactly from the execution's ordinary `Resource::Structures`
//! reservation, and the outcome capacity of the item outcomes it keeps from
//! the execution's `Resource::Outcomes` ([`outcomes_need`]); the rest of
//! both is released with the execution, after the storage it covered.
//! Nothing is copied to be measured, and no coverage is cut short: an
//! authorized execution's structure holds every result it can make
//! ([`coverage`]).
//!
//! - **Normal.** The live cleanup's complete result ([`Cleaned`]), as its
//!   last step hands it to the report ([`report`]): moved, never copied, with
//!   its surviving part of the execution structure, which was moved through
//!   every successor. Its only new storage, its box, lies within the
//!   registration and cleanup continuations freed before the last step runs
//!   ([`NORMAL_RESULT_BYTES`]).
//! - **Interrupted.** The physical execution's outputs, in plan order, as it
//!   ended before its registration-ready boundary ([`CreateOutcome`]):
//!   either the known outcome of an issued (or withheld) call that the write
//!   owner handed back unrecorded (SET-01, `super::resumable`), with that
//!   call's item outcomes and the recording's settlement apart, or another
//!   failure or stop, with its complete failure text. A last step
//!   ([`Interrupted`]) installs it; its new storage lies in the part of the
//!   structure only its successors would have used, which this ending never
//!   makes ([`INTERRUPTED_FIXED_BYTES`]).
//! - **Pre-effect.** A job that ended before installing anything has its
//!   terminal state as its result, which the engine seals alone; nothing
//!   physical is made up for it. Ending before its physical authorization
//!   establishes only that no physical effect was made under it, not that
//!   nothing about it is reportable: an outcome it made without the
//!   structure to cover it (outputs refused by validation, a refusal, its
//!   failure) is dropped, and reaches its client only through the job's
//!   compact terminal state ([`Interrupted::new`]).
//!
//! No text of a result is cut: its failure and the write owner's recording
//! detail are kept whole, as they were made, paths whole within
//! `MAX_PATH_BYTES`; a database or durable error's diagnostic is made within
//! the write owner's established diagnostic bound (`FAULT_DETAIL_BYTES`),
//! as a fault's detail is. The compact failure of the job's
//! state (`MAX_FAILURE_BYTES`) is the engine's status bound, apart from the
//! result.
//!
//! The result is evidence for reporting: it holds no directory, ownership,
//! write request, issue permit or registration authority.

use super::cleanup::{CONDITION_TEXT_BYTES, Cleaned, Cleanup, End, Report, SUCCESSOR_BYTES};
use super::registration::{Ineligible, Register, Settlement};
use super::{CreateOutcome, OutputResult};
use crate::durable::RECORDED_ITEM_BYTES;
use crate::jobs::{
    Completion, Continuation, Execution, Identity, MAX_FAILURE_BYTES, Need, Next, NotInstalled, Reservation, Resource,
    Unrecorded, fail_stop,
};
use crate::persistence::records::ItemOutcome;
use crate::specification::{allocation, string, vec};

/// The result a result-bearing generated job owns.
pub enum Generated {
    /// The live cleanup's complete result; its `structure` was split into
    /// the result's coverage, held by the owner, so it is `None` here.
    Cleaned(Cleaned),
    /// The physical execution's outputs as it ended before registration.
    Interrupted(CreateOutcome),
}

/// What one allocation of `bytes` occupies in the allocation model of
/// `crate::specification`, usable in a constant.
const fn allocated(bytes: usize) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes as u64 + crate::specification::ALLOCATION_OVERHEAD
    }
}

/// The new storage a normal result holds beside what the cleanup's result
/// already owned: its box.
pub(crate) const NORMAL_RESULT_BYTES: u64 = allocated(std::mem::size_of::<Generated>());

// The registration and cleanup continuations are freed before the last step
// boxes the result, so their counted storage holds its box.
const _: () = assert!(
    NORMAL_RESULT_BYTES <= allocated(std::mem::size_of::<Cleanup>()) + allocated(std::mem::size_of::<Register>())
);

/// The identifiers an interrupted result copies: the operation's, in the
/// outcome and in its handed-back call (32 hexadecimal digits each).
const IDENTIFIER_BYTES: usize = 32;

/// The texts the generated execution itself writes into an interrupted
/// result's failure, at most: a fixed sentence (under 256 bytes), an
/// output's kind and state names (under 64), its path quoted as Rust quotes
/// it (at most 6 characters per byte of a path within
/// `crate::filesystem::workspace::MAX_PATH_BYTES`, and its quotes), the
/// recording's two names (under 64), and a write owner's fault detail
/// (`FAULT_DETAIL_BYTES`) or a durable error's text quoted beside them;
/// formatted text grows by doubling, so at most twice that is held.
pub(crate) const FAILURE_TEXT_BYTES: usize = 2
    * (256 + 64 + 6 * crate::filesystem::workspace::MAX_PATH_BYTES + 2 + 64
        + 6 * crate::jobs::writer::FAULT_DETAIL_BYTES);

/// The new storage an interrupted result and its last step hold, at most,
/// for what the generated execution itself makes: the result's box, the
/// step's box, the two identifiers, the complete failure text and the
/// pieces it is formatted from ([`FAILURE_TEXT_BYTES`], three at once), the
/// job's compact failure, and the write owner's recording detail within its
/// fault bound. A diagnostic text made by another module (a durable or
/// database error's) is measured as it is kept ([`structure_bytes`]) and
/// covered from the same unused part.
pub(crate) const INTERRUPTED_FIXED_BYTES: u64 = allocated(std::mem::size_of::<Generated>())
    + allocated(std::mem::size_of::<Interrupted>())
    + 2 * allocated(IDENTIFIER_BYTES)
    + 3 * allocated(FAILURE_TEXT_BYTES)
    + allocated(MAX_FAILURE_BYTES)
    + allocated(crate::jobs::writer::FAULT_DETAIL_BYTES);

// An execution that ends before its registration-ready boundary never makes
// its successors, whose storage its structure counts.
const _: () = assert!(INTERRUPTED_FIXED_BYTES <= SUCCESSOR_BYTES);

fn text(text: &Option<String>) -> u64 {
    text.as_ref().map_or(0, string)
}

/// The heap a vector of outputs holds: its own slots and every path and
/// detail.
pub(crate) fn outputs_bytes(outputs: &Vec<OutputResult>) -> u64 {
    outputs.iter().fold(vec(outputs), |sum, output| {
        sum.saturating_add(string(&output.path)).saturating_add(text(&output.detail))
    })
}

fn recording_bytes(recording: &Unrecorded) -> u64 {
    string(&recording.detail)
}

fn outcome_text_bytes(outcome: &ItemOutcome) -> u64 {
    text(&outcome.stage_name)
        .saturating_add(text(&outcome.retained_slot))
        .saturating_add(text(&outcome.detail))
}

fn settlement_bytes(settlement: &Settlement) -> u64 {
    match settlement {
        Settlement::Committed { reply: detail, .. }
        | Settlement::Refused { reason: detail, .. }
        | Settlement::Unresolved { detail, .. }
        | Settlement::Uncertain { detail, .. }
        | Settlement::Persistent { detail, .. }
        | Settlement::Unauthorized { detail, .. }
        | Settlement::Contradicted(detail) => string(detail),
        Settlement::Ineligible(Ineligible::WrongKind { label }) => string(label),
        Settlement::NotRequired | Settlement::Unconfirmed | Settlement::Ineligible(_) | Settlement::Unreserved(_) => 0,
    }
}

fn end_bytes(end: &End) -> u64 {
    match end {
        End::AlreadySettled(detail) => text(detail),
        End::Unavailable(detail) | End::Withheld(detail) => string(detail),
        End::NotIssued { recording, .. } => recording.as_ref().map_or(0, recording_bytes),
        End::PlanUnrecorded(recording) => recording_bytes(recording),
        End::Unrecorded { outcome, recording, .. } => {
            outcome.as_ref().map_or(0, outcome_text_bytes).saturating_add(recording_bytes(recording))
        }
        End::Settled { .. } | End::Unresolved | End::Unreserved(_) | End::Stopped | End::Acted => 0,
    }
}

/// What a cleanup's result keeps: the operation's identifier (made at
/// exactly its length), the registration's settlement, the outputs, its end
/// and its conditions' vector, each kept condition's texts counted as the
/// cleanup's own sizing counts them ([`CONDITION_TEXT_BYTES`],
/// source-derived, not measured).
fn cleaned_bytes(cleaned: &Cleaned) -> u64 {
    allocation(cleaned.operation.as_str().len() as u64)
        .saturating_add(settlement_bytes(&cleaned.registration))
        .saturating_add(cleaned.outputs.as_ref().map_or(0, outputs_bytes))
        .saturating_add(end_bytes(&cleaned.end))
        .saturating_add(vec(&cleaned.conditions))
        .saturating_add((cleaned.conditions.len() as u64).saturating_mul(allocation(CONDITION_TEXT_BYTES as u64)))
}

/// The outcome capacity the item outcomes of a handed-back call keep: one
/// unit per issued outcome, the logical obligation, and one outcome's
/// recorded bytes ([`RECORDED_ITEM_BYTES`]) for each slot of the vector's
/// backing allocation, which a call's result can leave longer than the
/// outcomes it holds.
pub(crate) fn outcomes_need(outcomes: &Vec<ItemOutcome>) -> Need {
    Need::new(
        outcomes.len(),
        (outcomes.capacity() as u64).saturating_mul(RECORDED_ITEM_BYTES),
    )
}

/// What of a handed-back call's item outcomes their outcome capacity
/// ([`outcomes_need`]) does not count, the allocations' overheads above all:
/// measured, kept in the result's structure part.
fn outcomes_beyond(outcomes: &Vec<ItemOutcome>) -> u64 {
    let held = outcomes
        .iter()
        .fold(vec(outcomes), |sum, outcome| sum.saturating_add(outcome_text_bytes(outcome)));
    held.saturating_sub(outcomes_need(outcomes).bytes)
}

fn interrupted_bytes(outcome: &CreateOutcome) -> u64 {
    let unrecorded = outcome.unrecorded.as_ref().map_or(0, |unrecorded| {
        string(&unrecorded.operation)
            .saturating_add(recording_bytes(&unrecorded.recording))
            .saturating_add(outcomes_beyond(&unrecorded.outcomes))
    });
    string(&outcome.operation_id)
        .saturating_add(outputs_bytes(&outcome.outputs))
        .saturating_add(text(&outcome.refusal))
        .saturating_add(text(&outcome.failure))
        .saturating_add(unrecorded)
}

/// The execution structure (`Resource::Structures`) a result keeps: its
/// box and everything it holds, measured from the actual capacities with
/// the allocation model of `crate::specification`, except the item outcomes'
/// recorded bytes, which their outcome capacity covers ([`outcomes_need`]).
pub(crate) fn structure_bytes(result: &Generated) -> u64 {
    allocation(std::mem::size_of::<Generated>() as u64).saturating_add(match result {
        Generated::Cleaned(cleaned) => cleaned_bytes(cleaned),
        Generated::Interrupted(outcome) => interrupted_bytes(outcome),
    })
}

/// Splits exactly `bytes` of `Resource::Structures` off `structure`, or
/// nothing where it holds less: coverage is never cut short.
fn take_structure(structure: &mut Reservation, bytes: u64) -> Option<Reservation> {
    if bytes > structure.holds(Resource::Structures).bytes {
        return None;
    }
    match structure.split(Resource::Structures, Need::new(0, bytes)) {
        Ok(part) => Some(part),
        Err(_) => fail_stop("a structure part within what it holds could not be split"),
    }
}

/// The coverage `result` keeps, exactly: its structure part, taken from
/// `structure`, and, for the item outcomes of a handed-back call, their
/// outcome capacity from `outcomes`; or `None`, taking nothing, where either
/// holds less than that.
///
/// An authorized execution is never short (D3-DEC02): before its physical
/// authorization it established that its structure holds its outputs and
/// its successors (`super::resumable`, `footprint`), every text a result
/// keeps has a source-derived bound within the storage that structure
/// counts (paths within `MAX_PATH_BYTES`, details within `MAX_DETAIL_BYTES`,
/// the write owner's and durable errors' diagnostics within
/// `FAULT_DETAIL_BYTES`, the execution's own failure within
/// [`FAILURE_TEXT_BYTES`], a cleanup's conditions within
/// [`CONDITION_TEXT_BYTES`]), and its outcome capacity was reserved for
/// every item of its intent before its first command, which a call's
/// outcomes are a part of. Only an execution that ended before that point,
/// for want of that structure, can be short: it made no physical effect,
/// and its result is its terminal state alone, although the outcome it
/// could not keep may hold reportable domain facts.
fn coverage(result: &Generated, structure: &mut Reservation, outcomes: Option<&mut Reservation>) -> Option<Reservation> {
    let kept = match result {
        Generated::Interrupted(CreateOutcome {
            unrecorded: Some(unrecorded),
            ..
        }) => Some(outcomes_need(&unrecorded.outcomes)),
        _ => None,
    };
    let outcomes = match (kept, outcomes) {
        (Some(need), Some(outcomes)) => {
            let held = outcomes.holds(Resource::Outcomes);
            if need.count > held.count || need.bytes > held.bytes {
                return None;
            }
            Some((need, outcomes))
        }
        (Some(_), None) => return None,
        (None, _) => None,
    };
    let mut coverage = take_structure(structure, structure_bytes(result))?;
    if let Some((need, outcomes)) = outcomes {
        let part = match outcomes.split(Resource::Outcomes, need) {
            Ok(part) => part,
            Err(_) => fail_stop("an outcome capacity within what it holds could not be split"),
        };
        if coverage.merge(part).is_err() {
            fail_stop("a result's outcome capacity is not of its structure's ledger and class");
        }
    }
    Some(coverage)
}

/// Installs `result` as the job's owned result with `coverage`
/// ([`Execution::install`]). A job that bears no owned result (`NotOwned`)
/// reports its outcome as before, and both are dropped here, the result
/// before its coverage. An authorized job's installation is never refused;
/// any other refusal, for a job whose producer did not authorize it, is
/// returned, for the job's failure to carry beside its own.
pub(crate) fn install(execution: &Execution<'_>, result: Generated, coverage: Reservation) -> Result<(), String> {
    match execution.install(Box::new(result), coverage) {
        Ok(_) => Ok(()),
        Err(refused) if refused.why == NotInstalled::NotOwned => Ok(()),
        Err(refused) => {
            let why = refused.why;
            drop(refused);
            Err(format!("the generated result was not installed: {why:?}"))
        }
    }
}

/// The report of a live cleanup ([`super::cleanup::Cleanup::live`]) that
/// installs its complete result as the job's owned result, with the part of
/// the execution structure its surviving storage needs; the rest is
/// released once installed. Captures nothing, so making it allocates
/// nothing.
pub fn report() -> Report {
    Box::new(|execution, mut cleaned| {
        let Some(mut structure) = cleaned.structure.take() else {
            // The live chain moves the structure through every successor
            // and its authority was established with it.
            if execution.bears_result() {
                fail_stop("an authorized generated result reached its report without its structure");
            }
            return Ok(());
        };
        let result = Generated::Cleaned(cleaned);
        let Some(coverage) = coverage(&result, &mut structure, None) else {
            if execution.bears_result() {
                fail_stop("an authorized generated result exceeds the structure its execution established");
            }
            // A cleanup's result its job does not own: reported as before.
            drop(result);
            return Ok(());
        };
        let installed = install(execution, result, coverage);
        // Execution-only coverage, after what it covered.
        drop(structure);
        installed
    })
}

/// [`report`], after which the job ends as its operation did: failed where an
/// output was refused or left uncertain, or its round did not commit, by the
/// rules every generated body settles by ([`super::incomplete`]), and
/// otherwise in order, or as its stop decides. What was established is the
/// installed result's whichever way the job ends. Captures nothing, as
/// [`report`].
pub fn settling() -> Report {
    Box::new(|execution, cleaned| {
        let failure = unfinished(&cleaned, execution.stop_requested());
        report()(execution, cleaned)?;
        failure.map_or(Ok(()), Err)
    })
}

/// Why the live execution `cleaned` tells of did not do what it was
/// submitted for, within the engine's compact failure bound, or `None`. A
/// registration that ended in an error comes before an output's refusal, as
/// the error that ended the work does ([`crate::jobs::processing_failure`]).
fn unfinished(cleaned: &Cleaned, stopped: bool) -> Option<String> {
    let kind = cleaned.kind;
    let (registered, refusal) = match &cleaned.registration {
        Settlement::NotRequired => (None, None),
        Settlement::Committed { .. } => (Some(true), None),
        Settlement::Refused { reason, .. } => (Some(false), Some(reason.as_str())),
        Settlement::Unresolved { detail, .. }
        | Settlement::Uncertain { detail, .. }
        | Settlement::Persistent { detail, .. }
        | Settlement::Unauthorized { detail, .. }
        | Settlement::Contradicted(detail) => {
            return Some(compact(&format!("the registration of the published {} did not commit: {detail}", kind.outputs)));
        }
        Settlement::Unconfirmed | Settlement::Ineligible(_) | Settlement::Unreserved(_) => (Some(false), None),
    };
    let outputs = cleaned.outputs.as_deref().unwrap_or_default();
    super::unfinished(kind, outputs, registered, refusal, stopped).map(|failure| compact(&failure))
}

/// The generated result `reader` holds, if it holds one.
#[cfg(test)]
pub fn view(reader: &crate::jobs::ResultReader) -> Option<&Generated> {
    reader.payload()?.downcast_ref::<Generated>()
}

/// `text` within the engine's compact failure bound, in storage of exactly
/// its length: the job's terminal state, beside the complete text the
/// result keeps.
fn compact(text: &str) -> String {
    let mut end = text.len().min(MAX_FAILURE_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    super::resumable::exact(&text[..end])
}

/// The last step of an execution that ended before its registration-ready
/// boundary: installs its outputs as the job's result, then ends the job as
/// the execution ended (failed, with the compact form of the result's
/// complete failure, or stopped).
pub(crate) struct Interrupted {
    kind: &'static super::Kind,
    /// The result with its exact coverage; `None` where the execution's
    /// structure did not hold it (see [`coverage`]), the result then
    /// dropped at once, under the structure that held it.
    result: Option<(CreateOutcome, Reservation)>,
    /// Set where a result was made that the structure did not hold.
    uncovered: bool,
    failure: Option<String>,
    /// The structure part this step's own box and the job's compact
    /// failure occupy, until it ends.
    own: Option<Reservation>,
}

/// What the last step is taken apart into.
type Parts = (Option<(CreateOutcome, Reservation)>, bool, Option<String>, Option<Reservation>);

impl Interrupted {
    /// The step installing `outcome`, its coverage taken from `structure`
    /// and, for a handed-back call's item outcomes, from `outcomes`.
    pub(crate) fn new(
        outcome: CreateOutcome,
        structure: Option<&mut Reservation>,
        outcomes: Option<&mut Reservation>,
    ) -> Box<Interrupted> {
        let failure = outcome.failure.as_deref().map(compact);
        let kind = outcome.kind;
        let result = Generated::Interrupted(outcome);
        let Some(structure) = structure else {
            // No structure, so no physical authorization and no physical
            // effect; what the outcome reports is not kept as the result,
            // only its failure's compact form, as the job's state.
            drop(result);
            return Box::new(Interrupted {
                kind,
                result: None,
                uncovered: true,
                failure,
                own: None,
            });
        };
        let coverage = coverage(&result, structure, outcomes);
        let uncovered = coverage.is_none();
        let Generated::Interrupted(outcome) = result else {
            unreachable!("made above");
        };
        let result = match coverage {
            Some(coverage) => Some((outcome, coverage)),
            None => {
                drop(outcome);
                None
            }
        };
        let own = allocated(std::mem::size_of::<Interrupted>()).saturating_add(failure.as_ref().map_or(0, string));
        // The step's own storage lies in the successors' part, which an
        // execution ending here never makes (`INTERRUPTED_FIXED_BYTES`).
        let own = take_structure(structure, own);
        Box::new(Interrupted {
            kind,
            result,
            uncovered,
            failure,
            own,
        })
    }

    /// Takes the step apart, its own box freed on return, before anything
    /// its coverage covered is released.
    fn parts(self: Box<Self>) -> Parts {
        let Interrupted {
            result,
            uncovered,
            failure,
            own,
            ..
        } = *self;
        (result, uncovered, failure, own)
    }
}

impl Continuation for Interrupted {
    fn kind(&self) -> &'static str {
        self.kind.operation
    }

    fn identity(&self) -> Identity {
        Identity {
            phase: "interrupted",
            ..Identity::default()
        }
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, _: Completion) -> Next {
        let (result, uncovered, mut failure, own) = self.parts();
        let refused = match result {
            Some((result, coverage)) => install(execution, Generated::Interrupted(result), coverage).err(),
            None if uncovered && execution.bears_result() => {
                fail_stop("an authorized interrupted result exceeds the structure its execution established")
            }
            // Ended before its physical authorization, with no effect: its
            // terminal state is its result, whatever facts the outcome
            // that could not be kept reported.
            None => None,
        };
        // Execution-only coverage of this step, after its box.
        drop(own);
        if let Some(refused) = refused {
            // The execution's own failure stays first, the refusal beside it.
            failure = Some(match failure {
                Some(failure) => format!("{failure}; {refused}"),
                None => refused,
            });
        }
        match failure {
            Some(failure) => Next::Done(Err(failure)),
            None => Next::Done(Ok(())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D3-1-C1 maximum fit: the new storage of a normal and of an
    /// interrupted result stays within the parts of the execution structure
    /// that are freed, or never made, before it is (checked at compile time
    /// as well), and the production capacities the structure is reserved
    /// from stay exactly as approved (D2-RES04), as do the started
    /// continuations, which no result holds. The values are reported for the
    /// record; they are source-derived, not measured (RS-01).
    #[test]
    fn a_result_fits_the_structure_its_execution_reserved() {
        let freed = allocated(std::mem::size_of::<Cleanup>()) + allocated(std::mem::size_of::<Register>());
        assert!(NORMAL_RESULT_BYTES <= freed);
        assert!(INTERRUPTED_FIXED_BYTES <= SUCCESSOR_BYTES);
        let capacities = crate::jobs::capacities(&crate::jobs::Limits::production());
        let structures = capacities.get(Resource::Structures);
        assert_eq!(
            (structures.total.bytes - structures.protected.bytes, structures.protected.bytes, structures.total.bytes),
            (382_664_196, 66_812_672, 449_476_868)
        );
        let continuations = capacities.get(Resource::Continuations);
        assert_eq!((continuations.total, continuations.protected), (Need::count(200), Need::count(50)));
        println!(
            "normal result {NORMAL_RESULT_BYTES} <= freed successors {freed}; interrupted fixed \
             {INTERRUPTED_FIXED_BYTES} <= successors {SUCCESSOR_BYTES}; failure text bound {FAILURE_TEXT_BYTES}; \
             generated {} interrupted step {}; started continuations {:?} (protected {:?})",
            std::mem::size_of::<Generated>(),
            std::mem::size_of::<Interrupted>(),
            continuations.total,
            continuations.protected,
        );
    }

    /// An interrupted result of one output at a valid long native path
    /// (exactly `MAX_PATH_BYTES`), not committed, with no handed-back call:
    /// its failure quotes a write owner's diagnostic, which is made within
    /// the established 1 024-byte bound however long the error's text.
    fn long_outcome() -> CreateOutcome {
        let detail = crate::jobs::writer::diagnostic(format_args!("{}", "d".repeat(8 * MAX_FAILURE_BYTES)));
        let path = format!("out/{}", "p".repeat(crate::filesystem::workspace::MAX_PATH_BYTES - 4));
        CreateOutcome {
            kind: &crate::archive::CREATE,
            operation_id: "0".repeat(IDENTIFIER_BYTES),
            outputs: vec![OutputResult {
                path,
                state: super::super::OutputState::Published,
                size_bytes: 1,
                sha256: None,
                reason: None,
                detail: None,
            }],
            registered: None,
            refusal: None,
            phase: None,
            failure: Some(format!(
                "the admit write did not commit, so the operation is left to recovery: request (conflict): {detail}"
            )),
            unrecorded: None,
        }
    }

    /// B4, §10: a write owner's or durable error's diagnostic is kept within
    /// the established writer bound however long the error's text, marked
    /// where it was cut; the result keeps its complete failure (longer than
    /// the compact status bound) and its long path whole, and its coverage
    /// is split exactly or not at all: a structure holding one byte less
    /// than the result measures gives nothing, and is left as it was.
    #[test]
    fn a_result_is_kept_whole_and_covered_exactly_or_not_at_all() {
        use crate::jobs::{Class, Engine, Limits};
        let diagnostic = crate::jobs::writer::diagnostic(format_args!("{}", "e".repeat(4 * MAX_FAILURE_BYTES)));
        assert!(diagnostic.len() <= crate::jobs::writer::FAULT_DETAIL_BYTES && diagnostic.ends_with("..."));
        assert!(diagnostic.capacity() <= crate::jobs::writer::FAULT_DETAIL_BYTES);

        let engine = Engine::new(Limits::production()).unwrap();
        let ledger = std::sync::Arc::clone(engine.resources());
        let reserve = |bytes| ledger.reserve(Class::Ordinary, &[(Resource::Structures, Need::new(0, bytes))]).unwrap();
        let result = Generated::Interrupted(long_outcome());
        let needed = structure_bytes(&result);
        let Generated::Interrupted(outcome) = &result else { unreachable!() };
        let failure = outcome.failure.as_deref().unwrap();
        assert!(failure.len() > MAX_FAILURE_BYTES && failure.len() <= FAILURE_TEXT_BYTES);
        assert_eq!(outcome.outputs[0].path.len(), crate::filesystem::workspace::MAX_PATH_BYTES);

        let mut short = reserve(needed - 1);
        assert!(coverage(&result, &mut short, None).is_none());
        assert_eq!(short.holds(Resource::Structures), Need::new(0, needed - 1), "nothing taken");
        drop(short);

        let mut structure = reserve(needed + 4096);
        let covered = coverage(&result, &mut structure, None).expect("covered");
        assert_eq!(covered.holds(Resource::Structures), Need::new(0, needed));
        assert_eq!(structure.holds(Resource::Structures), Need::new(0, 4096));
        drop((result, covered, structure));
        assert_eq!(ledger.in_use(Resource::Structures), Need::default());

        // The last step keeps the complete result with that coverage, its
        // own box and compact failure apart; the job's status gets the
        // compact form only.
        let mut structure = reserve(needed + 4096);
        let step = Interrupted::new(long_outcome(), Some(&mut structure), None);
        let (Some((kept, coverage)), false) = (step.result.as_ref(), step.uncovered) else {
            panic!("the result is covered");
        };
        assert_eq!(coverage.holds(Resource::Structures), Need::new(0, needed));
        assert_eq!(kept.outputs[0].path.len(), crate::filesystem::workspace::MAX_PATH_BYTES);
        assert!(kept.failure.as_deref().unwrap().ends_with("..."), "the diagnostic's cut is marked, nothing else cut");
        assert_eq!(step.failure.as_deref().map(str::len), Some(MAX_FAILURE_BYTES));
        let own = step.own.as_ref().unwrap().holds(Resource::Structures).bytes;
        assert_eq!(own, allocated(std::mem::size_of::<Interrupted>()) + allocated(MAX_FAILURE_BYTES));
        assert_eq!(structure.holds(Resource::Structures), Need::new(0, 4096 - own));
        // Short: the result is dropped at once, under the structure that
        // held it, and only the step's own storage is taken.
        let mut short = reserve(needed - 1);
        let step2 = Interrupted::new(long_outcome(), Some(&mut short), None);
        assert!(step2.result.is_none() && step2.uncovered);
        drop((step, step2, structure, short));
        assert_eq!(ledger.in_use(Resource::Structures), Need::default());
        assert!(engine.join().settled());
    }

    /// N2: a handed-back call's outcome capacity counts its issued outcomes
    /// as units and its vector's backing slots as bytes: a vector truncated
    /// below its capacity keeps the bytes of every slot and the units of its
    /// outcomes alone; what the outcome bytes do not count (the allocations'
    /// overheads) is measured into the structure part.
    #[test]
    fn handed_back_outcomes_are_counted_by_obligation_and_by_backing_slot() {
        let reserved = || ItemOutcome {
            state: crate::persistence::records::ItemState::Applied,
            stage_name: Some(String::with_capacity(crate::durable::MAX_STAGE_NAME_BYTES)),
            stage_length: None,
            retained_slot: Some(String::with_capacity(crate::durable::MAX_STAGE_NAME_BYTES)),
            retained_kind: None,
            pending: false,
            detail: Some(String::with_capacity(crate::durable::MAX_DETAIL_BYTES)),
        };
        let overhead = crate::specification::ALLOCATION_OVERHEAD;
        // Exactly as long as its backing allocation: the outcome bytes count
        // the slot and its texts' bytes; the overheads of the vector and of
        // its three texts are the structure's.
        let mut whole: Vec<ItemOutcome> = Vec::with_capacity(1);
        whole.push(reserved());
        assert_eq!(outcomes_need(&whole), Need::new(1, RECORDED_ITEM_BYTES));
        assert_eq!(outcomes_beyond(&whole), 4 * overhead);
        // Truncated below its capacity (a call returning fewer outcomes
        // than members): one unit, the bytes of both backing slots, which
        // then hold its overheads as well.
        let mut cut: Vec<ItemOutcome> = Vec::with_capacity(2);
        cut.push(reserved());
        cut.push(reserved());
        cut.truncate(1);
        assert_eq!((cut.len(), cut.capacity()), (1, 2));
        assert_eq!(outcomes_need(&cut), Need::new(1, 2 * RECORDED_ITEM_BYTES));
        assert_eq!(outcomes_beyond(&cut), 0);
    }
}
