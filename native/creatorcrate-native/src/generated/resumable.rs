//! The physical execution of a batch of generated outputs as continuation
//! steps on the permanent engine (AP-01, AP-07, AR-01, AR-04): the half of
//! the durable generated operation between its owned staging result and its
//! registration, shared by every kind of generated output ([`Kind`]).
//!
//! It receives what staging hands over as owned values ([`Batch`]): the
//! resumable operation, recorded `preparing` and owned by the job, with its
//! held private directory; one entry per planned output, a staged
//! [`Candidate`] in its held staging workspace or why it was not staged; the
//! validated specification, read through [`Plan`]; and the operation's
//! settlement capacity. It executes what [`super::create`] executes after
//! staging, with the same items, contexts, admissions, authorizations and
//! shared filesystem calls, as typed steps that wait for the database
//! through the session's write owner holding no worker:
//!
//! 1. **Intent.** Each staged output's registration context is read from
//!    its stage ([`super::stage_context`]); one whose stage cannot be
//!    inspected fails alone, its staging removed. The staged outputs' items,
//!    one `publish` for a free destination, `capture` and `replace` for an
//!    authorized incumbent, are the operation's intent, recorded once
//!    (`Command::Begin`). An output that was not staged records no item.
//! 2. **Admission**, per output in plan order, immediately before its call:
//!    its candidate is taken by the operation, retained, first
//!    (`Operation::hold_candidate`), then its items are admitted against
//!    every other unsettled operation's pending effects together with its
//!    business authorization, checked against the current catalogue in the
//!    same transaction ([`super::Authorization::check`]). Staging found the
//!    destination eligible and parsed the authorization; neither authorizes
//!    anything here. A refusal is that output's alone, recorded `not_applied`
//!    with nothing attempted.
//! 3. **Issue.** An admitted call is issued only under the job's permit for
//!    exactly that call (`Execution::issue`), consumed by it. A free
//!    destination is published to without replacing anything
//!    (`Operation::publish`); an incumbent is replaced only if, read once
//!    where the capture finds it, it holds the bytes the application
//!    recorded ([`super::replacement_authority`], `Operation::replace`). A
//!    permit the session's retirement refuses leaves the call never issued:
//!    its items are recorded `not_applied`, and nothing further is issued.
//! 4. **Recording.** The call's outcomes, written into storage allocated
//!    before it was issued, are recorded through the write owner as
//!    settlement (`Command::Record`), however long the database takes, and
//!    never issued again; its candidate is given up only then.
//!
//!    A plan whose operation does more than publish ([`Plan::completes`]) ends
//!    here instead: its intent holds its further items too
//!    ([`Plan::following`]), and the successor receives the operation still
//!    executing, whatever became of its outputs ([`Physical::Executing`]).
//! 5. **Completion.** Once no further call is due (every output executed, a
//!    stop observed between outputs, or nothing further may be issued), the
//!    execution is completed in one settlement transaction
//!    (`Command::Finish`): items never attempted are recorded so, and the
//!    first registration round of the applied, eligible items is fixed with
//!    its permit, moving the operation to `registering`, or, with nothing
//!    to register, to `attention` or `cleanup`.
//!
//! **Registration-ready boundary.** The completed execution is handed, as an
//! owned [`Ready`], to the successor given at construction ([`Registrar`]),
//! which the job resumes next: the operation, still owned, its directory
//! held; the registration round to request; every output's result; the
//! database request unit; the outcome capacity kept for its settlement, one
//! outcome of each incumbent it retains and at least one, since an operation
//! retaining nothing still records its cleanup's settlement; and the
//! structural reservation of its outputs' results and of its successors. The
//! specification's capacity and every other outcome capacity are released
//! once nothing recorded needs them.
//!
//! **Structural ownership.** The storage the generated chain keeps across its
//! handoffs (the outputs' results in plan order, the operation's intent and
//! its items' contexts until the intent is recorded, the candidates and
//! their names while it executes, and the storage of its registration and
//! cleanup successors, further rounds included) is accounted by one
//! reservation of execution structure (`Resource::Structures`, D2-RES01),
//! never of specification capacity, so an operation holding its validated
//! specification never waits for more of it ([`needs`], [`structure_bytes`]).
//! The producer reserves it with its settlement capacity, all at once and
//! before its first command, from the outputs it validated. The execution's
//! representation, with the bounded detail a staged output's result can still
//! be given, is checked against it ([`footprint`]) before the result's
//! authority, the intent or any effect, so nothing is issued without it and
//! no result outgrows it later, and it is moved, never copied
//! or reserved again, through every successor to the cleanup's result, whose
//! receiver releases it after the storage it covers. A candidate's path is
//! moved into its output's result rather than copied; a result's detail and
//! every item's path and context are held in storage of exactly their
//! bounded length ([`exact`]).
//! Nothing here registers, restores, disposes of or removes what the records
//! name: registration, restoration and disposal follow from the records. The
//! permanent successor is the writer-owned registration of the round
//! (`super::registration::registering`).
//!
//! **Failures.** A write that does not commit is classified by its typed
//! disposition (`Written::disposition`), never by its text: a write certainly
//! not applied before anything was issued ends nothing public, and an
//! admission that may have committed halts the operation with its records as
//! they are, and the job ends. Recovery then takes the admitted call as
//! possibly issued, keeping its paths protected and its retained candidate;
//! nothing is issued again. Contention and recoverable storage failures are
//! the write owner's to wait out.
//!
//! **Known outcomes** (SET-01). The recording of an issued (or withheld)
//! call's outcomes declares that it holds them
//! (`Continuation::records_outcome`). The write owner records it through
//! every recoverable failure, automatically and without issuing anything
//! again. If it hands the recording back without a commit (a contradicting
//! record, a constraint, a panicking attempt, a lock met again on a
//! reopened connection, invalid authority, the drain's end), the operation
//! halts and the job ends at once with a typed unresolved result
//! ([`super::CreateOutcome::unrecorded`]): every output's actual state, the
//! call's item outcomes with their evidence (its kept candidate, a captured
//! incumbent's retention slot) and the recording's typed settlement, kept
//! apart, so a published output whose recording failed is reported
//! published, never failed. Nothing further is issued, completed, restored
//! or removed; the records keep the call pending and protected, the held
//! candidate stays retained in the private directory, and the job's
//! ownership, grants, specification and other reservations are released, so
//! recovery can acquire the operation again in the same session wherever
//! the authority is valid. The result is the job's owned result
//! (`super::result`), which takes over, before the execution ends, the
//! execution structure and the outcome capacity of the call's items that
//! cover what it keeps; a job that bears no owned result reports its
//! failure alone. A call the write owner's invalid authority kept
//! from being issued (`IssueRefused::Unrecordable`) is withheld, as for
//! retirement, and handed back so.
//!
//! **Stops** are observed only where nothing is under way: before the
//! intent, between outputs, and by each call's own final stop decision,
//! which settles that output as stopped. A stop never overrides an outcome
//! already established, whose recording and completion go on.
//!
//! The durable Archive is executed here (`crate::archive::resumable::create`).

use std::sync::Arc;

use super::{
    Destination, Kind, OutputResult, OutputState, Publication, SUPERSEDED, Unstaged,
    replacement_authority, stage_context,
};
use crate::durable::resumable::{Admission, Admitted, Command, Completed, Operation, Returned};
use crate::durable::{ItemSpec, MAX_DETAIL_BYTES, RECORDED_ITEM_BYTES};
use crate::filesystem::replacement::Authority as Replacing;
use crate::filesystem::workspace::{Flow, HeldWorkspace, MAX_COMPONENT_BYTES, Stage};
use crate::jobs::{
    ClaimRefused, Completion, Continuation, Decision, Disposition, Execution, Identity, IssueRefused, Need, Next,
    Reservation, Resource, Unrecorded, Wait, WriteOutcome, Written,
};
use crate::jobs::writer::diagnostic;
use crate::persistence::PersistenceError;
use crate::persistence::records::{Effect, ItemState, Phase, Write};
use crate::persistence::registration::RegistrationRequest;
use crate::specification::{self, Validated, allocation};

/// One planned output as the shared execution structure is sized for it
/// ([`structure_bytes`]): the byte length of its path, the bytes of its
/// item context's canonical texts (`super::Publication::context_bytes`) and
/// the items it records once staged: 1 for a free destination, 2 for an
/// incumbent's capture and replacement, 0 for an output refused before
/// staging, which records nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Planned {
    pub path: usize,
    pub context: usize,
    pub items: usize,
}

/// The settlement and structural capacity a producer reserves for a batch,
/// all together and before its first command (AR-01): the database request
/// unit; the outcome capacity of the `items` its staged outputs can record,
/// and at least one outcome, which its cleanup records even where nothing
/// was staged or nothing is retained; and the execution structure
/// (`Resource::Structures`, never specification capacity) of the `planned`
/// outputs, in plan order, of an operation whose own registration context
/// holds `operation_context` bytes ([`structure_bytes`]).
pub fn needs<P: Plan>(
    items: usize,
    planned: impl IntoIterator<Item = Planned>,
    operation_context: usize,
) -> Vec<(Resource, Need)> {
    let mut needs = crate::durable::resumable::needs(items.max(1));
    needs.push((Resource::Structures, Need::new(0, structure_bytes::<P>(planned, operation_context))));
    needs
}

/// The heap bytes the three names of a staged candidate hold
/// (`HeldWorkspace` name, `Stage` workspace and name), each a single path
/// component.
const CANDIDATE_NAMES_BYTES: u64 = 3 * (MAX_COMPONENT_BYTES as u64 + specification::ALLOCATION_OVERHEAD);

/// The fixed storage of the operation itself: its identifier, label and
/// generation, and the shared identity texts (`Arc<str>`, two per step) of
/// the execution, the registration and the cleanup.
// Identifiers and generations are 32 hexadecimal digits; a label at most
// 200 characters of 4 bytes (`schema/effects.sql`); an `Arc<str>` holds its
// two counts before its text.
const OPERATION_BYTES: u64 = (32 + 800 + 32 + 6 * (16 + 32)) + 9 * specification::ALLOCATION_OVERHEAD;

/// What making one output's item context holds beside the contexts already
/// made, one output at a time: the text as it is built, whose growth by
/// doubling holds at most twice its length, and its copy of exactly its
/// length ([`exact`]).
const CONTEXT_WORKING_BYTES: u64 =
    3 * (super::MAX_OUTPUT_CONTEXT_BYTES as u64 + super::FACTS_BYTES as u64 + specification::ALLOCATION_OVERHEAD);

/// The most registration rounds an operation of `items` items has: every
/// round registers at least one member no earlier round registered. Only the
/// provisional sizing ([`maximal_structure_bytes`]) counts rounds.
const fn rounds(items: u64) -> u64 {
    items
}

/// A source-derived bound of the storage the shared generated chain holds
/// for a batch of `planned` outputs of an operation whose registration
/// context holds `operation_context` bytes, with the allocation model of
/// `crate::specification`; mutually exclusive storage is counted once, at
/// its larger:
/// - held from the reservation to the cleanup's result: the results (one
///   vector, each holding its path, moved from its candidate or refusal, and
///   a detail of at most `MAX_DETAIL_BYTES`); the operation's intent (its
///   items' and states' vectors and each item's copy of its path); the
///   execution's own continuation; the operation's identity texts; the
///   registration and cleanup successors (`super::cleanup::SUCCESSOR_BYTES`);
///   and a further round's registration, the same whatever the operation's
///   members and rounds (`super::registration::FURTHER_ROUND_BYTES`);
/// - held until the registration-ready boundary: the candidates' vector and
///   each staged candidate's three names;
/// - one at a time: the batch's outputs' vector while the execution takes
///   it over, the operation's registration context until its preparation is
///   recorded, or every staged output's item context (and a superseded
///   capture's marker) from the intent's construction until it is recorded.
///
/// The allocator's actual behaviour is not measured here (RS-01).
pub fn structure_bytes<P: Plan>(planned: impl IntoIterator<Item = Planned>, operation_context: usize) -> u64 {
    let text = |bytes: usize| allocation(bytes as u64);
    let vector = |count: usize, size: usize| allocation((count as u64).saturating_mul(size as u64));
    let (mut outputs, mut items, mut staged) = (0usize, 0usize, 0usize);
    let (mut held, mut contexts) = (0u64, 0u64);
    for output in planned {
        outputs = outputs.saturating_add(1);
        items = items.saturating_add(output.items);
        staged = staged.saturating_add(usize::from(output.items > 0));
        held = held
            .saturating_add(text(output.path))
            .saturating_add(text(MAX_DETAIL_BYTES))
            .saturating_add((output.items as u64).saturating_mul(text(output.path)));
        if output.items > 0 {
            contexts = contexts.saturating_add(text(output.context.saturating_add(super::FACTS_BYTES)));
        }
        if output.items > 1 {
            contexts = contexts.saturating_add(text(SUPERSEDED.len()));
        }
    }
    let one_at_a_time = vector(outputs, std::mem::size_of::<Result<Candidate, Unstaged>>())
        .max(text(operation_context))
        .max(contexts.saturating_add(if staged > 0 { CONTEXT_WORKING_BYTES } else { 0 }));
    held.saturating_add(vector(outputs, std::mem::size_of::<OutputResult>()))
        .saturating_add(vector(items, std::mem::size_of::<ItemSpec>()))
        .saturating_add(vector(items, std::mem::size_of::<ItemState>()))
        .saturating_add(allocation(std::mem::size_of::<Publish<P>>() as u64))
        .saturating_add(OPERATION_BYTES)
        .saturating_add(super::cleanup::SUCCESSOR_BYTES)
        .saturating_add(super::registration::FURTHER_ROUND_BYTES)
        .saturating_add(vector(outputs, std::mem::size_of::<Option<Candidate>>()))
        .saturating_add((staged as u64).saturating_mul(CANDIDATE_NAMES_BYTES))
        .saturating_add(one_at_a_time)
}

/// The ratio of a canonical context text to the specification text it was
/// decoded from: at most 4.5 (`crate::specification::ARCHIVE_DECODING_PER_BYTE`),
/// written as halves.
const CANONICAL_HALVES: u64 = 9;

/// The execution structure ([`structure_bytes`]) of the largest live
/// operation the limits admit, `affected_paths` declared paths and a
/// specification of `specification_bytes`: the provisional ordinary share of
/// `Resource::Structures` (D2-RES02, RS-01). Every output's own path is a
/// declared path, so it plans at most `affected_paths` outputs, each staged
/// with an incumbent (two items); its path, copied three times (its result
/// and its two items), and its item context, at most 4.5 times the canonical
/// texts' span, are decoded from disjoint parts of the specification, so
/// together they hold at most 4.5 times its bytes, with each allocation's
/// overhead; every other part is fixed per output or per operation. The
/// successors and a further round's registration are counted as the approved
/// provisional sizing counts them (D2-RES04,
/// `super::registration::provisional`), with the members' and rounds' storage
/// that representation held, and a round's registration never less than its
/// bounded size (`super::registration::FURTHER_ROUND_BYTES`), which a small
/// configuration's provisional sizing can be: the production share stays
/// exactly as approved until RS-01 recalibrates it, and still covers every
/// supported live operation, whose round [`structure_bytes`] counts at its
/// bounded size (D2-HIST02, D2-REG01).
pub fn maximal_structure_bytes(affected_paths: usize, specification_bytes: usize) -> u64 {
    let outputs = affected_paths;
    let items = outputs.saturating_mul(crate::durable::MAX_ITEMS_PER_PATH);
    let text = |bytes: usize| allocation(bytes as u64);
    let vector = |count: usize, size: usize| allocation((count as u64).saturating_mul(size as u64));
    let decoded = (specification_bytes as u64).saturating_mul(CANONICAL_HALVES) / 2;
    // Each output: the overhead of its result's path and its two items'
    // paths, its detail, its item context's facts and overhead, and a
    // superseded marker; the paths' and contexts' bytes themselves are
    // `decoded`. Counting the contexts' part unconditionally covers the
    // other storage held one at a time with them, beside whichever of that
    // is larger.
    let per_output = 3 * specification::ALLOCATION_OVERHEAD
        + text(MAX_DETAIL_BYTES)
        + text(super::FACTS_BYTES)
        + text(SUPERSEDED.len())
        + CANDIDATE_NAMES_BYTES;
    let one_at_a_time = vector(outputs, std::mem::size_of::<Result<Candidate, Unstaged>>())
        .max(text(super::MAX_OPERATION_CONTEXT_BYTES))
        .max(CONTEXT_WORKING_BYTES);
    let further = super::registration::provisional::further_round_bytes(items as u64, rounds(items as u64))
        .max(super::registration::FURTHER_ROUND_BYTES);
    // The fixed terms a live operation actually claims ([`structure_bytes`])
    // can exceed the frozen basis the approved derivation counts: the
    // execution's actual width, and the actual successors. Where the
    // provisional further round, which a live round claims only at its
    // bounded size, does not already cover that difference (only for small
    // limits), the difference is added, so the share covers every live claim
    // the limits admit; at the production limits nothing is added.
    let live_fixed = allocation(std::mem::size_of::<Publish<MaximalPlan>>() as u64)
        .saturating_add(super::cleanup::SUCCESSOR_BYTES)
        .saturating_add(super::registration::FURTHER_ROUND_BYTES);
    let counted_fixed = allocation(D2_RES04_PUBLISH_WIDTH)
        .saturating_add(super::registration::provisional::SUCCESSOR_BYTES)
        .saturating_add(further);
    let floor = live_fixed.saturating_sub(counted_fixed);
    (outputs as u64)
        .saturating_mul(per_output)
        .saturating_add(decoded)
        .saturating_add(vector(outputs, std::mem::size_of::<OutputResult>()))
        .saturating_add(vector(items, std::mem::size_of::<ItemSpec>()))
        .saturating_add(vector(items, std::mem::size_of::<ItemState>()))
        .saturating_add(allocation(D2_RES04_PUBLISH_WIDTH))
        .saturating_add(OPERATION_BYTES)
        .saturating_add(super::registration::provisional::SUCCESSOR_BYTES)
        .saturating_add(further)
        .saturating_add(floor)
        .saturating_add(vector(outputs, std::mem::size_of::<Option<Candidate>>()))
        .saturating_add(one_at_a_time)
}

/// The plan [`maximal_structure_bytes`] sizes the execution's own
/// continuation for: a validated Archive request
/// (`crate::archive::CreateRequest`) held inline, at least as wide as the
/// handle on the shared specification the live Archive staging hands over
/// (`crate::archive::resumable::Shared`), which the approved provisional
/// capacity keeps counting at this width.
type MaximalPlan = crate::archive::CreateRequest;

/// The width of `Publish<MaximalPlan>` the approved provisional capacity of
/// `Resource::Structures` was derived with (D2-RES04): a frozen basis, not a
/// type's current width, so the approved capacity is the same in every build
/// and does not follow later layout changes. What a live operation claims
/// ([`structure_bytes`]) always counts the actual width, which
/// [`maximal_structure_bytes`] covers, until RS-01 recalibrates the basis.
const D2_RES04_PUBLISH_WIDTH: u64 = 1_488;

const _: () = assert!(
    std::mem::size_of::<Publish<crate::archive::resumable::Shared>>() <= std::mem::size_of::<Publish<MaximalPlan>>()
);

/// The storage the execution's own representation holds and can come to
/// hold, measured from its actual capacities with the same model as
/// [`structure_bytes`]: the results with their texts, the candidates' vector
/// and every staged candidate's names, and the successors' fixed storage;
/// and, for every staged output, the detail its result can still be given,
/// within `MAX_DETAIL_BYTES` ([`bounded`]), beside its candidate's names (a
/// refused admission's candidate may not be released). A detail a result
/// already holds is counted once, as held.
pub(crate) fn footprint(results: &Vec<OutputResult>, candidates: &Vec<Option<Candidate>>) -> u64 {
    let texts = results.iter().fold(0u64, |sum, result| {
        sum.saturating_add(specification::string(&result.path))
            .saturating_add(result.detail.as_ref().map_or(0, specification::string))
    });
    let names = candidates.iter().flatten().fold(0u64, |sum, candidate| {
        sum.saturating_add(candidate.workspace.heap_bytes())
            .saturating_add(candidate.stage.heap_bytes())
    });
    specification::vec(results)
        .saturating_add(specification::vec(candidates))
        .saturating_add(texts)
        .saturating_add(names)
        .saturating_add(future_details(results, candidates))
        .saturating_add(super::cleanup::SUCCESSOR_BYTES)
}

/// What the results of the staged outputs can still be given as their
/// bounded detail ([`footprint`]), beyond a detail already held.
fn future_details(results: &[OutputResult], candidates: &[Option<Candidate>]) -> u64 {
    results
        .iter()
        .zip(candidates)
        .filter(|(_, candidate)| candidate.is_some())
        .fold(0u64, |sum, (result, _)| {
            let held = result.detail.as_ref().map_or(0, specification::string);
            sum.saturating_add(allocation(MAX_DETAIL_BYTES as u64).saturating_sub(held))
        })
}

/// `text` in a new allocation of exactly its length (`String::with_capacity`
/// allocates exactly what it is asked for), so the storage it holds is the
/// length the structure was sized for, whatever capacity `text` was built
/// with.
pub(crate) fn exact(text: &str) -> String {
    let mut exact = String::with_capacity(text.len());
    exact.push_str(text);
    exact
}

/// `detail` kept within `MAX_DETAIL_BYTES`, cut at a character boundary,
/// in storage of exactly that length: the longer text, the producer's, is
/// released once its bounded copy is made.
fn bounded(detail: &mut Option<String>) {
    let Some(text) = detail.as_mut() else {
        return;
    };
    if text.capacity() <= MAX_DETAIL_BYTES {
        return;
    }
    let mut end = text.len().min(MAX_DETAIL_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    *text = exact(&text[..end]);
}

/// The validated specification of a batch of generated outputs, as its
/// physical execution reads it.
pub trait Plan: Send + 'static {
    /// One per planned output, in plan order.
    fn publications(&self) -> &[Publication];

    /// The project the operation was authorized for, revalidated in every
    /// admission transaction
    /// ([`super::authorization::project_current`]).
    fn project(&self) -> &crate::recovery::job::Project;

    /// Whether the job holds the live claim of planned output `index`'s
    /// write (`crate::jobs::Execution::claim_write`), as its admission
    /// requires: always, for a plan executed under its project's grant.
    fn claimed(&self, index: usize) -> bool;

    /// The project directory ownership token its execution verified against
    /// the bound catalogue binding and the directory's contained marker
    /// before it accessed the project (F5), which every admission requires
    /// still bound; `None` for a plan whose staging verifies none.
    fn ownership(&self) -> Option<&str> {
        None
    }

    /// The items the operation's intent holds after those of its outputs, which
    /// the successor carries out.
    fn following(&self) -> Vec<ItemSpec> {
        Vec::new()
    }

    /// Whether the operation is complete with its outputs. One that is not is
    /// handed over as it is, its completion the successor's.
    fn completes(&self) -> bool {
        true
    }
}

/// One staged output: its staging workspace, held as expendable staging of
/// the operation's directory and holding nothing of another output; the
/// completed stage of exactly its bytes and their SHA-256, computed as they
/// were written; and how its destination is to be published to, as staging's
/// inexpensive validation found it.
#[derive(Debug)]
pub struct Candidate {
    pub path: String,
    pub workspace: HeldWorkspace,
    pub stage: Stage,
    pub sha256: [u8; 32],
    pub destination: Destination,
}

/// What staging hands to the physical execution (see the module
/// documentation): `outputs` has one entry per planned output, in plan
/// order; `request` is the operation's database request unit; `outcomes`
/// the outcome capacity of `items`, the items its staged outputs can record,
/// and at least one; `structure` the structural reservation of the chain
/// ([`needs`]).
pub struct Batch<P: Plan> {
    pub kind: &'static Kind,
    pub operation: Operation,
    pub outputs: Vec<Result<Candidate, Unstaged>>,
    pub plan: Validated<P>,
    pub request: Reservation,
    pub outcomes: Reservation,
    pub items: usize,
    pub structure: Reservation,
}

/// How the physical execution ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Physical {
    /// Nothing was staged, so nothing was intended: the operation is still
    /// recorded `preparing`, its directory held, for its disposal.
    Unbegun,
    /// The completion committed: `registration` is the round to request, if
    /// an applied item is eligible, and `after_registration` where the
    /// operation goes once its rounds are committed.
    Finished {
        registration: Option<RegistrationRequest>,
        after_registration: Phase,
    },
    /// The outputs were gone through, and the operation is still `executing`,
    /// for a plan it does not complete ([`Plan::completes`]).
    Executing,
}

/// The authoritative state at the registration-ready boundary, owned by the
/// job (see the module documentation).
pub struct Ready {
    pub kind: &'static Kind,
    /// Still owned by the job, its private directory held.
    pub operation: Operation,
    pub physical: Physical,
    /// One per planned output, in plan order: its state and the
    /// classification of a refusal. An executed output's detail is its items'
    /// recorded detail, in the records alone.
    pub outputs: Vec<OutputResult>,
    pub request: Reservation,
    /// One outcome of each incumbent the operation retains, whose
    /// restoration or disposal records it, and at least one, which its
    /// cleanup records.
    pub retained: Reservation,
    /// The structural reservation of `outputs` and of the successors
    /// ([`needs`]); declared after `outputs`, so it is released after them.
    pub structure: Reservation,
}

/// Receives the registration-ready state and returns the job's next
/// continuation.
pub type Registrar = Box<dyn FnOnce(Ready) -> Box<dyn Continuation> + Send>;

/// Where a test observes the execution, and what it then does.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Point {
    /// An output's candidate is held, retained; its admission is not
    /// submitted yet.
    Held(usize),
    /// An output's admission committed; its permit is not asked for yet.
    Admitted(usize),
    /// An output's call returned; its outcome's recording is not submitted.
    Issued(usize),
    /// An output's outcome is recorded.
    Recorded(usize),
    /// The completion committed; nothing is handed over yet.
    Finished,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Continue,
    /// The job is lost here, as when its worker ends: nothing in memory
    /// survives, and nothing it holds on storage is removed.
    Lose,
}

/// A test's view of the execution: `at` each [`Point`]; `decide`, if given,
/// takes every final stop decision of the calls instead of the job's stop.
#[cfg(test)]
pub(crate) struct Probe {
    pub(crate) at: Box<dyn FnMut(Point, &Execution<'_>, &Operation) -> Action + Send>,
    pub(crate) decide: Option<Box<dyn FnMut() -> Flow + Send>>,
}

/// The physical execution of a [`Batch`] as continuation steps (see the
/// module documentation).
pub struct Publish<P: Plan> {
    kind: &'static Kind,
    operation: Option<Operation>,
    plan: Option<Validated<P>>,
    /// Per planned output, its candidate until it is admitted.
    candidates: Vec<Option<Candidate>>,
    results: Vec<OutputResult>,
    /// Items the outcome capacity was reserved for.
    reserved_items: usize,
    /// The next planned output the current pass over the outputs looks at;
    /// while the job waits for a deferred output's claim ([`Wait::Claim`]),
    /// that output. Where the pass looks for the next candidate's first
    /// intent item is the operation's call position (EA-12): the candidates
    /// still held and the items still planned never admitted are in the
    /// same order, each candidate's one or two items, so each one's original
    /// ordinal is found without storing it, whatever was executed or
    /// deferred before.
    next: usize,
    /// The output whose admission or outcome the pending write concerns,
    /// and its destination.
    current: Option<(usize, Destination)>,
    request: Option<Reservation>,
    outcomes: Option<Reservation>,
    waiting: Option<Command>,
    started: bool,
    registrar: Option<Registrar>,
    /// The operation's generation and identifier, shared with every request
    /// it submits ([`Identity`]): made once, before anything is issued.
    ids: (Arc<str>, Arc<str>),
    #[cfg(test)]
    probe: Option<Probe>,
    /// Declared last: a field is dropped in declaration order, so the
    /// storage it accounts for is freed before it is released.
    structure: Option<Reservation>,
}

impl<P: Plan> Publish<P> {
    pub fn new(batch: Batch<P>, registrar: Registrar) -> Publish<P> {
        let Batch {
            kind,
            operation,
            outputs,
            plan,
            request,
            outcomes,
            items,
            structure,
        } = batch;
        let mut results = Vec::with_capacity(outputs.len());
        let candidates = outputs
            .into_iter()
            .map(|output| match output {
                Ok(mut candidate) => {
                    // Moved, not copied: the result owns the path from now
                    // on, and the candidate is read through its index.
                    results.push(OutputResult {
                        path: std::mem::take(&mut candidate.path),
                        state: OutputState::NotAttempted,
                        size_bytes: candidate.stage.len(),
                        sha256: Some(candidate.sha256),
                        reason: None,
                        detail: None,
                    });
                    Some(candidate)
                }
                Err(unstaged) => {
                    let mut result = not_staged(unstaged);
                    bounded(&mut result.detail);
                    results.push(result);
                    None
                }
            })
            .collect();
        let ids = (Arc::from(operation.generation()), Arc::from(operation.id().as_str()));
        Publish {
            kind,
            ids,
            operation: Some(operation),
            plan: Some(plan),
            candidates,
            results,
            reserved_items: items,
            next: 0,
            current: None,
            request: Some(request),
            outcomes: Some(outcomes),
            waiting: None,
            started: false,
            registrar: Some(registrar),
            #[cfg(test)]
            probe: None,
            structure: Some(structure),
        }
    }

    #[cfg(test)]
    pub(crate) fn probed(mut self, probe: Probe) -> Publish<P> {
        self.probe = Some(probe);
        self
    }

    /// Cuts the structural reservation down to the bytes `to` chooses from
    /// what it holds, what the representation holds now and what it can come
    /// to hold ([`footprint`]), the rest released: a reservation the
    /// producer's sizing would not make.
    #[cfg(test)]
    pub(crate) fn structured(mut self, to: impl FnOnce(u64, u64, u64) -> u64) -> Publish<P> {
        let required = footprint(&self.results, &self.candidates);
        let held = required - future_details(&self.results, &self.candidates);
        if let Some(structure) = self.structure.as_mut() {
            let reserved = structure.holds(Resource::Structures).bytes;
            let keep = to(reserved, held, required);
            assert!(keep <= reserved, "{keep} exceeds the {reserved} reserved");
            if keep < reserved {
                let excess = structure.split(Resource::Structures, Need::new(0, reserved - keep));
                drop(excess.expect("a part within what the reservation holds"));
            }
        }
        self
    }

    /// `Some` once the test loses the job at `point`.
    #[cfg(test)]
    fn observe(&mut self, point: Point, execution: &Execution<'_>) -> Option<Next> {
        let (Some(probe), Some(operation)) = (self.probe.as_mut(), self.operation.as_ref()) else {
            return None;
        };
        match (probe.at)(point, execution, operation) {
            Action::Continue => None,
            Action::Lose => {
                // Expendable staging would remove its contents as it is
                // dropped; a lost worker removes nothing.
                for candidate in self.candidates.drain(..).flatten() {
                    std::mem::forget(candidate.workspace);
                }
                execution.forgo_result();
                Some(Next::Done(Ok(())))
            }
        }
    }

    fn send(mut self: Box<Self>, command: Command) -> Next {
        let Some(reservation) = self.request.take() else {
            return self.ended(Some("the execution holds no database request unit".to_owned()));
        };
        self.waiting = Some(command);
        Next::Await(
            self,
            Wait::Write {
                class: command.class(),
                reservation,
            },
        )
    }

    /// The first step: reads every staged output's registration context
    /// from its stage and records the intent of the staged outputs.
    fn begin(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        if execution.stop_requested() {
            return self.ended(None);
        }
        let (Some(operation), Some(plan)) = (self.operation.as_ref(), self.plan.as_ref()) else {
            return self.ended(Some("the execution holds no operation".to_owned()));
        };
        let kind = self.kind;
        let publications = plan.get().publications();
        if publications.len() != self.candidates.len() {
            let mismatch = format!(
                "{} {} were staged for {} planned",
                self.candidates.len(),
                kind.outputs,
                publications.len()
            );
            return self.ended(Some(mismatch));
        }
        let Some(area) = operation.area() else {
            return self.ended(Some("the operation holds no private directory".to_owned()));
        };
        // The structural and settlement ownership the whole chain needs,
        // established before anything is recorded or issued: nothing after
        // an effect waits for capacity.
        let structure = self.structure.as_ref().map_or(Need::default(), |s| s.holds(Resource::Structures));
        let measured = footprint(&self.results, &self.candidates);
        if structure.bytes < measured {
            return self.ended(Some(format!(
                "the structural reservation of {} bytes does not cover the {measured} the outputs and their successors hold or can come to hold",
                structure.bytes
            )));
        }
        let floor = self.outcomes.as_ref().map_or(Need::default(), |outcomes| outcomes.holds(Resource::Outcomes));
        if floor.count < 1 || floor.bytes < RECORDED_ITEM_BYTES {
            return self.ended(Some("the outcome capacity holds no outcome for the operation's cleanup".to_owned()));
        }
        // D3-DEC02: a result-bearing job's authority to install its result,
        // with the structure that will cover it, before anything is recorded
        // or issued, so no installation after an effect is refused.
        if let Some(structure) = self.structure.as_ref()
            && let Err(refused) = execution.authorize_result(structure)
        {
            return self.ended(Some(format!("the job's generated result cannot be owned: {refused:?}")));
        }
        let mut items = Vec::with_capacity(self.reserved_items);
        let mut foreign = None;
        let results = &mut self.results;
        for (index, (slot, publication)) in self.candidates.iter_mut().zip(publications).enumerate() {
            let Some(candidate) = slot.take() else {
                continue;
            };
            let Candidate {
                path: moved,
                workspace,
                stage,
                sha256,
                destination,
            } = candidate;
            let path = results[index].path.as_str();
            let owner = match workspace.attach(area) {
                Ok(owner) => owner,
                Err(workspace) => {
                    foreign = Some(format!(
                        "{} {path:?}: its staging workspace is not of the operation's directory",
                        kind.output
                    ));
                    *slot = Some(Candidate {
                        path: moved,
                        workspace,
                        stage,
                        sha256,
                        destination,
                    });
                    break;
                }
            };
            let context = stage_context(kind, &owner, path, &stage, &sha256, publication);
            let context = match context {
                // Held in storage of exactly its length, which the
                // structure was sized for, until the intent is recorded.
                Ok(context) => exact(&context),
                Err(error) => {
                    // Its stage cannot be inspected for its registration:
                    // that output's failure alone, its staging removed.
                    let detail = match owner.remove() {
                        Ok(()) => error,
                        Err(cleanup) => format!("{error}; its private staging is left as residue: {cleanup}"),
                    };
                    let path = std::mem::take(&mut results[index].path);
                    results[index] = not_staged(Unstaged { path, reason: None, detail });
                    bounded(&mut results[index].detail);
                    continue;
                }
            };
            let workspace = match owner.hold_expendable() {
                Ok(workspace) => workspace,
                Err(owner) => {
                    drop(owner);
                    let path = std::mem::take(&mut results[index].path);
                    let detail = "its staging workspace could not be held".to_owned();
                    results[index] = not_staged(Unstaged { path, reason: None, detail });
                    continue;
                }
            };
            match destination {
                Destination::Free => items.push(item(Effect::Publish, path, Some(context))),
                Destination::Incumbent(_) => {
                    items.push(item(Effect::Capture, path, Some(exact(SUPERSEDED))));
                    items.push(item(Effect::Replace, path, Some(context)));
                }
            }
            *slot = Some(Candidate {
                path: moved,
                workspace,
                stage,
                sha256,
                destination,
            });
        }
        if let Some(foreign) = foreign {
            return self.ended(Some(foreign));
        }
        if items.is_empty() {
            return self.handoff(Physical::Unbegun);
        }
        items.extend(plan.get().following());
        // AR-01: every item the intent records was reserved for before the
        // first command; nothing is reserved after an effect.
        let reserved = self.outcomes.as_ref().map_or(Need::default(), |outcomes| outcomes.holds(Resource::Outcomes));
        let needed = Need::new(items.len(), (items.len() as u64).saturating_mul(RECORDED_ITEM_BYTES));
        if items.len() > self.reserved_items || reserved.count < needed.count || reserved.bytes < needed.bytes {
            return self.ended(Some(format!(
                "the outcome capacity reserved for {} items does not cover the intent's {}",
                reserved.count,
                items.len()
            )));
        }
        let Some(operation) = self.operation.as_mut() else {
            return self.ended(Some("the execution holds no operation".to_owned()));
        };
        if let Err(error) = operation.intend(items) {
            return self.ended(Some(diagnostic(format_args!("{error}"))));
        }
        self.send(Command::Begin)
    }

    /// Admits the next staged output's call, its candidate held by the
    /// operation, or completes the execution once no call is due.
    ///
    /// EA-11/EA-12: the outputs are taken in passes, each in plan order. An
    /// output whose write claim another job's live read excludes now is
    /// deferred, its candidate kept in its slot, nothing recorded, and the
    /// pass goes on with the independent outputs after it (each output's
    /// call, one item or a capture and its replacement, is one call and is
    /// never split). Once a pass ends with outputs deferred, the job waits,
    /// holding no worker, read or transaction, for the first one's claim
    /// ([`Wait::Claim`]), admits that output as soon as the claim is
    /// granted, and goes on with a new pass. A claim refused for any other
    /// reason is a structural failure of the execution, never a business
    /// refusal of the output.
    fn next_output(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        loop {
            let halted = self.operation.as_ref().is_none_or(Operation::halted);
            if execution.stop_requested() || halted {
                return self.finish();
            }
            let index = self.next;
            let Some(slot) = self.candidates.get(index) else {
                // The pass ended: every candidate still held was deferred.
                let Some(first) = self.candidates.iter().position(Option::is_some) else {
                    return self.finish();
                };
                self.next = first;
                return Next::Await(self, Wait::Claim { index: first, footprint: None });
            };
            self.next += 1;
            let Some(count) = slot.as_ref().map(|candidate| match candidate.destination {
                Destination::Free => 1,
                Destination::Incumbent(_) => 2,
            }) else {
                continue;
            };
            let Some(operation) = self.operation.as_mut() else {
                return self.ended(Some("the execution holds no operation".to_owned()));
            };
            let Some(first) = operation.next_planned(operation.next()) else {
                return self.ended(Some("a staged output has no planned item left".to_owned()));
            };
            // The live claim of its write, immediately before its durable
            // admission, so no read of another job begins between them. The
            // admission's transaction checks it again from the plan's own
            // record of what is claimed ([`Plan::claimed`]).
            match execution.claim_write(index) {
                Ok(()) => {}
                Err(ClaimRefused::Conflict { .. }) => {
                    if let Err(error) = operation.pass(first + count) {
                        return self.ended(Some(diagnostic(format_args!("{error}"))));
                    }
                    continue;
                }
                Err(refused) => {
                    let structural = format!(
                        "the write claim of {} {:?} cannot be made: {refused}",
                        self.kind.output, self.results[index].path
                    );
                    return self.ended(Some(structural));
                }
            }
            return self.admit_output(execution, index, first, count);
        }
    }

    /// Holds output `index`'s candidate, whose write claim the job holds,
    /// and submits the admission of its `count` items from ordinal `first`.
    fn admit_output(mut self: Box<Self>, execution: &Execution<'_>, index: usize, first: usize, count: usize) -> Next {
        let Some(candidate) = self.candidates.get_mut(index).and_then(Option::take) else {
            return self.ended(Some("the claimed output holds no candidate".to_owned()));
        };
        let Some(operation) = self.operation.as_mut() else {
            return self.ended(Some("the execution holds no operation".to_owned()));
        };
        if let Err(error) = operation.at(first) {
            self.candidates[index] = Some(candidate);
            execution.release_write(index);
            return self.ended(Some(diagnostic(format_args!("{error}"))));
        }
        let Candidate {
            path,
            workspace,
            stage,
            sha256,
            destination,
        } = candidate;
        if let Err((error, workspace, stage)) = operation.hold_candidate(workspace, stage) {
            // A refusal of the durable layer itself: nothing of it was
            // admitted, and nothing further is.
            if let Some(workspace) = workspace {
                self.candidates[index] = Some(Candidate {
                    path,
                    workspace,
                    stage,
                    sha256,
                    destination,
                });
            }
            execution.release_write(index);
            return self.ended(Some(diagnostic(format_args!("{error}"))));
        }
        self.current = Some((index, destination));
        #[cfg(test)]
        if let Some(lost) = self.observe(Point::Held(index), execution) {
            return lost;
        }
        self.send(Command::Admit(count))
    }

    /// The write claim of deferred output `index` was granted: it is
    /// admitted at its original first ordinal, the first item still never
    /// admitted (every output before it in plan order was executed or
    /// settled), and a new pass begins after it.
    fn claimed(mut self: Box<Self>, execution: &Execution<'_>, index: usize) -> Next {
        let Some(count) = self.candidates.get(index).and_then(Option::as_ref).map(|candidate| match candidate.destination {
            Destination::Free => 1,
            Destination::Incumbent(_) => 2,
        }) else {
            return self.ended(Some("the claimed output holds no candidate".to_owned()));
        };
        let Some(first) = self.operation.as_ref().and_then(|operation| operation.next_planned(0)) else {
            return self.ended(Some("a staged output has no planned item left".to_owned()));
        };
        self.next = index + 1;
        self.admit_output(execution, index, first, count)
    }

    /// The admitted call of output `index` is issued under its permit, and
    /// its outcome's recording submitted as settlement.
    fn issue(mut self: Box<Self>, execution: &Execution<'_>, index: usize, destination: Destination) -> Next {
        #[cfg(test)]
        if let Some(lost) = self.observe(Point::Admitted(index), execution) {
            return lost;
        }
        let Some(operation) = self.operation.as_mut() else {
            return self.ended(Some("the execution holds no operation".to_owned()));
        };
        let Some(scope) = operation.issue_scope() else {
            operation.halt();
            return self.ended(Some("the admitted call has no issue scope".to_owned()));
        };
        let issue = match execution.issue(scope) {
            Ok(issue) => issue,
            Err(refused @ (IssueRefused::Retiring | IssueRefused::Unrecordable)) => {
                // Admitted but never issued: its items are known not
                // applied, recorded so where the authority allows, and
                // nothing further is issued.
                if let Err(error) = operation.withhold(refused.reason()) {
                    operation.halt();
                    return self.ended(Some(diagnostic(format_args!("{error}"))));
                }
                return self.send(Command::Record);
            }
            Err(refused @ IssueRefused::NotOwned) => {
                // An authority failure, not a stop: the records keep the
                // call admitted, so recovery takes it as possibly issued.
                operation.halt();
                let unauthorized = format!(
                    "the admitted call of {} {:?} was not authorized: {}",
                    self.kind.output,
                    self.results[index].path,
                    refused.reason()
                );
                return self.ended(Some(unauthorized));
            }
        };
        let stopped = || execution.stop_requested();
        let job_decides = || if execution.stop_requested() { Flow::Stop } else { Flow::Continue };
        #[cfg(test)]
        let mut test_decides = self.probe.as_mut().and_then(|probe| probe.decide.as_mut());
        #[cfg(test)]
        let decide = || match test_decides.as_mut() {
            Some(decide) => decide(),
            None => job_decides(),
        };
        #[cfg(not(test))]
        let decide = job_decides;
        let returned = match destination {
            Destination::Free => operation.publish(issue, decide),
            Destination::Incumbent(incumbent) => {
                let check = replacement_authority(&incumbent, &stopped);
                operation.replace(issue, Replacing::IncumbentRequired(&check), decide)
            }
        };
        let returned = match returned {
            Ok(returned) => returned,
            // Refused before it was issued; its items stay admitted, so
            // protected, for recovery.
            Err(refused) => return self.ended(Some(diagnostic(format_args!("{refused}")))),
        };
        let result = &mut self.results[index];
        let incumbent = matches!(destination, Destination::Incumbent(_));
        (result.state, result.reason) = match returned {
            Returned::Applied if incumbent => (OutputState::Replaced, None),
            Returned::Applied => (OutputState::Published, None),
            Returned::Stopped { .. } => (OutputState::Stopped, None),
            Returned::Refused { kind, .. } => (OutputState::NotPublished, Some(kind)),
            Returned::Uncertain(kind) => (OutputState::Uncertain, Some(kind)),
        };
        #[cfg(test)]
        if let Some(lost) = self.observe(Point::Issued(index), execution) {
            return lost;
        }
        self.send(Command::Record)
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, command: Command, written: Written) -> Next {
        let disposition = written.disposition();
        let uncertain = written.uncertain;
        self.request = Some(written.reservation);
        let decision = match written.outcome {
            WriteOutcome::Committed(decision) => decision,
            not_committed if command == Command::Record => {
                return self.unrecorded(disposition, uncertain, not_committed);
            }
            not_committed => return self.not_committed(command, disposition, not_committed),
        };
        match command {
            Command::Begin => {
                if let Some(operation) = self.operation.as_mut() {
                    operation.begun();
                }
                self.next_output(execution)
            }
            Command::Admit(count) => {
                let (Some(admission), Some((index, destination))) = (decision.take::<Admission>(), self.current) else {
                    return self.ended(Some("an admission committed without its decision".to_owned()));
                };
                let Some(operation) = self.operation.as_mut() else {
                    return self.ended(Some("the execution holds no operation".to_owned()));
                };
                match operation.admitted(count, admission) {
                    Admitted::Issue => self.issue(execution, index, destination),
                    Admitted::Refused(error) => {
                        // Nothing of it was attempted: its candidate is
                        // needed by nothing, nor is its live claim.
                        let _ = operation.release_candidate();
                        execution.release_write(index);
                        let result = &mut self.results[index];
                        result.state = OutputState::NotPublished;
                        result.reason = Some(error.kind);
                        result.detail = Some(error.to_string());
                        bounded(&mut result.detail);
                        self.current = None;
                        self.next_output(execution)
                    }
                }
            }
            Command::Record => {
                let Some(operation) = self.operation.as_mut() else {
                    return self.ended(Some("the execution holds no operation".to_owned()));
                };
                operation.recorded();
                // Nonessential: what stays is private data of the operation
                // directory, which its recovery accounts for.
                let _ = operation.release_candidate();
                let index = self.current.take().map(|(index, _)| index);
                #[cfg(test)]
                if let Some(index) = index
                    && let Some(lost) = self.observe(Point::Recorded(index), execution)
                {
                    return lost;
                }
                let _ = index;
                self.next_output(execution)
            }
            Command::Finish => {
                let Some(Completed(registration)) = decision.take::<Completed>() else {
                    return self.ended(Some("the completion committed without its decision".to_owned()));
                };
                #[cfg(test)]
                if let Some(lost) = self.observe(Point::Finished, execution) {
                    return lost;
                }
                let after_registration = self
                    .operation
                    .as_ref()
                    .map_or(Phase::Attention, Operation::after_registration);
                self.handoff(Physical::Finished {
                    registration,
                    after_registration,
                })
            }
            Command::Prepare | Command::Unprepared => {
                self.ended(Some(format!("a {} write completed that the execution did not wait for", command.name())))
            }
        }
    }

    /// A write that did not commit, by its typed disposition.
    fn not_committed(mut self: Box<Self>, command: Command, disposition: Disposition, outcome: WriteOutcome) -> Next {
        let why = match &outcome {
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => {
                format!("{} ({}): {}", disposition.name(), fault.class.name(), fault.detail)
            }
            WriteOutcome::NotAttempted(refusal) => format!("{}: not attempted: {refusal:?}", disposition.name()),
            WriteOutcome::Committed(_) => disposition.name().to_owned(),
        };
        match (command, disposition) {
            // Certainly not admitted, so never issued: the call's candidate
            // is needed by nothing, and the execution completes with the
            // rest unattempted.
            (Command::Admit(_), Disposition::NotApplied(_)) => {
                if let Some(operation) = self.operation.as_mut() {
                    let _ = operation.release_candidate();
                    operation.halt();
                }
                self.current = None;
                self.finish()
            }
            // The intent never committed: nothing is executing, and the
            // preparation is recovery's.
            (Command::Begin, _) => self.ended(Some(format!("the intent could not be recorded: {why}"))),
            // An admission that may have committed, or a completion the
            // records may not hold: the records stand as they are, the call
            // taken as possibly issued, for recovery.
            _ => {
                if let Some(operation) = self.operation.as_mut() {
                    operation.halt();
                }
                self.ended(Some(format!(
                    "the {} write did not commit, so the operation is left to recovery: {why}",
                    command.name()
                )))
            }
        }
    }

    /// The write recording the current call's known outcomes was handed back
    /// without a commit (`outcome`, completed with `disposition` after
    /// attempts that were `uncertain`): the job ends with the typed
    /// unresolved result (see "Known outcomes" in the module documentation).
    /// The result keeps every output's actual state and the call's outcomes
    /// with their evidence; everything else the execution holds is released
    /// as the job ends.
    fn unrecorded(
        mut self: Box<Self>,
        disposition: Disposition,
        uncertain: bool,
        outcome: WriteOutcome,
    ) -> Next {
        let Some(recording) = Unrecorded::new(outcome, disposition, uncertain) else {
            return self.ended(Some("a committed recording was handed back as unrecorded".to_owned()));
        };
        let current = self.current.take().map(|(index, _)| index);
        // The recording's detail is kept as the write owner delivered it.
        let unrecorded = self.operation.as_mut().and_then(|operation| operation.unrecorded(recording));
        let (what, settlement) = match &unrecorded {
            Some(unrecorded) => (
                current.and_then(|index| self.results.get(index)).map_or_else(
                    || "the call".to_owned(),
                    |output| format!("{} {:?} ({})", self.kind.output, output.path, output.state.name()),
                ),
                format!(
                    "{}, {}",
                    unrecorded.recording.unresolved.name(),
                    unrecorded.recording.disposition.name()
                ),
            ),
            None => ("the call".to_owned(), "no outcome was held".to_owned()),
        };
        let failure = format!(
            "the known outcome of {what} was handed back unrecorded ({settlement}), so the operation is left to recovery"
        );
        drop((what, settlement));
        let result = super::CreateOutcome {
            kind: self.kind,
            operation_id: self.ids.1.to_string(),
            outputs: std::mem::take(&mut self.results),
            registered: None,
            refusal: None,
            phase: None,
            failure: Some(failure),
            unrecorded,
        };
        // D2-D3-01: the result takes over the coverage of what it keeps
        // before this execution, which holds it, ends.
        self.interrupted(result)
    }

    /// No further call is due: the staging of every output never admitted
    /// is removed, and the execution completed.
    fn finish(mut self: Box<Self>) -> Next {
        self.discard_candidates();
        if self.plan.as_ref().is_some_and(|plan| !plan.get().completes()) {
            return self.handoff(Physical::Executing);
        }
        self.send(Command::Finish)
    }

    /// Removes the staging of every output whose call was never admitted:
    /// definitely unpublished and recorded nowhere.
    fn discard_candidates(&mut self) {
        let area = self.operation.as_ref().and_then(Operation::area);
        for Candidate { workspace, .. } in self.candidates.iter_mut().filter_map(Option::take) {
            let Some(area) = area else {
                // Dropping expendable staging removes its contents through
                // its own handle.
                drop(workspace);
                continue;
            };
            match workspace.attach(area) {
                // A failure leaves it at its verified name inside the
                // operation directory, which accounts for it.
                Ok(workspace) => {
                    let _ = workspace.remove();
                }
                Err(workspace) => drop(workspace),
            }
        }
    }

    /// Hands the registration-ready state to the successor, which the job
    /// resumes next. The specification is released, and the outcome
    /// capacity reduced to what the settlement records: one outcome of each
    /// retained incumbent and at least one, since an operation retaining
    /// nothing (publication to free destinations, or nothing staged) still
    /// has its cleanup's settlement to record, and nothing after an effect
    /// may wait for capacity. The structural reservation moves on whole.
    /// Nothing is taken before the handoff is known to succeed: should it
    /// not, the execution ends with everything it holds, its outputs and
    /// its coverage, and the physical ending it reached in its failure.
    fn handoff(mut self: Box<Self>, physical: Physical) -> Next {
        let complete = self.operation.is_some()
            && self.request.is_some()
            && self.outcomes.is_some()
            && self.registrar.is_some()
            && self.structure.is_some();
        if !complete {
            return self.ended(Some(format!("the execution's result is incomplete at {physical:?}")));
        }
        let retained = self.operation.as_ref().map_or(1, |operation| operation.retained_captures().max(1));
        let keep = match (&physical, self.outcomes.as_ref()) {
            // Its further items are recorded from what was reserved for them.
            (Physical::Executing, Some(outcomes)) => outcomes.holds(Resource::Outcomes),
            _ => Need::new(retained, (retained as u64).saturating_mul(RECORDED_ITEM_BYTES)),
        };
        let retained = match self.outcomes.as_mut().map(|outcomes| outcomes.split(Resource::Outcomes, keep)) {
            Some(Ok(retained)) => retained,
            _ => {
                return self.ended(Some(format!(
                    "the outcome capacity does not cover the operation's settlement at {physical:?}"
                )));
            }
        };
        let (Some(operation), Some(request), Some(outcomes), Some(registrar), Some(structure)) = (
            self.operation.take(),
            self.request.take(),
            self.outcomes.take(),
            self.registrar.take(),
            self.structure.take(),
        ) else {
            unreachable!("checked above");
        };
        drop(self.plan.take());
        drop(outcomes);
        // The candidates' vector holds nothing any more: freed here, before
        // its share of the structural reservation could be.
        drop(std::mem::take(&mut self.candidates));
        let ready = Ready {
            kind: self.kind,
            operation,
            physical,
            outputs: std::mem::take(&mut self.results),
            request,
            retained,
            structure,
        };
        Next::Await(registrar(ready), Wait::Yield)
    }

    /// Ends the job before the registration-ready boundary: a stop (`None`)
    /// before the intent, or `error`. Every expendable staging workspace it
    /// still holds is removed; a candidate the operation holds is retained
    /// and stays, as do the records, for recovery, and nothing is issued.
    /// The outputs as they are become the job's result, installed by a last
    /// step ([`super::result::Interrupted`]) with the coverage of what they
    /// hold, so an output already published is reported so; `error` is kept
    /// whole as the result's failure.
    fn ended(mut self: Box<Self>, error: Option<String>) -> Next {
        let outcome = super::CreateOutcome {
            kind: self.kind,
            operation_id: self.ids.1.to_string(),
            outputs: std::mem::take(&mut self.results),
            registered: None,
            refusal: None,
            phase: None,
            failure: error,
            unrecorded: None,
        };
        self.interrupted(outcome)
    }

    /// Ends the job before the registration-ready boundary with `outcome` as
    /// its result ([`Publish::ended`], [`Publish::unrecorded`]): every
    /// expendable staging workspace it still holds is removed, its operation
    /// given up, and the last step made with the result's part of the
    /// structure and, for a handed-back call's item outcomes, of the outcome
    /// capacity. What the execution holds besides is released as it is
    /// dropped, the rest of its structure last, after what it covered.
    fn interrupted(mut self: Box<Self>, outcome: super::CreateOutcome) -> Next {
        self.discard_candidates();
        if let Some(operation) = self.operation.take() {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "creatorcrate-native-worker: {} {}: physical execution {}; the operation is left to recovery",
                self.kind.operation,
                operation.id().as_str(),
                if outcome.failure.is_some() { "failed" } else { "stopped" },
            );
        }
        drop(self.plan.take());
        drop(self.registrar.take());
        drop(std::mem::take(&mut self.candidates));
        let handed_back = outcome.unrecorded.is_some();
        let mut structure = self.structure.take();
        let outcomes = if handed_back { self.outcomes.as_mut() } else { None };
        let last = super::result::Interrupted::new(outcome, structure.as_mut(), outcomes);
        // This execution's own storage is freed before the rest of the
        // structure that counted it is released.
        drop(self);
        drop(structure);
        Next::Await(last, Wait::Yield)
    }
}

impl<P: Plan> Continuation for Publish<P> {
    fn kind(&self) -> &'static str {
        self.kind.operation
    }

    fn identity(&self) -> Identity {
        let operation = self.operation.as_ref();
        Identity {
            generation: operation.map(|_| Arc::clone(&self.ids.0)),
            operation: operation.map(|_| Arc::clone(&self.ids.1)),
            phase: self.waiting.map_or("publishing", Command::name),
            item: self.current.map(|(index, _)| index as u64),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        let waiting = self.waiting.take();
        // Once started, the execution waits for nothing but its writes and
        // a deferred output's claim (output `next`).
        let claiming = self.started && waiting.is_none();
        match (waiting, completion) {
            (None, Completion::Resumed) if !self.started => {
                self.started = true;
                self.begin(execution)
            }
            (None, Completion::Claimed) if claiming => {
                let index = self.next;
                self.claimed(execution, index)
            }
            // A stop or the session's retirement ended the wait: cancellation,
            // not contention, so the deferred outputs are completed as never
            // attempted.
            (None, Completion::Stopped | Completion::Retired) if claiming => self.finish(),
            (None, Completion::Unauthorized) if claiming => {
                let structural = format!(
                    "the write claim of {} {:?} can never be granted as asked",
                    self.kind.output,
                    self.results.get(self.next).map_or("", |result| result.path.as_str())
                );
                self.ended(Some(structural))
            }
            (Some(command), Completion::Written(written)) => self.written(execution, command, written),
            (waiting, completion) => self.ended(Some(format!(
                "the physical execution waited for {waiting:?} and resumed with {completion:?}"
            ))),
        }
    }

    fn records_outcome(&self) -> bool {
        self.waiting == Some(Command::Record)
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let (Some(command), Some(operation)) = (self.waiting, self.operation.as_ref()) else {
            return Err(PersistenceError::Conflict("the physical execution has no pending command".to_owned()));
        };
        match (command, self.current, self.plan.as_ref()) {
            // The output's business authorization, checked on the rows the
            // admission transaction itself reads.
            (Command::Admit(_), Some((index, _)), Some(plan)) => {
                let Some(publication) = plan.get().publications().get(index) else {
                    return Err(PersistenceError::Conflict("the admitted output is not planned".to_owned()));
                };
                let path = self.results[index].path.as_str();
                let project_id = operation.scope().project_id();
                let plan = plan.get();
                let authorized = |w: &Write<'_>| {
                    if !plan.claimed(index) {
                        return Ok(Err(
                            "not admitted: another job holds a live read of the destination or of its binding"
                                .to_owned(),
                        ));
                    }
                    if let Err(stale) = super::authorization::project_current(w, plan.project())? {
                        return Ok(Err(stale));
                    }
                    if let Some(token) = plan.ownership()
                        && let Err(stale) = super::authorization::project_owned(w, plan.project(), token)?
                    {
                        return Ok(Err(stale));
                    }
                    match project_id {
                        Some(project_id) => publication.authorization.check(w, project_id, path),
                        None => Ok(Err("its operation's scope names no project".to_owned())),
                    }
                };
                operation.write(command, Some(&authorized), w)
            }
            (Command::Admit(_), ..) => Err(PersistenceError::Conflict("no output is being admitted".to_owned())),
            (command, ..) => operation.write(command, None, w),
        }
    }
}

fn not_staged(unstaged: Unstaged) -> OutputResult {
    OutputResult {
        path: unstaged.path,
        state: OutputState::NotPublished,
        size_bytes: 0,
        sha256: None,
        reason: unstaged.reason,
        detail: Some(unstaged.detail),
    }
}

fn item(effect: Effect, path: &str, registration_context: Option<String>) -> ItemSpec {
    ItemSpec {
        effect,
        path: exact(path),
        source_path: None,
        registration_context,
    }
}

#[cfg(test)]
mod structure {
    use serde_json::json;

    use super::*;
    use crate::generated::registration::{
        FURTHER_ROUND_BYTES, RECOVERED_STRUCTURE_BYTES, provisional, recovered_structure_capacity,
    };

    /// An item context ([`super::super::stage_context`]) holds its
    /// registration's and authorization's canonical texts and at most
    /// [`super::super::FACTS_BYTES`] more: the facts it writes, here at their
    /// widest (every integer at its longest, the provenance of the widest
    /// device, inode and birth time).
    #[test]
    fn an_item_context_holds_its_canonical_texts_and_at_most_the_facts_bound() {
        let authorization = json!({ "archive": { "kind": "cbz", "artifact": null, "comic": true } });
        let registration =
            super::super::Context::parse(Some(&json!({ "asset": { "id": 7, "name": "a" } })), 1 << 10).unwrap();
        let facts = json!({
            "authorization": authorization.clone(),
            "sha256": "f".repeat(64),
            "size_bytes": u64::MAX,
            "modified": { "seconds": i64::MIN, "nanoseconds": i64::MIN },
            "provenance": format!("v1:{}:{}:{}", u64::MAX, u64::MAX, u128::MAX),
        });
        let text = super::super::with_context(facts, "plan", &registration);
        let texts = registration.as_str().len() + super::super::canonical_len(&authorization);
        assert!(text.len() <= texts + super::super::FACTS_BYTES, "{} > {texts} + facts", text.len());
        assert!(text.len() > texts + 300, "the bound is not loose: {}", text.len());
    }

    /// The structure of `outputs` outputs, each staged with an incumbent,
    /// whose specification of `bytes` bytes is spent on paths of `path`
    /// bytes and contexts at their widest canonical expansion.
    fn maximal_shaped(outputs: usize, bytes: usize, path: usize) -> u64 {
        let span = bytes / outputs;
        let context = (span - path) * CANONICAL_HALVES as usize / 2;
        let planned = (0..outputs).map(|_| Planned { path, context, items: 2 });
        structure_bytes::<MaximalPlan>(planned, super::super::MAX_OPERATION_CONTEXT_BYTES)
    }

    /// D2-RES02: the ordinary share covers the structure of every supported
    /// live operation's shape at the production limits: the most outputs
    /// with their specification spent on paths, on contexts, or on both,
    /// and few outputs with the widest paths and contexts. The provisional
    /// capacities the engine derives are reported for the record.
    #[test]
    fn the_ordinary_share_covers_a_maximal_supported_live_operation() {
        let limits = crate::jobs::Limits::production();
        let (paths, bytes) = (limits.affected_paths, limits.specification_bytes);
        let maximal = maximal_structure_bytes(paths, bytes);
        for (outputs, path) in [(paths, 1), (paths, 300), (paths, 500), (2_000, MAX_PATH_BYTES), (20_000, 1_000)] {
            let shaped = maximal_shaped(outputs, bytes, path.min(bytes / outputs));
            assert!(shaped <= maximal, "{outputs} outputs of {path}-byte paths: {shaped} > {maximal}");
        }
        let all_paths = (0..paths).map(|_| Planned { path: bytes / paths, context: 0, items: 2 });
        assert!(structure_bytes::<MaximalPlan>(all_paths, 0) <= maximal);
        let capacities = crate::jobs::capacities(&limits);
        let structures = capacities.get(Resource::Structures);
        println!(
            "production structures: ordinary {} protected {} total {}; specifications {:?}; continuations {:?}",
            structures.total.bytes - structures.protected.bytes,
            structures.protected.bytes,
            structures.total.bytes,
            capacities.get(Resource::Specifications),
            capacities.get(Resource::Continuations),
        );
        println!(
            "fixed: successor {} further round {} (provisional: successor {}, further(1 member, 1 round) {}) \
             publish<archive> {} result {} itemspec {} candidate {} round standing {}",
            super::super::cleanup::SUCCESSOR_BYTES,
            FURTHER_ROUND_BYTES,
            provisional::SUCCESSOR_BYTES,
            provisional::further_round_bytes(1, 1),
            std::mem::size_of::<Publish<MaximalPlan>>(),
            std::mem::size_of::<OutputResult>(),
            std::mem::size_of::<ItemSpec>(),
            std::mem::size_of::<Option<Candidate>>(),
            std::mem::size_of::<crate::persistence::registration::RoundStanding>(),
        );
        assert_eq!(structures.total.bytes - structures.protected.bytes, maximal);
    }

    /// M4: at smaller non-default limits the ordinary share still covers
    /// every live operation's actual claim, whose fixed terms (the actual
    /// execution width and successors) the frozen basis does not count.
    #[test]
    fn smaller_limits_cover_their_live_claims() {
        for (paths, bytes) in [(1, 64), (1, 4_096), (2, 512), (8, 65_536), (100, 1 << 20), (1_000, 4 << 20)] {
            let maximal = maximal_structure_bytes(paths, bytes);
            for outputs in [1, paths] {
                let span = bytes / outputs;
                for path in [1, span / 2, span, MAX_PATH_BYTES.min(span)] {
                    let path = path.clamp(1, span);
                    let shaped = maximal_shaped(outputs, bytes, path);
                    assert!(shaped <= maximal, "{paths}/{bytes}: {outputs} outputs of {path}: {shaped} > {maximal}");
                }
                let plain = (0..outputs).map(|_| Planned { path: span, context: 0, items: 2 });
                assert!(structure_bytes::<MaximalPlan>(plain, 0) <= maximal);
            }
            let context = (0..1).map(|_| Planned { path: 1, context: 0, items: 0 });
            assert!(structure_bytes::<MaximalPlan>(context, super::super::MAX_OPERATION_CONTEXT_BYTES) <= maximal);
        }
    }

    /// D2-RES04 and D2-HIST02: the approved provisional capacities of
    /// `Resource::Structures` stay exactly as approved, although what a live
    /// operation and a recovered entry claim of it no longer depends on the
    /// operation's members or rounds (the shares' coverage of the actual
    /// claims is checked above).
    #[test]
    fn the_approved_provisional_capacities_are_unchanged_by_bounded_claims() {
        let capacities = crate::jobs::capacities(&crate::jobs::Limits::production());
        let structures = capacities.get(Resource::Structures);
        assert_eq!(
            (structures.total.bytes - structures.protected.bytes, structures.protected.bytes, structures.total.bytes),
            (382_664_196, 66_812_672, 449_476_868)
        );
    }

    use crate::filesystem::workspace::MAX_PATH_BYTES;

    /// D2-RES03: the protected share is sized (D2-RES04) for one entry of
    /// the largest live operation (every round registering one member)
    /// beside one-item entries for every other protected continuation; every
    /// entry now holds the same bounded structure (D2-HIST02), and the share
    /// holds as many as the protected continuation share admits at once.
    #[test]
    fn the_protected_share_covers_every_recovered_entry_of_the_live_envelope() {
        let limits = crate::jobs::Limits::production();
        let items = limits.affected_paths * crate::durable::MAX_ITEMS_PER_PATH;
        let capacities = crate::jobs::capacities(&limits);
        let protected = capacities.get(Resource::Structures).protected.bytes;
        let entries = capacities.get(Resource::Continuations).protected.count;
        assert_eq!(protected, recovered_structure_capacity(items, entries));
        assert!(RECOVERED_STRUCTURE_BYTES.saturating_mul(entries as u64) <= protected, "every entry at once");
        println!("protected structures: {protected} for {entries} entries of {RECOVERED_STRUCTURE_BYTES}");
    }

    /// C2A-R1-F1: under small non-default limits the provisional sizing
    /// alone counts a round's registration, and the recovered entries, below
    /// what they claim. The shares are floored by the actual claims, so they
    /// still hold the largest supported live operation and every recovered
    /// entry the protected continuation share admits at once.
    #[test]
    fn the_shares_of_small_limits_cover_the_actual_claims() {
        assert!(provisional::further_round_bytes(2, 2) < FURTHER_ROUND_BYTES, "the provisional sizing alone falls short");
        for (paths, bytes) in [(1, 1 << 10), (2, 4 << 10), (8, 64 << 10), (8, 1 << 20)] {
            let limits = crate::jobs::Limits {
                affected_paths: paths,
                specification_bytes: bytes,
                ..crate::jobs::Limits::production()
            };
            let capacities = crate::jobs::capacities(&limits);
            let structures = capacities.get(Resource::Structures);
            let ordinary = structures.total.bytes - structures.protected.bytes;
            let entries = capacities.get(Resource::Continuations).protected.count;
            for path in [1, MAX_PATH_BYTES] {
                let shaped = maximal_shaped(paths, bytes, path.min(bytes / paths));
                assert!(shaped <= ordinary, "{paths} paths, {bytes} bytes, {path}-byte paths: {shaped} > {ordinary}");
            }
            let recovered = RECOVERED_STRUCTURE_BYTES.saturating_mul(entries as u64);
            assert!(entries > 0 && recovered <= structures.protected.bytes, "{entries} entries: {recovered} > {}", structures.protected.bytes);
            println!("{paths} paths, {bytes} bytes: ordinary {ordinary}, protected {} for {entries} entries", structures.protected.bytes);
        }
    }

    /// D2-HIST02: a historical operation of nine million items, as many
    /// rounds and two retained captures, whose recovered entry D2-C1 sized
    /// beyond the whole protected share for its members and rounds alone,
    /// is reserved by the protected entry (`registration::needs`,
    /// `Class::Entry`) and by an ordinary Retry from the production
    /// capacities. D2-HIST03: so is one retaining more captures than either
    /// share has outcomes, since its settlement holds one outcome at a time.
    /// A live execution of as many items is still sized by them. Releasing it
    /// gives every share back whole.
    #[test]
    fn a_large_historical_entry_is_not_refused_for_its_items_captures_or_rounds() {
        use crate::jobs::resources::Ledger;
        use crate::jobs::{Class, Need};

        let capacities = crate::jobs::capacities(&crate::jobs::Limits::production());
        let protected = capacities.get(Resource::Structures).protected.bytes;
        let ledger = std::sync::Arc::new(Ledger::new(capacities, || {}));
        let items = 9_000_000usize;
        assert!(
            provisional::further_round_bytes(items as u64, items as u64) > protected,
            "D2-C1 claimed more than the protected share for its members and rounds"
        );
        let needs = crate::generated::registration::needs();
        let need = |resource: Resource| {
            needs.iter().filter(|(r, _)| *r == resource).fold(Need::default(), |sum, (_, need)| {
                Need::new(sum.count + need.count, sum.bytes + need.bytes)
            })
        };
        assert_eq!(need(Resource::Structures), Need::new(0, RECOVERED_STRUCTURE_BYTES));
        assert_eq!(need(Resource::Outcomes), Need::new(1, crate::durable::RECORDED_ITEM_BYTES));
        for class in [Class::Entry, Class::Ordinary] {
            let live = ledger.reserve(class, &crate::durable::resumable::needs(items));
            assert!(live.is_err_and(|exhausted| exhausted.never), "a live execution reserves for every item");
        }
        let entry = ledger.reserve(Class::Entry, &needs).expect("the protected entry is reserved");
        let retry = ledger.reserve(Class::Ordinary, &needs).expect("an ordinary Retry is reserved");
        assert_eq!(ledger.in_use(Resource::Structures), Need::new(0, 2 * RECOVERED_STRUCTURE_BYTES));
        drop((entry, retry));
        assert_eq!(ledger.in_use(Resource::Structures), Need::default());
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
    }
}
