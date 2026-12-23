//! The registration of a generated operation's round as the successor of its
//! shared physical execution (AP-08, AR-03, REG-01), shared by every kind of
//! generated output ([`Kind`]).
//!
//! It receives the execution's registration-ready state as owned values
//! ([`Ready`]) and reconstructs nothing: the operation, still owned by the
//! job, its private directory held or not as the execution left it; the round
//! the completion fixed with its permit (`Physical::Finished`) and where the
//! operation goes once that round commits; every output's result; the
//! database request unit; the outcome capacity kept for its settlement (one
//! outcome of each retained incumbent, and at least one); and the structural
//! reservation of the results and successors, which it hands on unchanged.
//! It issues no physical effect and reserves nothing further: registering
//! effects already applied is their settlement.
//!
//! **One transaction.** The round is registered by the shared business
//! registration ([`Write::register_generated`]), in one transaction that the
//! session's write owner attempts as settlement (`WriteClass::Settlement`)
//! while the job holds no worker: the catalogue rows, the receipt and the
//! round's settlement commit together or not at all. The same transaction
//! first reads the request's standing in the records
//! ([`Write::registration_standing`]), so an invalid or contradicted authority
//! is a typed decision that changes nothing. Everything the registration
//! needs (generation, round, permit, members, their admitted authorizations,
//! the catalogue's preconditions) is read from the records in that
//! transaction, so an operation whose directory could not be held again
//! registers all the same.
//!
//! **Automatic settlement (REG-01).** Contention and recoverable storage,
//! write-ahead log, capacity and interruption failures are the write owner's
//! to wait out: it attempts the transaction again after a pause, reopening its
//! store where the failure calls for it, for as long as the session lasts,
//! and the next attempt recognizes a commit whose confirmation was lost from
//! the receipt. No physical processing, staging, codec, client poll or
//! recovery check takes part.
//!
//! **Classification.** What the registration established is handed on as a
//! typed [`Settlement`], from the committed decision or from the write's
//! typed disposition, never from an error's text. An infrastructure failure
//! is never a refusal, and neither is a phase: only the refusal the refusing
//! transaction recorded under the round and permit (REG-02) establishes one.
//! A registration that may have committed is reconciled from the records
//! before anything is handed on: the round's standing is read once more
//! through the write owner, and a receipt under the permit is the committed
//! registration, a recorded refusal under it the refused one, a round still
//! `registering` without either never committed; if that reading establishes
//! nothing either, the result stays uncertain, never unapplied. A round found
//! waiting in `attention` with neither a receipt nor a recorded refusal is
//! unconfirmed (REG-03), whoever left it there. The standing is interpreted
//! the same way in an attempt and in its reconciliation, and a failure known
//! not to have applied is classified the same way whether that was known at
//! once or only once the records were read (`unapplied`).
//!
//! **Infrastructure explanations (REG-04).** The class and text of an
//! attempt's failure are this attempt's diagnosis, handed on and never
//! recorded: they are not a refusal, and a later attempt may meet another
//! failure or none. Where no diagnosis is current (a later pass, a
//! restarted session) the round is reported as what the records establish,
//! unresolved while it stays `registering`.
//!
//! **Durable boundary.** Whatever is not committed leaves the round as the
//! records hold it: `registering` under its permit, its members, their
//! protection and every retained candidate and capture unchanged, so a later
//! attempt, or recovery, settles it from the receipt alone. The failure's
//! class and text are facts of this attempt, handed on, not recorded.
//!
//! **Stops** are not observed here: a stop neither withholds nor ends the
//! registration of effects already applied. The session's retirement keeps
//! attempting settlement until its drain deadline; what the drain leaves is
//! handed on as unresolved or uncertain, never as refused.
//!
//! **Shared failures.** A failure that invalidates the write owner's store
//! is handed on as such (`Persistent { shared: true }`, or `Unauthorized`
//! with [`Authority::Generation`] for a retired or invalid generation), and
//! the write owner, which latches it, writes nothing further through that
//! store; a reconciliation refused by that latch keeps the registration
//! uncertain with the shared failure as its current one. Reopening after a
//! recoverable failure and settling every other request remain the write
//! owner's.
//!
//! **Successor.** The owned [`Registration`] goes to the successor given at
//! construction, which the job resumes next. Nothing here restores, disposes
//! of or removes anything, releases a path's protection, gives up the
//! operation or a reservation, or declares the job's work complete: all of
//! that follows from the records in the successor.
//!
//! **Recovered rounds.** The same registration also receives an operation
//! whose execution is over and whose round only its records hold
//! ([`Register::recovered`]): no execution state, output result or held
//! directory exists for it, and none is made up. It is given the job's
//! ownership of exactly that operation, its kind, the database request unit
//! and the outcome capacity of its settlement ([`Recovering`],
//! [`RECOVERED_OUTCOMES`]).
//! Its first write, attempted by the write owner as settlement like every
//! other, establishes the round from the records under that ownership and
//! changes nothing else: the operation's current round and permit, the
//! round's standing ([`Write::registration_standing`], so a receipt is
//! reconciled first and a receipt beside a refusal is a contradiction), its
//! members and the captures it retains (checked, not kept: [`Round`]), and
//! the standings of the operation's rounds (`Standings`), all read with
//! bounded aggregates, never whole item records or lists of ordinals or
//! rounds, and revalidated against what was sized under the same ownership.
//! A round still
//! `registering` (REG-01) is then registered; a round waiting in `attention`
//! that [`Write::reattempt_standing`] finds eligible (REG-03, an unconfirmed
//! round that is not a removal round) is requested again by
//! [`Write::reattempt_registration`] in that same transaction, under the same
//! round, members and permit, and then registered. Every other standing is
//! handed on as it is, registering nothing: a committed receipt as committed,
//! a recorded refusal as refused (only the explicit retry requests it again,
//! so nothing here attempts it twice), anything unauthorized or contradicted
//! as such; an operation with no round to register for a reason that is
//! neither ([`Ineligible`]) and an outcome capacity its settlement could not
//! record with ([`Shortfall`]) are typed, never refusals or losses of
//! authority. From there on the round is registered, retried and reconciled
//! by exactly the steps and transaction of a live round. A recovered round
//! moves on to `attention` once committed ([`RECOVERED_AFTER_REGISTRATION`]),
//! as recovery's own registration does, for its successor's reconciliation
//! of the records to move it on. The owned [`Recovered`] goes to the
//! successor.
//!
//! **Establishing uncertainty.** A write establishing the round whose commit
//! may have applied is never taken as uncommitted: the write owner attempts
//! it again through recoverable failures, and a failure it does not attempt
//! again is followed by one reading of the records that requests nothing.
//! The request again is reported confirmed only where the records establish
//! it: decided by the committed transaction, or found `registering` while
//! the sizing under the same continuous ownership found it in `attention`
//! ([`Reattempted`]). Where the reading establishes nothing either, the
//! establishment stays uncertain ([`Establishment::Uncertain`]) and no
//! registration is attempted.
//!
//! **Protected entry.** [`enter`] makes a recovered registration a job of its
//! own: the calling job owns the operation first, reads its extent from the
//! records under that ownership, reserves everything its settlement needs
//! together ([`needs`]) as protected capacity without waiting, and transfers
//! both to the new job.
//! Nothing is reserved partially or waited for while owning; an operation
//! another job owns is skipped at once.
//!
//! The recovered registration is activated: the recovery job's check enters
//! it as a share-bounded child (`recovery::generated`), and "Retry
//! registration" hands its job over to it. That check uses its own child
//! entry, bounded by the protected share (REC-01), rather than [`enter`],
//! which no activated caller uses. The live registration is not activated:
//! no composition submits the live Archive or Watermark execution.


use std::sync::Arc;

use super::resumable::{Physical, Ready, Registrar};
use super::{Kind, OutputResult};
use crate::durable::RECORDED_ITEM_BYTES;
use crate::durable::resumable::Operation;
use crate::jobs::{
    self, Class, Completion, Continuation, Decision, Disposition, EntryRefused, Execution, Identity, Need, Next,
    OwnershipRefused, Refusal, Reservation, Resource, Wait, WriteClass, WriteOutcome, Written,
};
use crate::persistence::generated::{Authority, Captured, Reattempt, Registered, Standing};
use crate::persistence::records::{OperationId, Phase, Write};
use crate::persistence::registration::{Extent, RegistrationRequest, RoundStanding, Standings};
use crate::persistence::{Failure, PersistenceError, Store};

/// What the registration of the round established (see the module
/// documentation).
#[derive(Debug, PartialEq, Eq)]
pub enum Settlement {
    /// There is no round to register: nothing was staged (`Unbegun`), or the
    /// completion fixed no round. Nothing was attempted.
    NotRequired,
    /// The round's receipt exists under its permit: its catalogue rows and
    /// its settlement committed with it. `replayed` when an earlier attempt
    /// committed it, so this one registered nothing.
    Committed { reply: String, replayed: bool },
    /// The round's refusal is recorded under its permit (REG-02): the
    /// business registration positively refused it, nothing of it was
    /// registered and the operation waits in `attention` for the explicit
    /// retry. `replayed` when the refusal was read from the records, after
    /// an attempt whose commit was uncertain, rather than decided by this
    /// attempt.
    Refused { reason: String, replayed: bool },
    /// The round waits in `attention` with neither a receipt nor a recorded
    /// refusal (REG-03): historical registration left it there. Never a
    /// refusal; whether it may be requested again automatically is
    /// `Write::reattempt_standing`'s to say.
    Unconfirmed,
    /// Known not to have committed, for a reason that may pass: the session's
    /// retirement ended the request (before an attempt, or after attempts
    /// that failed recoverably, `failure`). The round stays as the records
    /// hold it: `registering`, or, for a recovered round whose request again
    /// did not commit, waiting in `attention`.
    Unresolved { failure: Option<Failure>, detail: String },
    /// An attempt's commit may have applied, and reading the receipt
    /// established nothing either: only the receipt, read by a later
    /// attempt, establishes whether it did. `failure` is the current
    /// failure's class: the reading's own where it failed (`None` where it
    /// was refused unattempted, as by retirement), the attempt's where the
    /// reading failed in nothing; `shared` when that current failure
    /// invalidates the write owner's store or session, as for
    /// [`Settlement::Persistent`]. The attempt's own failure stays in
    /// `detail`.
    Uncertain {
        failure: Option<Failure>,
        shared: bool,
        detail: String,
    },
    /// Known not to have committed, for a reason attempting again does not
    /// address. `shared` when the failure invalidates the write owner's
    /// store or session (corruption, a database that cannot be written or
    /// opened, no write owner) rather than this operation's records.
    Persistent {
        failure: Option<Failure>,
        shared: bool,
        detail: String,
    },
    /// The request is not the records' authority, and nothing was changed:
    /// a retired or invalid database generation ([`Authority::Generation`],
    /// shared by every request of that generation), or the operation's own
    /// authority ([`Authority::Operation`]: a round or permit that is not
    /// current, an operation that is not this job's or not a generated one).
    Unauthorized { authority: Authority, detail: String },
    /// The records contradict the request (a receipt or refusal under
    /// another permit, both a receipt and a refusal, a conflict the
    /// registration met after its standing was read). Nothing was changed.
    Contradicted(String),
    /// A recovered operation the job owns has no round to register, for a
    /// reason that is neither a refusal nor a lack of authority (see
    /// [`Ineligible`]). Nothing was attempted or changed; its later cleanup
    /// may still be required.
    Ineligible(Ineligible),
    /// The capacity the registration was handed does not cover what the
    /// records, read in the establishing transaction, need (see
    /// [`Shortfall`]). Nothing was changed: the round stays as the records
    /// hold it, protected.
    Unreserved(Shortfall),
}

/// Why a recovered operation owned by the job has no round to register
/// (E2D-B1 F7): neither a refusal nor a lack of authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ineligible {
    /// No registration round was ever issued (round 0): its effects, if
    /// any, may still need cleanup.
    NoRound,
    /// Its current round is a closed removal round: withdrawn, never
    /// registered, its captures restored by cleanup.
    Closed,
    /// Its current round registers a removal and waits unconfirmed: it is
    /// closed by cleanup, never requested again.
    Removal,
    /// The records hold no such operation.
    Missing,
    /// The operation is of another kind than the registration's.
    WrongKind { label: String },
}

/// A resource the recovered obligation needs beyond what is held: `needed`
/// in all, `held` of it reserved. Neither a refusal nor a loss of authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortfall {
    pub resource: Resource,
    pub needed: Need,
    pub held: Need,
}

/// Whether the round of a recovered operation was requested again (REG-03)
/// by its establishment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reattempted {
    /// The records held the round `registering` already.
    No,
    /// The establishment moved it from `attention` back to `registering`:
    /// decided by its committed transaction, or established by the records
    /// read again under the job's continuous ownership, where they hold it
    /// `registering` while the sizing read under that ownership found it in
    /// `attention`, so only this establishment's earlier attempt moved it.
    Confirmed,
    /// An earlier attempt of the establishment may have moved it, and no
    /// evidence read under the job's ownership says whether it did.
    Uncertain,
}

/// What became of the write establishing a recovered round from the
/// records, apart from whether its registration then ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Establishment {
    /// Its transaction committed and its decision was received.
    Committed,
    /// Its commit may have applied and its confirmation was lost; the
    /// records, read again under the job's ownership, established the round
    /// (`Recovered::round`) or that nothing of it committed.
    Reconciled,
    /// Known not to have committed.
    NotCommitted,
    /// Its commit may have applied and reading the records again
    /// established nothing: no registration was attempted, and whether the
    /// round was requested again is unknown (`Settlement::Uncertain`).
    Uncertain,
}

/// The owned state after the registration, for the successor (see the
/// module documentation).
pub struct Registration {
    pub kind: &'static Kind,
    /// Still owned by the job, its directory held where the execution held
    /// it.
    pub operation: Operation,
    /// As the execution ended: the round and `after_registration` where one
    /// was fixed.
    pub physical: Physical,
    pub settlement: Settlement,
    /// One per planned output, in plan order, as the execution left them.
    pub outputs: Vec<OutputResult>,
    pub request: Reservation,
    /// One outcome of each incumbent the operation retains, and at least
    /// one.
    pub retained: Reservation,
    /// The structural reservation of `outputs` and of the successors, moved
    /// from the execution; declared after `outputs`, so it is released after
    /// them.
    pub structure: Reservation,
}

/// Receives the registration's result and returns the job's next
/// continuation.
pub type Successor = Box<dyn FnOnce(Registration) -> Box<dyn Continuation> + Send>;

/// The registration-ready state's successor: the registration of its round,
/// handing its result to `successor`.
#[cfg_attr(not(test), expect(dead_code, reason = "the live Archive and Watermark composition is not activated"))]
pub fn registering(successor: Successor) -> Registrar {
    Box::new(move |ready| Box::new(Register::new(ready, successor)))
}

/// Where a recovered round goes once it commits: `attention`, from which the
/// successor's reconciliation of the records issues any further round or
/// moves the operation on to `cleanup` once nothing is unresolved, as
/// recovery registers a round (`recovery::job::native_pass`).
pub const RECOVERED_AFTER_REGISTRATION: Phase = Phase::Attention;

/// What a caller hands to the registration of a recovered operation's round
/// ([`Register::recovered`]): nothing but the authority to establish it from
/// the records.
pub struct Recovering {
    pub kind: &'static Kind,
    pub operation: OperationId,
    /// The job's ownership of exactly that operation of its database
    /// generation, kept until the successor receives it.
    pub authority: jobs::Authority,
    /// The database request unit.
    pub request: Reservation,
    /// The outcome capacity the settlement records with: at least
    /// [`RECOVERED_OUTCOMES`] where the operation retains anything. A live
    /// execution's further round hands over all it kept.
    pub retained: Reservation,
    /// What the records held when the obligation was sized under the job's
    /// ownership ([`enter`]), revalidated by the establishing transaction;
    /// `None` where the caller sized nothing from them.
    pub extent: Option<Extent>,
    /// The execution structure the registration and its cleanup hold
    /// (`Resource::Structures`): a further round's carries the live
    /// execution's or the first recovered entry's on; `None` where `retained`
    /// holds it, as an entry's reservation does ([`needs`]), from which the
    /// registration takes it.
    pub structure: Option<Reservation>,
}

/// The most physical outcomes a recovered operation's settlement has issued
/// and not yet recorded at any moment, whatever it records (D2-HIST03): the
/// capacity it holds from before its first step until it ends.
///
/// It is one because of how the settlement acts, not because of an
/// operation's size. A retained capture is already a durable, protected
/// record, and its restoration or disposal a later call. Classifying an
/// interrupted execution (`crate::recovery::classify_interrupted`) and
/// registering a round change the database alone and issue nothing. Every
/// physical call is a cleanup action on at most one item
/// (`jobs::CleanupAction`), and the next one is planned only once the
/// outcome of the last is committed (`super::cleanup`, "Resources"). A
/// recovered step that issued a call of several members, or a second call
/// before the first is recorded, would have to raise it.
///
/// Never the sizing of a live execution, whose calls record several members
/// and which reserves for every item (`super::resumable::needs`).
pub const RECOVERED_OUTCOMES: usize = 1;

/// What the recovered registration of an operation and the cleanup that
/// follows it need together, as one protected reservation, the same for
/// every operation: the successor's started-continuation unit, the database
/// request unit and the outcomes its settlement can have outstanding
/// ([`RECOVERED_OUTCOMES`]; an operation retaining nothing may still need a
/// candidate, a slot or its directory removed), and the execution structure
/// they hold ([`RECOVERED_STRUCTURE_BYTES`]), from the protected share of
/// `Resource::Structures` (D2-RES03). No operation is refused for how much it
/// records.
pub fn needs() -> Vec<(Resource, Need)> {
    let mut needs = crate::durable::resumable::needs(RECOVERED_OUTCOMES);
    needs.push((Resource::Continuations, Need::count(1)));
    needs.push((Resource::Structures, Need::new(0, RECOVERED_STRUCTURE_BYTES)));
    needs
}

/// The bytes of the registration texts a round's registration can hold at
/// once and hand on: a committed receipt's reply (`schema/effects.sql`), a
/// refusal's reason and two infrastructure explanations, bounded where the
/// write owner writes them (`crate::filesystem::workspace::NOTE_BYTES`).
const SETTLEMENT_TEXT_BYTES: u64 = (64 << 10) + 3 * (1 << 10) + 4 * crate::specification::ALLOCATION_OVERHEAD;

/// The bytes of one standing's text: a contradiction (the operation's
/// identifier, a round and a fixed reason, with an operation phase or a
/// standing's name) or why an operation is not the records' authority.
const STANDING_TEXT_BYTES: u64 = 256;

/// The texts one reading of the standings holds (`Standings`): the first
/// contradicted earlier round's and the current round's, each of at most
/// [`STANDING_TEXT_BYTES`], and the whole operation's, which a
/// registration's own unauthorized or contradicted result may give (an
/// explanation of at most `crate::filesystem::workspace::NOTE_BYTES` beside
/// a fixed reason). The same whatever the operation's rounds.
const STANDINGS_TEXT_BYTES: u64 = 2 * (STANDING_TEXT_BYTES + crate::specification::ALLOCATION_OVERHEAD)
    + (crate::filesystem::workspace::NOTE_BYTES as u64 + STANDING_TEXT_BYTES + crate::specification::ALLOCATION_OVERHEAD);

/// What reading the standings holds while it reads (`Write::standings`),
/// beside the reading it returns: the operation's generation, origin, phase
/// and permit and the current round's receipt and refusal permits, each of
/// at most 32 bytes (`schema/effects.sql`).
const STANDINGS_READING_BYTES: u64 = 6 * (32 + crate::specification::ALLOCATION_OVERHEAD);

/// The storage a round's registration holds beyond the successors' fixed
/// storage (`super::cleanup::SUCCESSOR_BYTES`), whatever the operation's
/// members, retained captures and rounds (D2-HIST02): the round (its
/// request and its permit; its members and retained captures are checked in
/// the records, not kept), the owned state handed on, the registration
/// texts it hands on, and the standings, of which at most two readings are
/// held at once (one replaced by a newer reading) beside one reading under
/// way; and the registration attempt's own working storage on the writer's
/// thread, which reads the round's members one at a time
/// (`crate::persistence::generated::WORKING_BYTES`, D2-REG01). A round of a
/// live execution holds the same, so the live structure counts it
/// (`super::resumable::structure_bytes`). Derived from the types' sizes and
/// the texts' bounds, not measured (RS-01).
pub(crate) const FURTHER_ROUND_BYTES: u64 = std::mem::size_of::<Round>() as u64
    + std::mem::size_of::<Recovered>() as u64
    + std::mem::size_of::<Standings>() as u64
    + (32 + crate::specification::ALLOCATION_OVERHEAD)
    + SETTLEMENT_TEXT_BYTES
    + 2 * STANDINGS_TEXT_BYTES
    + STANDINGS_READING_BYTES
    + crate::persistence::generated::WORKING_BYTES;

/// The execution structure a recovered entry holds (D2-RES03), the same for
/// every operation whatever its members, retained captures and rounds
/// (D2-HIST02): the successors' fixed storage
/// (`super::cleanup::SUCCESSOR_BYTES`), the round's registration
/// ([`FURTHER_ROUND_BYTES`]), and the records' extent with the operation's
/// identity texts.
pub const RECOVERED_STRUCTURE_BYTES: u64 = super::cleanup::SUCCESSOR_BYTES
    + FURTHER_ROUND_BYTES
    + std::mem::size_of::<Extent>() as u64
    + 3 * (800 + crate::specification::ALLOCATION_OVERHEAD);

/// The approved provisional sizing of `Resource::Structures` (D2-RES04):
/// the representation the provisional capacities were sized from, which a
/// round's registration held before D2-HIST02 bounded it. Not the claim of
/// any operation ([`FURTHER_ROUND_BYTES`], [`RECOVERED_STRUCTURE_BYTES`]);
/// kept only so that the approved capacities stay exactly as approved until
/// RS-01 recalibrates them. Its values are those of that representation:
/// each member and each retained capture an ordinal of 4 bytes, each round
/// a standing with its explanation of 320 bytes, beside the fixed part of
/// the round's registration and the successors' fixed storage of that
/// representation.
pub(crate) mod provisional {
    use crate::persistence::registration::Extent;
    use crate::specification::{ALLOCATION_OVERHEAD, allocation};

    /// One round's standing: the standing and its explanation.
    const STANDING_BYTES: u64 = 320;

    /// The fixed part of a round's registration: the round and the owned
    /// state handed on, the permit and the registration texts.
    const ROUND_FIXED_BYTES: u64 = 69_664;

    /// The successors' fixed storage.
    pub(crate) const SUCCESSOR_BYTES: u64 = 476_372;

    /// A round's registration of `members` members and retained captures and
    /// `rounds` rounds.
    pub(crate) fn further_round_bytes(members: u64, rounds: u64) -> u64 {
        allocation(members.saturating_mul(4))
            .saturating_mul(2)
            .saturating_add(allocation(rounds.saturating_mul(STANDING_BYTES)))
            .saturating_add(ROUND_FIXED_BYTES)
    }

    /// A recovered entry of an operation of `items` items and as many
    /// rounds.
    fn recovered_bytes(items: usize) -> u64 {
        let rounds = u64::from(u32::try_from(items).unwrap_or(u32::MAX)).max(1);
        SUCCESSOR_BYTES
            .saturating_add(further_round_bytes(items as u64, rounds))
            .saturating_add(std::mem::size_of::<Extent>() as u64)
            .saturating_add(3 * (800 + ALLOCATION_OVERHEAD))
    }

    /// The provisional protected share (D2-RES03, D2-RES04): `entries`
    /// recovered settlement entries the protected continuation share admits
    /// at once, one of an operation of `operation_items` items (the largest
    /// a live operation records) and each other of one item.
    pub(crate) fn recovered_structure_capacity(operation_items: usize, entries: usize) -> u64 {
        let largest = recovered_bytes(operation_items.max(1));
        let others = recovered_bytes(1).saturating_mul(entries.saturating_sub(1) as u64);
        largest.saturating_add(others)
    }
}

/// The provisional protected share of `Resource::Structures` (D2-RES03,
/// D2-RES04, RS-01): [`provisional::recovered_structure_capacity`], and never
/// less than `entries` recovered entries of [`RECOVERED_STRUCTURE_BYTES`],
/// which a small configuration's provisional sizing can be. Every recovered
/// entry holds [`RECOVERED_STRUCTURE_BYTES`] of it, so it holds every entry
/// the protected continuation share admits at once, whatever their
/// operations' size. Recovered settlement never needs an ordinary grant of
/// it.
pub fn recovered_structure_capacity(operation_items: usize, entries: usize) -> u64 {
    provisional::recovered_structure_capacity(operation_items, entries)
        .max(RECOVERED_STRUCTURE_BYTES.saturating_mul(entries as u64))
}

/// Why [`enter`] entered nothing: the operation's records are as they were,
/// and the job holds nothing of it any more.
#[derive(Debug)]
#[cfg_attr(not(test), expect(dead_code, reason = "the check enters children through its share-bounded entry; `enter` has no activated caller"))]
pub enum NotEntered {
    /// Another job owns the operation: skipped at once.
    Owned { job: u64 },
    /// The session is retiring: nothing new enters.
    Retiring,
    Ineligible(Ineligible),
    /// The operation is not this database generation's native operation.
    Unauthorized { authority: Authority, reason: String },
    /// The capacity it needs is in use now: a later entry may find it free.
    Deferred(Shortfall),
    /// It needs more than protected capacity could ever be given.
    Unreservable(Shortfall),
    /// Reading the records to size it failed.
    Failed(PersistenceError),
}

impl std::fmt::Display for NotEntered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shortfall = |f: &mut std::fmt::Formatter<'_>, what: &str, s: &Shortfall| {
            write!(
                f,
                "{what} {} capacity: {} units and {} bytes needed, {} and {} held",
                s.resource.name(),
                s.needed.count,
                s.needed.bytes,
                s.held.count,
                s.held.bytes
            )
        };
        match self {
            NotEntered::Owned { job } => write!(f, "job {job} owns the operation"),
            NotEntered::Retiring => f.write_str("the session is retiring"),
            NotEntered::Ineligible(why) => write!(f, "ineligible: {why:?}"),
            NotEntered::Unauthorized { authority, reason } => write!(f, "unauthorized ({authority:?}): {reason}"),
            NotEntered::Deferred(s) => shortfall(f, "deferred for", s),
            NotEntered::Unreservable(s) => shortfall(f, "never reservable", s),
            NotEntered::Failed(error) => write!(f, "reading its records failed: {error}"),
        }
    }
}

/// Enters the recovered registration of `operation` as an independent
/// continuation job of its own (protected recovered entry): the calling job
/// takes the operation's ownership first (an operation another job owns is
/// skipped at once), reads the obligation's bounded aggregates under that
/// ownership ([`Extent`]), reserves everything it needs together
/// ([`needs`]) as protected capacity without waiting, and only then
/// transfers the ownership and the reservation to the new job
/// (`jobs::Execution::enter_protected`), whose first step is the
/// registration ([`Register::recovered`]). The new job is admitted by no
/// queue and holds no project grant, so neither ordinary admission nor a
/// project's running job holds it up, and it holds up neither; the calling
/// job never waits for it. Returns the new job's identifier; on any refusal
/// nothing changed and the ownership and every reservation are released.
///
/// It takes ordinary protected capacity, not the protected share bounded
/// for entries (`jobs::resources::Class::Entry`), so it does not meet REC-01;
/// the check's entry (`recovery::generated`) does.
#[cfg_attr(not(test), expect(dead_code, reason = "the check enters children through its share-bounded entry; this entry has no activated caller"))]
pub fn enter(
    execution: &Execution<'_>,
    store: &Store,
    kind: &'static Kind,
    operation: &OperationId,
    successor: RecoveredSuccessor,
) -> Result<u64, NotEntered> {
    let ownership = match execution.own(store.generation(), operation.as_str()) {
        Ok(ownership) => ownership,
        Err(OwnershipRefused::Held { job, .. }) => return Err(NotEntered::Owned { job }),
        Err(OwnershipRefused::Retired) => return Err(NotEntered::Retiring),
    };
    let extent = match store.extent(operation) {
        Ok(Some(extent)) => extent,
        Ok(None) => return Err(NotEntered::Ineligible(Ineligible::Missing)),
        Err(error) => return Err(NotEntered::Failed(error)),
    };
    if extent.label != kind.label {
        return Err(NotEntered::Ineligible(Ineligible::WrongKind { label: extent.label }));
    }
    if !extent.native || !extent.current_generation {
        return Err(NotEntered::Unauthorized {
            authority: Authority::Operation,
            reason: format!(
                "{}: not a native operation of this database generation",
                operation.as_str()
            ),
        });
    }
    let needs = needs();
    let mut reservation = match execution.reserve(Class::Protected, &needs) {
        Ok(reservation) => reservation,
        Err(exhausted) => {
            let needed = needs
                .iter()
                .filter(|(resource, _)| *resource == exhausted.resource)
                .fold(Need::default(), |sum, (_, need)| Need::new(sum.count + need.count, sum.bytes + need.bytes));
            let shortfall = Shortfall {
                resource: exhausted.resource,
                needed,
                held: Need::default(),
            };
            return Err(if exhausted.never {
                NotEntered::Unreservable(shortfall)
            } else {
                NotEntered::Deferred(shortfall)
            });
        }
    };
    let Ok(request) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
        unreachable!("the reservation holds the request unit it was made with");
    };
    let operation = operation.clone();
    let entered = execution.enter_protected(ownership.into_authority(), reservation, move |authority, retained| {
        let recovering = Recovering {
            kind,
            operation,
            authority,
            request,
            retained,
            extent: Some(extent),
            structure: None,
        };
        Box::new(Register::recovered(recovering, successor))
    });
    entered.map_err(|refused| {
        let jobs::Unentered {
            why,
            authority,
            reservation,
        } = refused;
        drop(reservation);
        match why {
            EntryRefused::Retiring => NotEntered::Retiring,
            why => NotEntered::Failed(PersistenceError::Conflict(format!(
                "{}: the protected entry was refused: {why:?}",
                authority.operation()
            ))),
        }
    })
}

/// What the records establish, under the job's ownership and in the write
/// owner's transaction, about the round of a recovered operation. Its
/// members and the captures the operation retains stay in the records,
/// which are their authority; establishing the round checks them against
/// what was sized ([`Write::check_round`]) and keeps none of them
/// (D2-HIST02).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Round {
    /// The operation's current round under its own permit.
    pub request: RegistrationRequest,
    /// Whether the round waited unconfirmed in `attention` and was requested
    /// again (REG-03) by its establishment.
    pub reattempted: Reattempted,
}

/// The owned state after the registration of a recovered round, for the
/// successor.
pub struct Recovered {
    pub kind: &'static Kind,
    pub operation: OperationId,
    /// Still the job's.
    pub authority: jobs::Authority,
    /// The round the records established, `None` where they established no
    /// round to register (the settlement says what they established instead)
    /// or the write establishing it did not commit.
    pub round: Option<Round>,
    /// [`RECOVERED_AFTER_REGISTRATION`].
    #[cfg_attr(not(test), expect(dead_code, reason = "the cleanup successor reads the phase from the records it reconciles"))]
    pub after_registration: Phase,
    pub settlement: Settlement,
    /// What became of the write establishing the round.
    #[cfg_attr(not(test), expect(dead_code, reason = "the cleanup successor acts on the settlement and standings, which carry it"))]
    pub establishment: Establishment,
    /// The standings of the operation's rounds (bounded: `Standings`), read
    /// in the transaction that established it; `None` where no reading of
    /// the records committed.
    pub standings: Option<Standings>,
    /// Whether the round's registration transaction was submitted to the
    /// write owner, whatever it then established: a round the records
    /// established without one (a standing handed on as it is) was not.
    pub attempted: bool,
    pub request: Reservation,
    pub retained: Reservation,
    /// The execution structure, moved on from the registration
    /// ([`Recovering::structure`]); `None` only where none was handed to it.
    pub structure: Option<Reservation>,
}

impl Recovered {
    /// The authoritative standing of `round` for a consumer acting on its
    /// members' effects ([`Standings::authority`] of
    /// [`Recovered::authority`]): a contradiction anywhere in the operation's
    /// registration evidence, or one this registration met, withholds every
    /// round's authority, and an earlier round's receipt authorizes its own
    /// members only beside nothing that contradicts it. Without a committed
    /// reading of the records nothing is established, and a missing receipt
    /// is never destructive authority.
    #[cfg_attr(not(test), expect(dead_code, reason = "the cleanup successor applies the standings' authority itself"))]
    pub fn standing(&self, round: u32) -> RoundStanding {
        match self.authority() {
            Some(standings) => standings.authority(round),
            None => match &self.settlement {
                Settlement::Uncertain { .. } => RoundStanding::Uncertain,
                _ => RoundStanding::Unauthorized {
                    authority: Authority::Operation,
                    reason: format!("{}: no reading of its records committed", self.operation.as_str()),
                },
            },
        }
    }

    /// The standings read when the round was established, the current
    /// round's replaced by what this registration then established about it
    /// ([`established`]); `None` where no reading of the records committed.
    #[cfg_attr(not(test), expect(dead_code, reason = "the cleanup successor applies the standings' authority itself"))]
    pub fn authority(&self) -> Option<Standings> {
        let standings = self.standings.clone()?;
        Some(match established(&self.settlement) {
            Some(current) => standings.with_current(current),
            None => standings,
        })
    }
}

/// What a registration established about its current round beyond the
/// records it read, as that round's standing; `None` where nothing of it
/// committed and the records stand.
pub(crate) fn established(settlement: &Settlement) -> Option<RoundStanding> {
    Some(match settlement {
        Settlement::Committed { .. } => RoundStanding::Committed,
        Settlement::Refused { .. } => RoundStanding::Refused,
        Settlement::Unconfirmed => RoundStanding::Unconfirmed,
        Settlement::Uncertain { .. } => RoundStanding::Uncertain,
        Settlement::Unauthorized { authority, detail } => RoundStanding::Unauthorized {
            authority: *authority,
            reason: detail.clone(),
        },
        Settlement::Contradicted(why) => RoundStanding::Contradicted(why.clone()),
        Settlement::NotRequired
        | Settlement::Unresolved { .. }
        | Settlement::Persistent { .. }
        | Settlement::Ineligible(_)
        | Settlement::Unreserved(_) => return None,
    })
}

/// Receives the registration of a recovered round and returns the job's next
/// continuation.
pub type RecoveredSuccessor = Box<dyn FnOnce(Recovered) -> Box<dyn Continuation> + Send>;

/// Where the registration's round and owned state come from.
enum Subject {
    /// The physical execution's registration-ready state.
    #[cfg_attr(not(test), expect(dead_code, reason = "the live Archive and Watermark composition is not activated"))]
    Live {
        operation: Operation,
        physical: Physical,
        outputs: Vec<OutputResult>,
        successor: Successor,
    },
    /// An operation's records, under the job's ownership; `round` once the
    /// records established it.
    Recovered {
        operation: OperationId,
        authority: jobs::Authority,
        round: Option<Round>,
        extent: Option<Extent>,
        establishment: Establishment,
        standings: Option<Standings>,
        successor: RecoveredSuccessor,
    },
}

/// What the write establishing a recovered round decided, with the
/// standings of the rounds it read.
struct Found {
    what: Establish,
    standings: Option<Standings>,
}

enum Establish {
    /// The round to register; whether this transaction requested it again.
    Round { round: Round, requested: bool },
    /// The round's standing, where it is not to be registered.
    Standing(Standing),
    Ineligible(Ineligible),
    /// The held capacity does not cover what the records need; nothing was
    /// changed.
    Short(Shortfall),
    /// The records changed under the job's ownership since the obligation
    /// was sized, other than by this establishment.
    Changed(String),
}

/// What one committed attempt decided: the registration's own decision, or
/// the request's standing where nothing was registered (every reconciliation,
/// and an attempt whose standing allowed no registration).
pub(crate) enum Decided {
    Registered(Registered),
    Standing(Standing),
}

/// An uncertain registration, while its round's standing is read: its
/// failure's class and text, kept if nothing settles it, and what it is
/// known to be if the records show that nothing of it committed.
#[derive(Debug)]
pub(crate) struct Reconciling {
    failure: Option<Failure>,
    detail: String,
    unapplied: Settlement,
}

/// What the write's completion established before any reconciliation.
#[derive(Debug)]
pub(crate) enum Settled {
    Settled(Settlement),
    Uncertain(Reconciling),
}

/// What a standing read in a committed transaction establishes, the same in
/// an attempt and in its reconciliation; `None` for a round still being
/// registered, which says only that nothing of it committed.
fn standing(standing: Standing) -> Option<Settlement> {
    Some(match standing {
        Standing::Registering => return None,
        Standing::Committed(reply) => Settlement::Committed { reply, replayed: true },
        Standing::Refused(reason) => Settlement::Refused { reason, replayed: true },
        Standing::Unconfirmed => Settlement::Unconfirmed,
        Standing::Unauthorized { authority, reason } => Settlement::Unauthorized { authority, detail: reason },
        Standing::Contradicted(why) => Settlement::Contradicted(why),
    })
}

/// What a write that did not commit establishes once it is known not to
/// have applied, whether that is known at once or only once the records
/// were read: the one classification of every attempt's failure.
fn unapplied(outcome: &WriteOutcome) -> Settlement {
    let fault = match outcome {
        WriteOutcome::Committed(_) => {
            return Settlement::Persistent {
                failure: None,
                shared: false,
                detail: "the registration committed without a decision it could interpret".to_owned(),
            };
        }
        WriteOutcome::NotAttempted(refusal) => {
            return match refusal {
                Refusal::Unauthorized => Settlement::Unauthorized {
                    authority: Authority::Operation,
                    detail: "the write owner refused the request: its job does not own the operation".to_owned(),
                },
                Refusal::GenerationMismatch => Settlement::Unauthorized {
                    authority: Authority::Generation,
                    detail: "the write owner refused the request: its database generation is not the owner's"
                        .to_owned(),
                },
                Refusal::Unavailable(why) => Settlement::Persistent {
                    failure: None,
                    shared: true,
                    detail: format!("the write owner's store cannot be opened: {why}"),
                },
                Refusal::Invalid(Failure::Generation) => Settlement::Unauthorized {
                    authority: Authority::Generation,
                    detail: "the write owner's store found its database generation retired".to_owned(),
                },
                Refusal::Invalid(class) => Settlement::Persistent {
                    failure: Some(*class),
                    shared: true,
                    detail: format!("the write owner's store was found invalid ({})", class.name()),
                },
                Refusal::NoWriter => Settlement::Persistent {
                    failure: None,
                    shared: true,
                    detail: "the session has no write owner".to_owned(),
                },
                Refusal::Retired => Settlement::Unresolved {
                    failure: None,
                    detail: "the session's retirement ended the registration before it was attempted".to_owned(),
                },
                Refusal::Unreserved => Settlement::Unresolved {
                    failure: None,
                    detail: "the write owner held no room for the request".to_owned(),
                },
            };
        }
        WriteOutcome::Unsettled(fault) => {
            return Settlement::Unresolved {
                failure: Some(fault.class),
                detail: format!("the session's retirement ended the registration: {}", fault.detail),
            };
        }
        WriteOutcome::Failed(fault) => fault,
    };
    match fault.class {
        // The store's generation was retired under the request.
        Failure::Generation => Settlement::Unauthorized {
            authority: Authority::Generation,
            detail: fault.detail.clone(),
        },
        // The standing was read first, so a conflict the registration itself
        // met is an inconsistency of the records it read.
        Failure::Conflict => Settlement::Contradicted(fault.detail.clone()),
        // A recoverable class is delivered as failed only when the write
        // owner's store can no longer be opened, which ends the session's
        // writing.
        class => Settlement::Persistent {
            failure: Some(class),
            shared: class.invalidates_authority() || class.recoverable(),
            detail: fault.detail.clone(),
        },
    }
}

/// The class of a write's own failure, if it has one, and whether that
/// failure invalidates the write owner's store or session rather than this
/// operation's records, classified as [`unapplied`] classifies them; `None`
/// for a write that committed.
fn current_failure(outcome: &WriteOutcome) -> Option<(Option<Failure>, bool)> {
    Some(match outcome {
        WriteOutcome::Committed(_) => return None,
        WriteOutcome::Failed(fault) => (
            Some(fault.class),
            fault.class.invalidates_authority() || fault.class.recoverable(),
        ),
        // Ended by the retirement's drain.
        WriteOutcome::Unsettled(fault) => (Some(fault.class), fault.class.invalidates_authority()),
        WriteOutcome::NotAttempted(refusal) => match refusal {
            Refusal::GenerationMismatch => (Some(Failure::Generation), true),
            Refusal::Invalid(class) => (Some(*class), true),
            Refusal::Unavailable(_) | Refusal::NoWriter => (None, true),
            Refusal::Unauthorized | Refusal::Retired | Refusal::Unreserved => (None, false),
        },
    })
}

/// What the completed write (its `outcome` and `disposition`) established.
pub(crate) fn settle(outcome: WriteOutcome, disposition: Disposition) -> Settled {
    let known = unapplied(&outcome);
    let (failure, detail) = match outcome {
        WriteOutcome::Committed(decision) => {
            let read = match decision.take::<Decided>() {
                Some(Decided::Registered(Registered::Committed { reply, replayed })) => {
                    return Settled::Settled(Settlement::Committed { reply, replayed });
                }
                Some(Decided::Registered(Registered::Refused(reason))) => {
                    return Settled::Settled(Settlement::Refused { reason, replayed: false });
                }
                Some(Decided::Standing(read)) => standing(read),
                None => None,
            };
            if let Some(settlement) = read {
                return Settled::Settled(settlement);
            }
            (None, "the registration committed without a decision it could interpret; its records decide".to_owned())
        }
        _ if disposition != Disposition::Uncertain => return Settled::Settled(known),
        WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => (Some(fault.class), fault.detail),
        WriteOutcome::NotAttempted(refusal) => (
            None,
            format!("an earlier attempt's commit may have applied; then not attempted: {refusal:?}"),
        ),
    };
    Settled::Uncertain(Reconciling {
        failure,
        detail,
        unapplied: known,
    })
}

/// What reading the round's standing (the reconciliation's `outcome` and
/// `disposition`) established about an uncertain registration: a receipt
/// under the permit is the committed registration, a recorded refusal under
/// it the refused one, and any other standing is interpreted as in an
/// attempt ([`standing`]); a round still registering never committed, so it
/// is what its failure is known to be once unapplied. Anything the reading
/// did not establish keeps it uncertain: uncertainty ends only with the
/// records. A reading that itself failed is classified as its own current
/// failure (E2C2-C1-R1 M3), never reduced to text, and the attempt's
/// failure is kept in the detail.
pub(crate) fn reconcile(outcome: WriteOutcome, disposition: Disposition, pending: Reconciling) -> Settlement {
    let Reconciling {
        failure,
        detail,
        unapplied,
    } = pending;
    let current = current_failure(&outcome);
    let reading = match &outcome {
        WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => {
            format!("{} ({}): {}", disposition.name(), fault.class.name(), fault.detail)
        }
        WriteOutcome::NotAttempted(refusal) => format!("not attempted: {refusal:?}"),
        WriteOutcome::Committed(_) => "it decided nothing".to_owned(),
    };
    let decided = match outcome {
        WriteOutcome::Committed(decision) => decision.take::<Decided>(),
        _ => None,
    };
    let uncertain = |detail: String| {
        let (failure, shared) = current.unwrap_or((failure, false));
        Settlement::Uncertain { failure, shared, detail }
    };
    match decided {
        Some(Decided::Standing(Standing::Registering)) => reconciled_from_records(unapplied),
        Some(Decided::Standing(read)) => standing(read).unwrap_or_else(|| uncertain(detail)),
        Some(Decided::Registered(_)) | None => {
            uncertain(format!("{detail} (reading its records established nothing: {reading})"))
        }
    }
}

/// `settlement`, its detail noting that the records established it.
fn reconciled_from_records(settlement: Settlement) -> Settlement {
    const NOTE: &str = " (reconciled from the records: nothing of it committed)";
    match settlement {
        Settlement::Unresolved { failure, detail } => Settlement::Unresolved {
            failure,
            detail: detail + NOTE,
        },
        Settlement::Persistent { failure, shared, detail } => Settlement::Persistent {
            failure,
            shared,
            detail: detail + NOTE,
        },
        Settlement::Unauthorized { authority, detail } => Settlement::Unauthorized {
            authority,
            detail: detail + NOTE,
        },
        Settlement::Contradicted(detail) => Settlement::Contradicted(detail + NOTE),
        other => other,
    }
}

/// A database failure a test makes an attempt end with, by its attempt
/// number from 1, before the attempt reads anything.
#[cfg(test)]
pub(crate) type Injected = Box<dyn Fn(usize) -> Option<PersistenceError> + Send>;

/// The registration of one generated operation's round as continuation
/// steps (see the module documentation).
pub struct Register {
    kind: &'static Kind,
    subject: Option<Subject>,
    request: Option<Reservation>,
    retained: Option<Reservation>,
    started: bool,
    waiting: bool,
    /// Set while a recovered round is established from the records.
    establishing: bool,
    /// Set while the records are read again, without requesting anything,
    /// after the establishing write's commit may have applied; holds that
    /// write's failure.
    reestablishing: Option<Reconciling>,
    /// Set while the records are read to reconcile an uncertain
    /// registration.
    reconciling: Option<Reconciling>,
    /// The operation's generation and identifier, shared with every request
    /// it submits ([`Identity`]): made once, when the registration is handed
    /// its operation.
    ids: (Arc<str>, Arc<str>),
    /// Set once the registration transaction itself was submitted.
    attempted: bool,
    /// REG-05: for a live round of a job holding report ownership, the most
    /// identities that ownership was reserved for. Every write that commits
    /// the round, or reads it committed, then reads its identities in the
    /// same transaction, and a committed settlement delivers them to the
    /// job's report ownership.
    capture: Option<u32>,
    #[cfg(test)]
    injected: Option<(std::sync::atomic::AtomicUsize, Injected)>,
    /// As `injected`, for the writes establishing a recovered round and
    /// reading it again.
    #[cfg(test)]
    establishing_injected: Option<(std::sync::atomic::AtomicUsize, Injected)>,
    /// The execution structure covering this registration, its subject and
    /// its successors. Declared last: fields are dropped in declaration
    /// order, so on every path that drops the registration (an error, a
    /// panic, the session's end) the storage it covers is freed before it
    /// is released.
    structure: Option<Reservation>,
}

impl Register {
    #[cfg_attr(not(test), expect(dead_code, reason = "the live Archive and Watermark composition is not activated"))]
    pub fn new(ready: Ready, successor: Successor) -> Register {
        let Ready {
            kind,
            operation,
            physical,
            outputs,
            request,
            retained,
            structure,
        } = ready;
        let subject = Subject::Live {
            operation,
            physical,
            outputs,
            successor,
        };
        Register::of(kind, subject, request, retained, Some(structure))
    }

    /// The registration of the round the records hold for the recovered
    /// operation `recovering` names ("Recovered rounds" in the module
    /// documentation), handing its result to `successor`.
    pub fn recovered(recovering: Recovering, successor: RecoveredSuccessor) -> Register {
        let Recovering {
            kind,
            operation,
            authority,
            request,
            mut retained,
            extent,
            structure,
        } = recovering;
        // An entry's reservation holds its execution structure with its
        // outcomes; it is kept apart from them, released only after the
        // storage it covers.
        let structure = structure.or_else(|| {
            let held = retained.holds(Resource::Structures);
            (!held.is_zero()).then(|| retained.split(Resource::Structures, held).ok()).flatten()
        });
        let subject = Subject::Recovered {
            operation,
            authority,
            round: None,
            extent,
            establishment: Establishment::NotCommitted,
            standings: None,
            successor,
        };
        Register::of(kind, subject, request, retained, structure)
    }

    fn of(
        kind: &'static Kind,
        subject: Subject,
        request: Reservation,
        retained: Reservation,
        structure: Option<Reservation>,
    ) -> Register {
        let ids = match &subject {
            Subject::Live { operation, .. } => (Arc::from(operation.generation()), Arc::from(operation.id().as_str())),
            Subject::Recovered { operation, authority, .. } => {
                (Arc::from(authority.generation()), Arc::from(operation.as_str()))
            }
        };
        Register {
            kind,
            ids,
            attempted: false,
            subject: Some(subject),
            request: Some(request),
            retained: Some(retained),
            started: false,
            waiting: false,
            establishing: false,
            reestablishing: None,
            reconciling: None,
            capture: None,
            #[cfg(test)]
            injected: None,
            #[cfg(test)]
            establishing_injected: None,
            structure,
        }
    }

    /// [`Register::recovered`], whose writes establishing the round or
    /// reading it again (not its registration attempts) fail as `injected`
    /// decides, by their attempt number from 1, before they read anything.
    #[cfg(test)]
    pub(crate) fn recovered_establishing_injecting(
        recovering: Recovering,
        successor: RecoveredSuccessor,
        injected: Injected,
    ) -> Register {
        let mut register = Register::recovered(recovering, successor);
        register.establishing_injected = Some((std::sync::atomic::AtomicUsize::new(0), injected));
        register
    }

    /// [`registering`], whose attempts fail as `injected` decides.
    #[cfg(test)]
    pub(crate) fn injecting(successor: Successor, injected: Injected) -> Registrar {
        Box::new(move |ready| {
            let mut register = Register::new(ready, successor);
            register.injected = Some((std::sync::atomic::AtomicUsize::new(0), injected));
            Box::new(register)
        })
    }

    /// [`Register::recovered`], whose registration attempts (not the write
    /// establishing the round) fail as `injected` decides.
    #[cfg(test)]
    pub(crate) fn recovered_injecting(
        recovering: Recovering,
        successor: RecoveredSuccessor,
        injected: Injected,
    ) -> Register {
        let mut register = Register::recovered(recovering, successor);
        register.injected = Some((std::sync::atomic::AtomicUsize::new(0), injected));
        register
    }

    /// The first step: the round is submitted to the write owner as
    /// settlement, whatever any stop says; without a round, the result is
    /// handed on at once. A recovered operation's round is first established
    /// from its records, in a write of its own.
    fn start(mut self: Box<Self>) -> Next {
        let foreign = match self.subject.as_ref() {
            None => return Next::Done(Err("the registration holds no operation".to_owned())),
            Some(Subject::Live { operation, physical, .. }) => {
                let Physical::Finished {
                    registration: Some(request),
                    ..
                } = physical
                else {
                    return self.handoff(Settlement::NotRequired);
                };
                (request.operation_id != *operation.id() || request.generation != operation.generation()).then(|| {
                    format!(
                        "the round of {} is not the round of the operation {} the job owns",
                        request.operation_id.as_str(),
                        operation.id().as_str()
                    )
                })
            }
            // The write owner checks the generation and the job's ownership
            // at every attempt (`Identity`).
            Some(Subject::Recovered { operation, authority, .. }) => {
                if authority.operation() != operation.as_str() {
                    Some(format!(
                        "{}: the job's ownership is of the operation {}",
                        operation.as_str(),
                        authority.operation()
                    ))
                } else {
                    self.establishing = true;
                    None
                }
            }
        };
        match foreign {
            Some(detail) => self.handoff(Settlement::Unauthorized {
                authority: Authority::Operation,
                detail,
            }),
            None => self.submit(),
        }
    }

    /// The round to register and where its operation goes once it commits.
    fn round(&self) -> Option<(&RegistrationRequest, Phase)> {
        match self.subject.as_ref()? {
            Subject::Live {
                physical:
                    Physical::Finished {
                        registration: Some(request),
                        after_registration,
                    },
                ..
            } => Some((request, *after_registration)),
            Subject::Recovered { round: Some(round), .. } => Some((&round.request, RECOVERED_AFTER_REGISTRATION)),
            _ => None,
        }
    }

    /// The write establishing a recovered operation's round: what the records
    /// hold for it under the job's ownership ("Recovered rounds" in the
    /// module documentation), read with bounded aggregates and revalidated
    /// against what was sized under that ownership. It changes nothing but,
    /// for an eligible unconfirmed round, its request again (REG-03); the
    /// outcome capacity is checked before that, so a shortfall changes
    /// nothing at all. Read again after its own commit may have applied
    /// (`reestablishing`), it requests nothing.
    fn establish(&self, w: &Write<'_>) -> Result<Found, PersistenceError> {
        let Some(Subject::Recovered {
            operation: id,
            authority,
            extent: sized,
            ..
        }) = self.subject.as_ref()
        else {
            return Err(PersistenceError::Conflict("the registration has no recovered operation".to_owned()));
        };
        let reading = self.reestablishing.is_some();
        let found = |what: Establish, standings: Option<Standings>| Ok(Found { what, standings });
        let Some(extent) = w.extent(id)? else {
            return found(Establish::Ineligible(Ineligible::Missing), None);
        };
        if extent.label != self.kind.label {
            return found(Establish::Ineligible(Ineligible::WrongKind { label: extent.label }), None);
        }
        if !extent.native || !extent.current_generation {
            return found(
                Establish::Standing(Standing::Unauthorized {
                    authority: Authority::Operation,
                    reason: format!("{}: not a native operation of this database generation", id.as_str()),
                }),
                None,
            );
        }
        let standings = w.standings(id)?;
        let registering = extent.phase == Phase::Registering.as_str();
        if let Some(sized) = sized {
            // Only this establishment, under the job's ownership, moves the
            // round from `attention` back to `registering`.
            let requested_here = sized.phase == Phase::Attention.as_str() && registering;
            if sized.round != extent.round
                || sized.members != extent.members
                || sized.retained != extent.retained
                || (sized.phase != extent.phase && !requested_here)
            {
                return found(
                    Establish::Changed(format!(
                        "{}: sized at round {} ({}, {} members, {} retained), the records now hold round {} ({}, {} members, {} retained)",
                        id.as_str(),
                        sized.round,
                        sized.phase,
                        sized.members,
                        sized.retained,
                        extent.round,
                        extent.phase,
                        extent.members,
                        extent.retained
                    )),
                    Some(standings),
                );
            }
        }
        if extent.round == 0 {
            return found(Establish::Ineligible(Ineligible::NoRound), Some(standings));
        }
        match standings.of(extent.round) {
            RoundStanding::Closed => return found(Establish::Ineligible(Ineligible::Closed), Some(standings)),
            RoundStanding::Unconfirmed if w.removal_round(id, extent.round)? => {
                return found(Establish::Ineligible(Ineligible::Removal), Some(standings));
            }
            _ => {}
        }
        let (request, requested) = if registering {
            let request = RegistrationRequest {
                operation_id: id.clone(),
                generation: authority.generation().to_owned(),
                round: extent.round,
                permit_token: extent.permit.clone().unwrap_or_default(),
            };
            // A receipt whose settlement was not moved on is registered
            // again only to settle it from that receipt.
            match w.registration_standing(&request)? {
                // Malformed category evidence on any member is never
                // registered (RC-02 Finding 3), decided before the attempt;
                // a receipt already committed is still settled from.
                Standing::Registering => match w.identified(id)? {
                    Some(crate::persistence::category::Identified::Malformed(why)) => {
                        let reason = format!("{}: {why}", id.as_str());
                        let unauthorized = Standing::Unauthorized {
                            authority: Authority::Operation,
                            reason,
                        };
                        return found(Establish::Standing(unauthorized), Some(standings));
                    }
                    _ => (request, false),
                },
                Standing::Committed(_) => (request, false),
                other => return found(Establish::Standing(other), Some(standings)),
            }
        } else {
            match w.reattempt_standing(id)? {
                // Read again, an eligible round shows that nothing of the
                // earlier establishment committed.
                Reattempt::Eligible(_) if reading => {
                    return found(Establish::Standing(Standing::Unconfirmed), Some(standings));
                }
                Reattempt::Eligible(request) => (request, true),
                Reattempt::Ineligible(standing) => return found(Establish::Standing(standing), Some(standings)),
            }
        };
        // No round is registered by a job that could not then record what
        // the cleanup of its captures does. One retaining nothing needs none
        // here: its cleanup reserves its own unit before it acts.
        let held = self.retained.as_ref().map_or_else(Need::default, |r| r.holds(Resource::Outcomes));
        let outcomes = extent.retained.min(RECOVERED_OUTCOMES);
        let needed = Need::new(outcomes, outcomes as u64 * RECORDED_ITEM_BYTES);
        if held.count < needed.count || held.bytes < needed.bytes {
            return found(
                Establish::Short(Shortfall {
                    resource: Resource::Outcomes,
                    needed,
                    held,
                }),
                Some(standings),
            );
        }
        w.check_round(id, request.round, extent.members, extent.retained)?;
        let standings = if requested {
            if w.reattempt_registration(id)? != request {
                return Err(PersistenceError::Conflict(format!(
                    "{}: the round requested again is not the round found eligible",
                    id.as_str()
                )));
            }
            // One reading of the standings at a time.
            drop(standings);
            w.standings(id)?
        } else {
            standings
        };
        found(
            Establish::Round {
                round: Round {
                    request,
                    reattempted: if requested { Reattempted::Confirmed } else { Reattempted::No },
                },
                requested,
            },
            Some(standings),
        )
    }

    /// What the completed write establishing a recovered round decided: the
    /// round is registered next; any other finding is handed on, registering
    /// nothing. A write known not to have committed registered nothing and
    /// is what its failure is known to be. A write whose commit may have
    /// applied is never taken as uncommitted: the records are read again
    /// under the job's ownership, requesting nothing (E2D-B1 F1, F2), and
    /// only they decide what it did. `uncertain` says that an earlier
    /// attempt of a write that then committed may have applied.
    fn established(mut self: Box<Self>, outcome: WriteOutcome, disposition: Disposition, uncertain: bool) -> Next {
        let reestablished = self.reestablishing.take();
        let found = match outcome {
            WriteOutcome::Committed(decision) => decision.take::<Found>(),
            other => {
                return match reestablished {
                    // The reading itself established nothing: the
                    // establishment stays uncertain, and no registration is
                    // attempted.
                    Some(pending) => {
                        let current = current_failure(&other);
                        let (failure, shared) = current.unwrap_or((pending.failure, false));
                        self.set_establishment(Establishment::Uncertain, None);
                        self.handoff(Settlement::Uncertain {
                            failure,
                            shared,
                            detail: format!(
                                "the round's establishment may have committed and no registration was attempted: {} \
                                 (reading its records established nothing: {})",
                                pending.detail,
                                disposition.name()
                            ),
                        })
                    }
                    None if disposition == Disposition::Uncertain => match settle(other, disposition) {
                        Settled::Uncertain(pending) => {
                            self.reestablishing = Some(pending);
                            self.establishing = true;
                            self.submit()
                        }
                        Settled::Settled(settlement) => self.handoff(settlement),
                    },
                    None => {
                        self.set_establishment(Establishment::NotCommitted, None);
                        self.handoff(unapplied(&other))
                    }
                };
            }
        };
        let establishment = match &reestablished {
            Some(_) => Establishment::Reconciled,
            None => Establishment::Committed,
        };
        let Some(Found { what, standings }) = found else {
            self.set_establishment(establishment, None);
            return self.handoff(Settlement::Persistent {
                failure: None,
                shared: false,
                detail: "the records were read without a decision the registration could interpret".to_owned(),
            });
        };
        self.set_establishment(establishment, standings);
        match what {
            Establish::Round { mut round, requested } => {
                // A round this transaction did not request again, found
                // `registering` after an earlier attempt's commit may have
                // applied: the sizing read under the job's ownership says
                // whether that attempt moved it.
                if !requested && (uncertain || reestablished.is_some()) {
                    round.reattempted = match self.sized_phase() {
                        Some(phase) if phase == Phase::Attention.as_str() => Reattempted::Confirmed,
                        Some(_) => Reattempted::No,
                        None => Reattempted::Uncertain,
                    };
                }
                if let Some(Subject::Recovered { round: established, .. }) = self.subject.as_mut() {
                    *established = Some(round);
                }
                self.submit()
            }
            // Read again, the round is unconfirmed: nothing of the earlier
            // establishment committed.
            Establish::Standing(Standing::Unconfirmed) if reestablished.is_some() => {
                let pending = reestablished.unwrap_or_else(|| unreachable!("matched above"));
                self.handoff(reconciled_from_records(pending.unapplied))
            }
            Establish::Standing(read) => {
                let settlement = standing(read).unwrap_or_else(|| Settlement::Persistent {
                    failure: None,
                    shared: false,
                    detail: "the records establish a round being registered that was not found".to_owned(),
                });
                self.handoff(settlement)
            }
            Establish::Ineligible(why) => self.handoff(Settlement::Ineligible(why)),
            // Nothing was changed; the round stays protected as it is.
            Establish::Short(shortfall) => self.handoff(Settlement::Unreserved(shortfall)),
            Establish::Changed(why) => self.handoff(Settlement::Contradicted(why)),
        }
    }

    /// Notes what became of the establishing write and the standings it
    /// read.
    fn set_establishment(&mut self, establishment: Establishment, read: Option<Standings>) {
        if let Some(Subject::Recovered {
            establishment: noted,
            standings,
            ..
        }) = self.subject.as_mut()
        {
            *noted = establishment;
            *standings = read;
        }
    }

    /// The phase the records held when the obligation was sized, if it was.
    fn sized_phase(&self) -> Option<&str> {
        match self.subject.as_ref()? {
            Subject::Recovered { extent: Some(extent), .. } => Some(extent.phase.as_str()),
            _ => None,
        }
    }

    /// Submits the write, the registration or its reconciliation, to the
    /// write owner as settlement, under the request unit.
    fn submit(mut self: Box<Self>) -> Next {
        let Some(reservation) = self.request.take() else {
            return Next::Done(Err("the registration holds no database request unit".to_owned()));
        };
        if !self.establishing && self.reconciling.is_none() {
            self.attempted = true;
        }
        self.waiting = true;
        Next::Await(
            self,
            Wait::Write {
                class: WriteClass::Settlement,
                reservation,
            },
        )
    }

    /// Hands the registration's result to the successor, which the job
    /// resumes next.
    fn handoff(mut self: Box<Self>, settlement: Settlement) -> Next {
        let live = matches!(self.subject, Some(Subject::Live { .. }));
        if live && self.structure.is_none() {
            return Next::Done(Err("the registration holds no execution structure".to_owned()));
        }
        let (Some(subject), Some(request), Some(retained)) =
            (self.subject.take(), self.request.take(), self.retained.take())
        else {
            return Next::Done(Err("the registration's result is incomplete".to_owned()));
        };
        let kind = self.kind;
        let structure = self.structure.take();
        let next = match (subject, structure) {
            (
                Subject::Live {
                    operation,
                    physical,
                    outputs,
                    successor,
                },
                Some(structure),
            ) => successor(Registration {
                kind,
                operation,
                physical,
                settlement,
                outputs,
                request,
                retained,
                structure,
            }),
            (Subject::Live { .. }, None) => unreachable!("checked above"),
            (
                Subject::Recovered {
                    operation,
                    authority,
                    round,
                    establishment,
                    standings,
                    successor,
                    ..
                },
                structure,
            ) => successor(Recovered {
                kind,
                operation,
                authority,
                round,
                after_registration: RECOVERED_AFTER_REGISTRATION,
                settlement,
                establishment,
                standings,
                attempted: self.attempted,
                request,
                retained,
                structure,
            }),
        };
        Next::Await(next, Wait::Yield)
    }
}

impl Continuation for Register {
    fn kind(&self) -> &'static str {
        self.kind.operation
    }

    fn identity(&self) -> Identity {
        let held = self.subject.is_some();
        Identity {
            generation: held.then(|| Arc::clone(&self.ids.0)),
            operation: held.then(|| Arc::clone(&self.ids.1)),
            phase: "registering",
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match (self.waiting, completion) {
            // Handed on by another continuation of the job, or the first
            // step of a job of its own (`enter`).
            (false, Completion::Resumed | Completion::Started) if !self.started => {
                self.started = true;
                #[cfg(target_os = "linux")]
                if matches!(self.subject, Some(Subject::Live { .. })) {
                    self.capture = execution.report_identity_limit();
                }
                self.start()
            }
            (true, Completion::Written(written)) => {
                self.waiting = false;
                let disposition = written.disposition();
                let Written {
                    outcome,
                    reservation,
                    uncertain,
                    ..
                } = written;
                self.request = Some(reservation);
                if std::mem::take(&mut self.establishing) {
                    return self.established(outcome, disposition, uncertain);
                }
                let (outcome, identities) = captured(outcome);
                if let Some(pending) = self.reconciling.take() {
                    let settlement = reconcile(outcome, disposition, pending);
                    deliver(execution, &settlement, identities);
                    return self.handoff(settlement);
                }
                match settle(outcome, disposition) {
                    // Reconciled once from the records before it is handed
                    // on: a failure after an applied commit must not be
                    // presented as uncertain when the records already say.
                    Settled::Uncertain(pending) => {
                        self.reconciling = Some(pending);
                        self.submit()
                    }
                    Settled::Settled(settlement) => {
                        deliver(execution, &settlement, identities);
                        self.handoff(settlement)
                    }
                }
            }
            (waiting, completion) => Next::Done(Err(format!(
                "the registration (waiting for its write: {waiting}) resumed with {completion:?}"
            ))),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        if self.establishing {
            #[cfg(test)]
            if let Some((attempts, injected)) = &self.establishing_injected {
                let attempt = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if let Some(error) = injected(attempt) {
                    return Err(error);
                }
            }
            return self.establish(w).map(Decision::new);
        }
        let Some((request, after_registration)) = self.round() else {
            return Err(PersistenceError::Conflict("the registration has no round to register".to_owned()));
        };
        #[cfg(test)]
        if let Some((attempts, injected)) = &self.injected {
            let attempt = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if let Some(error) = injected(attempt) {
                return Err(error);
            }
        }
        let standing = w.registration_standing(request)?;
        let decided = if self.reconciling.is_some() {
            Decided::Standing(standing)
        } else {
            match standing {
                Standing::Registering | Standing::Committed(_) => {
                    Decided::Registered(w.register_generated(request, after_registration)?)
                }
                other => Decided::Standing(other),
            }
        };
        // REG-05: a round this transaction committed, or read committed, has
        // its identities read in it, under the same authority, so a live
        // registration and its replay after a lost reply deliver the same.
        let committed = matches!(
            decided,
            Decided::Registered(Registered::Committed { .. }) | Decided::Standing(Standing::Committed(_))
        );
        let identities = match self.capture {
            Some(limit) if committed => Some(w.captured_identities(&request.operation_id, request.round, limit)?),
            _ => None,
        };
        Ok(Decision::new(Capturing { decided, identities }))
    }
}

/// A registration write's decision with the identities it read (REG-05).
struct Capturing {
    decided: Decided,
    identities: Option<Captured>,
}

/// `outcome` with its decision unwrapped for [`settle`] and [`reconcile`],
/// and the identities it read, if any. A committed write always carries a
/// [`Capturing`] decision; anything else is passed on as it is.
fn captured(outcome: WriteOutcome) -> (WriteOutcome, Option<Captured>) {
    match outcome {
        WriteOutcome::Committed(decision) => match decision.take::<Capturing>() {
            Some(Capturing { decided, identities }) => (WriteOutcome::Committed(Decision::new(decided)), identities),
            None => (WriteOutcome::Committed(Decision::none()), None),
        },
        other => (other, None),
    }
}

/// Hands a committed round's identities to the job's report ownership;
/// identities read by a write whose round did not settle committed are
/// dropped.
fn deliver(execution: &Execution<'_>, settlement: &Settlement, identities: Option<Captured>) {
    let Some(identities) = identities else {
        return;
    };
    if !matches!(settlement, Settlement::Committed { .. }) {
        return;
    }
    #[cfg(target_os = "linux")]
    execution.deliver_report_identities(identities);
    #[cfg(not(target_os = "linux"))]
    let _ = (execution, identities);
}

#[cfg(test)]
mod tests {
    //! The registration's one classification, driven with the write owner's
    //! own completion values (`Written`, its disposition included): what an
    //! attempt and its reconciliation establish for each standing and each
    //! failure. The transactions themselves are verified against real SQLite
    //! in `persistence::generated::tests` and through the write owner in
    //! `archive::tests::resumable::registration`.

    use super::*;
    use crate::jobs::writer::Fault;
    use crate::jobs::{Class, Decision, Reservation};

    fn completed(outcome: WriteOutcome, uncertain: bool) -> (WriteOutcome, Disposition) {
        let written = Written {
            request: None,
            outcome,
            uncertain,
            reservation: Reservation::empty(Class::Protected),
        };
        let disposition = written.disposition();
        (written.outcome, disposition)
    }

    fn fault(class: Failure, uncertain: bool) -> WriteOutcome {
        WriteOutcome::Failed(Fault {
            class,
            uncertain,
            detail: format!("{class:?}"),
            earlier: None,
        })
    }

    fn read(standing: Standing) -> WriteOutcome {
        WriteOutcome::Committed(Decision::new(Decided::Standing(standing)))
    }

    fn settled(outcome: WriteOutcome, uncertain: bool) -> Settled {
        let (outcome, disposition) = completed(outcome, uncertain);
        settle(outcome, disposition)
    }

    fn known(outcome: WriteOutcome) -> Settlement {
        match settled(outcome, false) {
            Settled::Settled(settlement) => settlement,
            uncertain => panic!("{uncertain:?}"),
        }
    }

    /// The reconciliation of `outcome`, an attempt whose commit may have
    /// applied, by a reading that completed as `reading`.
    fn reconciled(outcome: WriteOutcome, reading: WriteOutcome) -> Settlement {
        let Settled::Uncertain(pending) = settled(outcome, true) else {
            panic!("an attempt that may have committed is reconciled");
        };
        let (reading, disposition) = completed(reading, false);
        reconcile(reading, disposition, pending)
    }

    /// The settlement without its detail text.
    fn typed(settlement: &Settlement) -> String {
        match settlement {
            Settlement::Unresolved { failure, .. } => format!("unresolved {failure:?}"),
            Settlement::Uncertain { failure, shared, .. } => format!("uncertain {failure:?} shared {shared}"),
            Settlement::Persistent { failure, shared, .. } => format!("persistent {failure:?} shared {shared}"),
            Settlement::Unauthorized { authority, .. } => format!("unauthorized {authority:?}"),
            Settlement::Contradicted(_) => "contradicted".to_owned(),
            other => format!("{other:?}"),
        }
    }

    /// E2C2-R1 F1: a round waiting in `attention` is a refusal only by its
    /// recorded refusal, whether or not an attempt's commit was uncertain and
    /// whether it is read by the attempt or by its reconciliation; without
    /// that record it is unconfirmed, never refused.
    #[test]
    fn only_a_recorded_refusal_is_a_refusal() {
        for uncertain in [false, true] {
            assert!(
                matches!(settled(read(Standing::Unconfirmed), uncertain), Settled::Settled(Settlement::Unconfirmed)),
                "uncertain: {uncertain}"
            );
            let Settled::Settled(recorded) = settled(read(Standing::Refused("stale".to_owned())), uncertain) else {
                panic!("a recorded refusal is settled");
            };
            assert_eq!(recorded, Settlement::Refused { reason: "stale".to_owned(), replayed: true });
        }
        let decided = WriteOutcome::Committed(Decision::new(Decided::Registered(Registered::Refused("stale".to_owned()))));
        assert!(matches!(
            settled(decided, false),
            Settled::Settled(Settlement::Refused { replayed: false, .. })
        ));
        for failure in [Failure::Persistent, Failure::Io, Failure::Corruption] {
            assert_eq!(reconciled(fault(failure, true), read(Standing::Unconfirmed)), Settlement::Unconfirmed);
            assert_eq!(
                reconciled(fault(failure, true), read(Standing::Refused("stale".to_owned()))),
                Settlement::Refused { reason: "stale".to_owned(), replayed: true }
            );
        }
    }

    /// An attempt whose commit may have applied is settled only by the
    /// records: a receipt is the committed registration, a round still
    /// registering never committed, and is what its failure is known to be
    /// (a retirement's drain leaves it unresolved, never persistent or
    /// refused); a reading that establishes nothing keeps it uncertain, with
    /// the reading's own failure as its current class and whether that
    /// failure is shared (E2C2-C1-R1 M3), the attempt's failure kept in its
    /// detail.
    #[test]
    fn an_uncertain_registration_is_settled_only_by_its_records() {
        let committed = read(Standing::Committed("{}".to_owned()));
        assert_eq!(
            reconciled(fault(Failure::Persistent, true), committed),
            Settlement::Committed { reply: "{}".to_owned(), replayed: true }
        );
        let drained = || {
            WriteOutcome::Unsettled(Fault {
                class: Failure::Contention,
                uncertain: true,
                detail: "busy".to_owned(),
                earlier: None,
            })
        };
        let registering = reconciled(drained(), read(Standing::Registering));
        assert_eq!(typed(&registering), "unresolved Some(Contention)");
        let Settlement::Unresolved { detail, .. } = &registering else { unreachable!() };
        assert!(detail.contains("nothing of it committed"), "{detail}");
        for (reading, expected) in [
            (WriteOutcome::NotAttempted(Refusal::Retired), "uncertain None shared false"),
            (fault(Failure::Generation, false), "uncertain Some(Generation) shared true"),
            (fault(Failure::Io, true), "uncertain Some(Io) shared true"),
            (fault(Failure::Persistent, false), "uncertain Some(Persistent) shared false"),
            (WriteOutcome::NotAttempted(Refusal::Invalid(Failure::Corruption)), "uncertain Some(Corruption) shared true"),
            (WriteOutcome::NotAttempted(Refusal::GenerationMismatch), "uncertain Some(Generation) shared true"),
            (WriteOutcome::Committed(Decision::none()), "uncertain Some(Contention) shared false"),
        ] {
            let sticky = reconciled(drained(), reading);
            assert_eq!(typed(&sticky), expected);
            let Settlement::Uncertain { detail, .. } = &sticky else { unreachable!() };
            assert!(detail.contains("busy"), "the attempt's own failure is kept: {detail}");
        }
    }

    /// E2C2-R1 F3: a retired or invalid generation, the operation's own
    /// authority, a contradiction and a shared or operation-local persistent
    /// failure keep their types, the same whether the write is known not to
    /// have applied at once or only once the records show that nothing of it
    /// committed.
    #[test]
    fn authority_and_failure_types_are_the_same_in_an_attempt_and_its_reconciliation() {
        let cases = [
            (Failure::Generation, "unauthorized Generation"),
            (Failure::Conflict, "contradicted"),
            (Failure::Corruption, "persistent Some(Corruption) shared true"),
            (Failure::ReadOnly, "persistent Some(ReadOnly) shared true"),
            (Failure::Io, "persistent Some(Io) shared true"),
            (Failure::Persistent, "persistent Some(Persistent) shared false"),
            (Failure::Panicked, "persistent Some(Panicked) shared false"),
            (Failure::Configuration, "persistent Some(Configuration) shared true"),
        ];
        for (failure, expected) in cases {
            assert_eq!(typed(&known(fault(failure, false))), expected);
            assert_eq!(typed(&reconciled(fault(failure, true), read(Standing::Registering))), expected);
        }
        let refusals = [
            (Refusal::GenerationMismatch, "unauthorized Generation"),
            (Refusal::Unauthorized, "unauthorized Operation"),
            (Refusal::NoWriter, "persistent None shared true"),
            (Refusal::Retired, "unresolved None"),
            (Refusal::Invalid(Failure::Corruption), "persistent Some(Corruption) shared true"),
            (Refusal::Invalid(Failure::Generation), "unauthorized Generation"),
        ];
        for (refusal, expected) in refusals {
            assert_eq!(typed(&known(WriteOutcome::NotAttempted(refusal))), expected);
        }
        for authority in [Authority::Generation, Authority::Operation] {
            let unauthorized = || {
                read(Standing::Unauthorized {
                    authority,
                    reason: "not the records' authority".to_owned(),
                })
            };
            let expected = format!("unauthorized {authority:?}");
            assert_eq!(typed(&known(unauthorized())), expected);
            assert_eq!(typed(&reconciled(fault(Failure::Persistent, true), unauthorized())), expected);
        }
    }
}
