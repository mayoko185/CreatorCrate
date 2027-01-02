//! Native job engine: the single authority for native job admission, job IDs,
//! the waiting queue, dispatch, project conflict grants, progress,
//! cancellation and terminal outcomes.
//!
//! All job state lives in one table behind one mutex. Every transition (admit,
//! claim, progress, cancel, settle, prune) happens under that lock and is
//! short. Job bodies run on a fixed set of execution threads with the lock
//! released, so a control caller such as the protocol session never waits for
//! a running body or for a free execution thread.
//!
//! Resource grants are derived from the table rather than counted separately:
//! - an execution slot is a running job that occupies an execution thread:
//!   neither parked (see "Synchronous settlement waits" below) nor waiting
//!   between continuation steps (see "Continuations" below), so at most
//!   `execution_threads` bodies or steps execute at once;
//! - a project grant is a running job of that project that acts under it, so
//!   at most one such job per project runs; whoever asked first starts first.
//!
//! A job claims both grants atomically when an execution thread moves it from
//! `queued` to `running` (a gated continuation its project's only with its
//! first step, see "Execution gate" below), and holds them until its body has
//! returned and the job is settled. Stop requests, timeouts and a vanished client never release
//! them early; only a parked body or a waiting continuation leaves its
//! execution slot to other work, and both keep the project grant.
//!
//! **Exact operation authority (EA-02-P1 items 2 and 3).** A gated
//! continuation that declares it ([`Continuation::phased`]) never takes its
//! project's grant: it is selected, receives and validates its specification
//! and waits for capacity holding only what its accepted job needs (its
//! gate, started-continuation unit, validated specification and result
//! slot), so it neither waits for its project's running job nor holds up its
//! project's later jobs while it prepares or waits. Before it accesses
//! anything of its project it acquires the claims of its [`Footprint`]
//! (`authority`: the paths it reads, the writes it plans, or the whole
//! binding) together with its execution and completion capacity, in one
//! transition ([`Wait::Authorize`]), or neither. Claims exclude only what is
//! genuinely incompatible: a read excludes a write of its entry and the
//! vacating of an ancestor; reads share; disjoint paths and different
//! children of one directory are independent; write/write conflicts stay the
//! durable admission's, per effect, so who wins a destination is unchanged.
//! Each planned write is claimed only at its own durable admission
//! ([`Execution::claim_write`]), never waiting: it is refused where another
//! job holds an incompatible read. A running job holding the project's grant,
//! whose footprint the engine does not know, excludes every claim of its
//! project both ways: a granted job is not selected while a footprint that
//! names the project is held, whatever its holder was admitted under, and
//! claims are not granted while a granted job of the project runs. While its
//! claims are not grantable, a waiter for them is no
//! capacity waiter at all (B1): it is not served, aged or counted ahead of
//! another and keeps nothing from any request, so it never holds up the
//! holder it waits for, nor other projects; an ageing it earned earlier is
//! inert meanwhile and applies again once it is grantable. A stop
//! or the session's retirement ends the wait as any ordinary capacity wait.
//! Reads are held until the job releases them ([`Execution::release_reads`]);
//! writes, through registration, restoration and cleanup, until its last
//! step has returned; a result retained after settlement holds none.
//! Declaring the phase authorizes nothing physical: a phased job holding no
//! footprint is refused every call ([`Execution::issue`]) and every write
//! claim.
//!
//! **Bounded progression.** What is held decides whether a request can be
//! granted; of two requests that exclude each other, the older is passed at
//! most once. Three kinds of request wait for authority: a job for its
//! project's grant, queued or authorized at its gate; a phased job for its
//! footprint ([`Wait::Authorize`]); and a write claim ([`Wait::Claim`]). Once
//! authority that keeps such a waiter waiting is given to a newer request, or
//! a write is claimed that excludes a footprint waited for, the waiter has
//! been passed (`Job::passed`). From then on a newer request whose authority
//! would keep it waiting again, counting the writes it only plans, is held
//! back until the waiter is served or gives up: a wait goes on, and an
//! immediate engagement ([`Execution::engage`]) is refused as it is where the
//! authority is held. So a waiter waits for what was held when it was passed
//! and for nothing that arrives later.
//! - Only requests that concern each other are ordered: whatever would not
//!   keep the waiter waiting is granted as if it were not there, in its
//!   project as in any other. There is no queue all requests pass through.
//! - A request concerns the project its footprint names, whatever its job was
//!   admitted under; one that names none, its job's ([`concerned`]).
//! - Only a job that holds nothing of what it asks for is ever held back. Write
//!   claims, and whatever a job asks for that holds a footprint or a grant
//!   covering it, are decided by what is held alone: a waiter may be waiting
//!   for that very job. A grant narrower than its project's covers no read of
//!   the binding, so a job under one is held back as one that holds nothing,
//!   but never for a waiter for that same grant.
//! - A waiter that lacks capacity which waiting jobs may hold themselves (a
//!   started-continuation unit, specification storage) holds nothing back
//!   until it is there, or the two could wait for each other.
//! **Protected entry.** An obligation a running job already owns, such as the
//! registration of a recovered operation's round, may continue as a
//! continuation job of its own ([`Execution::enter_protected`]): the
//! operation's ownership and a protected started-continuation unit the job
//! reserved beforehand pass to the new job in one transition, which starts
//! running at once. It is not admitted through the queue, and it holds no
//! project grant, so it neither waits for its project's running job nor holds
//! up that project's later jobs; the exact operation ownership is what keeps
//! other work off that operation. The protected units bound how many exist.
//!
//! **Child entry and join (REC-01, REC-03).** A job may enter such an
//! obligation as its child ([`Execution::enter_child`]) and wait for its
//! children ([`Wait::Join`]): every child's settlement, however it ends (its
//! last step, a failure, a panic, a continuation that could not be made),
//! resumes the joining job ([`Completion::Joined`]) under the table lock, so
//! no wakeup is missed. The joining job holds nothing of its children and
//! they hold nothing of it; a join holds no worker, and only its children's
//! settlement ends it: neither a stop nor a retirement's drain does, as an
//! entered child may still be issuing a physical call. Recovery's entries
//! reserve the entry class (`resources::Class::Entry`), bounded by the
//! protected share left free: an entry waiting holds up only later entries,
//! never ordinary work nor protected settlement.
//!
//! **Coordination lifetime (REC-02).** A job never becomes terminal while a
//! child it entered is still running, however its own work ended (its last
//! step, a failure, a panic, a continuation dropped): its body's end is then
//! kept as its pending state, and the job stays `running`, holding no worker,
//! project grant or started-continuation unit, until its last child settles,
//! which settles it with that state. A client that holds coordination until
//! the job is terminal therefore keeps it over every entered child, without
//! relying on the job's own report. A retirement does not wait for it beyond
//! its deadline: a job still pending then is reported unfinished like any
//! running one ([`Retired`]), and only the process's confirmed exit ends it.
//!
//! **Handover.** A recovery action that may act on storage
//! (`Work::Recovery`) is a continuation from its selection on
//! (`recovery::job::Entering`), so it waits at its gate holding no worker. It
//! starts with its project's grant, which it gives up with the first wait
//! of a continuation that no longer needs it
//! ([`Continuation::keeps_grant`]), so its further waits and joins hold up
//! none of its project's later jobs. The job keeps its unit and the operations
//! it owns, which are all it then acts under.
//!
//! **Background entry.** The session's automatic recovery
//! (`recovery::automatic`), which has no client, enters its work as running
//! continuation jobs of its own ([`Engine::enter_background`]). They pass
//! neither the queue nor a submission number, so they never use up what a
//! client may submit, and hold no project grant, so they never hold up a
//! project's jobs; they act only under the operations they own and the claims
//! they are granted. They are refused, never waited for, while a job runs
//! under the project's grant, and take their started-continuation unit from
//! the entry class. They give way to what a client asks for: a managed
//! Restore, which must be the session's only job, asks them to stop before it
//! begins ([`Engine::background_yielded_by`]), and a decision about an
//! operation one of them owns asks that one ([`Execution::reclaimed_by`]).
//!
//! **Fixed workers and continuations.** The execution threads are a fixed
//! set of reusable workers started with the engine. A continuation job
//! (`Work::Continuation`) executes as bounded synchronous steps
//! ([`Continuation::resume`]); between two steps it waits as an owned, typed
//! continuation in its own table record, holding no worker ([`Wait`]): for
//! resource capacity it needs ([`Wait::Reserve`], `resources`), for a
//! database write attempt of the session's write owner (`Wait::Write`,
//! `writer`), or for its next turn at a safe boundary ([`Wait::Yield`]).
//! Across every wait the job keeps its project grant (a phased job, its
//! footprint once acquired), the operations it owns
//! ([`Authority`]) and its started-continuation unit, and the continuation
//! keeps the identities it acts under ([`Identity`]); an in-memory
//! continuation is not durable evidence. The engine schedules and delivers;
//! the domain supplies each next lawful step and interprets its completion
//! ([`Completion`]). A worker serves the oldest eligible step (AP-05), by
//! when it became ready: a queued job from its admission, a continuation
//! from the end of its last wait, so a continuation that yields re-enters
//! behind the steps that became ready before it, and neither fresh nor
//! resumed work has priority of its own. Work that cannot be served yet (a
//! job whose project is busy, a continuation still waiting, a continuation
//! job no started-continuation capacity is left for) is skipped, never
//! waited behind. A continuation waiting for capacity holds nothing partial:
//! its whole need is reserved at once when available, oldest waiter first.
//! A waiter for protected or entry capacity whose need does not fit yet
//! keeps that whole need from every later request of its service class,
//! waiting or immediate, as if it were reserved, and a protected waiter
//! keeps it from ordinary requests too. An ordinary waiter that does not fit
//! keeps nothing at first: a later ordinary request that fits is served past
//! it, at most once. A later request whose reservation takes some count or
//! byte quantity of a resource both ask for, leaving less of it than the
//! waiter and the needs kept ahead of it require, has bypassed it; from that
//! reservation on, decided in the same critical section, the waiter keeps
//! its whole need as an older protected waiter does, so capacity accumulates
//! for it as holders release. A later request is served only if it fits
//! beside every need kept ahead of it in each quantity it takes, so a
//! satisfiable older need is never overtaken without bound, while requests
//! that leave room for it, for other resources or for what it does not lack,
//! go on. Being kept is eligibility, not a holding: nothing is reserved for
//! a waiter until its whole need is. Holders release without any ordinary
//! request in a waiting need's resources (a settlement holder waits only for
//! codec units, protected outcomes or the write owner; a codec holder waits
//! for nothing), so what a waiter keeps never holds up the release it waits
//! for. A stop ends a wait for ordinary capacity
//! (`Completion::Stopped`); a wait for protected capacity completes work
//! already under way and ends only with its grant or the session's
//! retirement, and no stop ends a database write already handed over.
//!
//! **Synchronous settlement waits (retained, not the permanent mechanism).**
//! A synchronous body (every body except a continuation) whose next step is
//! database-only settlement that the database cannot take yet, such as
//! recording the known outcome of a physical effect while another
//! connection holds the SQLite writer ([`Settler`]), or that waits for its
//! client to attempt a registration round
//! ([`Execution::await_registration`]), is parked: it keeps its thread, its
//! project grant, every operation it owns and its retained result, but gives
//! up its execution slot, so queued work of other projects is selected
//! meanwhile. A thread is started for the lent slot when none is idle, so
//! threads never number more than the execution slots plus the parked
//! bodies, and a thread left over once a body resumes exits. A parked body
//! whose wait ended takes the next free slot before any queued job is
//! selected, and only then goes on. This is the unaccepted DBF-L1a
//! mechanism: it stays reachable only until those waits' callers
//! (`durable::settle`, recovery's `Pass`, the registration wait) execute as
//! continuations. No continuation uses it, except a recovery action's first
//! step for an operation that only the synchronous pass recovers
//! (`recovery::job`), which no production producer makes.
//!
//! Codec capacity is one ledger resource (`Resource::Codecs`, `codec_slots`
//! units): a codec process runs only under a unit of it, so at most
//! `codec_slots` run at once, whichever execution mechanism starts them. A
//! continuation waits for a unit like any capacity (`Wait::Reserve`),
//! holding no worker, and gives it back once its codec work has ended. A
//! synchronous body asks for one only when it is about to start a codec,
//! after its own input preparation ([`Execution::codec_grant`]); it waits in
//! the same oldest-first order as waiting continuations, but keeps its
//! execution slot meanwhile, an outgoing limitation of the unconverted
//! bodies. Its wait ends only by obtaining the unit or by a stop request. A
//! codec holder waits for no other grant, so no order of acquisition can
//! deadlock among codec holders.
//!
//! That limitation is a dependency once both mechanisms can run in one
//! composition: a continuation granted a unit needs a worker to
//! run and release it, so synchronous bodies occupying every worker while
//! they wait for that same capacity would never be served. Only callers that
//! wait as continuations may therefore share a composition's codec capacity
//! with codec continuations, and every job of the production composition that
//! runs a codec is one. A synchronous codec caller (the qualification
//! workloads) is acceptable only where the composition's actual submit
//! mappings keep it apart from them, as `crate::protocol` does.
//!
//! **Staged validation eligibility (L4-WP3-D03).** A Backup creation's
//! staged integrity check is one long synchronous step. Before it, the
//! creation waits as a continuation for one unit of
//! `Resource::StagedValidations` ([`Wait::Reserve`], ordinary class), whose
//! capacity is every execution slot but one ([`staged_validations`]), and
//! gives the unit back as soon as the check has ended. A waiting validation
//! therefore holds no worker or slot, is served oldest first among
//! validations like any capacity waiter, and is resumed in AP-05 order once
//! granted; validations together never occupy every slot, while no slot is
//! dedicated to any kind of work. Snapshot copying and every other phase need
//! no unit. A codec run is the other long synchronous step and takes one of
//! the same units with its codec unit ([`codec_unit`]).
//!
//! The first step of a gated continuation job has its complete specification
//! claim (`Resource::Specifications`): one unit, the incoming buffer and
//! everything its decoding holds beside it
//! ([`Continuation::specification_claim`]), handed over with the
//! specification ([`Specification::reservation`]), so decoding never waits
//! for more. How large a specification will be is not known until its client
//! declares it, and a client may take any time to. A job is therefore
//! selected with its started-continuation unit and the claim for a
//! specification of [`GATE_SPECIFICATION_BYTES`] alone, so small that every
//! gate there can be open leaves the largest claim free: a client that keeps
//! its job waiting keeps no other job from its own, and a job that waits for a
//! large claim is not bypassed by a selection and holds none back. The claim
//! is reduced to what the client declares. For a larger declaration the buffer alone is
//! reserved, from the share no other work uses, so its pages are not refused
//! while others are received; the complete claim takes its place once the
//! client has authorized the job, which waits for it as for any capacity,
//! holding no worker. A job whose claim does not fit is passed over for the
//! next eligible one, holding nothing, until a release lets it fit; one whose
//! largest claim no ordinary reservation could ever hold is refused at
//! admission.
//!
//! Lifecycle: `queued` → `running` → `succeeded` | `failed` | `cancelled`, or
//! `queued` → `cancelled`. A terminal state is never changed. A body that
//! returns an error or panics settles as `failed`, even after a stop request,
//! so a stop never hides a failure. A body that returns successfully settles
//! as `cancelled` if a stop was accepted while it ran, else `succeeded`.
//!
//! **Execution gate.** A job admitted gated ([`Engine::submit_gated`]) stops
//! at its gate as soon as an execution thread selects it, before its body
//! runs at all: a synchronous body holding its execution slot and project
//! grant, a continuation neither. Only
//! [`Engine::proceed`] opens the gate: it names the job and the gate's token
//! and delivers the job's detailed specification in ordered bounded pages,
//! the last of them authorizing execution. The specification is declared at
//! the gate, not at admission, because the client builds it only once the
//! job was selected: the first page declares its size and affected
//! paths, which are validated against the limits and then fixed for that
//! gate, and every page is checked against them. Nothing is reserved for a
//! queued job. A partly delivered specification never authorizes anything. A stop (cancellation
//! or shutdown) while the job waits closes the gate for good: the body is
//! dropped without running, the pages received are released, and the job
//! settles `cancelled`, releasing its grants. Nothing here times out: the
//! client that holds the job decides when it proceeds or cancels. The gate
//! lets a client take further coordination of its own between the native
//! grant of a synchronous body and its execution; queued jobs hold no such
//! coordination. A gated continuation job waits at its gate in its own
//! record, holding neither a worker nor any authority: how long it waits is
//! its client's to decide, so nothing may wait for it. Only once authorized
//! does it ask for its project's grant (a phased job, for none), waiting
//! where it is held (see "Bounded progression"); with it its first step is
//! ready with the specification ([`Completion::Authorized`]). A stop before
//! that settles it as cancelled without any step, its gate closed.
//!
//! **Registration wait.** A running body that must have a registration round
//! registered by its client presents the round's authority at the same gate
//! ([`Execution::await_registration`]) and waits there, parked but still
//! holding its project grant and its operation, until the client reports its
//! attempt ([`Engine::registered`]) or the session retires; a stop accepted
//! before the presentation withholds it. A report says only that the client's
//! transaction attempt is over and how it ended; it is never authority for
//! what the attempt established, which the body reads from the durable
//! records. As at
//! the execution gate nothing times out, so the client that holds the job,
//! and any coordination it took for it, decides when the wait ends.
//!
//! A native body whose work completed declares it ([`Execution::complete`]):
//! a stop accepted after that found nothing left to stop, so it no longer turns the body's success into `cancelled`.
//!
//! A body may retain a result ([`Execution::retain`]), which is reported only
//! once the job is terminal and is kept exactly as long as its terminal
//! record. Only the job's kind interprets it. A result its client must still
//! use after the job settles is retained held ([`Execution::retain_held`],
//! [`Execution::retain_request`]):
//! the record is then exempt from expiry and eviction until the client
//! releases it ([`Engine::release`]). Each hold belongs to its own job:
//! holding a result never releases another job's hold, even in the same
//! project. A hold its client never releases ends with the worker, as the
//! table lives only in its memory.
//!
//! **Owned results (D3-DEC01, D3-DEC02, D3-DEC03).** A job admitted as
//! result-bearing ([`Engine::submit_result_bearing`], a gated continuation)
//! owns one immutable result, kept in its own record, the one result table:
//! - before it is accepted, its result's storage (`ResultCell`), identity
//!   ([`ResultId`]: the session's nonce and the job) and failure text
//!   storage are made, and one result slot taken (D3-DEC06, D3-DEC07:
//!   [`Limits::result_slots`], each within [`RESULT_SLOT_METADATA_BYTES`] of
//!   fixed metadata); no slot free is the existing `CapacityReached` for
//!   new work. The slot is no execution resource: the job is selected,
//!   runs and settles with its started-continuation unit exactly as any
//!   continuation job, from its selection to its settlement, so a queued or
//!   completed result holds no execution unit, and nothing is reserved for
//!   its result after it is accepted;
//! - before its physical authorization, its producer establishes its
//!   authority to install (`Execution::authorize_result`) with the ordinary
//!   reservation that will cover the result; its last step then installs
//!   what it established ([`Execution::install`]), once, with the part of
//!   that reservation covering the result's surviving storage, moved, never
//!   protected capacity (D3-R1). Once authorized, an installation is never
//!   refused: a refusal there would be a broken invariant, and fail-stops;
//! - every terminal transition seals it in the same critical section, so it
//!   is visible exactly when the job is terminal: what was installed, or, for
//!   a job that ended before installing anything (a queued cancellation, a
//!   gate closed, a failure before its effects), its terminal state alone;
//! - it stays, exempt from expiry and eviction, until its delivery owner
//!   acknowledges or surrenders it ([`Engine::release_result`]); nothing
//!   releases it automatically, and the end of the worker frees it without
//!   either. One reader at a time shares it ([`Engine::read_result`]); a
//!   reader outlives its release, and the last holder frees its storage
//!   before the reservations covering it, and those before its slot.
//!
//! It holds no worker, started-continuation unit, project grant, codec
//! unit, write request, operation ownership or issue permit: only its
//! storage, the reservation covering it and its slot. Results retained by
//! [`Execution::retain`] keep their own lifecycle.
//!
//! **Operation ownership.** A durable native operation is acted on only by
//! the job that owns it ([`Execution::own`]): its producer, from before its
//! record is first written (`durable::prepare` takes the ownership) until its
//! body returns, or a recovery action, from before it reads the record it
//! acts on until it is done with that one operation. Ownership is keyed by
//! the database generation and the operation identifier, lives in this
//! table and is acquired, transferred and released under its lock alone, so
//! two jobs never own one operation and nothing else is ever excluded: a
//! project, its other operations and the paths they share are not owned.
//! An operation owned by another job is reported as that job's, never
//! reconciled as interrupted, and a request about it is answered at once.
//! A body's ownership ends when it is dropped or, at the latest, when the
//! body has returned, so a stop, an error or a panic never leaves one
//! behind. The one ownership that outlives its body is the outstanding
//! request a held record hands it to ([`Execution::retain_request`]): the job that
//! settles that request takes it over ([`Execution::take_over`]), and the
//! record's release ends it. Once the session retires no ownership is
//! granted: an empty table in a later worker proves nothing, so taking over
//! from an earlier worker relies on that worker's confirmed exit, which its
//! client establishes before it relies on the records again.
//!
//! **Retirement (AP-10, AR-04).** One authoritative transition begins it
//! ([`Engine::shutdown_within`] while the client is connected, or
//! [`Engine::retire_by`] once it is gone), under one deadline that a later
//! request, poll, retry or phase may only shorten, never extend: admission
//! closes, queued jobs are cancelled under the existing queued-only contract,
//! running bodies are asked to stop, pre-effect waits (a gate, ordinary
//! capacity) end, and new physical issue closes in the same critical section,
//! so no consequential physical call starts after it ([`Execution::issue`]).
//! Physical issue under one database generation also closes, alone, once
//! the session's write owner finds that generation's recording authority
//! permanently invalid (`Shared::invalidate_authority`); every other job
//! goes on.
//! A call issued before it is reported as issuing until it returns, and its
//! outcome may still be recorded. Until the drain deadline, a short settle
//! margin before the deadline, the session's write owner goes on attempting
//! every request it holds and accepts settlement writes, protected capacity
//! waits stay open and parked settlement waits keep attempting; only ordinary
//! new writes are refused. Then what is still held is ended unsettled and
//! reported, the write owner's attempt under way is asked to stop (never
//! before the drain's end, `writer`), and [`Engine::join_by`] waits for the
//! workers no longer than the
//! deadline: a body that has not returned by then is reported as unfinished,
//! never assumed stopped ([`Retired`]). Only the process's exit, which its
//! client confirms, proves that nothing of the session remains.
//!
//! Unexpected internal failures are fail-stop: if the table lock is poisoned
//! or an execution thread fails outside a job body, the authoritative state
//! can no longer be trusted, so the process aborts instead of admitting or
//! dispatching more work. Abort, not exit, so it is never mistaken for a clean
//! settlement and no job is given a fabricated outcome.

use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub mod authority;
pub mod resources;
#[cfg(target_os = "linux")]
pub mod writer;

pub use authority::{Binding, ClaimRefused, Engaged, Footprint};
pub use resources::{Class, Exhausted, Ledger, Need, Reservation, Resource};
#[cfg(target_os = "linux")]
pub use writer::{
    Decision, Disposition, Refusal, RequestId, Unrecorded, WriteClass, WriteOutcome, Written,
};

#[cfg(target_os = "linux")]
use crate::persistence::records::Write as Transaction;
#[cfg(target_os = "linux")]
use crate::persistence::{PersistenceError, Store};
use resources::Capacities;

pub const MAX_PROJECT_BYTES: usize = 128;
/// How often a worker looks again at continuations waiting for capacity
/// while it has nothing to serve. Releases by the engine itself wake it at
/// once; this bounds the delay of one whose wakeup a worker missed between
/// its last look and its wait.
const CAPACITY_RECHECK: Duration = Duration::from_millis(20);
/// The budget of a retirement its client did not bound, from when it begins
/// (`Engine::shutdown`, `Engine::retire`, `Engine::join`). A provisional
/// internal value (RS-01), chosen to end, with the Node.js supervisor's own
/// bounded escalation after it, within Docker's default 10 s stop allowance.
pub const RETIREMENT_BUDGET: Duration = Duration::from_secs(8);
/// At most this much of a retirement budget, and at most a quarter of it, is
/// kept at its end for what settles once the write owner stops attempting:
/// continuations take their completions, workers exit and stores close.
/// Provisional (RS-01).
const SETTLE_MARGIN: Duration = Duration::from_millis(250);
/// Keeps a failure message, and so every job status reply, far below the
/// protocol frame limit.
pub(crate) const MAX_FAILURE_BYTES: usize = 512;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Execution slots, each first served by its own execution thread; a
    /// body parked for database settlement lends its slot out (see the
    /// module documentation). Zero admits work but never dispatches it,
    /// which protocol tests rely on.
    pub execution_threads: usize,
    /// Admitted jobs that may wait for dispatch, not counting running jobs.
    pub waiting_jobs: usize,
    pub retained_terminal: usize,
    pub terminal_retention: Duration,
    /// Running jobs that may hold a codec grant at once.
    pub codec_slots: usize,
    /// The largest detailed specification a gated job may declare.
    pub specification_bytes: usize,
    /// The most affected paths a gated job may declare. An upper bound on
    /// one operation's footprint, not a number of assets.
    pub affected_paths: usize,
    /// Owned results alive at once (D3-DEC06, D3-DEC07): each result-bearing
    /// job takes one before it is accepted and its result keeps it until
    /// the result's storage is gone (see "Owned results" in the module
    /// documentation). Not an execution resource: no continuation, worker
    /// or ledger capacity is held for it, so retained results never hold up
    /// other work. Zero admits no result-bearing job.
    pub result_slots: usize,
}

impl Limits {
    /// Initial qualification settings; not approved production capacity.
    /// Qualification sessions admit no gated jobs, so no result-bearing job
    /// either: no result slot.
    pub const QUALIFICATION: Limits = Limits {
        execution_threads: 2,
        waiting_jobs: 16,
        retained_terminal: 100,
        terminal_retention: Duration::from_secs(5 * 60),
        codec_slots: 1,
        specification_bytes: 0,
        affected_paths: 0,
        result_slots: 0,
    };

    /// [`Limits::QUALIFICATION`] for a session granted a database and project
    /// storage: its project scans hold what they observe in the structure
    /// capacity, which these two limits size and nothing else there uses.
    pub fn qualification_of_projects() -> Limits {
        let Limits { specification_bytes, affected_paths, .. } = Limits::production();
        Limits { specification_bytes, affected_paths, ..Limits::QUALIFICATION }
    }

    /// The approved production configuration. The specification bound is
    /// provisional; the result slots are approved (D3-DEC07), their
    /// metadata allowance provisional (RS-01).
    pub fn production() -> Limits {
        Limits {
            execution_threads: 4,
            waiting_jobs: 100,
            retained_terminal: 100,
            terminal_retention: Duration::from_secs(5 * 60),
            codec_slots: codec_slots(thread::available_parallelism().ok().map(|n| n.get())),
            specification_bytes: 32 << 20,
            affected_paths: 60_000,
            result_slots: PRODUCTION_RESULT_SLOTS,
        }
    }
}

/// What one codec run waits for: a codec unit ([`Resource::Codecs`]), and one
/// of the units that never cover every execution slot
/// ([`Resource::StagedValidations`]). A run keeps its slot until the adapter
/// was reaped and there may be as many codec units as slots, so however many
/// runs are wanted, one slot is left for everything else. Both are given back
/// together.
pub(crate) fn codec_unit() -> Wait {
    Wait::Reserve {
        class: Class::Ordinary,
        needs: vec![(Resource::Codecs, Need::count(1)), (Resource::StagedValidations, Need::count(1))],
    }
}

/// Staged Backup validations that may run at once on an engine of
/// `execution_threads` slots (L4-WP3-D03, MS-D03-R1): every slot but one, so
/// concurrent validations always leave a slot to other eligible work. With a
/// single slot, which no supported composition configures (only test
/// engines do), the one slot stays eligible to a validation as to any other
/// work, so no validation is ever permanently ineligible (MS-D03-R4). With
/// none, nothing is dispatched at all.
pub fn staged_validations(execution_threads: usize) -> usize {
    match execution_threads {
        0 => 0,
        1 => 1,
        slots => slots - 1,
    }
}

/// What the grant key of a project's scans begins with (`crate::scan`): a
/// key no other work takes, so a scan and a project's other work never wait
/// for each other, and its scans run one after the other.
pub const SCAN_LANE: &str = "project-scan:";

/// Project scans that may run at once on an engine of `execution_threads`
/// slots: every slot but one, as for staged validations. A step held in a
/// call to storage that does not answer keeps its worker until the call
/// returns, whatever is asked of the job, so without this bound scans of
/// unanswering storage could hold every worker.
pub fn concurrent_scans(execution_threads: usize) -> usize {
    staged_validations(execution_threads)
}

/// The size of the specification a gated continuation job holds the complete
/// claim of while its gate is open. Its client alone decides how long that
/// is, so the claims of all gates that can be open at once must leave the
/// largest claim the limits admit free (see "A gated continuation job" in the
/// module documentation); almost every specification is smaller.
pub(crate) const GATE_SPECIFICATION_BYTES: usize = 32 << 10;

/// The approved production result slots (D3-DEC07).
pub const PRODUCTION_RESULT_SLOTS: usize = 256;

/// The approved fixed metadata allowance of one result slot (D3-DEC10 as
/// amended by L4-WP3-D05): everything a result's owner holds beside its
/// payload, whose variable storage its transferred `Structures` and
/// `Outcomes` coverage accounts for. Quantitative qualification is RS-01's.
pub const RESULT_SLOT_METADATA_BYTES: u64 = 17_107;

/// The approved aggregate metadata allowance of the production result slots
/// (D3-DEC10 as amended by L4-WP3-D05): every production slot at its own
/// allowance and the job table's once-per-engine share
/// ([`RESULT_ENGINE_BYTES`]) at once.
pub const RESULT_SLOTS_METADATA_BYTES: u64 = 4_390_602;

/// What one allocation of `bytes` occupies in the allocation model of
/// `crate::specification`, usable in a constant.
const fn allocated(bytes: usize) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes as u64 + crate::specification::ALLOCATION_OVERHEAD
    }
}

/// `bytes` rounded up to a multiple of `align`, as a type's size is.
const fn padded(bytes: usize, align: usize) -> usize {
    bytes.div_ceil(align) * align
}

/// One table bucket: a `(u64, Job)` entry and its control byte.
const TABLE_BUCKET_BYTES: u64 = std::mem::size_of::<(u64, Job)>() as u64 + 1;

/// The fixed metadata one result slot covers, incremental to the general
/// job table, source-derived from the compiler's type sizes and the texts'
/// bounds with the allocation model of `crate::specification`; not measured
/// (RS-01). A slot is held from the job's admission until its result's
/// storage is gone. Counted at its largest, whatever state the job is in:
/// - its record's share of the table (`Table::jobs`, the std `HashMap`):
///   [`TABLE_BUCKET_BYTES`] × 48/7. The table doubles once its free room is
///   spent, which deleted-slot markers can do at just over 7/16 of its
///   buckets live, and the old and the new table are held at once while it
///   moves: 3 × 16/7 buckets per live record. It never shrinks, so its size
///   follows the most records it held, and the slots add at most
///   [`PRODUCTION_RESULT_SLOTS`] to that. The policy is the vendored
///   hashbrown's, cited, not re-read from a local copy;
/// - the record's own heap: its project (at most [`MAX_PROJECT_BYTES`]), its
///   stop flag (`ArcInner<AtomicBool>`, padded), a gate token while it runs
///   (32 hexadecimal digits), and its compact failure text in storage of
///   exactly [`MAX_FAILURE_BYTES`] made at admission (`Owned::record_text`);
/// - the failure text the job's last step ends with, compact for a
///   generated result (`crate::generated::result`), from the step's return
///   until sealing replaces it with the record's own;
/// - the result's cell (`ArcInner<ResultCell>`: two counts and the cell,
///   which holds the sealed state, the coverage reservation inline, the
///   payload's handle and the slot) and the sealed failure text, also
///   [`MAX_FAILURE_BYTES`] made at admission (`Owned::sealed_text`);
/// - its one reader's handle, once granted ([`ResultReader`]), wherever its
///   delivery owner keeps it (boxed, at most), which may outlive the record
///   (an acknowledged or surrendered result whose reader is still held keeps
///   only the cell, already counted).
/// Not per slot: the payload's box header is the payload's own (counted by
/// its coverage); the reservation's ledger and the slot counter are one per
/// engine; the table's once-per-engine excess is [`RESULT_ENGINE_BYTES`].
/// The record's `Reservation`s, `Owned` and `Option<Work>` are inline in
/// `Job`, so inside its bucket. A released result's record stays as an
/// ordinary terminal record, bounded as every other one
/// (`Limits::retained_terminal`, `terminal_retention`), holding only its
/// compact failure text: no slot covers it, and no bound of other records,
/// held ones included, is claimed here.
pub(crate) const RESULT_OWNER_BYTES: u64 = (TABLE_BUCKET_BYTES * 48).div_ceil(7)
    + allocated(MAX_PROJECT_BYTES)
    + allocated(padded(
        std::mem::size_of::<AtomicBool>() + 2 * std::mem::size_of::<usize>(),
        std::mem::align_of::<usize>(),
    ))
    + allocated(32)
    + allocated(MAX_FAILURE_BYTES)
    + allocated(MAX_FAILURE_BYTES)
    + allocated(2 * std::mem::size_of::<usize>() + std::mem::size_of::<ResultCell>())
    + allocated(MAX_FAILURE_BYTES)
    + allocated(std::mem::size_of::<ResultReader>());

/// The table's result-slot share that is once per engine, not per slot: the
/// two tables' trailing 16-byte control groups and allocation overheads
/// held at once while it doubles, and the excess of its two smallest sizes
/// over 48/7 buckets per record (a 4-bucket table can double with one
/// record: 12 buckets, 36/7 more than 48/7).
pub(crate) const RESULT_ENGINE_BYTES: u64 =
    2 * (16 + crate::specification::ALLOCATION_OVERHEAD) + (TABLE_BUCKET_BYTES * 36).div_ceil(7);

// D3-DEC10: one slot's metadata fits its approved allowance, and the
// production slots with the once-per-engine share fit the aggregate. A
// layout that exceeds either fails to build instead of being assumed to fit.
const _: () = assert!(RESULT_OWNER_BYTES <= RESULT_SLOT_METADATA_BYTES);
const _: () = assert!(
    RESULT_OWNER_BYTES * PRODUCTION_RESULT_SLOTS as u64 + RESULT_ENGINE_BYTES <= RESULT_SLOTS_METADATA_BYTES
);
// The two allowances agree: the aggregate holds every production slot at its
// full per-slot allowance beside the once-per-engine share, so neither can
// be met only by borrowing from the other (L4-WP3-D05, MS-D05-R1).
const _: () = assert!(
    RESULT_SLOT_METADATA_BYTES * PRODUCTION_RESULT_SLOTS as u64 + RESULT_ENGINE_BYTES <= RESULT_SLOTS_METADATA_BYTES
);

/// One to four codec slots from the available parallelism, the policy of
/// `getDefaultProcessingConcurrency` (src/services/processing-concurrency-service.js).
fn codec_slots(parallelism: Option<usize>) -> usize {
    parallelism.unwrap_or(1).clamp(1, 4)
}

/// The deployment's processor and memory envelope and the credential
/// computation concurrency it supports (NAA-WP3-C4-D05), beside the codec
/// slots' sizing.
pub(crate) mod envelope {
    use std::thread;

    /// What the deployment grants this process: the processors it may use at
    /// once and the memory it may hold, each `None` when it cannot be
    /// established.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Envelope {
        pub(crate) processors: Option<usize>,
        pub(crate) memory: Option<u64>,
    }

    impl Envelope {
        /// Reads the envelope from the process's own control group (cgroup v2:
        /// the CPU quota `cpu.max` and `memory.max` of its group and every
        /// ancestor, the tightest applying), the available parallelism (which
        /// the scheduler's affinity bounds) and the machine's memory. A container
        /// limited to one CPU on a larger host is one processor, not the host's
        /// count.
        pub(crate) fn detect() -> Envelope {
            let read = |path: &std::path::Path| std::fs::read_to_string(path).ok();
            let groups = read(std::path::Path::new("/proc/self/cgroup"))
                .and_then(|text| text.lines().find_map(|line| line.strip_prefix("0::").map(str::to_owned)))
                .map(|group| cgroup_ancestry(std::path::Path::new("/sys/fs/cgroup"), &group))
                .unwrap_or_default();
            let tightest = |file: &str, parse: fn(&str) -> Option<u64>| {
                groups.iter().filter_map(|dir| read(&dir.join(file)).as_deref().and_then(parse)).min()
            };
            let quota = tightest("cpu.max", |text| quota_processors(text).map(|n| n as u64)).map(|n| n as usize);
            let parallelism = thread::available_parallelism().ok().map(|n| n.get());
            let processors = match (parallelism, quota) {
                (Some(parallelism), Some(quota)) => Some(parallelism.min(quota)),
                (parallelism, quota) => parallelism.or(quota),
            };
            let machine = read(std::path::Path::new("/proc/meminfo")).as_deref().and_then(machine_memory);
            let memory = match (tightest("memory.max", memory_limit), machine) {
                (Some(limit), Some(machine)) => Some(limit.min(machine)),
                (limit, machine) => limit.or(machine),
            };
            Envelope { processors, memory }
        }
    }

    /// The directories of the cgroup v2 group `group` (as `/proc/self/cgroup`
    /// names it) under `root`, from the group up to the root.
    pub(crate) fn cgroup_ancestry(root: &std::path::Path, group: &str) -> Vec<std::path::PathBuf> {
        let mut dirs = vec![root.to_path_buf()];
        let mut dir = root.to_path_buf();
        for part in group.split('/').filter(|part| !part.is_empty() && *part != "." && *part != "..") {
            dir.push(part);
            dirs.push(dir.clone());
        }
        dirs.reverse();
        dirs
    }

    /// The whole processors a cgroup v2 `cpu.max` (`"<quota> <period>"`) grants,
    /// at least one; `None` when unlimited (`max`) or unreadable.
    pub(crate) fn quota_processors(cpu_max: &str) -> Option<usize> {
        let mut fields = cpu_max.split_whitespace();
        let quota = fields.next()?;
        let period: u64 = fields.next()?.parse().ok()?;
        if quota == "max" || period == 0 {
            return None;
        }
        let quota: u64 = quota.parse().ok()?;
        Some(usize::try_from(quota / period).unwrap_or(usize::MAX).max(1))
    }

    /// A cgroup v2 `memory.max` in bytes; `None` when unlimited or unreadable.
    pub(crate) fn memory_limit(memory_max: &str) -> Option<u64> {
        memory_max.trim().parse().ok()
    }

    /// `MemTotal` of `/proc/meminfo` in bytes.
    pub(crate) fn machine_memory(meminfo: &str) -> Option<u64> {
        let line = meminfo.lines().find(|line| line.starts_with("MemTotal:"))?;
        let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        kib.checked_mul(1024)
    }

    /// How many credential computations may run at once (NAA-WP3-C4-D05): the
    /// count of the authentication `CredentialComputations` capacity. One on a
    /// single processor, and whenever the envelope cannot be established; two
    /// where at least two processors are granted and the memory holds `beside`
    /// (everything else the deployment keeps) and two computations of
    /// `computation` bytes each. Never more than two. Their byte capacity is a
    /// numerical allocation, not decided here.
    pub(crate) fn credential_computations(envelope: Envelope, computation: u64, beside: u64) -> usize {
        match envelope {
            Envelope { processors: Some(processors), memory: Some(memory) }
                if processors >= 2 && beside.saturating_add(computation.saturating_mul(2)) <= memory =>
            {
                2
            }
            _ => 1,
        }
    }
}

/// The finite set of job bodies the engine can execute.
pub enum Work {
    /// Private staging qualification workload, admitted only by the
    /// `--qualify-jobs` composition, which supplies the authorized roots. Its
    /// progress total is set once the input is open.
    #[cfg(target_os = "linux")]
    StageFile {
        staging: Arc<crate::staging::Staging>,
        request: crate::staging::StageFile,
    },
    /// Archive qualification workload, admitted only when the composition
    /// also configured the codec.
    #[cfg(target_os = "linux")]
    Archive {
        staging: Arc<crate::staging::Staging>,
        codec: Arc<crate::codec::Codec>,
        request: crate::archive::ArchiveJob,
    },
    /// Watermark batch qualification workload, admitted only when the
    /// composition also configured the codec.
    #[cfg(target_os = "linux")]
    Watermark {
        staging: Arc<crate::staging::Staging>,
        codec: Arc<crate::codec::Codec>,
        request: crate::watermark::WatermarkJob,
    },
    /// A native recovery action of one project that may act on its storage,
    /// admitted only by a composition granted recovery, which supplies the
    /// database and the roots. Queued as its request; from its selection on a
    /// continuation (see "Handover" in the module documentation).
    #[cfg(target_os = "linux")]
    Recovery {
        composition: Arc<crate::recovery::job::Composition>,
        request: crate::recovery::job::Request,
    },
    /// A job executed as continuation steps on the fixed workers (see the
    /// module documentation), starting with [`Completion::Started`].
    Continuation(Box<dyn Continuation>),
    #[cfg(test)]
    Test(Box<dyn FnOnce(&Execution) -> Result<(), String> + Send>),
}

/// The exact authority a waiting continuation's next step acts under,
/// preserved across the wait. The engine adds the session and the job; a
/// generation and operation, where given, must be the job's own
/// ([`Authority`]) for a database write to be attempted for it, and the
/// generation must be the write owner's.
///
/// The generation and operation are shared: a continuation makes them once,
/// before anything it settles is issued, and hands the write owner a copy
/// with each request, which the owner compares at every attempt, so neither
/// allocates after an effect (AR-01).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    pub generation: Option<Arc<str>>,
    pub operation: Option<Arc<str>>,
    /// The domain's phase of the operation at this boundary.
    pub phase: &'static str,
    /// The item or group the next step acts on, if any.
    pub item: Option<u64>,
}

/// One resumable job, executed as bounded synchronous steps (see "Fixed
/// workers and continuations" in the module documentation). A step may run
/// existing synchronous helpers (filesystem, hashing, codec, transaction);
/// it never waits for a resource, an authority or the database inside
/// itself, but returns the wait ([`Next::Await`]) with the owned state its
/// next step needs. It holds no borrowed transaction, scoped directory
/// reference or live grant across a wait.
pub trait Continuation: Send + 'static {
    /// The job kind it reports.
    fn kind(&self) -> &'static str;

    /// What its next step acts under.
    fn identity(&self) -> Identity;

    /// Executes the next step, given how the previous wait ended.
    fn resume(self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next;

    /// For a gated continuation: the specification capacity
    /// (`Resource::Specifications` bytes) it needs, from its selection, to
    /// receive a specification of `declared` and decode it without asking
    /// for more: the incoming buffer and everything its decoding and
    /// validation hold at once beside it. It must never decrease as either
    /// declared figure grows. The engine reserves it, with one unit, for a
    /// specification of [`GATE_SPECIFICATION_BYTES`] when it selects the job,
    /// makes it that of the actual declaration before the first step, and
    /// hands it over with the specification
    /// ([`Specification::reservation`]). By default the buffer alone: a
    /// decoder whose decoding needs more says so here.
    fn specification_claim(&self, declared: Declared) -> u64 {
        declared.bytes as u64
    }

    /// Whether, admitted gated, its job acts under exact operation authority
    /// instead of its project's grant (see "Exact operation authority" in
    /// the module documentation): it is selected without the grant and
    /// acquires the claims of its footprint with its execution capacity
    /// ([`Wait::Authorize`]) before it accesses anything of its project.
    /// Asked once, at admission. Declaring it gives no authority: until the
    /// job holds its footprint, the engine refuses it every physical call
    /// ([`Execution::issue`]) and every write claim
    /// ([`Execution::claim_write`]).
    fn phased(&self) -> bool {
        false
    }

    /// For a recovery action's job, whether this continuation still acts
    /// under the project grant the job was selected with: the first wait of
    /// one that does not gives the grant up (see "Handover" in the module
    /// documentation). Never asked of any other job.
    fn keeps_grant(&self) -> bool {
        false
    }

    /// The database write of a `Wait::Write`, attempted by the session's
    /// write owner inside one `Store::attempt` transaction, possibly more
    /// than once: an attempt that failed recoverably is attempted again later,
    /// and so must recognize its own committed effect from the records. It
    /// returns its typed decision, of which only the committed attempt's
    /// reaches the next step (`WriteOutcome::Committed`); it changes nothing
    /// of the continuation, so a rolled-back attempt leaves nothing behind.
    /// Only the typed statements of `Write` may be issued; nothing else (no
    /// filesystem, IPC or waiting) is done here.
    #[cfg(target_os = "linux")]
    fn write(&self, write: &Transaction<'_>) -> Result<Decision, PersistenceError> {
        let _ = write;
        Err(PersistenceError::Conflict(
            "this continuation has no database write".to_owned(),
        ))
    }

    /// Whether the write it waits for records the outcome of a physical call
    /// already issued, or withheld, which only this continuation holds until
    /// that write commits. The write owner treats it as every other write
    /// (SET-01): held and attempted again automatically through recoverable
    /// failures, handed back at once after a failure attempting again does
    /// not address or with invalid authority. Such a continuation then ends
    /// its job with a typed unresolved result carrying the actual outcome
    /// (`writer::Unrecorded`), never as a failed effect; the retirement
    /// report names one the drain ended (`writer::Abandoned::outcome`).
    #[cfg(target_os = "linux")]
    fn records_outcome(&self) -> bool {
        false
    }

    /// Whether the write it waits for may be attempted again after an
    /// attempt whose commit may have taken effect. By default it may: the
    /// write recognizes its own committed effect from the authoritative
    /// records (see [`Continuation::write`]), so the next attempt reconciles
    /// it. A write with no authoritative record of its own effect, whose
    /// repetition could apply it twice or overwrite a later change, answers
    /// `false`: the write owner then delivers it at once, uncertain
    /// (`writer::Disposition::Uncertain`), and never attempts it again,
    /// while every other request goes on. Asked of the request's current
    /// write, so one continuation may answer differently for each. A write
    /// that records a known physical outcome ([`Continuation::records_outcome`])
    /// keeps the default.
    #[cfg(target_os = "linux")]
    fn retries_uncertain(&self) -> bool {
        true
    }
}

/// What a continuation step established.
pub enum Next {
    /// The job's work is over; settles as a returned body does.
    Done(Result<(), String>),
    /// The job waits for `Wait`, then resumes with the continuation.
    Await(Box<dyn Continuation>, Wait),
}

/// What a continuation waits for between two steps. None holds a worker.
pub enum Wait {
    /// Nothing but its next turn: it resumes after the steps that became
    /// ready before it, so independent work re-enters scheduling at a safe
    /// boundary. Resumes with [`Completion::Resumed`].
    Yield,
    /// Capacity of every need at once, for `class`: resumes with the
    /// [`Reservation`] ([`Completion::Reserved`]), or at once with
    /// [`Completion::Unreservable`] if the class could never be given it.
    /// Nothing partial is held while it waits; a stop or the session's
    /// retirement ends the wait.
    Reserve {
        class: Class,
        needs: Vec<(Resource, Need)>,
    },
    /// A phased job's execution boundary (see "Exact operation authority"
    /// in the module documentation): ordinary capacity of every need at once
    /// together with the claims of `footprint`, granted in one transition,
    /// or neither. Resumes with the [`Reservation`]
    /// ([`Completion::Reserved`]), the footprint then held by the job until
    /// its last step has returned, or as [`Wait::Reserve`] ends otherwise.
    /// Nothing of either is held while it waits, and while its claims are
    /// not grantable it is no capacity waiter at all: it is not served, not
    /// aged and keeps nothing from other requests. Asked again with the
    /// footprint the job holds, it is an ordinary capacity wait under that
    /// authority; with another footprint while it holds one, or one of
    /// another project, it ends at once with [`Completion::Unauthorized`].
    /// A job that is not phased holds its project's grant, which covers
    /// every claim, so for it this is an ordinary [`Wait::Reserve`], unless
    /// the footprint names no project: a grant narrower than its project's
    /// (a category's own) covers nothing physical, so such a footprint's
    /// claims are granted, waited for and held exactly as a phased job's.
    Authorize {
        needs: Vec<(Resource, Need)>,
        footprint: Arc<dyn Footprint>,
    },
    /// A write claim another job's live read now excludes (EA-11, EA-14):
    /// planned write `index` of the footprint the job holds, or, with
    /// `footprint`, of that footprint, which a job holding none (a protected
    /// entry or a job acting under the operations it owns) holds from the
    /// grant on. Granted under the table lock exactly as
    /// [`Execution::claim_write`] decides a claim, in the transition that
    /// makes the job ready ([`Completion::Claimed`]); decided again as the
    /// job suspends, so a release between its refused claim and this wait is
    /// never missed. Nothing is reserved or held for it while it waits, and
    /// it waits holding no worker. A job holding its project's grant, or a
    /// footprint whose claimed write already covers the path, is ready at
    /// once. A claim that can never be granted as asked (no such planned
    /// write, another footprint held) ends it with
    /// [`Completion::Unauthorized`]. A stop or the session's retirement ends
    /// the wait of a job that is not protected; a protected job's, only the
    /// end of the drain, as for protected capacity.
    Claim {
        index: usize,
        footprint: Option<Arc<dyn Footprint>>,
    },
    /// The settlement of durable obligations of operation `operation` of
    /// `generation` that the job found its reads depend on (EA-13), as of
    /// the settlement epoch `observed` that the write owner reported with
    /// the records the job read ([`Execution::settlement_epoch`]). It ends
    /// with [`Completion::Settled`] once a write of that operation commits
    /// or its ownership ends after `observed` (at once if either already
    /// happened), and with [`Completion::Unowned`] at once where no job owns
    /// the operation, so nothing could settle it without a recovery being
    /// requested. Neither proves the obligation settled: the job reads the
    /// records again. The job holds no footprint, capacity, worker or
    /// transaction for it; a stop or the session's retirement ends it.
    Settle {
        generation: Arc<str>,
        operation: Arc<str>,
        observed: u64,
    },
    /// One database write attempt of the continuation ([`Continuation::write`])
    /// by the session's write owner, for `class`, under the request unit
    /// `reservation` holds (`Resource::DatabaseRequests`), which is given
    /// back with the completion ([`Completion::Written`]).
    #[cfg(target_os = "linux")]
    Write {
        class: WriteClass,
        reservation: Reservation,
    },
    /// One command to the session's authentication owner
    /// (`crate::authentication::owner`), under `reservation`, which the
    /// owner's own ledger reservation made from the command's declared sizes
    /// before its inputs were materialized (`Submitter::reserve`). The
    /// owner, independent of the workers, accepts it, drives it and delivers
    /// its typed answer ([`Completion::Authenticated`]), with the
    /// reservations of its result; the job holds no worker meanwhile.
    /// Neither a stop nor the retirement ends this wait: the owner answers
    /// every command it accepted, interrupted ones included.
    #[cfg(target_os = "linux")]
    Authenticate {
        command: crate::authentication::owner::Command,
        reservation: crate::authentication::owner::Admitted,
    },
    /// The settlement of a child the job entered ([`Execution::enter_child`])
    /// since it last joined, or at once when none is outstanding or one
    /// already settled: resumes with [`Completion::Joined`]. Holding no
    /// worker; nothing else ends it, neither a stop nor a retirement's
    /// drain, as the children are obligations already entered whose physical
    /// calls may still be under way (see "Coordination lifetime" in the
    /// module documentation).
    Join,
}

/// How the wait before a step ended.
#[derive(Debug)]
pub enum Completion {
    /// The job's first step.
    Started,
    /// The first step of a job admitted gated, once its client authorized
    /// execution with this complete specification ([`Engine::proceed`]) and
    /// the job has its project's grant (a phased job, none), which it did not
    /// hold while it waited for its client.
    Authorized(
        Specification,
    ),
    /// After [`Wait::Yield`].
    Resumed,
    Reserved(Reservation),
    /// The need could never be reserved; nothing was.
    Unreservable(Exhausted),
    /// The authority a [`Wait::Authorize`] asked for can never be granted as
    /// asked: another footprint while the job holds one (it would wait
    /// holding claims), or a footprint of another project. Nothing was
    /// reserved or claimed, and what the job held it still holds.
    Unauthorized,
    /// A stop ended a wait for capacity.
    Stopped,
    /// The session's retirement ended a wait for capacity.
    Retired,
    /// The write claim a [`Wait::Claim`] waited for is held from this
    /// transition on.
    Claimed,
    /// After [`Wait::Settle`]: a write of the operation committed, or its
    /// ownership ended, since the epoch observed. Authorizes nothing.
    Settled,
    /// After [`Wait::Settle`]: no job owns the operation, so nothing in the
    /// session settles it unless a recovery is requested.
    Unowned,
    #[cfg(target_os = "linux")]
    Written(Written),
    /// After [`Wait::Join`]: a child settled, or none is outstanding. What a
    /// child established is the domain's to deliver, not the engine's.
    Joined,
    /// After [`Wait::Authenticate`]: the authentication owner's typed answer,
    /// or its refusal before acceptance (with the command and reservation
    /// handed back).
    #[cfg(target_os = "linux")]
    Authenticated(Authenticated),
}

/// How a [`Wait::Authenticate`] ended.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub enum Authenticated {
    Answered(crate::authentication::owner::Answer),
    /// Not accepted: nothing of it was attempted.
    Refused {
        rejection: crate::authentication::owner::Rejection,
        // Handed back whole: dropping the refusal clears the command and
        // returns its reservation.
        #[cfg_attr(not(test), expect(dead_code, reason = "handed back to be dropped; only tests inspect it"))]
        command: crate::authentication::owner::Command,
        #[cfg_attr(not(test), expect(dead_code, reason = "handed back to be dropped; only tests inspect it"))]
        reservation: crate::authentication::owner::Admitted,
    },
}

/// A job's ownership of one operation that outlives the step that took it
/// ([`Ownership::into_authority`]): it lasts until it is dropped or, at the
/// latest, until the job settles, so a continuation keeps it across waits.
pub struct Authority {
    shared: Weak<Shared>,
    job: u64,
    key: (String, String),
}

impl Authority {
    pub fn generation(&self) -> &str {
        &self.key.0
    }

    pub fn operation(&self) -> &str {
        &self.key.1
    }

    pub fn covers(&self, generation: &str, operation: &str) -> bool {
        self.key.0 == generation && self.key.1 == operation
    }
}

impl Drop for Authority {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.upgrade() {
            let mut table = shared.lock();
            if table
                .operations
                .get(&self.key)
                .is_some_and(|owner| owner.job == self.job && owner.handoff.is_none())
            {
                table.operations.remove(&self.key);
                // A reader waiting for this operation's settlement reads the
                // records again (EA-13).
                table.settled(Some((&self.key.0, &self.key.1)));
                drop(table);
                shared.dispatch.notify_all();
            }
        }
    }
}

impl Work {
    pub fn kind(&self) -> &'static str {
        // Dereferenced so the match stays exhaustive where no variant exists.
        match *self {
            #[cfg(target_os = "linux")]
            Work::StageFile { .. } => "stage_file",
            #[cfg(target_os = "linux")]
            Work::Archive { .. } => "archive",
            #[cfg(target_os = "linux")]
            Work::Watermark { .. } => "watermark",
            #[cfg(target_os = "linux")]
            #[cfg(target_os = "linux")]
            Work::Recovery { .. } => "recovery",
            Work::Continuation(ref continuation) => continuation.kind(),
            #[cfg(test)]
            Work::Test(_) => "test",
        }
    }

    /// Whether the job executes as a continuation, started with a
    /// started-continuation unit.
    fn continues(&self) -> bool {
        match *self {
            Work::Continuation(_) => true,
            #[cfg(target_os = "linux")]
            Work::Recovery { .. } => true,
            _ => false,
        }
    }

    /// The work as a selected job executes it: a recovery action as the
    /// continuation that enters it.
    fn selected(self) -> Work {
        match self {
            #[cfg(target_os = "linux")]
            Work::Recovery { composition, request } => {
                Work::Continuation(crate::recovery::job::entering(composition, request))
            }
            work => work,
        }
    }

    /// Runs a synchronous body to its end.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(unused_variables))]
    fn run_body(self, execution: &Execution) -> Result<(), String> {
        match self {
            #[cfg(target_os = "linux")]
            Work::StageFile { staging, request } => {
                crate::staging::stage_file(&staging, &request, execution)
            }
            #[cfg(target_os = "linux")]
            Work::Archive {
                staging,
                codec,
                request,
            } => crate::archive::archive(&staging, &codec, &request, execution),
            #[cfg(target_os = "linux")]
            Work::Watermark {
                staging,
                codec,
                request,
            } => crate::watermark::watermark(&staging, &codec, &request, execution),
            // The engine steps a continuation itself (`execute`).
            #[cfg(target_os = "linux")]
            Work::Recovery { .. } => Err("a recovery action is not a synchronous body".to_owned()),
            Work::Continuation(_) => Err("a continuation is not a synchronous body".to_owned()),
            #[cfg(test)]
            Work::Test(body) => body(execution),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed(String),
    Cancelled,
}

impl JobState {
    pub fn name(&self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running => "running",
            JobState::Succeeded => "succeeded",
            JobState::Failed(_) => "failed",
            JobState::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub completed: u64,
    pub total: u64,
}

/// What a gated job's client declared at its gate: the bytes of the detailed
/// specification delivered there, and the most paths that specification may
/// affect. The count bounds the specification; it is not evidence of the
/// operation's actual footprint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Declared {
    pub bytes: usize,
    pub paths: usize,
}

/// The complete specification of a gated job, handed to its body once the
/// gate has authorized execution. The body refuses one that affects more
/// paths than `declared.paths` before anything consequential.
#[derive(Debug)]
pub struct Specification {
    pub declared: Declared,
    pub bytes: Vec<u8>,
    /// What a gated continuation job's specification holds of
    /// `Resource::Specifications`: one unit and its claim for the declared
    /// specification ([`Continuation::specification_claim`]), reserved since
    /// the job's selection, which its continuation keeps for as long as it
    /// retains the specification or what it decodes from it. `None` for a
    /// synchronous body's, which its execution slot bounds instead.
    pub reservation: Option<Reservation>,
    /// How the page that authorized execution was admitted (NAA-WP5-C).
    pub admission: SpecificationAuthority,
}

/// Equal content; what capacity holds it is not compared.
impl PartialEq for Specification {
    fn eq(&self, other: &Specification) -> bool {
        self.declared == other.declared && self.bytes == other.bytes && self.admission == other.admission
    }
}

/// What binds a keyed creation's specification to its request's own
/// authority (`crate::authentication::admission`): fixed-size, never a
/// claim of the client's.
#[cfg(target_os = "linux")]
pub type CreationBinding = crate::authentication::admission::CreationBinding;
#[cfg(not(target_os = "linux"))]
pub type CreationBinding = ();

/// The owner of the Pages the authorizing request deleted, as its authority
/// derived it.
#[cfg(target_os = "linux")]
pub type DeletedPagesOwner = crate::authentication::security::PageUndoOwnerKey;
#[cfg(not(target_os = "linux"))]
pub type DeletedPagesOwner = ();

/// What the authorizing request's own authority says of a specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bound {
    Nothing,
    /// It is a keyed creation, exactly this one.
    Creation(CreationBinding),
    /// Whose deleted Pages it may be about.
    DeletedPages(DeletedPagesOwner),
}

/// How a gated job's specification was accepted (NAA-WP5-C). The page that
/// authorizes execution is the specification's actual acceptance, so its
/// request's own authority is admitted there, not at the job's submission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpecificationAuthority {
    /// The session's composition has no authentication owner, so no
    /// request-bound authority exists (the dormant compositions).
    #[default]
    Unbound,
    /// Under the authorizing request's own admitted authority.
    Authorized(Bound),
}

impl Eq for Specification {}

/// The gate of a gated job.
enum Gate {
    /// Not yet selected for execution.
    Pending,
    /// Selected and waiting for the client to proceed.
    Waiting {
        token: String,
        /// Set once by the first page the gate accepts, and never replaced.
        declared: Option<Declared>,
        /// Unallocated until a page carries bytes; then reserved exactly
        /// for the declared size (see [`Engine::proceed`]).
        received: Vec<u8>,
    },
    /// Execution authorized; the execution thread has yet to take the
    /// specification, or a continuation waits with it for what it starts with
    /// ([`Job::starting`]).
    Authorized(Specification),
    Passed,
    /// A stop ended the wait before execution; the gate never opens again.
    Closed,
    /// The running body waits for its client to attempt the registration of
    /// a round. Once presented, the attempt may already be under way, so a
    /// stop does not end the wait; only the report or the session's
    /// retirement does. `gated` restores `Passed` once the wait ends.
    Registering {
        token: String,
        registration: Registration,
        gated: bool,
    },
    /// The client reported its attempt; the body has yet to take it.
    Attempted { attempt: Attempt, gated: bool },
}

/// The authority of one registration round, exactly as the client's
/// registration transaction verifies it, presented at a job's gate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    pub operation_id: String,
    pub generation: String,
    pub round: u32,
    pub permit_token: String,
}

/// How the client reports its registration attempt ended. Never authority
/// for what it established: a lost commit is reported as anything at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attempt {
    /// The transaction returned: committed now or replayed.
    Committed,
    /// The registration was definitively refused.
    Refused,
    /// The attempt failed for a reason unrelated to the request; it may be
    /// requested again.
    Failed,
}

/// How a registration wait ended ([`Execution::await_registration`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistrationWait {
    /// A stop was accepted before the round was presented, so the client
    /// cannot have attempted it.
    Withheld,
    Reported(Attempt),
    /// The session ended with the attempt unreported.
    Retired,
}

/// What a snapshot reports of a gate, bounded whatever the specification's
/// size. Nothing is reported while the job is queued.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateView {
    Waiting {
        token: String,
        /// `None` until the client declares the specification.
        declared: Option<Declared>,
        received: usize,
    },
    Authorized,
    Closed,
    /// The running body waits for the registration of `registration`.
    Registration {
        token: String,
        registration: Registration,
    },
    /// The client's report awaits the body.
    Attempted,
}

impl Gate {
    fn view(&self) -> Option<GateView> {
        match self {
            Gate::Pending => None,
            Gate::Registering {
                token,
                registration,
                ..
            } => Some(GateView::Registration {
                token: token.clone(),
                registration: registration.clone(),
            }),
            Gate::Attempted { .. } => Some(GateView::Attempted),
            Gate::Waiting {
                token,
                declared,
                received,
            } => Some(GateView::Waiting {
                token: token.clone(),
                declared: *declared,
                received: received.len(),
            }),
            Gate::Authorized(_) | Gate::Passed => Some(GateView::Authorized),
            Gate::Closed => Some(GateView::Closed),
        }
    }
}

/// Why [`Engine::proceed`] refused a page, or [`Engine::registered`] a
/// report. A refused request changes nothing.
#[derive(Debug, PartialEq, Eq)]
pub enum ProceedError {
    Unknown(UnknownJob),
    /// The job is not waiting at an open gate: it was never gated, is still
    /// queued, already proceeded, or a stop closed its gate; for a report,
    /// it is not waiting for a registration.
    NotWaiting,
    /// The token is not the one of this job's gate, or a report names
    /// another operation or round than the one awaited.
    Mismatch,
    /// A page declared the specification again; the first declaration
    /// stands.
    AlreadyDeclared,
    /// A page carried bytes, or did not authorize, before the specification
    /// was declared.
    Undeclared,
    /// The declaration exceeds the limits.
    Exceeds(&'static str),
    /// The page does not start where the received specification ends.
    OutOfOrder { received: usize },
    /// The page would exceed the declared specification.
    TooLarge { declared: usize },
    /// Proceeding requires the complete declared specification.
    Incomplete { received: usize, declared: usize },
    /// The storage for the declared specification could not be allocated.
    Unavailable { declared: usize },
    /// A keyed creation's binding (NAA-WP5-C-C1, F04) authorizes only the
    /// specification of a job that takes keyed creations (a category
    /// catalogue job or a catalogue change): never another continuation,
    /// synchronous body or legacy job.
    CreationMisplaced,
}

/// Why [`Engine::abandon`] refused. A refusal changes nothing.
#[derive(Debug, PartialEq, Eq)]
pub enum AbandonRefused {
    Unknown(UnknownJob),
    /// The job has no execution gate: its admission accepted its work.
    Ungated,
    /// Its execution was accepted at its gate; only its settlement ends it.
    Accepted,
}

/// The result a body retained, shared with every snapshot that reports it.
/// It is never changed once retained.
#[derive(Clone)]
pub struct Retained(pub Arc<dyn Any + Send + Sync>);

impl fmt::Debug for Retained {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Retained(..)")
    }
}

impl PartialEq for Retained {
    fn eq(&self, other: &Retained) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Retained {}

/// The identity of a job's owned result ([`Engine::submit_result_bearing`]):
/// the worker session's nonce (`Table::nonce`) and the job's identifier,
/// which the session never issues twice. A job owns at most one result, made
/// at its admission and sealed once, so no result sequence is needed. An
/// identity names a result; it authorizes no physical or registration effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResultId {
    pub session: u64,
    pub job: u64,
}

/// How an owned result left the table's ownership: acknowledged by its
/// delivery owner as consumed, or surrendered unconsumed by an authorized
/// decision. The end of the worker session is neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Released {
    Acknowledged,
    Surrendered,
}

/// Where a job's owned result is ([`Engine::result_status`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedView {
    /// The job is not terminal yet: no result is visible.
    Pending,
    /// Sealed, immutable and held until its release.
    Available,
    Released(Released),
}

/// What [`Engine::release_passing`] did with the owned result of the job
/// whose hold it released.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Passing {
    /// The job is not terminal, or bears no sealed, unreleased result: the
    /// hold ended as [`Engine::release`] ends it.
    NoResult,
    /// The result was passed on, then the hold ended.
    Passed,
    /// The result could not be passed on: nothing changed.
    Kept,
}

/// Why a request about an owned result was refused. A refusal changes
/// nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultRefused {
    /// No record of the job: never admitted, or released and since pruned.
    /// Establishes nothing about whether it was consumed.
    Unknown,
    /// The identity names another worker session.
    WrongSession,
    /// The identity names another job, or the job bears no owned result.
    Mismatch,
    /// The job is not terminal: its result is not sealed yet.
    Pending,
    /// Already released, as recorded with the job.
    Released(Released),
    /// Its one reader is still outstanding ([`ResultReader`]).
    Reading,
}

/// What a report publication established ([`Engine::publish_report`]).
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub(crate) enum Published {
    /// Published now, once.
    Published(crate::reports::ReportSummary),
    /// Published by an earlier request of this session: exact replay.
    Replayed(crate::reports::ReportSummary),
}

/// Why a report was not published. Nothing changed: an unpublished report's
/// ownership stays with its result.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub(crate) enum PublishRefused {
    /// The result itself refused the request.
    Result(ResultRefused),
    /// The job reserved no report: it ended before its physical
    /// authorization, and its terminal state is its whole outcome.
    Absent,
    /// A report of the result is already in the store.
    Exists,
    /// Internal: the built report exceeded its reservation.
    Exceeded(crate::reports::ReportShare, String),
    /// The report could not be built or stored.
    Failed(String),
}

/// Why [`Execution::install`] installed nothing; what was offered is handed
/// back unchanged, to be dropped by its caller outside the table lock.
pub struct Uninstalled {
    pub why: NotInstalled,
    #[cfg_attr(not(test), expect(dead_code, reason = "handed back only to be dropped by its caller"))]
    pub payload: Box<dyn Any + Send + Sync>,
    #[cfg_attr(not(test), expect(dead_code, reason = "handed back only to be dropped by its caller"))]
    pub coverage: Reservation,
}

impl fmt::Debug for Uninstalled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Uninstalled").field("why", &self.why).finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotInstalled {
    /// The job was not admitted as result-bearing.
    NotOwned,
    /// The job is not running: a terminal result is never replaced.
    NotRunning,
    /// A result is already installed: it is immutable.
    Installed,
    /// The coverage is protected capacity, which a retained result never
    /// holds (D3-R1), or capacity of another engine.
    Coverage,
}

/// The engine's result slots ([`Limits::result_slots`]): how many are
/// taken. Taken only under the table lock, so the bound holds; given back
/// by a [`Slot`] wherever its result's last holder drops it, with no lock.
struct ResultSlots {
    taken: std::sync::atomic::AtomicUsize,
}

impl ResultSlots {
    /// One slot of `limit`, or `None` while all are taken.
    fn take(slots: &Arc<ResultSlots>, limit: usize) -> Option<Slot> {
        slots
            .taken
            .try_update(Ordering::AcqRel, Ordering::Acquire, |taken| (taken < limit).then_some(taken + 1))
            .ok()?;
        Some(Slot(Arc::clone(slots)))
    }

    #[cfg(test)]
    fn taken(&self) -> usize {
        self.taken.load(Ordering::Acquire)
    }
}

/// One taken result slot, given back when dropped.
struct Slot(Arc<ResultSlots>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.taken.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The storage of one owned result, made with the job's record at its
/// admission so that nothing is allocated to seal it, and shared with its
/// reader once sealed. Its slot is its last field, so it is given back only
/// after the sealed result, its payload and its coverage are dropped; its
/// last holder also frees the cell itself before that ([`discard`]).
struct ResultCell {
    sealed: std::sync::OnceLock<Sealed>,
    /// Set once, at admission, before the cell is shared; held for its
    /// release, after the result it bounds.
    slot: Option<Slot>,
}

/// Drops a holder's share of a result's cell. The last holder takes the
/// cell out of its shared allocation, which is freed first, then drops the
/// sealed result (its payload, then its coverage) and finally its slot, so
/// a slot is given back only once nothing of its result is left.
fn discard(cell: Option<Arc<ResultCell>>) {
    if let Some(cell) = cell.and_then(Arc::into_inner) {
        drop(cell);
    }
}

/// A sealed result: immutable once set. Fields drop in declaration order,
/// so the payload's storage is freed before the reservation covering it.
struct Sealed {
    /// The job's terminal state; a failure's text in storage made at
    /// admission.
    state: JobState,
    payload: Option<Box<dyn Any + Send + Sync>>,
    #[expect(dead_code, reason = "held for its release, after the payload it covers")]
    coverage: Option<Reservation>,
}

/// A job's owned result in its table record (see "Owned results" in the
/// module documentation).
struct Owned {
    id: ResultId,
    /// The table's ownership of the result; `None` once released.
    cell: Option<Arc<ResultCell>>,
    /// Storage of exactly [`MAX_FAILURE_BYTES`] for the record's compact
    /// failure text, made at admission, used or freed when sealed.
    record_text: Option<String>,
    /// The same for the sealed state's failure text.
    sealed_text: Option<String>,
    /// Set once its producer established, before its physical
    /// authorization, that the result will be installed
    /// ([`Execution::authorize_result`]): from then on a refused
    /// installation is a broken invariant.
    authorized: bool,
    /// What the job's last step installed, until the job is terminal.
    installed: Option<(Box<dyn Any + Send + Sync>, Reservation)>,
    /// Whether its one reader is outstanding.
    reading: bool,
    released: Option<Released>,
    /// The job's report ownership (EA-15): its original facts and the report
    /// bytes reserved before its physical authorization
    /// ([`Execution::reserve_report`]), until its report is published
    /// ([`Engine::publish_report`]) or the result released.
    #[cfg(target_os = "linux")]
    report: Option<Box<crate::reports::ReportShare>>,
    /// Whether its report was published to the session's store.
    published: bool,
}

impl Owned {
    /// Whether the table still holds the result, so its record must stay.
    fn retains(&self) -> bool {
        self.released.is_none()
    }

    fn view(&self, terminal: bool) -> OwnedView {
        match self.released {
            Some(released) => OwnedView::Released(released),
            None if terminal => OwnedView::Available,
            None => OwnedView::Pending,
        }
    }

    /// Seals the result with the job's terminal `state`, under the table
    /// lock, allocating nothing: what the last step installed, if anything,
    /// moves into the cell made at admission, and a failure's compact text
    /// is copied into the two texts made at admission, the record's own
    /// replacing whatever storage the failure arrived in, so the record
    /// holds exactly its allowance ([`RESULT_OWNER_BYTES`]) however long it
    /// is retained. A job that installed nothing has its pre-effect outcome:
    /// its terminal state alone. Unused texts are freed.
    fn seal(&mut self, state: &mut JobState) {
        let (record_text, sealed_text) = (self.record_text.take(), self.sealed_text.take());
        let Some(cell) = self.cell.as_ref() else {
            return;
        };
        let sealed_state = match state {
            JobState::Failed(message) => {
                let sealed = copied(sealed_text, message);
                *message = copied(record_text, message);
                JobState::Failed(sealed)
            }
            other => other.clone(),
        };
        let (payload, coverage) = match self.installed.take() {
            Some((payload, coverage)) => (Some(payload), Some(coverage)),
            None => (None, None),
        };
        let sealed = Sealed {
            state: sealed_state,
            payload,
            coverage,
        };
        if cell.sealed.set(sealed).is_err() {
            fail_stop("an owned result was sealed twice");
        }
    }
}

/// `message` written into `spare`, storage made for it at admission, within
/// its capacity (a compact failure is already within [`MAX_FAILURE_BYTES`]),
/// cut at a character boundary.
fn copied(spare: Option<String>, message: &str) -> String {
    let mut text = spare.unwrap_or_default();
    text.clear();
    let mut end = message.len().min(text.capacity());
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    text.push_str(&message[..end]);
    text
}

/// The one reader of a sealed owned result ([`Engine::read_result`]): shared
/// ownership of the immutable result, never a copy. While it is held no
/// other reader is granted; its release may still acknowledge or surrender
/// the result, after which it keeps reading what it holds, and the last
/// holder frees the result's storage before its reservations. Holds no
/// table lock: dropping it marks the reader gone under the lock and frees
/// the result after unlocking.
pub struct ResultReader {
    id: ResultId,
    cell: Option<Arc<ResultCell>>,
    shared: Weak<Shared>,
}

impl ResultReader {
    pub fn id(&self) -> ResultId {
        self.id
    }

    fn sealed(&self) -> &Sealed {
        match self.cell.as_ref().and_then(|cell| cell.sealed.get()) {
            Some(sealed) => sealed,
            None => fail_stop("a reader holds an unsealed result"),
        }
    }

    /// The job's terminal state.
    pub fn state(&self) -> &JobState {
        &self.sealed().state
    }

    /// What the job's last step installed; `None` for a pre-effect outcome,
    /// which is its terminal state alone.
    pub fn payload(&self) -> Option<&(dyn Any + Send + Sync)> {
        self.sealed().payload.as_deref()
    }
}

impl fmt::Debug for ResultReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResultReader").field("id", &self.id).finish_non_exhaustive()
    }
}

impl Drop for ResultReader {
    fn drop(&mut self) {
        let cell = self.cell.take();
        if let Some(shared) = self.shared.upgrade() {
            let mut table = shared.lock();
            if let Some(owned) = table.jobs.get_mut(&self.id.job).and_then(|job| job.owned.as_mut()) {
                owned.reading = false;
            }
        }
        // Possibly the last holder: freed with no lock held, its slot last.
        discard(cell);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub id: u64,
    pub kind: &'static str,
    pub project: String,
    pub state: JobState,
    /// Set once a stop was accepted while running; the job still holds its
    /// grants until its body returns.
    pub stop_requested: bool,
    pub progress: Progress,
    /// What the body retained, reported only once the job is terminal.
    pub result: Option<Retained>,
    /// The gate of a gated job, once selected.
    pub gate: Option<GateView>,
    /// The database write its continuation waits for, if any.
    pub write: Option<WriteView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Open,
    /// No new admissions; accepted jobs still run.
    Draining,
    /// No new admissions; queued jobs were cancelled and running jobs asked
    /// to stop.
    Stopping,
}

impl Admission {
    pub fn name(self) -> &'static str {
        match self {
            Admission::Open => "open",
            Admission::Draining => "draining",
            Admission::Stopping => "stopping",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summary {
    pub admission: Admission,
    pub queued: usize,
    pub running: usize,
    /// Running jobs with an accepted stop request.
    pub stopping: usize,
    pub retained: usize,
    /// Codec units held (`Resource::Codecs`): codec runs under way or about
    /// to start, whichever kind of job holds them.
    pub codec: usize,
    /// Physical calls issued and not yet returned ([`Execution::issue`]).
    pub issuing: usize,
    /// Running jobs whose continuation waits for the write owner.
    pub writing: usize,
    /// Once retirement began: the time left until its deadline.
    pub retiring: Option<Duration>,
}

impl Summary {
    /// True only when no job is queued and no body is still executing.
    pub fn settled(&self) -> bool {
        self.queued == 0 && self.running == 0
    }
}

/// What a retirement established ([`Engine::join_by`]). Each part says only
/// what was verified: a worker or write owner that did not end by the
/// deadline is reported, never assumed stopped.
#[derive(Debug)]
pub struct Retired {
    pub summary: Summary,
    /// Every execution thread ended and was joined.
    pub workers_joined: bool,
    /// The write owner, if the session had one, ended and was joined.
    pub writer_joined: bool,
    /// Jobs still running when the deadline passed.
    pub unfinished: Vec<Unfinished>,
    /// Write requests the write owner ended unsettled at its drain deadline.
    #[cfg(target_os = "linux")]
    pub abandoned: Vec<writer::Abandoned>,
    /// The authentication owner's retirement, if the session had one.
    #[cfg(target_os = "linux")]
    pub authentication: Option<AuthenticationRetired>,
}

/// How the session's authentication owner retired: released only once its
/// authority settled completely and released the installation; otherwise
/// it retains custody, says what is outstanding, and the owner's custody
/// handle, which the session never held, still settles it.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug)]
pub struct AuthenticationRetired {
    pub released: bool,
    #[cfg_attr(not(test), expect(dead_code, reason = "the connected composition reports custody through the execution root"))]
    pub custody: crate::authentication::owner::Custody,
    #[cfg_attr(not(test), expect(dead_code, reason = "the connected composition reports custody through the execution root"))]
    pub report: Option<crate::authentication::service::Settlement>,
}

impl Retired {
    /// No job is queued or running and every worker was joined.
    pub fn settled(&self) -> bool {
        self.summary.settled() && self.workers_joined
    }

    /// Settled, the write owner joined, any authentication authority
    /// released, and nothing either held was ended unsettled: no known
    /// outcome was left unrecorded by this session.
    pub fn complete(&self) -> bool {
        #[cfg(target_os = "linux")]
        let abandoned = self.abandoned.is_empty() && self.authentication.is_none_or(|retired| retired.released);
        #[cfg(not(target_os = "linux"))]
        let abandoned = true;
        self.settled() && self.writer_joined && abandoned
    }
}

/// A job still running when a retirement's deadline passed, as the table
/// knew it: what it may still have under way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unfinished {
    pub id: u64,
    pub kind: &'static str,
    pub project: String,
    /// Physical calls it issued that had not returned.
    pub issuing: usize,
    pub write: Option<WriteView>,
    /// The operations it owned.
    pub operations: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AdmissionError {
    Invalid(&'static str),
    /// The submission number is not above the last admitted one. No job is
    /// named: a repeated number does not show that the request is the same.
    Duplicate,
    CapacityReached,
    Closed,
    /// A managed Restore excludes new work ([`Exclusion`]).
    Excluded,
    /// Another job under the same grant is queued or running
    /// ([`Engine::submit_gated_alone`]).
    Occupied,
}

/// How a job is admitted.
#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    gated: bool,
    /// Bearing an owned result.
    owned: bool,
    /// A phased continuation without a gate ([`Engine::submit_issuance`]).
    ungated_phased: bool,
    /// Only while no other job is queued or running under its grant.
    alone: bool,
}

/// A managed Restore's exclusion of new work (`crate::restore`). It is held
/// in the job table, so it is established, together with its conflict
/// predicate, and observed by every admission under the same lock: no job
/// can be admitted between the Restore confirming that it is alone and
/// excluding everything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exclusion {
    None,
    /// The application database is being replaced, or its replacement could
    /// not be confirmed: nothing is admitted.
    Replacing,
    /// The replacement (or the recovered original) is served but its client
    /// has not settled its adoption: only jobs of this kind are admitted,
    /// and each refuses at its start anything but that settlement.
    Adopting(&'static str),
}

/// Why a background job was not entered ([`Engine::enter_background`]).
/// Nothing was reserved or recorded, and nothing waits.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackgroundRefused {
    /// Admission has ended or a managed Restore excludes new work.
    Closed,
    /// Job `job` runs under the project's grant.
    Occupied { job: u64 },
    /// No started-continuation unit is free for an entry now.
    Capacity,
}

/// The job ID was never issued in this session, or its terminal record is
/// no longer retained (`expired`).
#[derive(Debug, PartialEq, Eq)]
pub struct UnknownJob {
    pub expired: bool,
}

/// Why an operation's ownership was not granted. Nothing waits for it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum OwnershipRefused {
    /// Job `job` owns the operation: its body is running, or, with
    /// `request`, its held record carries that outstanding request.
    Held { job: u64, request: Option<String> },
    /// The session has retired: no ownership is granted any more.
    Retired,
}

/// The authority of one job over one durable operation, until it is dropped
/// (see the module documentation). Only [`Execution::own`] and
/// [`Execution::take_over`] grant one.
pub struct Ownership<'e> {
    /// `None` only for the test-only [`Unsupervised`] grant.
    shared: Option<&'e Shared>,
    job: u64,
    key: (String, String),
    handed_off: bool,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Ownership<'_> {
    pub fn generation(&self) -> &str {
        &self.key.0
    }

    pub fn operation(&self) -> &str {
        &self.key.1
    }

    /// Whether this is the authority over the operation `operation` of
    /// `generation`.
    pub fn covers(&self, generation: &str, operation: &str) -> bool {
        self.key.0 == generation && self.key.1 == operation
    }

    /// Whether `execution` is the job this authority belongs to.
    pub fn belongs_to(&self, execution: &Execution<'_>) -> bool {
        self.shared
            .is_some_and(|shared| std::ptr::eq(shared, execution.shared) && self.job == execution.id)
    }

    /// The database settlement waits of the job this authority belongs to.
    pub fn settler(&self) -> Settler {
        Settler {
            shared: self.shared.and_then(|shared| shared.this.upgrade()),
        }
    }

    /// Keeps this authority beyond the step that took it, for a
    /// continuation to hold across its waits ([`Authority`]).
    pub fn into_authority(mut self) -> Authority {
        // Dropping `self` must not release what the authority now holds.
        self.handed_off = true;
        Authority {
            shared: self.shared.map_or_else(Weak::new, |shared| shared.this.clone()),
            job: self.job,
            key: self.key.clone(),
        }
    }
}

impl Drop for Ownership<'_> {
    fn drop(&mut self) {
        if self.handed_off {
            return;
        }
        if let Some(shared) = self.shared {
            let mut table = shared.lock();
            if table
                .operations
                .get(&self.key)
                .is_some_and(|owner| owner.job == self.job && owner.handoff.is_none())
            {
                table.operations.remove(&self.key);
                // A reader waiting for this operation's settlement reads the
                // records again (EA-13).
                table.settled(Some((&self.key.0, &self.key.1)));
                drop(table);
                shared.dispatch.notify_all();
            }
        }
    }
}

/// What grants operation ownership: a running job ([`Execution`]).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub trait Owners {
    fn own(&self, generation: &str, operation: &str) -> Result<Ownership<'_>, OwnershipRefused>;
}

impl Owners for Execution<'_> {
    fn own(&self, generation: &str, operation: &str) -> Result<Ownership<'_>, OwnershipRefused> {
        Execution::own(self, generation, operation)
    }
}

/// Grants every ownership without an engine, for tests of the durable and
/// recovery layers that run outside a job.
#[cfg(test)]
pub struct Unsupervised;

#[cfg(test)]
impl Owners for Unsupervised {
    fn own(&self, generation: &str, operation: &str) -> Result<Ownership<'_>, OwnershipRefused> {
        Ok(Ownership {
            shared: None,
            job: 0,
            key: (generation.to_owned(), operation.to_owned()),
            handed_off: false,
        })
    }
}

/// The first pause of a settlement wait before it attempts again; each
/// further pause doubles, up to [`SETTLEMENT_PAUSE_MAX`]. Every attempt may
/// also wait out the database connection's own busy timeout, parked.
const SETTLEMENT_PAUSE_FIRST: Duration = Duration::from_millis(50);
const SETTLEMENT_PAUSE_MAX: Duration = Duration::from_secs(1);

/// What one settlement attempt established ([`Settler::settle`]).
pub enum Retry<T> {
    /// The attempt settled, successfully or definitively not: nothing is
    /// attempted again.
    Done(T),
    /// The database could not take the attempt yet; it may be attempted
    /// again unchanged.
    Again,
}

/// The database settlement waits of one job, given by its ownership of the
/// operation it settles ([`Ownership::settler`]).
#[derive(Clone)]
pub struct Settler {
    /// `None` only for the test-only [`Unsupervised`] grant, which has no
    /// engine and so no execution slot to give up.
    shared: Option<Arc<Shared>>,
}

impl Settler {
    /// Attempts a replay-safe, database-only step again until it settles,
    /// once its first attempt found the database unable to take it. The body
    /// is parked for the whole wait: its execution slot serves other work,
    /// while it keeps its project grant and the operations it owns, so no
    /// other job can act on them and its known outcome stays with it. Between
    /// attempts it pauses, up to [`SETTLEMENT_PAUSE_MAX`]; neither a stop nor
    /// any number of attempts ends the wait, since an attempt that has not
    /// settled establishes nothing about the outcome it records. Retirement
    /// does not end it either: it goes on attempting, at its own pace, until
    /// the drain of the retirement ends, and only then returns `None`, after
    /// a last attempt, so the end of the session is bounded and what was not
    /// recorded is left to recovery from the durable records. A body resumes
    /// only once it has a free execution slot again.
    pub fn settle<T>(&self, mut attempt: impl FnMut() -> Retry<T>) -> Option<T> {
        let mut pause = SETTLEMENT_PAUSE_FIRST;
        let Some(shared) = &self.shared else {
            loop {
                thread::sleep(pause);
                if let Retry::Done(value) = attempt() {
                    return Some(value);
                }
                pause = (pause * 2).min(SETTLEMENT_PAUSE_MAX);
            }
        };
        let mut parked = Parked::new(shared);
        loop {
            let drained = parked.pause(pause);
            match attempt() {
                Retry::Done(value) => {
                    parked.resume();
                    return Some(value);
                }
                Retry::Again if drained => return None,
                Retry::Again => pause = (pause * 2).min(SETTLEMENT_PAUSE_MAX),
            }
        }
    }
}

/// A body parked by [`Settler::settle`]: dropping it before it resumed, as
/// an unwinding panic or a retirement does, gives the parked count back
/// without taking a slot.
struct Parked<'s> {
    shared: &'s Shared,
    /// Whether the body actually gave up its slot.
    parked: bool,
}

impl<'s> Parked<'s> {
    fn new(shared: &'s Shared) -> Parked<'s> {
        let mut table = shared.lock();
        let parked = shared.park(&mut table);
        Parked { shared, parked }
    }

    /// Pauses for up to `pause`, never past the drain of a retirement in
    /// progress; returns whether that drain has ended.
    fn pause(&self, pause: Duration) -> bool {
        let table = self.shared.lock();
        let now = Instant::now();
        if table.drained(now) {
            return true;
        }
        let pause = table
            .retirement
            .map_or(pause, |retirement| pause.min(retirement.drain - now));
        let (table, _) = unpoisoned(self.shared.gate.wait_timeout(table, pause));
        table.drained(Instant::now())
    }

    fn resume(&mut self) {
        if std::mem::take(&mut self.parked) {
            drop(self.shared.resume(self.shared.lock()));
        }
    }
}

impl Drop for Parked<'_> {
    fn drop(&mut self) {
        if std::mem::take(&mut self.parked) {
            let mut table = self.shared.lock();
            table.parked -= 1;
            drop(table);
            self.shared.dispatch.notify_all();
        }
    }
}

struct Job {
    kind: &'static str,
    project: String,
    state: JobState,
    progress: Progress,
    /// Present only while queued; the claiming execution thread takes it.
    work: Option<Work>,
    stop: Arc<AtomicBool>,
    settled_at: Option<Instant>,
    /// A synchronous body's wait for a codec unit ([`Execution::codec_grant`]).
    codec: CodecWait,
    /// A gated continuation job's specification capacity
    /// (`Resource::Specifications`) from its selection until its
    /// authorization hands it to the first step with the specification.
    specification: Option<Reservation>,
    result: Option<Retained>,
    /// Exempt from pruning; set only by `Execution::retain_held` and
    /// `Execution::retain_request`.
    held: bool,
    /// The owned result of a result-bearing job, from its admission
    /// ([`Engine::submit_result_bearing`]); its record is exempt from
    /// pruning until the result is released.
    owned: Option<Owned>,
    /// Present only for a gated job.
    gate: Option<Gate>,
    /// Set once the job's body declared its work completed
    /// ([`Execution::complete`]).
    completed: bool,
    /// Whether the job executes as a continuation.
    continuation: bool,
    /// A running continuation job's continuation while it holds no worker.
    step: Option<Suspension>,
    /// A running continuation job's started-continuation unit
    /// (`Resource::Continuations`), from its claim until it settles.
    unit: Option<Reservation>,
    /// When the job's next step became ready to execute ([`Table::claim`]):
    /// its admission while queued, the end of its continuation's last wait
    /// while ready.
    ready_at: u64,
    /// What is known of the database write the job's continuation waits
    /// for, while the write owner holds it.
    write: Option<WriteView>,
    /// Physical calls of the job issued and not yet returned
    /// ([`Execution::issue`]).
    issuing: usize,
    /// Whether the job holds its project's grant while it runs: every
    /// admitted job does, one that hands over only until then (`handover`), a
    /// gated continuation only from its first step on ([`Table::start`]); a
    /// protected entry ([`Execution::enter_protected`]) and a phased job
    /// never do.
    grant: bool,
    /// Whether it acts under exact operation authority instead of the grant
    /// ([`Continuation::phased`]).
    phased: bool,
    /// Set while it waits for authority and a newer request, or a write
    /// claimed meanwhile, has kept it waiting: it is not passed again (see
    /// "Bounded progression" in the module documentation).
    passed: bool,
    /// The footprint whose claims a phased job holds (see "Exact operation
    /// authority" in the module documentation), from the transition that
    /// grants it ([`Wait::Authorize`]) until its last step has returned.
    /// A job that is not phased holds one only from a granted
    /// [`Wait::Claim`] until it gives it up ([`Execution::release_claim`]).
    footprint: Option<Arc<dyn Footprint>>,
    /// A footprint the engine took from the job under the table lock (an
    /// ended wait's, one given up), kept here so that the worker resuming
    /// the job drops it after unlocking: it may be the last owner of a large
    /// specification.
    released: Option<Arc<dyn Footprint>>,
    /// A recovery action ([`Work::Recovery`]) until it gives up its project's
    /// grant ([`Continuation::keeps_grant`]).
    handover: bool,
    /// The job that entered this one as its child
    /// ([`Execution::enter_child`]), which its settlement resumes.
    parent: Option<u64>,
    /// Children entered and not settled yet.
    children: usize,
    /// Children settled since the job last waited for them ([`Wait::Join`]).
    joined: usize,
    /// The state its body's end settles it with, kept while children it
    /// entered are still running (see "Coordination lifetime" in the module
    /// documentation): the job stays `running` until the last one settles.
    pending: Option<JobState>,
}

/// What a running continuation job's pending database write is known to be
/// (WP2-R1 F7): engine state, never what the database holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteView {
    /// Accepted by the session's write owner and not attempted yet.
    Accepted,
    /// Held after a recoverable failure of class `reason`, or the first
    /// `SQLITE_LOCKED` of the request, and attempted again automatically
    /// after a pause; `reopening` when its failure closed the owner's store
    /// to be opened again first, and `uncertain` once an attempt's commit
    /// may already have taken effect. A write that will never be attempted
    /// again is not waiting: its continuation has it back.
    Deferred {
        reason: &'static str,
        uncertain: bool,
        reopening: bool,
    },
}

/// Where a running continuation job's continuation is while no worker
/// executes it.
enum Suspension {
    /// Ready for a worker, with how its wait ended; its job is in
    /// `Table::ready`.
    Ready(Box<dyn Continuation>, Completion),
    /// Waiting for capacity, or, authorized at its gate, for what it starts
    /// with ([`Job::starting`]); its job is in `Table::reserving`.
    Reserving {
        continuation: Box<dyn Continuation>,
        class: Class,
        needs: Vec<(Resource, Need)>,
        /// An ordinary waiter that a later reservation has bypassed
        /// ([`Table::age_bypassed`]): it keeps its whole need from later
        /// ordinary requests until its wait ends.
        /// Inert while the waiter is not authorizable: an earned
        /// protection that is neither reset nor applied until it is again.
        aged: bool,
        /// A phased job's [`Wait::Authorize`]: the footprint served only
        /// with its capacity, and only while no claim another job holds
        /// excludes it ([`Table::excluder`]).
        footprint: Option<Arc<dyn Footprint>>,
        /// Whether that footprint was authorizable as of the table's
        /// authority epoch `.0` ([`Table::authority`]): `None` if so, else
        /// the running job found excluding it, or the older waiter it is held
        /// back for ([`Table::kept_back`]). Judged once per change of
        /// what is held, not once per look, narrowed within a look as each
        /// grant installs a footprint ([`Table::competing`]), and judged
        /// again only when the job excluding it gives authority up
        /// ([`Table::authority_removed`]).
        eligible: (u64, Option<u64>),
    },
    /// Waiting for a write claim ([`Wait::Claim`]); its job is in
    /// `Table::claiming`.
    Claiming {
        continuation: Box<dyn Continuation>,
        index: usize,
        footprint: Option<Arc<dyn Footprint>>,
    },
    /// Waiting for a durable settlement ([`Wait::Settle`]); its job is in
    /// `Table::settling`.
    Settling {
        continuation: Box<dyn Continuation>,
        generation: Arc<str>,
        operation: Arc<str>,
    },
    /// Handed to the session's write owner, which holds the continuation
    /// and delivers it back with its completion.
    #[cfg(target_os = "linux")]
    Writing(RequestId),
    /// Handed to the session's authentication owner with its command; the
    /// owner's recipient holds the continuation and delivers it back.
    #[cfg(target_os = "linux")]
    Authenticating(u64),
    /// A gated continuation job waiting at its gate for its client's
    /// authorization ([`Engine::proceed`]), before its first step.
    Gated(Box<dyn Continuation>),
    /// Waiting for a child it entered to settle ([`Wait::Join`]).
    Joining(Box<dyn Continuation>),
}

/// Where a synchronous body's wait for a codec unit is
/// ([`Execution::codec_grant`]).
enum CodecWait {
    Idle,
    /// Waiting in `Table::reserving`, in the one order of capacity waiters;
    /// `aged` as for a waiting continuation (`Suspension::Reserving`).
    Waiting { aged: bool },
    /// Granted while waiting; the body has yet to take it.
    Granted(Reservation),
}

/// What a codec run needs ([`Resource::Codecs`]).
const CODEC_NEED: [(Resource, Need); 1] = [(Resource::Codecs, Need::count(1))];

/// What one look for work found ([`Table::claim_once`]).
enum Claimed {
    /// A gated continuation job started waiting at its gate.
    Gated,
    Dispatch(Option<Dispatch>),
}

/// What a worker took to execute ([`Table::claim`]).
enum Dispatch {
    Fresh {
        id: u64,
        work: Work,
        stop: Arc<AtomicBool>,
        gated: bool,
    },
    Resumed {
        id: u64,
        continuation: Box<dyn Continuation>,
        completion: Completion,
        stop: Arc<AtomicBool>,
        /// Dropped by the worker once the table is unlocked (F8).
        released: Option<Arc<dyn Footprint>>,
    },
}

impl Job {
    /// Whether it has claimed all of the storage of `project`
    /// ([`Execution::engage`]).
    fn has_whole(&self, project: &str) -> bool {
        self.footprint.as_deref().is_some_and(|held| held.whole() && held.binding().project == project)
    }

    /// Whether it is a project scan, by its grant.
    fn scans(&self) -> bool {
        self.project.starts_with(SCAN_LANE)
    }

    /// Whether it is a gated continuation its client has authorized that
    /// waits, in `Table::reserving`, for what its first step starts with: the
    /// complete claim of a large specification, then its project's grant.
    fn starting(&self) -> bool {
        self.continuation
            && matches!(self.gate, Some(Gate::Authorized(_)))
            && matches!(self.step, Some(Suspension::Reserving { .. }))
    }

    /// Whether it waits for its project's grant: queued as a job that starts
    /// with it, or [`Job::starting`].
    fn wants_grant(&self) -> bool {
        match self.state {
            JobState::Queued => self.grant,
            JobState::Running => !self.phased && self.starting(),
            _ => false,
        }
    }

    /// Whether it lacks nothing a job that waits may hold: a waiter that does
    /// must hold no other back, which might be the one that holds it. A claim
    /// for a large specification is always such a lack, however much is free,
    /// since an older capacity waiter may be kept ahead of it.
    fn servable(&self, ledger: &Ledger) -> bool {
        let needs: &[(Resource, Need)] = match &self.step {
            Some(Suspension::Reserving { needs, .. }) if self.starting() => return needs.is_empty(),
            Some(Suspension::Reserving { needs, .. }) => needs,
            None if self.continuation => &[(Resource::Continuations, Need::count(1))],
            _ => &[],
        };
        let wanted = resources::wanted(needs);
        let held = [Resource::Continuations, Resource::Specifications].map(|resource| (resource, wanted[resource.index()]));
        ledger.check(Class::Ordinary, &held).is_ok()
    }

    fn snapshot(&self, id: u64) -> Snapshot {
        Snapshot {
            id,
            kind: self.kind,
            project: self.project.clone(),
            state: self.state.clone(),
            stop_requested: self.state == JobState::Running && self.stop.load(Ordering::Acquire),
            progress: self.progress,
            result: self.settled_at.and_then(|_| self.result.clone()),
            gate: self.gate.as_ref().and_then(Gate::view),
            write: self.write,
        }
    }

    /// Every terminal transition passes here once, so an owned result is
    /// sealed in the same critical section that makes the job terminal: it
    /// is never visible before, and never missing after.
    fn settle(&mut self, state: JobState, now: Instant) {
        self.state = state;
        self.settled_at = Some(now);
        if let Some(owned) = self.owned.as_mut() {
            owned.seal(&mut self.state);
        }
    }

    /// Whether pruning must keep the record.
    fn kept(&self) -> bool {
        self.held || self.owned.as_ref().is_some_and(Owned::retains)
    }
}

struct Table {
    jobs: HashMap<u64, Job>,
    /// Queued job IDs in submission order.
    queue: VecDeque<u64>,
    /// IDs are issued only by admission, consecutively from 1, in the same
    /// critical section that inserts the record, and records leave only by
    /// pruning once terminal: an ID below this without a record was issued
    /// and pruned, never refused or skipped.
    next_id: u64,
    /// Submission number of the last admission. Submission numbers must
    /// increase, so duplicate protection needs no request history and is
    /// unaffected by terminal records expiring.
    last_submission: Option<u64>,
    admission: Admission,
    exclusion: Exclusion,
    /// Distinguishes this engine's gate tokens from those of any other
    /// worker session, whose job IDs start at 1 as well, so a proceed meant
    /// for another session's job is refused. Not a security mechanism.
    nonce: u64,
    /// Set once the session has ended (see [`Engine::join`]): no client can
    /// report a registration attempt any more, and nothing is selected again.
    retired: bool,
    /// Set by the one transition that begins retirement (see "Retirement" in
    /// the module documentation); new physical issue is closed from then on.
    retirement: Option<Retirement>,
    /// Set once the session's write owner found the authority of this
    /// generation permanently invalid (`Shared::invalidate_authority`): new
    /// physical issue under it is closed from then on, for every job, as
    /// nothing it returned could be recorded.
    unrecordable: Option<String>,
    /// The owner of each owned operation, by database generation and
    /// operation identifier (see the module documentation).
    operations: HashMap<(String, String), Owner>,
    /// The background jobs entered and not yet seen terminal
    /// ([`Engine::enter_background`]).
    #[cfg(target_os = "linux")]
    background: Vec<u64>,
    /// Running bodies parked for database settlement: they hold no execution
    /// slot (see "Database settlement" in the module documentation).
    parked: usize,
    /// Parked bodies whose wait ended and that wait for a free slot; while
    /// any does, no queued job is selected.
    resuming: usize,
    /// Live execution threads, idle or running a body, parked or not.
    threads: usize,
    /// Execution threads ever started, which names the next one.
    started: usize,
    /// Continuation jobs ready to resume, in the order they became ready.
    ready: VecDeque<u64>,
    /// Continuation jobs waiting for capacity, oldest first.
    reserving: VecDeque<u64>,
    /// Continuation jobs waiting for a write claim, oldest first
    /// ([`Wait::Claim`]); storage for every continuation that can start,
    /// allocated with the engine.
    claiming: VecDeque<u64>,
    /// Continuation jobs waiting for a durable settlement ([`Wait::Settle`]);
    /// storage as for `claiming`.
    settling: VecDeque<u64>,
    /// Changes whenever what running jobs hold for authority may have
    /// changed (a footprint installed or given up, a claim or read held or
    /// released, a grant taken or ended), so an authority waiter's cached
    /// eligibility is judged again only then.
    authority: u64,
    /// Counts the commits of operations' writes and the ends of operations'
    /// ownership ([`Wait::Settle`]): a settlement waiter that observed an
    /// older value may have missed one and reads the records again.
    settlements: u64,
    /// The project scans that may run at once ([`concurrent_scans`]).
    concurrent_scans: usize,
    /// Running continuation jobs whose continuation no worker executes: they
    /// hold no execution slot.
    suspended: usize,
    /// Running continuation jobs, executing or waiting. Workers stay while
    /// any is left, even once admission has stopped.
    continuations: usize,
    /// Orders readiness: each job admitted and each continuation made ready
    /// takes the next value (`Job::ready_at`), so the queue and `ready` are
    /// each in readiness order.
    readiness: u64,
    /// Set when a look at the capacity waiters granted a synchronous body's
    /// codec wait, which `Shared::codec_free` must then wake.
    codec_granted: bool,
    /// The largest `Resource::Reports` need of a waiter the last look at the
    /// capacity waiters could not serve for want of report bytes: what the
    /// report store's eviction of eligible reports is asked to free
    /// (`Shared::relieve`), outside this lock. Zero when no such waiter is
    /// left.
    report_pressure: u64,
}

/// The deadlines of a retirement in progress.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Retirement {
    /// By when the session must have retired.
    pub(crate) deadline: Instant,
    /// Until when settlement goes on: the write owner attempts what it
    /// holds and protected capacity waits stay open.
    pub(crate) drain: Instant,
}

impl Retirement {
    /// A retirement beginning at `now` that must end by `deadline`.
    pub(crate) fn new(now: Instant, deadline: Instant) -> Retirement {
        let budget = deadline.saturating_duration_since(now);
        Retirement {
            deadline,
            drain: deadline - SETTLE_MARGIN.min(budget / 4),
        }
    }

    /// Both boundaries of two retirements of the same session: neither
    /// may be extended by a later request, whenever it is computed.
    pub(crate) fn earliest(self, other: Retirement) -> Retirement {
        Retirement {
            deadline: self.deadline.min(other.deadline),
            drain: self.drain.min(other.drain),
        }
    }
}

/// A gated continuation job's started-continuation unit and its complete claim
/// for a specification of `bytes` ([`Continuation::specification_claim`]). It
/// is selected with that of the smaller of [`GATE_SPECIFICATION_BYTES`] and
/// what the limits admit, so its client delivers such a specification without
/// any capacity wait (CAP-01: control of accepted work is never refused for
/// capacity) and its decoding asks for nothing more.
fn gated_need(work: Option<&Work>, bytes: usize, limits: &Limits) -> [(Resource, Need); 2] {
    let declared = Declared {
        bytes,
        paths: limits.affected_paths,
    };
    let claim = match work {
        Some(Work::Continuation(continuation)) => continuation.specification_claim(declared),
        _ => declared.bytes as u64,
    };
    [
        (Resource::Continuations, Need::count(1)),
        (Resource::Specifications, Need::new(1, claim)),
    ]
}

/// Whether queued job `job` receives its specification into reserved storage
/// at its gate: only a gated continuation does; a recovery action's client
/// authorizes it with none, and a synchronous body takes it once a worker
/// runs it.
fn stepped(job: &Job) -> bool {
    job.gate.is_some() && matches!(job.work, Some(Work::Continuation(_)))
}

/// What of `need`, a selection's ([`selection_need`]), competes with capacity
/// waiters: not its specification claim, which every open gate can hold beside
/// the largest one ([`GATE_SPECIFICATION_BYTES`]).
fn competes(mut need: [(Resource, Need); 2]) -> [(Resource, Need); 2] {
    for (resource, need) in &mut need {
        if *resource == Resource::Specifications {
            *need = Need::default();
        }
    }
    need
}

/// What selecting queued continuation job `job` reserves: its
/// started-continuation unit and, gated, its specification claim
/// ([`gated_need`]). A result-bearing job is selected as any other: its
/// result slot is no execution resource.
fn selection_need(job: &Job, limits: &Limits) -> [(Resource, Need); 2] {
    if stepped(job) {
        gated_need(job.work.as_ref(), GATE_SPECIFICATION_BYTES.min(limits.specification_bytes), limits)
    } else {
        [
            (Resource::Continuations, Need::count(1)),
            (Resource::Specifications, Need::default()),
        ]
    }
}

/// What older waiters that are not served yet keep from later requests of
/// each service class ([`Table::grant_reservations`]): the whole need of
/// each protected or entry waiter, and of each ordinary waiter a later
/// reservation has bypassed ([`Table::age_bypassed`]), as if it were
/// reserved. A later request is served only if it fits beside the kept
/// needs in every count and byte quantity it takes, so it never takes what
/// such an older waiter still needs, while it may take what is left beside
/// that, including a resource an older multi-resource waiter is served with
/// but waits for another of.
#[derive(Clone, Copy, Default)]
struct Blocked {
    /// Kept from later ordinary requests: ordinary and protected waiters'
    /// needs.
    ordinary: [Need; Resource::ALL.len()],
    /// Kept from later protected requests: protected waiters' needs.
    protected: [Need; Resource::ALL.len()],
    /// Kept from later entries: protected waiters' and entries' needs, so
    /// an entry never takes what settlement waits for, and a larger entry
    /// waiting is not overtaken without bound by later smaller ones.
    entry: [Need; Resource::ALL.len()],
}

impl Blocked {
    /// Whether a request of `class` for `needs` must wait behind an older
    /// waiter or for capacity.
    fn holds(&self, ledger: &Ledger, class: Class, needs: &[(Resource, Need)]) -> bool {
        self.first(ledger, class, needs).is_some()
    }

    /// The first resource of `needs` a request of `class` cannot be served
    /// with now beside what older waiters keep: `None` once the request can
    /// be reserved at once without taking anything an older waiter needs.
    fn first(&self, ledger: &Ledger, class: Class, needs: &[(Resource, Need)]) -> Option<Resource> {
        let kept = match class {
            Class::Ordinary => &self.ordinary,
            Class::Protected => &self.protected,
            Class::Entry => &self.entry,
        };
        let wanted = resources::wanted(needs);
        let mut beside = [(Resource::Continuations, Need::default()); Resource::ALL.len()];
        for resource in Resource::ALL {
            let index = resource.index();
            let (want, kept) = (wanted[index], kept[index]);
            // A quantity the request does not take is never taken from an
            // older waiter, however little of it is left.
            let kept = Need::new(
                if want.count > 0 { kept.count } else { 0 },
                if want.bytes > 0 { kept.bytes } else { 0 },
            );
            beside[index] = (resource, want.plus(kept));
        }
        ledger.check(class, &beside).err().map(|exhausted| exhausted.resource)
    }

    /// Keeps the need of a waiter of `class` that is not served yet and
    /// holds later requests back (see the type's documentation).
    fn add(&mut self, class: Class, needs: &[(Resource, Need)]) {
        match class {
            // Ordinary work never takes capacity that work under way waits
            // for; an ordinary waiter never holds up work under way.
            Class::Ordinary => keep(&mut self.ordinary, needs),
            Class::Protected => {
                keep(&mut self.ordinary, needs);
                keep(&mut self.protected, needs);
                keep(&mut self.entry, needs);
            }
            // An entry waiting holds up neither ordinary work, whose capacity
            // it never uses, nor settlement (REC-01): only later entries.
            Class::Entry => keep(&mut self.entry, needs),
        }
    }
}

/// Adds every need of `needs` to `kept`; a resource named twice counts for
/// the sum of its needs.
fn keep(kept: &mut [Need; Resource::ALL.len()], needs: &[(Resource, Need)]) {
    for (resource, need) in needs {
        let index = resource.index();
        kept[index] = kept[index].plus(*need);
    }
}

/// Whether an ordinary reservation `taken`, which left `left` for ordinary
/// work, bypassed an older ordinary waiter for `needs` behind `ahead`, what
/// is kept ahead of it: whether it took some count or byte quantity of a
/// resource the waiter asks for, of which less is left than the waiter and
/// what is kept ahead of it require. A reservation that took only resources
/// the waiter does not ask for, or only a surplus beyond that requirement,
/// bypassed nothing.
fn bypassed(
    needs: &[(Resource, Need)],
    ahead: &[Need; Resource::ALL.len()],
    taken: &[Need; Resource::ALL.len()],
    left: &[Need; Resource::ALL.len()],
) -> bool {
    let wanted = resources::wanted(needs);
    Resource::ALL.into_iter().any(|resource| {
        let index = resource.index();
        let (want, took, ahead, left) = (wanted[index], taken[index], ahead[index], left[index]);
        (want.count > 0 && took.count > 0 && left.count < ahead.count.saturating_add(want.count))
            || (want.bytes > 0 && took.bytes > 0 && left.bytes < ahead.bytes.saturating_add(want.bytes))
    })
}

/// The key of the operation-ownership table, `(generation, operation)`,
/// read without making an owned key: a write request's identity is checked
/// against the table at every attempt, which must not allocate (AR-01).
trait OperationKey {
    fn generation(&self) -> &str;
    fn operation(&self) -> &str;
}

impl OperationKey for (String, String) {
    fn generation(&self) -> &str {
        &self.0
    }

    fn operation(&self) -> &str {
        &self.1
    }
}

impl OperationKey for (&str, &str) {
    fn generation(&self) -> &str {
        self.0
    }

    fn operation(&self) -> &str {
        self.1
    }
}

impl<'a> std::borrow::Borrow<dyn OperationKey + 'a> for (String, String) {
    fn borrow(&self) -> &(dyn OperationKey + 'a) {
        self
    }
}

/// Hashes as `(String, String)` does, each string in turn, so a borrowed key
/// finds the owned one.
impl std::hash::Hash for dyn OperationKey + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.generation().hash(state);
        self.operation().hash(state);
    }
}

impl PartialEq for dyn OperationKey + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.generation() == other.generation() && self.operation() == other.operation()
    }
}

impl Eq for dyn OperationKey + '_ {}

/// The job whose authority an operation is under.
struct Owner {
    job: u64,
    /// Set once the job's body handed its authority to the outstanding
    /// request its held record carries, as the request's identity.
    handoff: Option<String>,
}

/// The project that `footprint`, held or asked for by a job admitted under
/// `project`, concerns: the one it names, which need not be the job's (a job
/// under a label of its own claims names in any project,
/// [`Execution::engage`]), or the job's where it names none.
fn concerned<'a>(project: &'a str, footprint: &'a dyn Footprint) -> &'a str {
    match footprint.binding().project {
        "" => project,
        named => named,
    }
}

/// Whether `job`, which holds no footprint and asks for `footprint`, may be
/// held back for a waiter that was passed ([`Table::kept_back`]): not where
/// its grant covers what it asks for. A footprint that names no project lies
/// beside a grant narrower than its project's, which covers nothing of it.
fn held_back(job: &Job, footprint: &dyn Footprint) -> bool {
    !job.grant || footprint.binding().project.is_empty()
}

/// Whether `waiting`, a job that waits for authority, is kept waiting by
/// another job of `project` that holds `footprint`, or its project's grant
/// (`None`); with `planned`, also by one that only plans to write what
/// `waiting` reads. The rules are those authority is granted by
/// ([`Table::project_free`], [`Table::excluder`], [`Table::write_excluded`]),
/// asked of one job.
fn keeps_waiting(project: &str, footprint: Option<&dyn Footprint>, waiting: &Job, planned: bool) -> bool {
    if waiting.wants_grant() {
        return footprint.map_or(project, |held| concerned(project, held)) == waiting.project;
    }
    match (&waiting.step, footprint) {
        (
            Some(Suspension::Reserving { footprint: Some(wanted), .. } | Suspension::Claiming { footprint: Some(wanted), .. }),
            None,
        ) => project == concerned(&waiting.project, wanted.as_ref()),
        (Some(Suspension::Reserving { footprint: Some(wanted), .. }), Some(held)) => {
            authority::conflict(held, wanted.as_ref()) || planned && authority::plans_against(held, wanted.as_ref())
        }
        (Some(Suspension::Claiming { index, footprint, .. }), Some(held)) => {
            footprint.as_ref().or(waiting.footprint.as_ref()).is_some_and(|own| {
                own.planned(*index)
                    .is_some_and(|(path, vacates)| authority::excludes_write(held, own.as_ref(), path, vacates))
            })
        }
        _ => false,
    }
}

impl Table {
    fn job(&self, id: u64) -> Result<&Job, UnknownJob> {
        self.jobs.get(&id).ok_or(UnknownJob {
            expired: id > 0 && id < self.next_id,
        })
    }

    /// Whether waiting job `job` may start as far as its project is concerned:
    /// one that starts without the grant (a phased job, a gated continuation
    /// at its selection) always; any other only while no
    /// running job holds its project's grant or a footprint of it, whatever
    /// that one was admitted under ([`concerned`]), since the engine does not
    /// know what a granted job touches.
    fn project_free(&self, job: &Job) -> bool {
        !job.wants_grant()
            || !self.jobs.values().any(|other| {
                other.state == JobState::Running
                    && (other.grant && other.project == job.project
                        || other.footprint.as_deref().is_some_and(|held| concerned(&other.project, held) == job.project))
            })
    }

    /// Whether waiting job `id` may start now as far as authority is
    /// concerned: its project is free for it and no older waiter that was
    /// passed holds it back.
    fn startable(&self, id: u64, job: &Job, ledger: &Ledger) -> bool {
        self.project_free(job)
            && (!job.wants_grant() || self.kept_back(id, job.ready_at, &job.project, None, ledger).is_none())
    }

    /// The job at `position` among all that may wait for authority.
    fn authority_waiter(&self, position: usize) -> Option<u64> {
        let after_queue = position.checked_sub(self.queue.len());
        match after_queue {
            None => self.queue.get(position).copied(),
            Some(position) => match position.checked_sub(self.reserving.len()) {
                None => self.reserving.get(position).copied(),
                Some(position) => self.claiming.get(position).copied(),
            },
        }
    }

    /// The waiter that keeps job `id` of `project` from being given
    /// `footprint`, or its project's grant (`None`), now: one that waits since
    /// before `since`, was passed already and would be kept waiting by it. Not
    /// to be asked for a job that holds a footprint, which such a waiter may be
    /// waiting for, or a grant that covers what it asks for ([`held_back`]). A
    /// job under a narrower grant is held back, but never for a waiter of its
    /// own project: that one waits for this very grant, and neither could go on.
    fn kept_back(&self, id: u64, since: u64, project: &str, footprint: Option<&dyn Footprint>, ledger: &Ledger) -> Option<u64> {
        let granted = self.jobs.get(&id).is_some_and(|job| job.state == JobState::Running && job.grant);
        (0..).map_while(|position| self.authority_waiter(position)).find(|&waiter| {
            waiter != id
                && self.jobs.get(&waiter).is_some_and(|waiting| {
                    waiting.passed
                        && waiting.ready_at < since
                        && !(granted && waiting.project == project)
                        && waiting.servable(ledger)
                        && keeps_waiting(project, footprint, waiting, true)
                })
        })
    }

    /// Job `id`, which asked at `since`, was given `footprint`, or its
    /// project's grant (`None`): each waiter older than that which is kept
    /// waiting by it has been passed.
    fn passed_by(&mut self, id: u64, since: u64, footprint: Option<&dyn Footprint>) {
        let mut position = 0;
        let mut passed = false;
        while let Some(waiter) = self.authority_waiter(position) {
            position += 1;
            let past = match (self.jobs.get(&waiter), self.jobs.get(&id)) {
                (Some(waiting), Some(given)) => {
                    waiter != id
                        && !waiting.passed
                        && waiting.ready_at < since
                        && keeps_waiting(&given.project, footprint, waiting, false)
                }
                _ => false,
            };
            if past && let Some(waiting) = self.jobs.get_mut(&waiter) {
                waiting.passed = true;
                passed = true;
            }
        }
        if passed {
            self.reconsider();
        }
    }

    /// A waiter was marked as passed, which may hold back others: those found
    /// authorizable are judged again. One found excluded stays so until what
    /// excludes it is given up, and is judged again then.
    fn reconsider(&mut self) {
        let stale = self.authority.wrapping_sub(1);
        for &waiter in &self.reserving {
            if let Some(Some(Suspension::Reserving {
                footprint: Some(_),
                eligible,
                ..
            })) = self.jobs.get_mut(&waiter).map(|job| &mut job.step)
                && eligible.1.is_none()
            {
                eligible.0 = stale;
            }
        }
    }

    /// Job `id` no longer waits: whoever was held back for it is judged again.
    fn wait_ended(&mut self, id: u64) {
        if self.jobs.get_mut(&id).is_some_and(|job| std::mem::take(&mut job.passed)) {
            self.authority_removed(id);
        }
    }

    /// The project scans running now, by the lanes they hold.
    fn scans_running(&self) -> usize {
        self.jobs.values().filter(|job| job.state == JobState::Running && job.grant && job.scans()).count()
    }

    /// The running job, other than `id`, that excludes the claims of
    /// `footprint` of `project` now, if any: job `id` may be granted them
    /// (they are authorizable) only while no running job holds the
    /// project's grant and no footprint another job holds excludes them
    /// ([`authority::conflict`]). Only what is held counts: queued jobs and
    /// other waiters hold nothing.
    fn excluder(&self, id: u64, project: &str, footprint: &dyn Footprint) -> Option<u64> {
        let project = concerned(project, footprint);
        self.jobs
            .iter()
            .find(|&(&other, job)| {
                other != id
                    && job.state == JobState::Running
                    && ((job.grant && job.project == project)
                        || job.footprint.as_deref().is_some_and(|held| authority::conflict(held, footprint)))
            })
            .map(|(&other, _)| other)
    }

    /// Whether capacity waiter `id` takes part in the capacity rules now: a
    /// waiter for authority only while it is authorizable (B1: one that is
    /// not is never served, aged or counted ahead of another, and keeps
    /// nothing; an aging it earned stays, inert, until it is authorizable
    /// again); every other waiter always. The authorizability of a footprint
    /// is judged once per authority epoch and kept in the waiter's record
    /// (`eligible` of [`Suspension::Reserving`]).
    fn competing(&mut self, id: u64, ledger: &Ledger) -> bool {
        let epoch = self.authority;
        let Some(job) = self.jobs.get(&id) else {
            return true;
        };
        let Some(Suspension::Reserving {
            needs,
            footprint,
            eligible: (checked, excluder),
            ..
        }) = &job.step
        else {
            return true;
        };
        let Some(footprint) = footprint else {
            // One its client authorized waits for its specification's claim
            // as for any capacity, and with that for its grant.
            return !job.wants_grant()
                || !needs.is_empty()
                || (!job.scans() || self.scans_running() < self.concurrent_scans) && self.startable(id, job, ledger);
        };
        let judged = if *checked == epoch {
            *excluder
        } else {
            let held = self.excluder(id, &job.project, footprint.as_ref());
            let judged = held.or_else(|| {
                held_back(job, footprint.as_ref())
                    .then(|| self.kept_back(id, job.ready_at, &job.project, Some(footprint.as_ref()), ledger))
                    .flatten()
            });
            if let Some(Some(Suspension::Reserving { eligible, .. })) = self.jobs.get_mut(&id).map(|job| &mut job.step) {
                *eligible = (epoch, judged);
            }
            judged
        };
        let Some(other) = judged else {
            return true;
        };
        // Held back for a waiter that has come to lack what this one may
        // hold itself: it must not wait for that.
        if self.jobs.get(&other).is_none_or(|other| !other.passed || other.servable(ledger)) {
            return false;
        }
        match self.jobs.get(&id) {
            Some(Job { project, step: Some(Suspension::Reserving { footprint: Some(footprint), .. }), .. }) => {
                self.excluder(id, project, footprint.as_ref()).is_none()
            }
            _ => true,
        }
    }

    /// Records that what running jobs hold for authority may have changed.
    fn authority_changed(&mut self) {
        self.authority = self.authority.wrapping_add(1);
    }

    /// Installs `footprint` as job `id`'s, in the transition that grants it:
    /// its reads held anew, and every authority waiter's cached eligibility
    /// narrowed against it alone (F1, F3): installing a footprint only ever
    /// removes eligibility, and only where the new footprint excludes the
    /// waiter's, which for a footprint engaging no write is a comparison of
    /// bindings. The epoch advances with the narrowed values, so nothing is
    /// judged again for it.
    fn install(&mut self, id: u64, footprint: Arc<dyn Footprint>) {
        footprint.grant_reads(&Engaged::new());
        let before = self.authority;
        self.authority_changed();
        let after = self.authority;
        let installed: &dyn Footprint = footprint.as_ref();
        // Taken out and put back whole, keeping its storage, so the waiters'
        // records can be narrowed while it is walked.
        let reserving = std::mem::take(&mut self.reserving);
        for &waiter in &reserving {
            if let Some(Some(Suspension::Reserving {
                footprint: Some(waiting),
                eligible,
                ..
            })) = self.jobs.get_mut(&waiter).map(|job| &mut job.step)
                && eligible.0 == before
            {
                let excluder = eligible
                    .1
                    .or_else(|| authority::conflict(installed, waiting.as_ref()).then_some(id));
                *eligible = (after, excluder);
            }
        }
        self.reserving = reserving;
        if let Some(job) = self.jobs.get_mut(&id) {
            job.footprint = Some(footprint);
        }
    }

    /// The running job, other than `id`, whose authority excludes job `id`
    /// of `project` holding the write of `path` (`vacates`) of `own`: a
    /// footprint with a read of it ([`authority::excludes_write`]) or the
    /// whole binding, or, for a claim of a job holding no exact authority of
    /// its own (`granted_too`), a project grant, which may read anything.
    fn write_excluded(
        &self,
        id: u64,
        project: &str,
        own: &dyn Footprint,
        path: &str,
        vacates: bool,
        granted_too: bool,
    ) -> Option<u64> {
        self.jobs
            .iter()
            .find(|&(&other, job)| {
                other != id
                    && job.state == JobState::Running
                    && ((granted_too && job.grant && job.project == project)
                        || job
                            .footprint
                            .as_deref()
                            .is_some_and(|held| authority::excludes_write(held, own, path, vacates)))
            })
            .map(|(&other, _)| other)
    }

    /// Decides write claim `index` of job `id` in one transition: of the
    /// footprint it holds, or, with `installing`, of that footprint, which
    /// it then holds (a job holding none). Covered already, holding nothing
    /// more, for a job holding its project's grant, and for a job whose held
    /// claimed write is the same entry. A footprint to install that names
    /// another project than the job's is refused as unauthorized.
    ///
    /// A granted job installing a footprint that names no project (a
    /// binding-scoped claim, such as a category deletion's capture under its
    /// category's own grant) is not covered by that grant: a grant narrower
    /// than its project's excludes no reader of the project, so the claim is
    /// decided against every other footprint of the binding as any claim is.
    fn try_claim(&mut self, id: u64, index: usize, installing: Option<&Arc<dyn Footprint>>) -> Result<(), ClaimRefused> {
        let Some(job) = self.jobs.get(&id) else {
            fail_stop("a running job has no record");
        };
        if job.grant && installing.is_none_or(|installing| !installing.binding().project.is_empty()) {
            return Ok(());
        }
        // As for a wait for authority: a footprint bound to another project
        // never becomes this job's authority, whatever its claims' paths. A
        // footprint naming no project (a restoration's) is judged against
        // the job's own grant alone.
        if installing.is_some_and(|installing| {
            let project = installing.binding().project;
            !project.is_empty() && project != job.project
        }) {
            return Err(ClaimRefused::Unauthorized);
        }
        // A further owner of a footprint the job (or `installing`) keeps, so
        // dropping it here never drops the footprint under the lock (F8).
        let own: Arc<dyn Footprint> = match (installing, job.footprint.as_ref()) {
            (None, Some(held)) => Arc::clone(held),
            (Some(installing), None) => Arc::clone(installing),
            (Some(installing), Some(held)) => {
                // A job already holding the claim of that entry (a live
                // restoration under the write it claimed) is covered.
                let Some((path, _)) = installing.planned(index) else {
                    return Err(ClaimRefused::Unplanned);
                };
                let names = held.binding().names(&installing.binding());
                let mut covered = false;
                held.writes(&mut |held_path, _| {
                    covered = authority::relation(held_path, path, names) == authority::Relation::Same;
                    covered
                });
                return if covered { Ok(()) } else { Err(ClaimRefused::Unauthorized) };
            }
            (None, None) => return Err(ClaimRefused::Unauthorized),
        };
        let Some((path, vacates)) = own.planned(index) else {
            return Err(ClaimRefused::Unplanned);
        };
        if let Some(other) = self.write_excluded(id, &job.project, own.as_ref(), path, vacates, installing.is_some()) {
            return Err(ClaimRefused::Conflict { job: other });
        }
        own.hold_write(&Engaged::new(), index, true);
        if let Some(installing) = installing {
            if let Some(job) = self.jobs.get_mut(&id) {
                job.footprint = Some(Arc::clone(installing));
            }
            self.install(id, Arc::clone(installing));
            self.passed_by(id, u64::MAX, Some(installing.as_ref()));
        } else {
            self.write_changed(id, own.as_ref(), path, vacates, true);
        }
        Ok(())
    }

    /// Job `id`, holding its project's grant, started running (F3): it
    /// excludes exactly the authority waiters of its project, so the epoch
    /// advances with every other waiter's cached eligibility carried over.
    fn grant_started(&mut self, id: u64) {
        let before = self.authority;
        self.authority_changed();
        let after = self.authority;
        for &waiter in &self.reserving {
            let same = match (self.jobs.get(&waiter), self.jobs.get(&id)) {
                (Some(waiting), Some(started)) => waiting.project == started.project,
                _ => continue,
            };
            if let Some(Some(Suspension::Reserving {
                footprint: Some(_),
                eligible,
                ..
            })) = self.jobs.get_mut(&waiter).map(|job| &mut job.step)
                && eligible.0 == before
            {
                *eligible = (after, eligible.1.or(same.then_some(id)));
            }
        }
    }

    /// Job `id` gave up authority it held: a footprint, its reads, a claim
    /// or its project's grant (F3). Giving authority up only ever makes
    /// waiters authorizable, so the epoch advances with every waiter's
    /// cached judgement carried over except where `id` is the job recorded
    /// as excluding it: only those are judged again, in full, at the next
    /// look. A waiter excluded by another job stays excluded by it, as that
    /// job's authority did not change.
    fn authority_removed(&mut self, id: u64) {
        let before = self.authority;
        self.authority_changed();
        let after = self.authority;
        for &waiter in &self.reserving {
            if let Some(Some(Suspension::Reserving {
                footprint: Some(_),
                eligible,
                ..
            })) = self.jobs.get_mut(&waiter).map(|job| &mut job.step)
                && eligible.0 == before
                && eligible.1 != Some(id)
            {
                eligible.0 = after;
            }
        }
    }

    /// Write `path` (`vacates`) of `holder`, a held footprint, was claimed
    /// (`claimed`) or released (F3): only an authority waiter reading that
    /// entry, or one beneath an entry it vacates, can be judged otherwise,
    /// so the epoch advances with every other waiter's cached eligibility
    /// carried over. A claim narrows the waiters it excludes; a release
    /// leaves each waiter it excluded to be judged again at the next look
    /// (another held footprint may still exclude it), unless it is recorded
    /// as excluded by another job. Each waiter costs one lookup in its own
    /// reads, never a scan of the holder's writes. `holder` is job
    /// `holder_id`'s.
    fn write_changed(&mut self, holder_id: u64, holder: &dyn Footprint, path: &str, vacates: bool, claimed: bool) {
        let before = self.authority;
        self.authority_changed();
        let after = self.authority;
        let mut passed = false;
        for &waiter in &self.reserving {
            let Some(Job {
                step:
                    Some(Suspension::Reserving {
                        footprint: Some(waiting),
                        eligible,
                        ..
                    }),
                passed: marked,
                ..
            }) = self.jobs.get_mut(&waiter)
            else {
                continue;
            };
            // Judged anyway at the next look, but whether this claim passes it
            // is decided now.
            if eligible.0 != before && !(claimed && !*marked) {
                continue;
            }
            let excluded = authority::excludes_write(waiting.as_ref(), holder, path, vacates);
            if claimed && excluded && !*marked {
                *marked = true;
                passed = true;
            }
            if eligible.0 != before {
                continue;
            }
            if claimed {
                *eligible = (after, eligible.1.or(excluded.then_some(holder_id)));
            } else if eligible.1 != Some(holder_id) || !excluded {
                eligible.0 = after;
            }
        }
        if passed {
            self.reconsider();
        }
    }

    /// Grants every claim waiter whose claim is grantable now, oldest
    /// first, each in its own transition ([`Table::try_claim`]); one whose
    /// claim can never be granted as asked is made ready unauthorized.
    /// Claims are decided before the capacity waiters of the same look, so
    /// a write that waited for a read's release is not passed by a read
    /// requested in the same look.
    fn grant_claims(&mut self) -> bool {
        let mut granted = false;
        let mut index = 0;
        while let Some(&id) = self.claiming.get(index) {
            let (claim, installing) = match self.jobs.get(&id).map(|job| &job.step) {
                Some(Some(Suspension::Claiming { index, footprint, .. })) => (*index, footprint.clone()),
                _ => fail_stop("a claim waiter holds no waiting continuation"),
            };
            let decided = self.try_claim(id, claim, installing.as_ref());
            drop(installing);
            let completion = match decided {
                Err(ClaimRefused::Conflict { .. }) => {
                    index += 1;
                    continue;
                }
                Ok(()) => Completion::Claimed,
                Err(_) => Completion::Unauthorized,
            };
            self.claiming.remove(index);
            let Some(job) = self.jobs.get_mut(&id) else {
                fail_stop("a claim waiter has no job");
            };
            let Some(Suspension::Claiming { continuation, footprint, .. }) = job.step.take() else {
                unreachable!("matched above");
            };
            // An installed footprint is now also the job's; this copy is
            // dropped by the worker that resumes the job.
            job.released = footprint;
            self.make_ready(id, continuation, completion);
            granted = true;
        }
        granted
    }

    /// Ends the hold of job `id`'s record; once it is terminal, an ownership
    /// it carried for its outstanding request ends with it, and the
    /// settlement waiters read the records again (EA-13). Returns whether
    /// an ownership ended.
    fn end_hold(&mut self, id: u64) -> bool {
        let terminal = match self.jobs.get_mut(&id) {
            Some(job) => {
                job.held = false;
                job.settled_at.is_some()
            }
            None => false,
        };
        if !terminal {
            return false;
        }
        let before = self.operations.len();
        self.operations.retain(|_, owner| owner.job != id);
        let ended = self.operations.len() != before;
        if ended {
            self.settled(None);
        }
        ended
    }

    /// Makes every settlement waiter of operation `key` ready (all of them
    /// with `None`), as one of its writes committed or its ownership ended;
    /// the epoch advances first, so a waiter registering after this observes
    /// a newer epoch than the records it read.
    fn settled(&mut self, key: Option<(&str, &str)>) {
        self.settlements = self.settlements.wrapping_add(1);
        let mut index = 0;
        while let Some(&id) = self.settling.get(index) {
            let matches = match self.jobs.get(&id).map(|job| &job.step) {
                Some(Some(Suspension::Settling { generation, operation, .. })) => {
                    key.is_none_or(|(g, o)| **generation == *g && **operation == *o)
                }
                _ => fail_stop("a settlement waiter holds no waiting continuation"),
            };
            if !matches {
                index += 1;
                continue;
            }
            self.settling.remove(index);
            let Some(job) = self.jobs.get_mut(&id) else {
                fail_stop("a settlement waiter has no job");
            };
            let Some(Suspension::Settling { continuation, .. }) = job.step.take() else {
                unreachable!("matched above");
            };
            self.make_ready(id, continuation, Completion::Settled);
        }
    }

    /// The execution slots in use: running bodies that are not parked, and
    /// continuation steps a worker executes. A job whose body has ended and
    /// that waits only for its children executes nothing.
    fn slots_in_use(&self) -> usize {
        let running = self
            .jobs
            .values()
            .filter(|job| job.state == JobState::Running && job.pending.is_none())
            .count();
        running.saturating_sub(self.parked + self.suspended)
    }

    /// The token of job `id`'s gate, at execution and registration alike.
    fn token(&self, id: u64) -> String {
        format!("{:016x}{id:016x}", self.nonce)
    }

    /// The next readiness value ([`Table::readiness`]).
    fn next_readiness(&mut self) -> u64 {
        self.readiness += 1;
        self.readiness
    }

    /// Makes job `id`'s continuation ready to resume with `completion`, as
    /// the newest ready step.
    fn make_ready(&mut self, id: u64, continuation: Box<dyn Continuation>, completion: Completion) {
        let ready_at = self.next_readiness();
        let Some(job) = self.jobs.get_mut(&id) else {
            fail_stop("a continuation made ready has no job");
        };
        job.step = Some(Suspension::Ready(continuation, completion));
        job.ready_at = ready_at;
        // Its storage was allocated for every continuation that can start.
        debug_assert!(self.ready.len() < self.ready.capacity(), "the ready queue would grow");
        self.ready.push_back(id);
        self.wait_ended(id);
    }

    /// Starts job `id`, which its client authorized at its gate and which now
    /// has its complete specification claim: its first step is ready with the
    /// specification, and, unless it is phased, with its project's grant,
    /// taken in the same transition.
    fn start(&mut self, id: u64) {
        let Some(job) = self.jobs.get_mut(&id) else {
            fail_stop("a starting job has no record");
        };
        let (Some(Suspension::Reserving { continuation, .. }), Some(Gate::Authorized(specification))) =
            (job.step.take(), job.gate.replace(Gate::Passed))
        else {
            fail_stop("a starting job holds no authorized continuation");
        };
        let since = job.ready_at;
        if !job.phased {
            job.grant = true;
            self.grant_started(id);
            self.passed_by(id, since, None);
        }
        self.make_ready(id, continuation, Completion::Authorized(specification));
    }

    /// Takes the next step for a worker, if one of the execution slots is
    /// free and no parked body resuming waits for it: the oldest eligible
    /// step by readiness (AP-05), either the first queued job that can start
    /// (its project is free for it, [`Table::project_free`], and, for a continuation job, a
    /// started-continuation unit can be reserved, with its specification's
    /// storage for a gated one), moved to `running`, a gated one to waiting
    /// at its gate in the same transition, or the continuation that has been
    /// ready to resume longest. Called with the lock held, so no two threads
    /// can claim the same job.
    fn claim(&mut self, limits: &Limits, ledger: &Arc<Ledger>) -> Option<Dispatch> {
        loop {
            match self.claim_once(limits, ledger) {
                // Waits at its gate holding no worker: look again.
                Claimed::Gated => {}
                Claimed::Dispatch(dispatch) => return dispatch,
            }
        }
    }

    fn claim_once(&mut self, limits: &Limits, ledger: &Arc<Ledger>) -> Claimed {
        if self.resuming > 0 || self.slots_in_use() >= limits.execution_threads {
            return Claimed::Dispatch(None);
        }
        let (blocked, _) = self.grant_reservations(ledger);
        let scans_full = self.scans_running() >= self.concurrent_scans;
        let position = self.queue.iter().position(|id| {
            self.jobs.get(id).is_some_and(|job| {
                let selectable = !job.continuation || {
                    let need = selection_need(job, limits);
                    ledger.check(Class::Ordinary, &need).is_ok() && !blocked.holds(ledger, Class::Ordinary, &competes(need))
                };
                selectable && !(scans_full && job.grant && job.scans()) && self.startable(*id, job, ledger)
            })
        });
        let fresh_at = position
            .and_then(|position| self.queue.get(position))
            .and_then(|id| self.jobs.get(id))
            .map(|job| job.ready_at);
        let resumed_at = self
            .ready
            .front()
            .and_then(|id| self.jobs.get(id))
            .map(|job| job.ready_at);
        let resume = match (fresh_at, resumed_at) {
            (Some(fresh), Some(resumed)) => resumed < fresh,
            (fresh, resumed) => resumed.is_some() && fresh.is_none(),
        };
        let mut aging = None;
        let (unit, specification) = match position {
            Some(position) if !resume => {
                let selected = self
                    .queue
                    .get(position)
                    .and_then(|id| self.jobs.get(id))
                    .filter(|job| job.continuation)
                    .map(|job| (selection_need(job, limits), stepped(job)));
                if let Some((need, gated)) = selected {
                    match Self::reserve_unaged(ledger, Class::Ordinary, &need) {
                        Ok((mut unit, mut taken, left)) => {
                            // Aged once the job runs with whatever grant it
                            // holds (F1).
                            taken[Resource::Specifications.index()] = Need::default();
                            aging = Some((taken, left));
                            let specification = if gated {
                                match unit.split(Resource::Specifications, need[1].1) {
                                    Ok(specification) => Some(specification),
                                    Err(_) => fail_stop("a gated selection holds no specification storage"),
                                }
                            } else {
                                None
                            };
                            (Some(unit), specification)
                        }
                        // Checked under the table lock just above; only an
                        // outside reservation can have taken it since.
                        Err(_) => return Claimed::Dispatch(None),
                    }
                } else {
                    (None, None)
                }
            }
            _ => (None, None),
        };
        if resume {
            let Some(id) = self.ready.pop_front() else {
                return Claimed::Dispatch(None);
            };
            let Some(job) = self.jobs.get_mut(&id) else {
                fail_stop("a ready continuation has no job");
            };
            let Some(Suspension::Ready(continuation, completion)) = job.step.take() else {
                fail_stop("a ready job holds no ready continuation");
            };
            self.suspended -= 1;
            return Claimed::Dispatch(Some(Dispatch::Resumed {
                id,
                continuation,
                completion,
                stop: Arc::clone(&job.stop),
                released: job.released.take(),
            }));
        }
        let Some(position) = position else {
            return Claimed::Dispatch(None);
        };
        let Some(&id) = self.queue.get(position) else {
            return Claimed::Dispatch(None);
        };
        let token = self.token(id);
        let Some(job) = self.jobs.get_mut(&id) else {
            fail_stop("a queued job has no record");
        };
        if job.continuation {
            job.unit = unit;
            job.specification = specification;
            self.continuations += 1;
        }
        self.queue.remove(position);
        job.state = JobState::Running;
        let (since, granted) = (job.ready_at, job.grant);
        self.wait_ended(id);
        if granted {
            self.grant_started(id);
            self.passed_by(id, since, None);
        }
        if let Some((taken, left)) = aging {
            self.age_past(ledger, Class::Ordinary, &taken, &left);
        }
        let Some(job) = self.jobs.get_mut(&id) else {
            fail_stop("a queued job has no record");
        };
        if matches!(job.gate, Some(Gate::Pending)) {
            job.gate = Some(Gate::Waiting {
                token,
                declared: None,
                received: Vec::new(),
            });
        }
        let Some(work) = job.work.take() else {
            fail_stop("a queued job holds no work");
        };
        match work.selected() {
            // A gated continuation waits for its authorization in its own
            // record, holding no authority.
            Work::Continuation(continuation) if job.gate.is_some() => {
                job.step = Some(Suspension::Gated(continuation));
                self.suspended += 1;
                Claimed::Gated
            }
            work => Claimed::Dispatch(Some(Dispatch::Fresh {
                id,
                work,
                stop: Arc::clone(&job.stop),
                gated: job.gate.is_some(),
            })),
        }
    }

    /// Closes the gate of a gated continuation job waiting there, or
    /// authorized and waiting to start ([`Job::starting`]), once its
    /// stop was accepted: it settles as cancelled without any step having
    /// run, and the continuation is returned to be dropped once the table is
    /// unlocked.
    fn close_gated(&mut self, id: u64, now: Instant) -> Option<Box<dyn Continuation>> {
        let job = self.jobs.get_mut(&id)?;
        let starting = job.starting();
        if !starting && !matches!(job.step, Some(Suspension::Gated(_))) {
            return None;
        }
        let Some(Suspension::Gated(continuation) | Suspension::Reserving { continuation, .. }) = job.step.take() else {
            unreachable!("matched above");
        };
        job.gate = Some(Gate::Closed);
        job.passed = false;
        if starting {
            self.reserving.retain(|waiting| *waiting != id);
        }
        self.suspended -= 1;
        self.settle_execution(id, Ok(()), now, false);
        Some(continuation)
    }

    /// Serves every capacity waiter whose whole need can now be reserved
    /// beside what older waiters keep, oldest first: a continuation is made
    /// ready, a synchronous body's codec wait granted (`codec_granted`). One
    /// that cannot be served yet stays; waiting for protected or entry
    /// capacity, or as an ordinary waiter once bypassed, it keeps its whole
    /// need from later requests ([`Blocked`]), so it is never overtaken
    /// without bound; a later waiter that leaves room for it is served past
    /// it. Returns what the remaining waiters keep, for the immediate
    /// requests made meanwhile, and whether any waiter was served. A phased
    /// job's execution wait ([`Wait::Authorize`]) takes part only while its
    /// footprint is authorizable ([`Table::competing`]), judged as the look
    /// reaches it, and is then granted its claims in the same transition as
    /// its reservation; one that is not authorizable is passed over
    /// entirely: nothing is debited, decided, aged or kept for it.
    fn grant_reservations(&mut self, ledger: &Arc<Ledger>) -> (Blocked, bool) {
        let mut granted = self.grant_claims();
        let mut blocked = Blocked::default();
        let mut pressure = 0u64;
        let mut index = 0;
        while let Some(&id) = self.reserving.get(index) {
            if !self.competing(id, ledger) {
                index += 1;
                continue;
            }
            let Some(job) = self.jobs.get(&id) else {
                fail_stop("a capacity waiter has no job");
            };
            let (starting, since) = (job.starting(), job.ready_at);
            let codec = matches!(job.codec, CodecWait::Waiting { .. });
            let (class, needs, aged): (Class, &[(Resource, Need)], bool) = match (&job.step, &job.codec) {
                (Some(Suspension::Reserving { class, needs, aged, .. }), _) => (*class, needs, *aged),
                (_, CodecWait::Waiting { aged }) => (Class::Ordinary, &CODEC_NEED, *aged),
                _ => fail_stop("a job waiting for capacity holds no waiting continuation"),
            };
            let reserved = match blocked.first(ledger, class, needs) {
                Some(_) => None,
                None => ledger.reserve_leaving(class, needs).ok(),
            };
            let Some((reservation, left)) = reserved else {
                // EA-15: a waiter short of report bytes asks the store to
                // evict eligible reports, outside this lock.
                let reports = resources::wanted(needs)[Resource::Reports.index()].bytes;
                if reports > 0
                    && matches!(ledger.check(class, needs), Err(resources::Exhausted { resource: Resource::Reports, never: false }))
                {
                    pressure = pressure.max(reports);
                }
                // An ordinary waiter keeps nothing from the later ones
                // until one is served past it; then they are served in
                // order where they compete.
                if class != Class::Ordinary || aged {
                    blocked.add(class, needs);
                }
                index += 1;
                continue;
            };
            let taken = Resource::ALL.map(|resource| reservation.holds(resource));
            granted = true;
            if starting && !needs.is_empty() {
                // Its specification's complete claim, in place of what covered
                // the buffer. Looked at again, now for its grant alone.
                if let Some(Job {
                    gate: Some(Gate::Authorized(specification)),
                    step: Some(Suspension::Reserving { needs, aged, .. }),
                    ..
                }) = self.jobs.get_mut(&id)
                {
                    specification.reservation = Some(reservation);
                    needs.clear();
                    *aged = false;
                }
                self.age_bypassed(ledger, index, &taken, &left, Some(&mut blocked));
                continue;
            }
            self.reserving.remove(index);
            if starting {
                self.start(id);
                blocked = self.kept_ahead(ledger, index);
                continue;
            }
            let Some(job) = self.jobs.get_mut(&id) else {
                unreachable!("found above");
            };
            let granting = if codec {
                job.codec = CodecWait::Granted(reservation);
                self.codec_granted = true;
                None
            } else {
                let Some(Suspension::Reserving {
                    continuation, footprint, ..
                }) = job.step.take()
                else {
                    unreachable!("matched above");
                };
                Some((continuation, footprint, reservation))
            };
            // F1: the footprint is installed in the serialized decision
            // before anything is aged, so an older waiter it excludes is
            // neither aged by this grant nor kept ahead of later requests.
            let footprint = granting.as_ref().and_then(|(_, footprint, _)| footprint.clone());
            if let Some(footprint) = footprint {
                self.install(id, Arc::clone(&footprint));
                self.passed_by(id, since, Some(footprint.as_ref()));
                blocked = self.kept_ahead(ledger, index);
            }
            if class == Class::Ordinary {
                self.age_bypassed(ledger, index, &taken, &left, Some(&mut blocked));
            }
            if let Some((continuation, footprint, reservation)) = granting {
                if let Some(job) = self.jobs.get_mut(&id) {
                    // Installed above; the waiting record's copy goes with
                    // the worker that resumes the job.
                    job.released = footprint;
                }
                self.make_ready(id, continuation, Completion::Reserved(reservation));
            }
        }
        self.report_pressure = pressure;
        (blocked, granted)
    }

    /// What the capacity waiters among the `older` oldest keep from later
    /// requests as the look stands: each competing one waiting for protected
    /// or entry capacity, or aged (F1: rebuilt once a grant has changed which
    /// of them compete, so nothing an ineligible waiter needs is kept).
    fn kept_ahead(&mut self, ledger: &Ledger, older: usize) -> Blocked {
        let mut blocked = Blocked::default();
        for position in 0..older.min(self.reserving.len()) {
            let id = self.reserving[position];
            if !self.competing(id, ledger) {
                continue;
            }
            let Some(job) = self.jobs.get(&id) else {
                fail_stop("a capacity waiter has no job");
            };
            let (class, needs, aged): (Class, &[(Resource, Need)], bool) = match (&job.step, &job.codec) {
                (Some(Suspension::Reserving { class, needs, aged, .. }), _) => (*class, needs, *aged),
                (_, CodecWait::Waiting { aged }) => (Class::Ordinary, &CODEC_NEED, *aged),
                _ => fail_stop("a job waiting for capacity holds no waiting continuation"),
            };
            if class != Class::Ordinary || aged {
                blocked.add(class, needs);
            }
        }
        blocked
    }

    /// Ages each ordinary capacity waiter among the `older` oldest that the
    /// ordinary reservation `taken`, which left `left` for ordinary work,
    /// bypassed ([`bypassed`], judged behind what is kept ahead of it): from
    /// then on it keeps its whole need from later ordinary requests, as
    /// `blocked`, the look in progress, is told. Called in the critical
    /// section of the reservation itself, so no other request can be served
    /// between the two. A waiter for authority that is not authorizable now
    /// is no competitor ([`Table::competing`]): a reservation served while
    /// it could not have been is no bypass of it, and it is not counted
    /// ahead of the others.
    fn age_bypassed(
        &mut self,
        ledger: &Ledger,
        older: usize,
        taken: &[Need; Resource::ALL.len()],
        left: &[Need; Resource::ALL.len()],
        mut blocked: Option<&mut Blocked>,
    ) {
        let mut ahead = [Need::default(); Resource::ALL.len()];
        for position in 0..older.min(self.reserving.len()) {
            let id = self.reserving[position];
            if !self.competing(id, ledger) {
                continue;
            }
            let Some(job) = self.jobs.get_mut(&id) else {
                fail_stop("a capacity waiter has no job");
            };
            let (class, needs, aged): (Class, &[(Resource, Need)], &mut bool) = match (&mut job.step, &mut job.codec) {
                (Some(Suspension::Reserving { class, needs, aged, .. }), _) => (*class, needs, aged),
                (_, CodecWait::Waiting { aged }) => (Class::Ordinary, &CODEC_NEED, aged),
                _ => fail_stop("a job waiting for capacity holds no waiting continuation"),
            };
            match class {
                Class::Protected => keep(&mut ahead, needs),
                Class::Entry => {}
                Class::Ordinary => {
                    if !*aged && bypassed(needs, &ahead, taken, left) {
                        *aged = true;
                        if let Some(blocked) = blocked.as_deref_mut() {
                            blocked.add(Class::Ordinary, needs);
                        }
                    }
                    if *aged {
                        keep(&mut ahead, needs);
                    }
                }
            }
        }
    }

    /// Reserves `needs` for `class` at once ([`Ledger::reserve`]) for a
    /// request younger than every capacity waiter, which has been checked
    /// against what they keep, and ages the ordinary waiters an ordinary
    /// reservation bypassed ([`Table::age_bypassed`]).
    fn reserve_past(
        &mut self,
        ledger: &Arc<Ledger>,
        class: Class,
        needs: &[(Resource, Need)],
    ) -> Result<Reservation, Exhausted> {
        let (reservation, taken, left) = Self::reserve_unaged(ledger, class, needs)?;
        self.age_past(ledger, class, &taken, &left);
        Ok(reservation)
    }

    /// [`Table::reserve_past`]'s reservation alone, with what it took and
    /// left, for a request that first changes what it holds for authority
    /// (a footprint installed, a grant taken) and only then ages, in the
    /// same critical section ([`Table::age_past`]): a waiter that change
    /// excludes is no competitor the reservation bypassed (F1).
    fn reserve_unaged(
        ledger: &Arc<Ledger>,
        class: Class,
        needs: &[(Resource, Need)],
    ) -> Result<(Reservation, [Need; Resource::ALL.len()], [Need; Resource::ALL.len()]), Exhausted> {
        let (reservation, left) = ledger.reserve_leaving(class, needs)?;
        let taken = Resource::ALL.map(|resource| reservation.holds(resource));
        Ok((reservation, taken, left))
    }

    /// Ages the ordinary waiters an ordinary reservation younger than all of
    /// them bypassed ([`Table::age_bypassed`]).
    fn age_past(
        &mut self,
        ledger: &Ledger,
        class: Class,
        taken: &[Need; Resource::ALL.len()],
        left: &[Need; Resource::ALL.len()],
    ) {
        if class == Class::Ordinary {
            self.age_bypassed(ledger, self.reserving.len(), taken, left, None);
        }
    }

    /// Ends capacity waits: the waits for ordinary or entry capacity of
    /// stopped jobs, or only of job `only`, with the stop, and every one of
    /// them once retirement has begun, which ends pre-effect work (an entry
    /// not made yet holds nothing to complete); a wait for protected capacity
    /// completes work already under way, so only the end of the drain
    /// (`expired`) ends it.
    fn interrupt_reserving(&mut self, only: Option<u64>, expired: bool) {
        let retiring = self.retirement.is_some();
        let mut index = 0;
        while let Some(&id) = self.reserving.get(index) {
            let Some(job) = self.jobs.get_mut(&id) else {
                fail_stop("a capacity waiter has no job");
            };
            // A synchronous body's codec wait ends with its own stop check, a
            // job that has not started with its gate ([`Table::close_gated`]).
            if matches!(job.codec, CodecWait::Waiting { .. }) || job.starting() {
                index += 1;
                continue;
            }
            let Some(Suspension::Reserving { class, .. }) = &job.step else {
                fail_stop("a job waiting for capacity holds no waiting continuation");
            };
            let interrupted = expired
                || (*class != Class::Protected
                    && (retiring
                        || (only.is_none_or(|only| only == id) && job.stop.load(Ordering::Acquire))));
            if !interrupted {
                index += 1;
                continue;
            }
            let Some(Suspension::Reserving {
                continuation, footprint, ..
            }) = job.step.take()
            else {
                unreachable!("matched above");
            };
            // Never dropped under the lock (F8): it may be the last owner of
            // a large specification.
            job.released = footprint;
            let ended = if retiring {
                Completion::Retired
            } else {
                Completion::Stopped
            };
            self.reserving.remove(index);
            self.make_ready(id, continuation, ended);
        }
        // Claim waits: a protected job's (a recovered restoration's) as
        // protected capacity, every other as ordinary pre-effect work.
        let mut index = 0;
        while let Some(&id) = self.claiming.get(index) {
            let Some(job) = self.jobs.get_mut(&id) else {
                fail_stop("a claim waiter has no job");
            };
            let protected = matches!(&job.step, Some(Suspension::Claiming { footprint: Some(_), .. })) && !job.phased;
            let interrupted = expired
                || (!protected
                    && (retiring || (only.is_none_or(|only| only == id) && job.stop.load(Ordering::Acquire))));
            if !interrupted {
                index += 1;
                continue;
            }
            let Some(Suspension::Claiming {
                continuation, footprint, ..
            }) = job.step.take()
            else {
                fail_stop("a claim waiter holds no waiting continuation");
            };
            job.released = footprint;
            self.claiming.remove(index);
            self.make_ready(id, continuation, if retiring { Completion::Retired } else { Completion::Stopped });
        }
        let mut index = 0;
        while let Some(&id) = self.settling.get(index) {
            let Some(job) = self.jobs.get_mut(&id) else {
                fail_stop("a settlement waiter has no job");
            };
            let interrupted =
                expired || retiring || (only.is_none_or(|only| only == id) && job.stop.load(Ordering::Acquire));
            if !interrupted {
                index += 1;
                continue;
            }
            let Some(Suspension::Settling { continuation, .. }) = job.step.take() else {
                fail_stop("a settlement waiter holds no waiting continuation");
            };
            self.settling.remove(index);
            self.make_ready(id, continuation, if retiring { Completion::Retired } else { Completion::Stopped });
        }
    }

    /// Whether the drain of a retirement in progress has ended.
    fn drained(&self, now: Instant) -> bool {
        self.retirement.is_some_and(|retirement| now >= retirement.drain)
    }

    /// Records the outcome of a body that has returned; its grants are
    /// released by this transition. An error always settles as `failed`; a
    /// stop accepted before this point only turns a success into `cancelled`,
    /// unless the job's work had completed, which no stop interrupted. A job
    /// whose entered children are still running keeps that state pending and
    /// stays `running` until the last one settles (see "Coordination
    /// lifetime" in the module documentation).
    ///
    /// An authorized owned result is installed by the job's last step before
    /// it ends (`Execution::authorize_result`), so a body that ends without
    /// it, other than by a contained panic (`panicked`, which keeps its
    /// existing receivers), would lose a result reporting physical effects:
    /// a broken invariant, which fail-stops rather than sealing the job's
    /// terminal state as a pre-effect outcome.
    fn settle_execution(&mut self, id: u64, result: Result<(), String>, now: Instant, panicked: bool) {
        let mut held = false;
        let mut terminal = false;
        if let Some(job) = self.jobs.get_mut(&id) {
            if !panicked && job.owned.as_ref().is_some_and(|owned| owned.authorized && owned.installed.is_none()) {
                fail_stop("an authorized owned result ended without being installed");
            }
            let state = match result {
                Err(message) => JobState::Failed(bounded(message)),
                Ok(()) if job.stop.load(Ordering::Acquire) && !job.completed => {
                    JobState::Cancelled
                }
                Ok(()) => JobState::Succeeded,
            };
            // Its claims end with its body, as its grant does. A finished
            // step gives them up before this transition
            // (`Shared::finish_step`), so what is dropped here, under the
            // lock, is only what another ending left.
            job.footprint = None;
            if job.children > 0 {
                job.pending = Some(state);
                // It executes nothing more: no project of its own is held
                // up while it waits for its children.
                job.grant = false;
            } else {
                job.settle(state, now);
                terminal = true;
            }
            held = job.held;
            // Whatever capacity the engine still holds for it is released
            // with it: a specification's storage its gate never handed over,
            // and a codec unit granted to a wait its body never took.
            job.specification = None;
            if !matches!(std::mem::replace(&mut job.codec, CodecWait::Idle), CodecWait::Idle) {
                self.reserving.retain(|waiting| *waiting != id);
            }
            if job.continuation {
                // Its started-continuation unit is released with it, an
                // owned result's job's too: the result holds its slot.
                job.unit = None;
                self.continuations -= 1;
            }
        }
        // Its footprint, claims and grant ended with it.
        self.authority_removed(id);
        // The body has returned, so nothing it owned can be acted on by it
        // any more; only a handoff its held record carries outlives it.
        let owned = self.operations.len();
        self.operations
            .retain(|_, owner| owner.job != id || (held && owner.handoff.is_some()));
        // An ownership ended here rather than by its guard: a reader waiting
        // for that operation's settlement reads the records again (EA-13).
        if self.operations.len() != owned {
            self.settled(None);
        }
        // Whatever ended it (its end, a failure, a panic, an entry that could
        // not be made), a child's settlement reaches the job that entered
        // it, under the same lock, so no wakeup is missed.
        if terminal && let Some(parent) = self.jobs.get(&id).and_then(|job| job.parent) {
            self.child_settled(parent, now);
        }
    }

    /// A child of job `parent` settled ([`Execution::enter_child`]): it is
    /// counted, and the parent's join, if it waits in one, ends; a parent
    /// whose body has ended settles with its pending state once it was the
    /// last, and reaches its own parent in turn.
    fn child_settled(&mut self, parent: u64, now: Instant) {
        let Some(job) = self.jobs.get_mut(&parent) else {
            return;
        };
        if job.state != JobState::Running {
            return;
        }
        job.children = job.children.saturating_sub(1);
        if job.pending.is_some() {
            if job.children > 0 {
                return;
            }
            let Some(state) = job.pending.take() else {
                unreachable!("matched above");
            };
            job.settle(state, now);
            if let Some(grandparent) = job.parent {
                self.child_settled(grandparent, now);
            }
            return;
        }
        job.joined += 1;
        if !matches!(job.step, Some(Suspension::Joining(_))) {
            return;
        }
        let Some(Suspension::Joining(continuation)) = job.step.take() else {
            unreachable!("matched above");
        };
        job.joined = 0;
        self.make_ready(parent, continuation, Completion::Joined);
    }

    /// Cancels a queued job so it can never be dispatched; returns its body
    /// so the caller drops it after releasing the lock.
    fn cancel_queued(&mut self, id: u64, now: Instant) -> Option<Work> {
        self.queue.retain(|queued| *queued != id);
        self.wait_ended(id);
        let job = self.jobs.get_mut(&id)?;
        job.settle(JobState::Cancelled, now);
        job.work.take()
    }

    /// Removes terminal records older than the retention period, then the
    /// oldest beyond the count limit. Queued and running jobs, held records
    /// and records whose owned result is not released are never removed;
    /// the last are bounded by the result slots their results hold.
    fn prune(&mut self, now: Instant, limits: &Limits) {
        self.jobs.retain(|_, job| {
            job.kept()
                || job
                    .settled_at
                    .is_none_or(|at| now.saturating_duration_since(at) < limits.terminal_retention)
        });
        let mut terminal: Vec<(Instant, u64)> = self
            .jobs
            .iter()
            .filter(|(_, job)| !job.kept())
            .filter_map(|(id, job)| job.settled_at.map(|at| (at, *id)))
            .collect();
        if terminal.len() > limits.retained_terminal {
            terminal.sort_unstable();
            for (_, id) in &terminal[..terminal.len() - limits.retained_terminal] {
                self.jobs.remove(id);
            }
        }
    }

    fn summary(&self, ledger: &Ledger) -> Summary {
        let mut summary = Summary {
            admission: self.admission,
            queued: self.queue.len(),
            running: 0,
            stopping: 0,
            retained: 0,
            codec: ledger.in_use(Resource::Codecs).count,
            issuing: 0,
            writing: 0,
            retiring: self
                .retirement
                .map(|retirement| retirement.deadline.saturating_duration_since(Instant::now())),
        };
        for job in self.jobs.values() {
            match job.state {
                JobState::Queued => {}
                JobState::Running => {
                    summary.running += 1;
                    summary.issuing += job.issuing;
                    summary.writing += usize::from(job.write.is_some());
                    if job.stop.load(Ordering::Acquire) {
                        summary.stopping += 1;
                    }
                }
                _ => summary.retained += 1,
            }
        }
        summary
    }

    /// Whether any background job is still running; those that ended are
    /// forgotten.
    #[cfg(target_os = "linux")]
    fn background_running(&mut self) -> bool {
        let jobs = &self.jobs;
        self.background
            .retain(|id| jobs.get(id).is_some_and(|job| job.state == JobState::Running));
        !self.background.is_empty()
    }

    /// The background job that job `id` is or was entered by.
    #[cfg(target_os = "linux")]
    fn background_of(&self, id: u64) -> Option<u64> {
        let parent = self.jobs.get(&id).and_then(|job| job.parent);
        std::iter::once(id).chain(parent).find(|job| self.background.contains(job))
    }

    /// Asks the running background jobs, or only `only`, and what they
    /// entered to stop.
    #[cfg(target_os = "linux")]
    fn stop_background(&mut self, only: Option<u64>) {
        let asked: Vec<u64> = self
            .jobs
            .iter()
            .filter(|(id, _)| self.background_of(**id).is_some_and(|background| only.is_none_or(|only| only == background)))
            .filter(|(_, job)| job.state == JobState::Running && !job.stop.swap(true, Ordering::AcqRel))
            .map(|(id, _)| *id)
            .collect();
        for id in asked {
            self.interrupt_reserving(Some(id), false);
        }
    }

    /// The jobs still running, with what they may still have under way.
    fn unfinished(&self) -> Vec<Unfinished> {
        let mut unfinished: Vec<Unfinished> = self
            .jobs
            .iter()
            .filter(|(_, job)| job.state == JobState::Running)
            .map(|(id, job)| Unfinished {
                id: *id,
                kind: job.kind,
                project: job.project.clone(),
                issuing: job.issuing,
                write: job.write,
                operations: self
                    .operations
                    .iter()
                    .filter(|(_, owner)| owner.job == *id)
                    .map(|((_, operation), _)| operation.clone())
                    .collect(),
            })
            .collect();
        unfinished.sort_by_key(|job| job.id);
        unfinished
    }
}

fn bounded(mut message: String) -> String {
    if message.len() > MAX_FAILURE_BYTES {
        let mut end = MAX_FAILURE_BYTES;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
    }
    message
}

pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// The failure a processing body reports, by the precedence every processing
/// job shares. `completed` is the feature's own finding that every required
/// effect of the requested work was applied and registered, whatever its
/// business rules require: generated outputs alone, or source effects too.
/// Completed work is never a failure, whatever a later step reported.
/// Otherwise `failure`, the error that ended the work, comes before
/// `incomplete`, the feature's account of the work it did not complete; with
/// neither, the body settles as its stop decides.
#[cfg_attr(
    not(any(test, target_os = "linux")),
    expect(dead_code, reason = "only Linux bodies settle processing")
)]
pub fn processing_failure(
    completed: bool,
    failure: Option<&str>,
    incomplete: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if completed {
        return None;
    }
    failure.map(str::to_owned).or_else(incomplete)
}

/// The authentication owner's recipient of one continuation's command: the
/// continuation travels with the command, as with the write owner, and is
/// made ready again with the answer.
#[cfg(target_os = "linux")]
struct AuthenticationRecipient {
    engine: Weak<Shared>,
    job: u64,
    request: u64,
    continuation: Box<dyn Continuation>,
}

#[cfg(target_os = "linux")]
impl crate::authentication::owner::Recipient for AuthenticationRecipient {
    /// The engine takes the answer over with the job's continuation: the
    /// answer's reservations stay with it, in the job's record, until the
    /// continuation resumes with it. An engine already gone has no job left
    /// to resume: the answer is handed back, never silently dropped, for
    /// the owner's explicit disposition.
    fn receive(
        self: Box<Self>,
        answer: crate::authentication::owner::Answer,
    ) -> Result<(), crate::authentication::owner::Answer> {
        let AuthenticationRecipient { engine, job, request, continuation } = *self;
        match engine.upgrade() {
            Some(shared) => {
                shared.deliver_authenticated(job, request, continuation, Authenticated::Answered(answer));
                Ok(())
            }
            None => Err(answer),
        }
    }
}

/// Ends the process after an unexpected internal engine failure. Writes go to
/// the unlocked stderr handle so this cannot wait on a lock another thread
/// holds.
pub(crate) fn fail_stop(reason: &str) -> ! {
    let _ = writeln!(
        io::stderr(),
        "creatorcrate-native-worker: job engine failed: {reason}; aborting"
    );
    std::process::abort()
}

/// A poisoned table lock means a transition panicked part-way, so the table
/// may hold an orphaned grant or a half-applied change.
fn unpoisoned<T>(result: Result<T, PoisonError<impl Sized>>) -> T {
    result.unwrap_or_else(|_| fail_stop("the job table lock is poisoned"))
}

struct Shared {
    /// The engine's own handle, from which a parked body starts a thread
    /// for the slot it lends out.
    this: Weak<Shared>,
    /// Every execution thread started, joined by [`Engine::join`]. Locked
    /// only after `table` where both are held.
    threads: Mutex<Vec<JoinHandle<()>>>,
    table: Mutex<Table>,
    /// Signalled when a job may have become dispatchable or the engine stops.
    dispatch: Condvar,
    /// Signalled when a job settles.
    settled: Condvar,
    /// Signalled when capacity is released, a synchronous codec wait was
    /// granted, or a stop may end such a wait.
    codec_free: Condvar,
    /// Signalled when a gate is authorized or a stop may close one.
    gate: Condvar,
    limits: Limits,
    clock: Clock,
    /// The engine's resource capacities and reservations. Its release
    /// notification only signals `dispatch` and `codec_free` and never
    /// takes the table lock, so a reservation may be released with the
    /// table locked.
    resources: Arc<Ledger>,
    /// The result slots taken ([`Limits::result_slots`]); shared with every
    /// owned result's cell, which gives its slot back wherever it is freed.
    results: Arc<ResultSlots>,
    /// The session's write owner, once started ([`Engine::start_writer`]).
    /// Locked only before `table`, never while it is held.
    #[cfg(target_os = "linux")]
    writer: Mutex<Option<Arc<writer::Writer>>>,
    /// What the session holds of its authentication owner, once installed
    /// ([`Engine::install_authentication`]): submission and retirement,
    /// never custody. Locked only before `table`, never while it is held.
    #[cfg(target_os = "linux")]
    authentication: Mutex<Option<crate::authentication::owner::Submitter>>,
    /// The session's published reports (EA-15). Locked only after `table`
    /// where both are held; it never calls into the engine.
    #[cfg(target_os = "linux")]
    reports: crate::reports::ReportStore,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Table> {
        unpoisoned(self.table.lock())
    }

    #[cfg(target_os = "linux")]
    fn writer(&self) -> Option<Arc<writer::Writer>> {
        self.writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    #[cfg(target_os = "linux")]
    fn authentication(&self) -> Option<crate::authentication::owner::Submitter> {
        self.authentication.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Delivers the answer to authentication command `request` of job `id`,
    /// whose continuation becomes ready to resume. Called by the owner's
    /// recipient ([`AuthenticationRecipient`]) on the owner's thread, holding
    /// none of the owner's locks.
    #[cfg(target_os = "linux")]
    fn deliver_authenticated(&self, id: u64, request: u64, continuation: Box<dyn Continuation>, answer: Authenticated) {
        let mut table = self.lock();
        let Some(job) = table.jobs.get_mut(&id) else {
            fail_stop("an authentication answer has no job");
        };
        if !matches!(job.step, Some(Suspension::Authenticating(waited)) if waited == request) {
            fail_stop("an authentication answer for a job not waiting for it");
        }
        table.make_ready(id, continuation, Completion::Authenticated(answer));
        drop(table);
        self.dispatch.notify_all();
    }

    /// Wakes what a look at the capacity waiters served: workers for the
    /// continuations it made ready, and bodies whose codec wait it granted.
    fn wake_granted(&self, table: &mut Table) {
        self.dispatch.notify_all();
        self.wake_codec_waits(table);
    }

    /// Wakes the synchronous codec waits if one of them was granted.
    fn wake_codec_waits(&self, table: &mut Table) {
        if std::mem::take(&mut table.codec_granted) {
            self.codec_free.notify_all();
        }
    }

    /// Records what a continuation step of job `id` established: settles the
    /// job, or suspends its continuation for its wait. Returns the table
    /// locked, for the worker to go on. `panicked`: the step's panic was
    /// contained and `next` reports it.
    fn finish_step(&self, id: u64, next: Next, panicked: bool) -> MutexGuard<'_, Table> {
        let (continuation, wait) = match next {
            Next::Done(result) => {
                // Its last step has returned, so nothing its claims protect
                // is left to do: they are given up first, and dropped
                // outside the lock, as their footprint may be the last owner
                // of a large specification.
                let released = {
                    let mut table = self.lock();
                    let released = table.jobs.get_mut(&id).and_then(|job| job.footprint.take());
                    if released.is_some() {
                        table.authority_removed(id);
                    }
                    released
                };
                drop(released);
                let mut table = self.lock();
                let now = (self.clock)();
                table.settle_execution(id, result, now, panicked);
                table.prune(now, &self.limits);
                self.dispatch.notify_all();
                self.settled.notify_all();
                return table;
            }
            Next::Await(continuation, wait) => (continuation, wait),
        };
        #[cfg(target_os = "linux")]
        let writer = matches!(wait, Wait::Write { .. })
            .then(|| self.writer())
            .flatten();
        #[cfg(target_os = "linux")]
        let authentication = matches!(wait, Wait::Authenticate { .. })
            .then(|| self.authentication())
            .flatten();
        let mut table = self.lock();
        let drained = table.drained(Instant::now());
        let Some(job) = table.jobs.get_mut(&id) else {
            fail_stop("a suspended continuation has no job");
        };
        let stopped = job.stop.load(Ordering::Acquire);
        let phased = job.phased;
        // A footprint a wait carried that the job will not hold: kept in the
        // job's record (`Job::released`), never dropped here under the lock,
        // as it may be the last owner of a large specification.
        let mut unheld: Option<Arc<dyn Footprint>> = None;
        // What a wait for authority is for this job (`Wait::Authorize`): a
        // capacity wait under the grant or the footprint it already holds,
        // a request it can never be granted, or a wait for the claims. A
        // granted job asking for a footprint that names no project (a
        // binding-scoped read beside a grant narrower than its project's, as
        // a category enablement's observation of its directory) is not
        // covered by that grant, which excludes no writer of the binding, so
        // its claims are decided as a phased job's are (`try_claim` decides a
        // binding-scoped write claim the same way).
        let binding_scoped = matches!(&wait, Wait::Authorize { footprint, .. } if footprint.binding().project.is_empty());
        let wait = match wait {
            Wait::Authorize { needs, footprint } if !job.phased && !binding_scoped => {
                unheld = Some(footprint);
                Wait::Reserve {
                    class: Class::Ordinary,
                    needs,
                }
            }
            Wait::Authorize { needs, footprint }
                if job
                    .footprint
                    .as_ref()
                    .is_some_and(|held| std::ptr::addr_eq(Arc::as_ptr(held), Arc::as_ptr(&footprint))) =>
            {
                Wait::Reserve {
                    class: Class::Ordinary,
                    needs,
                }
            }
            wait => wait,
        };
        let unauthorized = matches!(
            &wait,
            Wait::Authorize { footprint, .. }
                if job.footprint.is_some()
                    || (footprint.binding().project != job.project && (job.phased || !binding_scoped))
        );
        // A job that hands over gives up its project grant as it waits with a
        // continuation that no longer needs it: it then acts only under the
        // operations it owns, so it neither holds up the project's later jobs
        // nor waits for them.
        let handed_over = job.handover && !continuation.keeps_grant();
        if handed_over {
            job.handover = false;
            job.grant = false;
        }
        // A join ends at once when no child is outstanding or one settled
        // since the last join, so a settlement before the wait is never
        // missed; otherwise only a child's settlement ends it.
        let joined = matches!(wait, Wait::Join).then(|| {
            let ended = job.children == 0 || job.joined > 0;
            if ended {
                job.joined = 0;
            }
            ended
        });
        let retiring = table.retirement.is_some();
        let interrupted = if retiring {
            Completion::Retired
        } else {
            Completion::Stopped
        };
        // Ordinary capacity is for new or not yet issued work, and an entry
        // enters new work, which a stop or retirement ends; protected
        // capacity completes work under way, which only the end of the
        // drain does.
        let protected_claim = matches!(&wait, Wait::Claim { footprint: Some(_), .. }) && !phased;
        let ended = match wait {
            Wait::Reserve {
                class: Class::Ordinary | Class::Entry,
                ..
            } => stopped || retiring,
            Wait::Reserve { class: Class::Protected, .. } => drained,
            Wait::Authorize { .. } => stopped || retiring,
            Wait::Claim { .. } if protected_claim => drained,
            Wait::Claim { .. } | Wait::Settle { .. } => stopped || retiring,
            _ => false,
        };
        if handed_over {
            table.authority_removed(id);
        }
        let suspension = match wait {
            Wait::Yield => Suspension::Ready(continuation, Completion::Resumed),
            Wait::Join if joined == Some(true) => Suspension::Ready(continuation, Completion::Joined),
            Wait::Join => Suspension::Joining(continuation),
            Wait::Authorize { footprint, .. } if unauthorized => {
                unheld = Some(footprint);
                Suspension::Ready(continuation, Completion::Unauthorized)
            }
            Wait::Authorize { footprint, .. } if ended => {
                unheld = Some(footprint);
                Suspension::Ready(continuation, interrupted)
            }
            Wait::Claim { footprint, .. } if ended => {
                unheld = footprint;
                Suspension::Ready(continuation, interrupted)
            }
            Wait::Reserve { .. } | Wait::Settle { .. } if ended => Suspension::Ready(continuation, interrupted),
            // Decided as the job suspends, so a release since its refused
            // claim is never missed.
            Wait::Claim { index, footprint } => match table.try_claim(id, index, footprint.as_ref()) {
                Ok(()) => {
                    if let Some(job) = table.jobs.get_mut(&id) {
                        job.released = footprint;
                    }
                    Suspension::Ready(continuation, Completion::Claimed)
                }
                Err(ClaimRefused::Conflict { .. }) => Suspension::Claiming {
                    continuation,
                    index,
                    footprint,
                },
                Err(_) => {
                    if let Some(job) = table.jobs.get_mut(&id) {
                        job.released = footprint;
                    }
                    Suspension::Ready(continuation, Completion::Unauthorized)
                }
            },
            // No lost wake: a commit or an ownership end after the records
            // the job read has advanced the epoch it observed.
            Wait::Settle {
                generation,
                operation,
                observed,
            } => {
                let key: &dyn OperationKey = &(&*generation, &*operation);
                if table.settlements != observed {
                    Suspension::Ready(continuation, Completion::Settled)
                } else if !table.operations.contains_key(key) {
                    Suspension::Ready(continuation, Completion::Unowned)
                } else {
                    Suspension::Settling {
                        continuation,
                        generation,
                        operation,
                    }
                }
            }
            Wait::Reserve { class, needs } => self.reserve_or_wait(&mut table, id, continuation, class, needs, None),
            Wait::Authorize { needs, footprint } => {
                // A footprint given up before is asked for again with its
                // reads released; it is to be judged by what it would hold.
                footprint.grant_reads(&Engaged::new());
                self.reserve_or_wait(&mut table, id, continuation, Class::Ordinary, needs, Some(footprint))
            }
            #[cfg(target_os = "linux")]
            Wait::Write { class, reservation } => {
                let refused = |refusal: Refusal,
                               continuation: Box<dyn Continuation>,
                               reservation: Reservation| {
                    Suspension::Ready(
                        continuation,
                        Completion::Written(Written {
                            request: None,
                            outcome: WriteOutcome::NotAttempted(refusal),
                            uncertain: false,
                            reservation,
                        }),
                    )
                };
                if !reservation.is_of(&self.resources)
                    || reservation.holds(Resource::DatabaseRequests).count == 0
                {
                    refused(Refusal::Unreserved, continuation, reservation)
                } else if let Some(writer) = writer {
                    let identity = continuation.identity();
                    match writer.submit(id, identity, class, continuation, reservation) {
                        Ok(request) => {
                            #[cfg(test)]
                            crate::allocations::accepted();
                            Suspension::Writing(request)
                        }
                        Err((refusal, continuation, reservation)) => {
                            refused(refusal, continuation, reservation)
                        }
                    }
                } else {
                    refused(Refusal::NoWriter, continuation, reservation)
                }
            }
            #[cfg(target_os = "linux")]
            Wait::Authenticate { command, reservation } => {
                use crate::authentication::owner::Rejection;
                let refused = |rejection, command, reservation, continuation| {
                    Suspension::Ready(continuation, Completion::Authenticated(Authenticated::Refused { rejection, command, reservation }))
                };
                match authentication {
                    // The recipient's delivery takes the table lock, held
                    // here until the job records this suspension.
                    Some(owner) => {
                        let recipient = AuthenticationRecipient {
                            engine: self.this.clone(),
                            job: id,
                            request: 0,
                            continuation,
                        };
                        let bind = |recipient: &mut AuthenticationRecipient, request| recipient.request = request;
                        match owner.submit_with(command, reservation, recipient, bind) {
                            Ok(request) => Suspension::Authenticating(request),
                            Err((rejection, command, reservation, recipient)) => {
                                refused(rejection, command, reservation, recipient.continuation)
                            }
                        }
                    }
                    None => refused(Rejection::Ended, command, reservation, continuation),
                }
            }
        };
        if let Some(footprint) = unheld {
            let Some(job) = table.jobs.get_mut(&id) else {
                fail_stop("a suspended continuation has no job");
            };
            // Taken by the worker that resumes the job, before this wait.
            debug_assert!(job.released.is_none(), "a released footprint was not dropped");
            job.released = Some(footprint);
        }
        if !table.jobs.contains_key(&id) {
            fail_stop("a suspended continuation has no job");
        }
        table.suspended += 1;
        match suspension {
            Suspension::Ready(continuation, completion) => {
                table.make_ready(id, continuation, completion);
            }
            suspension => {
                // Since when it waits, which orders it with what else waits
                // for authority.
                let since = table.next_readiness();
                match suspension {
                    Suspension::Reserving { .. } => table.reserving.push_back(id),
                    Suspension::Claiming { .. } => {
                        debug_assert!(table.claiming.len() < table.claiming.capacity(), "the claim waiters would grow");
                        table.claiming.push_back(id);
                    }
                    Suspension::Settling { .. } => {
                        debug_assert!(table.settling.len() < table.settling.capacity(), "the settlement waiters would grow");
                        table.settling.push_back(id);
                    }
                    _ => {}
                }
                if let Some(job) = table.jobs.get_mut(&id) {
                    #[cfg(target_os = "linux")]
                    if matches!(suspension, Suspension::Writing(_)) {
                        job.write = Some(WriteView::Accepted);
                    }
                    job.ready_at = since;
                    job.step = Some(suspension);
                }
            }
        }
        self.wake_granted(&mut table);
        table
    }

    /// The immediate attempt of job `id`'s capacity wait for `needs` of
    /// `class`, made under the table lock as the job suspends: an older
    /// waiter is served first, and this one queues behind it if it needs
    /// what that one keeps. With `footprint` (a phased job's
    /// [`Wait::Authorize`]) it is served only while the footprint is
    /// authorizable, judged by the same rule as the queued look
    /// ([`Table::excluder`]), and its claims are then held from the same
    /// transition; while it is not, nothing is reserved, so nothing is aged
    /// by it either.
    fn reserve_or_wait(
        &self,
        table: &mut Table,
        id: u64,
        continuation: Box<dyn Continuation>,
        class: Class,
        needs: Vec<(Resource, Need)>,
        footprint: Option<Arc<dyn Footprint>>,
    ) -> Suspension {
        let (blocked, _) = table.grant_reservations(&self.resources);
        // Judged once, at the epoch it is judged in, and kept if it waits
        // (F3): its first look does not judge it again.
        let excluder = footprint.as_deref().and_then(|footprint| {
            let job = table.jobs.get(&id)?;
            table.excluder(id, &job.project, footprint).or_else(|| {
                held_back(job, footprint)
                    .then(|| table.kept_back(id, u64::MAX, &job.project, Some(footprint), &self.resources))
                    .flatten()
            })
        });
        let judged = (table.authority, excluder);
        let open = excluder.is_none();
        let reserved = match (self.resources.check(class, &needs), blocked.first(&self.resources, class, &needs)) {
            (Err(exhausted), _) if exhausted.never => Some(Err(exhausted)),
            // Kept behind an older waiter, short of capacity, or its claims
            // not authorizable: it waits, nothing debited.
            (_, Some(_)) => None,
            (_, None) if !open => None,
            (_, None) => match Table::reserve_unaged(&self.resources, class, &needs) {
                Err(exhausted) if !exhausted.never => None,
                Err(exhausted) => Some(Err(exhausted)),
                Ok(reserved) => Some(Ok(reserved)),
            },
        };
        match reserved {
            Some(Ok((reservation, taken, left))) => {
                // F1: installed in the same transition and before aging, so
                // no older waiter it excludes counts as bypassed.
                if let Some(footprint) = footprint {
                    table.install(id, Arc::clone(&footprint));
                    table.passed_by(id, u64::MAX, Some(footprint.as_ref()));
                }
                table.age_past(&self.resources, class, &taken, &left);
                Suspension::Ready(continuation, Completion::Reserved(reservation))
            }
            Some(Err(exhausted)) => {
                if let Some(job) = table.jobs.get_mut(&id) {
                    job.released = footprint;
                }
                Suspension::Ready(continuation, Completion::Unreservable(exhausted))
            }
            None => {
                // EA-15: as in the look at the waiters, a waiter short of
                // report bytes asks the store to evict eligible reports.
                let reports = resources::wanted(&needs)[Resource::Reports.index()].bytes;
                if reports > 0
                    && matches!(
                        self.resources.check(class, &needs),
                        Err(resources::Exhausted { resource: Resource::Reports, never: false })
                    )
                {
                    table.report_pressure = table.report_pressure.max(reports);
                }
                Suspension::Reserving {
                    continuation,
                    class,
                    needs,
                    aged: false,
                    footprint,
                    eligible: judged,
                }
            }
        }
    }

    /// Whether the write owner may attempt `request` for job `id`, which
    /// waits for it, under `identity`: the job's own operation and the owner's
    /// `generation`. The job's continuation is with the owner, so nothing of
    /// the job can change this before the attempt.
    #[cfg(target_os = "linux")]
    fn authorize(
        &self,
        id: u64,
        request: RequestId,
        identity: &Identity,
        generation: &str,
    ) -> Result<(), Refusal> {
        let table = self.lock();
        let waiting = table.jobs.get(&id).is_some_and(|job| {
            job.state == JobState::Running
                && matches!(job.step, Some(Suspension::Writing(waited)) if waited == request)
        });
        if !waiting {
            fail_stop("a write request's job does not wait for it");
        }
        if identity
            .generation
            .as_deref()
            .is_some_and(|given| given != generation)
        {
            return Err(Refusal::GenerationMismatch);
        }
        if let Some(operation) = &identity.operation {
            let Some(given) = &identity.generation else {
                return Err(Refusal::Unauthorized);
            };
            let key: &dyn OperationKey = &(&**given, &**operation);
            let owned = table
                .operations
                .get(key)
                .is_some_and(|owner| owner.job == id);
            if !owned {
                return Err(Refusal::Unauthorized);
            }
        }
        Ok(())
    }

    /// Delivers the completion of `request` to job `id`, whose continuation
    /// becomes ready to resume.
    #[cfg(target_os = "linux")]
    fn deliver(&self, id: u64, request: RequestId, continuation: Box<dyn Continuation>, written: Written) {
        let mut table = self.lock();
        let Some(job) = table.jobs.get_mut(&id) else {
            fail_stop("a write completion has no job");
        };
        if !matches!(job.step, Some(Suspension::Writing(waited)) if waited == request) {
            fail_stop("a write completion for a job not waiting for it");
        }
        job.write = None;
        // A write of an operation that may have committed (committed, or
        // failed after possibly committing) may have settled durable
        // obligations a reader waits for (EA-13); one not attempted changed
        // nothing. A waiter woken in vain reads the records and waits again.
        let attempted = !matches!(written.outcome, WriteOutcome::NotAttempted(_));
        let identity = continuation.identity();
        table.make_ready(id, continuation, Completion::Written(written));
        if attempted
            && let (Some(generation), Some(operation)) = (identity.generation.as_deref(), identity.operation.as_deref())
        {
            table.settled(Some((generation, operation)));
        }
        drop(table);
        drop(identity);
        self.dispatch.notify_all();
    }

    /// Notes that the write owner holds `request` of job `id` again after a
    /// recoverable failure of `class`, so the job reports it deferred.
    #[cfg(target_os = "linux")]
    fn deferred(
        &self,
        id: u64,
        request: RequestId,
        class: crate::persistence::Failure,
        uncertain: bool,
        reopening: bool,
    ) {
        let mut table = self.lock();
        if let Some(job) = table.jobs.get_mut(&id)
            && matches!(job.step, Some(Suspension::Writing(waited)) if waited == request)
        {
            job.write = Some(WriteView::Deferred {
                reason: class.name(),
                uncertain,
                reopening,
            });
        }
    }

    /// The write owner of `generation` found its authority permanently
    /// invalid: from now on no physical call of that generation is issued
    /// ([`Execution::issue`]), as nothing it returned could be recorded. A
    /// call already issued keeps its permit and returns its outcome. Other
    /// generations are unaffected; the first invalidation stands.
    #[cfg(target_os = "linux")]
    fn invalidate_authority(&self, generation: &str) {
        let mut table = self.lock();
        if table.unrecordable.is_none() {
            table.unrecordable = Some(generation.to_owned());
        }
    }

    /// Locks the table with expired records already pruned, so callers never
    /// observe a record past its retention.
    fn lock_pruned(&self) -> (MutexGuard<'_, Table>, Instant) {
        let mut table = self.lock();
        let now = (self.clock)();
        table.prune(now, &self.limits);
        (table, now)
    }

    fn threads_lock(&self) -> MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.threads.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts an execution thread, counted in `table`.
    fn start_thread(&self, table: &mut Table) -> io::Result<()> {
        let shared = self.this.upgrade().ok_or_else(|| io::Error::other("the engine is gone"))?;
        let handle = thread::Builder::new()
            .name(format!("creatorcrate-job-{}", table.started + 1))
            .spawn(move || {
                // A panic outside a job body (for example while settling, or
                // from a panic payload's destructor) would leave its job
                // `running` with grants that are never released. The payload
                // is kept alive so its destructor cannot run.
                if let Err(_payload) = panic::catch_unwind(AssertUnwindSafe(|| execute(&shared))) {
                    fail_stop("an execution thread failed outside a job body");
                }
            })?;
        table.started += 1;
        table.threads += 1;
        let mut handles = self.threads_lock();
        // A thread that has exited needs no join: its handle is reclaimed
        // here rather than kept until the session ends.
        handles.retain(|handle| !handle.is_finished());
        handles.push(handle);
        Ok(())
    }

    /// Parks the running body calling it: its execution slot is lent out,
    /// and a thread started for it if no idle one is left. Returns whether
    /// the body parked. Once the session stops admitting work, or if no
    /// thread can be started for the slot, the body keeps it instead: a lent
    /// slot nothing can use would only make its resumption wait.
    fn park(&self, table: &mut Table) -> bool {
        let slots = self.limits.execution_threads;
        if table.retired || table.admission == Admission::Stopping || slots == 0 {
            return false;
        }
        if table.threads < table.parked + 1 + slots && self.start_thread(table).is_err() {
            let _ = writeln!(
                io::stderr(),
                "creatorcrate-native-worker: no thread could be started for a parked job; \
                 it keeps its execution slot"
            );
            return false;
        }
        table.parked += 1;
        self.dispatch.notify_all();
        true
    }

    /// Ends the parking of a body: it waits for a free execution slot, ahead
    /// of every queued job, and takes it. After the session retired it takes
    /// none, as nothing is selected any more.
    fn resume<'t>(&self, mut table: MutexGuard<'t, Table>) -> MutexGuard<'t, Table> {
        table.resuming += 1;
        while !table.retired && table.slots_in_use() >= self.limits.execution_threads {
            table = unpoisoned(self.dispatch.wait(table));
        }
        table.resuming -= 1;
        table.parked -= 1;
        // A thread started for the lent slot may now be left over.
        self.dispatch.notify_all();
        table
    }
}

/// Handle given to a running body: the cooperative stop signal and the job's
/// progress.
pub struct Execution<'a> {
    shared: &'a Shared,
    id: u64,
    stop: Arc<AtomicBool>,
    specification: Mutex<Option<Specification>>,
}

impl Execution<'_> {
    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// The executing job's ID.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// The session it executes in ([`Engine::session`]).
    #[cfg(test)]
    pub(crate) fn session(&self) -> u64 {
        self.shared.lock().nonce
    }

    /// Whether a job runs under the grant of `project` now, or has claimed all
    /// of its storage. A claim of single names in it does not count, here as in
    /// [`Engine::enter_background`]: who asks acts under no grant but under
    /// claims and operations of its own, which are decided against those names
    /// one by one, and would otherwise wait for as long as any file of the
    /// project is being changed.
    #[cfg(target_os = "linux")]
    pub(crate) fn granted(&self, project: &str) -> bool {
        self.shared
            .lock()
            .jobs
            .values()
            .any(|job| job.state == JobState::Running && (job.grant && job.project == project || job.has_whole(project)))
    }

    /// Claims the whole binding `footprint` names, at once or not at all:
    /// whether this job, which holds no footprint, does so now. Refused while a
    /// running job has the grant of the binding's project, or `grant`, or holds
    /// a footprint of the binding. While it is held no job of the project is
    /// selected and no claim of the binding is given; it is given up with
    /// [`Execution::release_footprint`] or as the job ends. A waiting job holds
    /// nothing and is in the way only where such a claim has passed it before,
    /// so that claims that follow one another do not keep it waiting for ever
    /// (see "Bounded progression" in the module documentation).
    #[cfg(target_os = "linux")]
    pub(crate) fn engage(&self, footprint: Arc<dyn Footprint>, grant: &str) -> bool {
        let mut table = self.shared.lock();
        let project = footprint.binding().project;
        let taken = |job: &Job| job.state == JobState::Running && job.grant && job.project == grant;
        let kept_back = |job: &Job| {
            held_back(job, footprint.as_ref())
                && table
                    .kept_back(self.id, u64::MAX, &job.project, Some(footprint.as_ref()), &self.shared.resources)
                    .is_some()
        };
        if table.retirement.is_some()
            || table.jobs.get(&self.id).is_none_or(|job| job.footprint.is_some())
            || table.excluder(self.id, project, footprint.as_ref()).is_some()
            || table.jobs.values().any(taken)
            || table.jobs.get(&self.id).is_some_and(kept_back)
        {
            // Dropped after the table is unlocked (F8).
            drop(table);
            return false;
        }
        table.install(self.id, Arc::clone(&footprint));
        table.passed_by(self.id, u64::MAX, Some(footprint.as_ref()));
        true
    }

    /// Whether `needs` could ever be reserved for `class` beside what the
    /// job holds of `class` and keeps while it waits, `beside`
    /// ([`Ledger::satisfiable_beside`]). Nothing is reserved.
    #[cfg(target_os = "linux")]
    pub(crate) fn satisfiable_beside(
        &self,
        class: Class,
        needs: &[(Resource, Need)],
        beside: &[(Resource, Need)],
    ) -> Result<(), resources::Exhausted> {
        self.shared.resources.satisfiable_beside(class, needs, beside)
    }

    /// The job's stop, to observe inside a step that cannot reach a step
    /// boundary soon, such as a SQLite statement's progress handler; never
    /// set through it.
    pub fn stop_signal(&self) -> crate::persistence::StopSignal {
        crate::persistence::StopSignal::new(Arc::clone(&self.stop))
    }

    /// Takes the specification a gated job received at its gate; `None` for
    /// a job admitted without a gate, and after it was taken.
    #[cfg_attr(
        not(any(test, target_os = "linux")),
        expect(dead_code, reason = "only Linux bodies read a specification")
    )]
    #[cfg(test)]
    pub fn specification(&self) -> Option<Specification> {
        self.specification
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Waits at the job's gate until the client authorizes execution, and
    /// returns the complete specification, or `None` once a stop is
    /// requested, which closes the gate and releases what was received. A
    /// stop wins over an authorization the body has not yet taken, so a job
    /// cancelled before it began never begins.
    fn wait_at_gate(&self) -> Option<Specification> {
        let mut table = self.shared.lock();
        loop {
            // Checked under the lock that `cancel` and `shutdown` hold when
            // they set the stop, and they notify after it, so no wakeup is
            // lost.
            let job = table.jobs.get_mut(&self.id)?;
            if self.stop_requested() {
                job.gate = Some(Gate::Closed);
                return None;
            }
            match job.gate.take() {
                Some(Gate::Authorized(specification)) => {
                    job.gate = Some(Gate::Passed);
                    return Some(specification);
                }
                gate => job.gate = gate,
            }
            table = unpoisoned(self.shared.gate.wait(table));
        }
    }

    /// Presents `registration` at the job's gate and waits until the client
    /// reports how its registration attempt ended or the session retires. A
    /// stop requested before the presentation returns `Withheld` without
    /// presenting, so nothing can be attempted. Once presented, the client
    /// may have started its transaction, which no stop can withdraw:
    /// releasing the project grant or the operation's ownership before the
    /// report would let another job act while it is outstanding, so both are
    /// held. The wait is the client's database settlement, so the body is
    /// parked meanwhile and its execution slot serves other work; it resumes
    /// once a slot is free. Either way the caller settles from the durable
    /// records, never from the report.
    pub fn await_registration(&self, registration: Registration) -> RegistrationWait {
        let mut table = self.shared.lock();
        let token = table.token(self.id);
        // A retirement is recorded with the stop it requests (`retire`), so
        // a stop seen here without it was requested.
        let retired = table.retired;
        let Some(job) = table.jobs.get_mut(&self.id) else {
            return RegistrationWait::Retired;
        };
        if retired {
            return RegistrationWait::Retired;
        }
        if self.stop_requested() {
            return RegistrationWait::Withheld;
        }
        // Only a gated job that has passed its gate has one here.
        let gated = job.gate.is_some();
        job.gate = Some(Gate::Registering {
            token,
            registration,
            gated,
        });
        let parked = self.shared.park(&mut table);
        let ended = loop {
            // Checked under the lock that retirement and `registered` hold,
            // and they notify after it.
            let retired = table.retired;
            let Some(job) = table.jobs.get_mut(&self.id) else {
                break RegistrationWait::Retired;
            };
            match job.gate.take() {
                Some(Gate::Attempted { attempt, gated }) => {
                    job.gate = gated.then_some(Gate::Passed);
                    break RegistrationWait::Reported(attempt);
                }
                Some(Gate::Registering { gated, .. }) if retired => {
                    job.gate = gated.then_some(Gate::Passed);
                    break RegistrationWait::Retired;
                }
                gate => job.gate = gate,
            }
            table = unpoisoned(self.shared.gate.wait(table));
        };
        if parked {
            drop(self.shared.resume(table));
        }
        ended
    }

    /// Records progress. Completed work never decreases: an update below the
    /// current count, or above its own total, is ignored.
    pub fn progress(&self, completed: u64, total: u64) {
        if completed > total {
            return;
        }
        let mut table = self.shared.lock();
        if let Some(job) = table.jobs.get_mut(&self.id)
            && job.state == JobState::Running
            && completed >= job.progress.completed
        {
            job.progress = Progress { completed, total };
        }
    }

    /// Declares the job's work complete, as its authoritative outcome
    /// established it (a committed transaction, a reported legacy outcome):
    /// a stop accepted before or after this interrupted none of that work, so
    /// it no longer turns the job's success into `cancelled`. Only the domain
    /// declares it, and only for the whole of its requested work: one
    /// committed member of a multi-member operation is not the operation's
    /// completion. A stop never overrides it, but an error still fails the
    /// job.
    pub fn complete(&self) {
        let mut table = self.shared.lock();
        if let Some(job) = table.jobs.get_mut(&self.id)
            && job.state == JobState::Running
        {
            job.completed = true;
        }
    }

    /// Authorizes exactly one consequential physical call of this job: the
    /// admitted call `scope` names, of an operation the job owns (AR-04). It
    /// is refused once retirement has begun, in the same critical section
    /// that closes physical issue, so no call starts after that transition;
    /// a call authorized before it may still return, and its outcome be
    /// recorded while the drain lasts. Admission is not issue: a call admitted
    /// but refused here was never issued, and its items are known not
    /// applied. The permit borrows the step's execution, so it never outlives
    /// the step that acquired it and cannot be held across a wait; the call
    /// it authorizes consumes it (`durable::resumable::Operation`), so it
    /// authorizes no later effect.
    #[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
    pub fn issue(&self, scope: IssueScope) -> Result<Issue<'_>, IssueRefused> {
        let mut table = self.shared.lock();
        if table.retirement.is_some() {
            return Err(IssueRefused::Retiring);
        }
        // Checked in the same critical section that grants the permit, so a
        // call admitted before the authority was found invalid and not yet
        // issued is never issued after it.
        if table
            .unrecordable
            .as_ref()
            .is_some_and(|generation| *generation == scope.generation)
        {
            return Err(IssueRefused::Unrecordable);
        }
        let key: &dyn OperationKey = &(scope.generation.as_str(), scope.operation.as_str());
        let owned = table
            .operations
            .get(key)
            .is_some_and(|owner| owner.job == self.id && owner.handoff.is_none());
        // An effect names its items; a cleanup action exactly one item, or
        // none for the private directory alone.
        let named = match &scope.action {
            IssueAction::Effect => scope.count > 0,
            IssueAction::Cleanup {
                action: CleanupAction::RemoveDirectory | CleanupAction::ClearPreparation,
                ..
            } => scope.count == 0,
            IssueAction::Cleanup { .. } => scope.count == 1,
        };
        if !owned || !named {
            return Err(IssueRefused::NotOwned);
        }
        let Some(job) = table.jobs.get_mut(&self.id) else {
            fail_stop("a running job has no record");
        };
        // A phased job acts under its footprint or not at all: declaring the
        // phase authorizes nothing physical.
        if job.phased && job.footprint.is_none() {
            return Err(IssueRefused::NotOwned);
        }
        // A restoration recreates an entry of the project that a live read
        // may hold (F2-B, EA-14): not being phased authorizes nothing, so it
        // is issued only under the project's grant or a claimed write of
        // that very entry ([`Wait::Claim`]).
        if let IssueAction::Cleanup {
            action: CleanupAction::Restore,
            target,
            ..
        } = &scope.action
            && !job.grant
        {
            let covered = job.footprint.as_deref().is_some_and(|own| {
                let names = own.binding().names;
                let mut covered = false;
                own.writes(&mut |path, _| {
                    covered = authority::relation(path, target, names) == authority::Relation::Same;
                    covered
                });
                covered
            });
            if !covered {
                return Err(IssueRefused::NotOwned);
            }
        }
        job.issuing += 1;
        Ok(Issue {
            shared: self.shared,
            id: self.id,
            scope,
        })
    }

    /// Claims planned write `index` of the footprint this job holds (see
    /// "Exact operation authority" in the module documentation), decided at
    /// once in one critical section: refused, holding nothing more, where
    /// another job holds a read of the entry it writes, a read beneath an
    /// entry it vacates, or the whole binding; otherwise held from now until
    /// the job's last step has returned. Made immediately before the write's
    /// durable admission, which decides it against other writes, so live
    /// and durable protection join with no interval between them. A job
    /// holding its project's grant, or acting under operations it owns
    /// (a protected entry or child), is covered already; a phased job
    /// holding no footprint is refused.
    pub fn claim_write(&self, index: usize) -> Result<(), ClaimRefused> {
        let mut table = self.shared.lock();
        let Some(job) = table.jobs.get(&self.id) else {
            fail_stop("a running job has no record");
        };
        if !job.phased {
            return Ok(());
        }
        // A refused claim holds nothing; the job may wait for it
        // ([`Wait::Claim`]), decided again as it suspends.
        table.try_claim(self.id, index, None)
    }

    /// Gives up planned write `index`, claimed and then refused by its
    /// durable admission, so nothing of it is applied or pending.
    pub fn release_write(&self, index: usize) {
        let mut table = self.shared.lock();
        // A further owner of the footprint the job keeps (F8).
        let own = table.jobs.get(&self.id).and_then(|job| job.footprint.clone());
        match own.as_deref() {
            Some(own) => {
                own.hold_write(&Engaged::new(), index, false);
                match own.planned(index) {
                    Some((path, vacates)) => table.write_changed(self.id, own, path, vacates, false),
                    None => table.authority_removed(self.id),
                }
            }
            None => table.authority_removed(self.id),
        }
        drop(table);
        drop(own);
        // A waiter whose reads it excluded is judged again at the next look.
        self.shared.dispatch.notify_all();
    }

    /// Gives up every read of the footprint this job holds, once no read is
    /// left to make.
    pub fn release_reads(&self) {
        let mut table = self.shared.lock();
        if let Some(own) = table.jobs.get(&self.id).and_then(|job| job.footprint.as_deref()) {
            own.release_reads(&Engaged::new());
        }
        table.authority_removed(self.id);
        drop(table);
        self.shared.dispatch.notify_all();
    }

    /// Gives up the whole footprint this job holds, its reads and any claim,
    /// before it waits for a durable settlement its reads depend on (EA-13)
    /// or once a recovered write it claimed has been recorded (EA-14): from
    /// then on it holds no exact authority, and may ask for it again
    /// ([`Wait::Authorize`], [`Wait::Claim`]). Dropped after the table is
    /// unlocked (F8).
    pub fn release_footprint(&self) {
        let released = {
            let mut table = self.shared.lock();
            let released = table.jobs.get_mut(&self.id).and_then(|job| job.footprint.take());
            if let Some(released) = released.as_deref() {
                released.release_reads(&Engaged::new());
                let mut index = 0;
                while let Some(_) = released.planned(index) {
                    released.hold_write(&Engaged::new(), index, false);
                    index += 1;
                }
                table.authority_removed(self.id);
            }
            released
        };
        drop(released);
        self.shared.dispatch.notify_all();
    }

    /// Gives up the write claim a job that is not phased took with a
    /// [`Wait::Claim`] of its own footprint (a restoration's, EA-14), once
    /// the call it covered has returned. A phased job's footprint, and a
    /// granted job's grant, are kept: they are not this claim's.
    pub fn release_recovered(&self) {
        let released = {
            let mut table = self.shared.lock();
            let released = table
                .jobs
                .get_mut(&self.id)
                .filter(|job| !job.phased)
                .and_then(|job| job.footprint.take());
            if let Some(released) = released.as_deref() {
                released.hold_write(&Engaged::new(), 0, false);
                table.authority_removed(self.id);
            }
            released
        };
        if released.is_some() {
            drop(released);
            self.shared.dispatch.notify_all();
        }
    }

    /// The settlement epoch as of now ([`Wait::Settle`]). Read before the
    /// write that observes the records is submitted: every write committed
    /// after that transaction advances the epoch after this read, so a wait
    /// registered with it misses none (one committed before it at worst
    /// wakes the job once more).
    pub fn settlement_epoch(&self) -> u64 {
        self.shared.lock().settlements
    }

    /// Settles a processing body from what it established, by the precedence
    /// every processing job shares ([`processing_failure`]), and returns the
    /// body's result. Once the feature's own rules find the requested work
    /// `completed`, the body declares it so, as its durable outcome
    /// established: a stop accepted while it ran, which interrupted none of
    /// that work, does not turn its success into `cancelled`, and the
    /// `failure` of a later step is reported to diagnostics as an obligation
    /// left to recovery and to the session's own retirement. `subject` names
    /// the work in that report.
    #[cfg_attr(
        not(any(test, target_os = "linux")),
        expect(dead_code, reason = "only Linux bodies settle processing")
    )]
    pub fn settle_processing(
        &self,
        subject: &str,
        completed: bool,
        failure: Option<&str>,
        incomplete: impl FnOnce() -> Option<String>,
    ) -> Result<(), String> {
        if completed {
            self.complete();
            if let Some(outstanding) = failure {
                let _ = writeln!(
                    io::stderr(),
                    "creatorcrate-native-worker: {subject} completed; outstanding: {outstanding}"
                );
            }
        }
        processing_failure(completed, failure, incomplete).map_or(Ok(()), Err)
    }

    /// Retains `result` for the job's terminal record, replacing anything
    /// retained before. It is reported only once the job has settled, so a
    /// result is never mistaken for the outcome of a body still running.
    /// A result-bearing job's result is its owned result alone
    /// ([`Execution::install`]): nothing is retained beside it.
    pub fn retain(&self, result: Arc<dyn Any + Send + Sync>) {
        let mut table = self.shared.lock();
        if let Some(job) = table.jobs.get_mut(&self.id)
            && job.state == JobState::Running
            && job.owned.is_none()
        {
            job.result = Some(Retained(result));
        }
    }

    /// Retains `result` as `retain` does, and holds the record once terminal
    /// until the client releases it, so neither its age nor later records
    /// remove it while the client still uses it. Only this job's hold is set:
    /// a hold belongs to the job that retained it, so no other job's hold,
    /// of the same project or another, is affected.
    pub fn retain_held(&self, result: Arc<dyn Any + Send + Sync>) {
        let mut table = self.shared.lock();
        if let Some(job) = table.jobs.get_mut(&self.id)
            && job.state == JobState::Running
            && job.owned.is_none()
        {
            job.result = Some(Retained(result));
            job.held = true;
        }
    }

    /// Retains `result` held, as [`Execution::retain_held`] does, and hands
    /// the ownership `authority` to the outstanding request `request` the
    /// record then carries, in one transition: the ownership outlives the job
    /// until the job that settles the request takes it over or the record is
    /// released. That is the job's whole work, so a later stop no longer
    /// turns it into `cancelled`. Once a stop was accepted nothing is
    /// retained or handed over and the ownership ends here, so a cancelled
    /// job leaves no operation owned by a request its client was never given.
    /// Returns whether it was handed over.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn retain_request(&self, result: Arc<dyn Any + Send + Sync>, authority: Authority, request: String) -> bool {
        let mut table = self.shared.lock();
        // Decided under the lock that `cancel` and a retirement hold when
        // they set the stop.
        let handed = !self.stop_requested()
            && authority.job == self.id
            && table.jobs.get(&self.id).is_some_and(|job| job.state == JobState::Running && job.owned.is_none())
            && match table.operations.get_mut(&authority.key) {
                Some(owner) if owner.job == self.id && owner.handoff.is_none() => {
                    owner.handoff = Some(request);
                    true
                }
                _ => false,
            };
        if handed && let Some(job) = table.jobs.get_mut(&self.id) {
            job.result = Some(Retained(result));
            job.held = true;
            job.completed = true;
        }
        drop(table);
        // Locks the table to end an ownership that was not handed over.
        drop(authority);
        handed
    }

    /// Whether `coverage` may cover an owned result: ordinary capacity of
    /// this engine, never protected (D3-R1) or another engine's.
    fn foreign(&self, coverage: &Reservation) -> bool {
        coverage.class() != Class::Ordinary
            || (!coverage.is_of(&self.shared.resources) && Resource::ALL.iter().any(|r| !coverage.holds(*r).is_zero()))
    }

    /// Establishes, before this job's physical authorization, its authority
    /// to install its owned result later ([`Execution::install`]) with part
    /// of `coverage`: `Ok(true)` once it is authorized, `Ok(false)` for a
    /// job that bears no owned result, which reports its outcome as before,
    /// and refused, changing nothing, while the job is not running, already
    /// authorized or installed, or for coverage no result may hold. Once
    /// authorized, an installation by this job is never refused: what could
    /// refuse it was checked here, before any effect, so a refusal then
    /// would be a broken invariant and fail-stops.
    pub fn authorize_result(&self, coverage: &Reservation) -> Result<bool, NotInstalled> {
        let foreign = self.foreign(coverage);
        let mut table = self.shared.lock();
        let Some(job) = table.jobs.get_mut(&self.id) else {
            return Ok(false);
        };
        let running = job.state == JobState::Running;
        let Some(owned) = job.owned.as_mut() else {
            return Ok(false);
        };
        if !running {
            Err(NotInstalled::NotRunning)
        } else if owned.authorized || owned.installed.is_some() {
            Err(NotInstalled::Installed)
        } else if foreign {
            Err(NotInstalled::Coverage)
        } else {
            owned.authorized = true;
            Ok(true)
        }
    }

    /// Whether this job is authorized to install its owned result
    /// ([`Execution::authorize_result`]) and has not installed it yet.
    pub fn bears_result(&self) -> bool {
        let table = self.shared.lock();
        table
            .jobs
            .get(&self.id)
            .and_then(|job| job.owned.as_ref())
            .is_some_and(|owned| owned.authorized && owned.installed.is_none())
    }

    /// Hands this result-bearing job's report ownership to its result owner
    /// (EA-15): the operation's original facts and the `Resource::Reports`
    /// reserved for its whole report, before its physical authorization, so
    /// its report is published later without asking for capacity
    /// ([`Engine::publish_report`]). `Ok(true)` once held; `Ok(false)` for a
    /// job that bears no owned result, which needs no report and drops the
    /// share. Refused, handing it back, while the job is not running, holds a
    /// share already, or for capacity that is not this engine's ordinary
    /// `Resource::Reports` alone.
    #[cfg(target_os = "linux")]
    pub fn reserve_report(
        &self,
        share: Box<crate::reports::ReportShare>,
    ) -> Result<bool, Box<crate::reports::ReportShare>> {
        let reservation = &share.reservation;
        let only_reports = Resource::ALL
            .iter()
            .all(|resource| *resource == Resource::Reports || reservation.holds(*resource).is_zero());
        let valid = reservation.class() == Class::Ordinary && reservation.is_of(&self.shared.resources) && only_reports;
        let mut table = self.shared.lock();
        let Some(job) = table.jobs.get_mut(&self.id) else {
            drop(table);
            return Err(share);
        };
        let running = job.state == JobState::Running;
        let Some(owned) = job.owned.as_mut() else {
            drop(table);
            drop(share);
            return Ok(false);
        };
        if !running || !valid || owned.report.is_some() || owned.published {
            drop(table);
            return Err(share);
        }
        owned.report = Some(share);
        Ok(true)
    }

    /// How many original registered identities this job's report ownership
    /// was reserved for (REG-05, [`crate::reports::ReportShare::identity_limit`]);
    /// `None` for a job that holds none, whose registration delivers none.
    #[cfg(target_os = "linux")]
    pub fn report_identity_limit(&self) -> Option<u32> {
        let table = self.shared.lock();
        let owned = table.jobs.get(&self.id)?.owned.as_ref()?;
        owned.report.as_ref().map(|share| share.identity_limit())
    }

    /// What this job's report ownership holds of its registration's
    /// identities: `None` without report ownership.
    #[cfg(all(test, target_os = "linux"))]
    pub fn report_identities(&self) -> Option<Option<crate::persistence::generated::Captured>> {
        let table = self.shared.lock();
        let owned = table.jobs.get(&self.id)?.owned.as_ref()?;
        owned.report.as_ref().map(|share| share.identities.clone())
    }

    /// Hands the original registered identities of this job's committed
    /// round to its report ownership (REG-05), where its report is built from
    /// them: moved under the lock, allocating nothing; whatever they replace
    /// is dropped with no lock held. Identities for a job that holds no
    /// report ownership are dropped.
    #[cfg(target_os = "linux")]
    pub fn deliver_report_identities(&self, identities: crate::persistence::generated::Captured) {
        let replaced = {
            let mut table = self.shared.lock();
            match table
                .jobs
                .get_mut(&self.id)
                .and_then(|job| job.owned.as_mut())
                .and_then(|owned| owned.report.as_mut())
            {
                Some(share) => share.identities.replace(identities),
                None => Some(identities),
            }
        };
        drop(replaced);
    }

    /// For a test step that ends the job where production never does: a
    /// simulated lost worker (process death, which settles nothing), or a
    /// stand-in for the registration and cleanup chain that would install
    /// the result. The job gives its result's authority up with everything
    /// else it held, so ending it is not an authorized job ending without
    /// its result.
    #[cfg(test)]
    pub(crate) fn forgo_result(&self) {
        let mut table = self.shared.lock();
        if let Some(owned) = table.jobs.get_mut(&self.id).and_then(|job| job.owned.as_mut()) {
            owned.authorized = false;
        }
    }

    /// Installs `payload` as this result-bearing job's owned result, with the
    /// reservation `coverage` that accounts for its storage, moved into the
    /// result and released only after that storage, once the result's last
    /// holder drops it. Nothing is allocated here, and nothing is reserved:
    /// the result was made at admission and its storage was covered before
    /// the effects it reports. Installed once, while the job runs; it becomes
    /// visible, sealed, only with the job's terminal state. Refused, handing
    /// both back, for a job that bears no owned result (`NotOwned`, which
    /// its caller drops: such a job reports its outcome as before); for a
    /// job not authorized ([`Execution::authorize_result`]), also while it
    /// is no longer running or already installed one, and for protected
    /// capacity, which a retained result never holds (D3-R1), or another
    /// engine's. An authorized job's installation is never refused.
    pub fn install(
        &self,
        payload: Box<dyn Any + Send + Sync>,
        coverage: Reservation,
    ) -> Result<ResultId, Uninstalled> {
        let refused = |why, payload, coverage| Err(Uninstalled { why, payload, coverage });
        let foreign = self.foreign(&coverage);
        let mut table = self.shared.lock();
        let Some(job) = table.jobs.get_mut(&self.id) else {
            drop(table);
            return refused(NotInstalled::NotOwned, payload, coverage);
        };
        let running = job.state == JobState::Running;
        let Some(owned) = job.owned.as_mut() else {
            drop(table);
            return refused(NotInstalled::NotOwned, payload, coverage);
        };
        let why = if !running {
            Some(NotInstalled::NotRunning)
        } else if owned.installed.is_some() {
            Some(NotInstalled::Installed)
        } else if foreign {
            Some(NotInstalled::Coverage)
        } else {
            None
        };
        if let Some(why) = why {
            if owned.authorized {
                fail_stop("an authorized owned result could not be installed");
            }
            drop(table);
            return refused(why, payload, coverage);
        }
        owned.installed = Some((payload, coverage));
        Ok(owned.id)
    }

    /// Takes this continuation job's started-continuation unit
    /// (`Resource::Continuations`) out of the engine's keeping, for the
    /// receiver of a result the job delivers as it ends (a child's result
    /// to the job that entered it, [`Execution::enter_child`]) to hold until
    /// it has taken that result: what the continuation made under its unit
    /// stays accounted while it outlives the job. The job settles as before;
    /// `None` where the job holds no unit.
    pub fn deliver_unit(&self) -> Option<Reservation> {
        let mut table = self.shared.lock();
        let job = table.jobs.get_mut(&self.id)?;
        if job.state != JobState::Running {
            return None;
        }
        job.unit.take()
    }

    /// Takes the ownership of the operation `operation` of `generation` for
    /// this job, at once or not at all: refused while any job owns it, this
    /// one included, and once the session has retired.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn own(
        &self,
        generation: &str,
        operation: &str,
    ) -> Result<Ownership<'_>, OwnershipRefused> {
        self.acquire(generation, operation, None)
    }

    /// Whether no background job owns the operation: one that does is asked to
    /// stop, and waited for until `deadline` at the latest. Says nothing of
    /// any other owner, which is never asked for anything.
    #[cfg(target_os = "linux")]
    pub(crate) fn reclaimed_by(&self, generation: &str, operation: &str, deadline: Instant) -> bool {
        let mut table = self.shared.lock();
        loop {
            let key: &dyn OperationKey = &(generation, operation);
            let owner = table.operations.get(key).map(|owner| owner.job);
            let Some(background) = owner.and_then(|job| table.background_of(job)) else {
                return true;
            };
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            table.stop_background(Some(background));
            self.shared.dispatch.notify_all();
            table = unpoisoned(self.shared.settled.wait_timeout(table, deadline - now)).0;
        }
    }

    /// Takes over the ownership that job `from` handed to the outstanding
    /// request its held record carries ([`Execution::retain_request`]), or takes it
    /// as [`Execution::own`] does if nobody owns the operation any more.
    /// Refused while any other job owns it, including `from` itself while
    /// its body has not handed it off.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn take_over(
        &self,
        generation: &str,
        operation: &str,
        from: u64,
    ) -> Result<Ownership<'_>, OwnershipRefused> {
        self.acquire(generation, operation, Some(from))
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn acquire(
        &self,
        generation: &str,
        operation: &str,
        from: Option<u64>,
    ) -> Result<Ownership<'_>, OwnershipRefused> {
        let mut table = self.shared.lock();
        if table.retired {
            return Err(OwnershipRefused::Retired);
        }
        let key = (generation.to_owned(), operation.to_owned());
        match table.operations.get(&key) {
            Some(owner)
                if from == Some(owner.job) && owner.job != self.id && owner.handoff.is_some() => {}
            Some(owner) => {
                return Err(OwnershipRefused::Held {
                    job: owner.job,
                    request: owner.handoff.clone(),
                });
            }
            None => {}
        }
        table.operations.insert(
            key.clone(),
            Owner {
                job: self.id,
                handoff: None,
            },
        );
        Ok(Ownership {
            shared: Some(self.shared),
            job: self.id,
            key,
            handed_off: false,
        })
    }

    /// Enters an independent obligation this job already owns as a running
    /// continuation job of its own (protected entry): the operation
    /// `authority` covers, which must be this job's, and the protected
    /// `reservation`, which must hold one started-continuation unit
    /// (`Resource::Continuations`), are transferred to a new job record in
    /// one transition under the table lock, so the operation is never
    /// unowned and never owned twice. `start` then receives the new job's
    /// ownership and the reservation without its unit, and makes the
    /// continuation whose first step ([`Completion::Started`]) is made ready
    /// at once. Returns the new job's identifier.
    ///
    /// The new job is not admitted through the queue: no submission number,
    /// waiting-queue bound or project grant applies, and it holds no
    /// project's grant while it runs, so it neither waits for that project's
    /// running job nor holds up the project's later jobs. It is bounded by
    /// the protected started-continuation units the caller reserved
    /// beforehand. Nothing waits here, and the caller of a protected entry
    /// never waits for the job it entered; only a child entry's parent waits
    /// for its children, through [`Wait::Join`]. Refused, with everything
    /// handed back unchanged, once the session's retirement has begun, for
    /// an ownership that is not this job's, for a reservation that is not
    /// this engine's protected capacity with a started-continuation unit,
    /// and, for a child entry, while the parent keeps its project's grant.
    #[cfg_attr(not(test), expect(dead_code, reason = "the check enters its obligations as children (`enter_child`); no activated caller enters one alone"))]
    pub fn enter_protected(
        &self,
        authority: Authority,
        reservation: Reservation,
        start: impl FnOnce(Authority, Reservation) -> Box<dyn Continuation>,
    ) -> Result<u64, Unentered> {
        self.enter(authority, reservation, start, false)
    }

    /// Enters an obligation this job owns as [`Execution::enter_protected`]
    /// does, as a child of this job (REC-03): the child's settlement, however
    /// it ends (its last step, a failure, a panic, an entry whose
    /// continuation could not be made), reaches this job, whose
    /// [`Wait::Join`] it ends. The entered job still holds nothing of this
    /// job's, and this job holds nothing of it; what the child established
    /// is delivered by the domain, through storage this job made before the
    /// entry, never through the child's terminal record.
    pub fn enter_child(
        &self,
        authority: Authority,
        reservation: Reservation,
        start: impl FnOnce(Authority, Reservation) -> Box<dyn Continuation>,
    ) -> Result<u64, Unentered> {
        self.enter(authority, reservation, start, true)
    }

    fn enter(
        &self,
        authority: Authority,
        mut reservation: Reservation,
        start: impl FnOnce(Authority, Reservation) -> Box<dyn Continuation>,
        child: bool,
    ) -> Result<u64, Unentered> {
        let refused = |why, authority, reservation| Err(Unentered { why, authority, reservation });
        if !reservation.is_of(&self.shared.resources)
            || reservation.class() != Class::Protected
            || reservation.holds(Resource::Continuations).count == 0
        {
            return refused(EntryRefused::Unreserved, authority, reservation);
        }
        if authority.job != self.id || !std::ptr::eq(authority.shared.as_ptr(), self.shared) {
            return refused(EntryRefused::Foreign, authority, reservation);
        }
        let mut table = self.shared.lock();
        if table.retired || table.retirement.is_some() {
            drop(table);
            return refused(EntryRefused::Retiring, authority, reservation);
        }
        let key: &dyn OperationKey = &(authority.generation(), authority.operation());
        let held = table
            .operations
            .get(key)
            .is_some_and(|owner| owner.job == self.id && owner.handoff.is_none());
        let Some((project, granted)) = table
            .jobs
            .get(&self.id)
            .map(|job| (job.project.clone(), job.grant && !job.handover))
            .filter(|_| held)
        else {
            drop(table);
            return refused(EntryRefused::Foreign, authority, reservation);
        };
        // A parent joins its children holding no project grant (REC-03): a
        // job handing over gives its grant up as it next waits, but one
        // keeping its grant would hold up its project's later jobs for as
        // long as its children run, so it enters none.
        if child && granted {
            drop(table);
            return refused(EntryRefused::Granted, authority, reservation);
        }
        let Ok(unit) = reservation.split(Resource::Continuations, Need::count(1)) else {
            unreachable!("checked above");
        };
        let id = table.next_id;
        table.next_id += 1;
        if child && let Some(parent) = table.jobs.get_mut(&self.id) {
            parent.children += 1;
        }
        table.jobs.insert(
            id,
            Job {
                handover: false,
                parent: child.then_some(self.id),
                children: 0,
                joined: 0,
                pending: None,
                kind: "protected_entry",
                project,
                state: JobState::Running,
                progress: Progress::default(),
                work: None,
                stop: Arc::new(AtomicBool::new(false)),
                settled_at: None,
                codec: CodecWait::Idle,
                specification: None,
                result: None,
                held: false,
                owned: None,
                gate: None,
                completed: false,
                continuation: true,
                // Its first step is made ready once `start` has made it.
                step: None,
                unit: Some(unit),
                ready_at: 0,
                write: None,
                issuing: 0,
                grant: false,
                phased: false,
                passed: false,
                footprint: None,
                released: None,
            },
        );
        table.continuations += 1;
        table.suspended += 1;
        if let Some(owner) = table.operations.get_mut(&authority.key) {
            owner.job = id;
        }
        let entered = Authority {
            shared: authority.shared.clone(),
            job: id,
            key: authority.key.clone(),
        };
        drop(table);
        // The operation is the new job's now, so this job's authority gives
        // nothing up as it is dropped (it locks the table to look).
        drop(authority);
        let made = panic::catch_unwind(AssertUnwindSafe(move || start(entered, reservation)));
        let kind = made.as_ref().ok().map(|continuation| continuation.kind());
        let mut table = self.shared.lock();
        let failed = match made {
            Ok(continuation) => {
                if let Some(job) = table.jobs.get_mut(&id) {
                    job.kind = kind.unwrap_or("protected_entry");
                }
                table.make_ready(id, continuation, Completion::Started);
                None
            }
            Err(payload) => {
                table.suspended -= 1;
                let now = (self.shared.clock)();
                table.settle_execution(id, Err("the entered continuation could not be made".to_owned()), now, true);
                Some(payload)
            }
        };
        drop(table);
        self.shared.dispatch.notify_all();
        // A panic payload is dropped only with the table unlocked.
        drop(failed);
        Ok(id)
    }

    /// Reserves every need at once for `class`, or nothing, without waiting
    /// ([`Ledger::reserve`]); refused while an older waiter keeps what it
    /// would take, and an ordinary reservation served past an older ordinary
    /// waiter ages it (see the module documentation). A continuation that
    /// must wait for capacity returns [`Wait::Reserve`] instead, holding
    /// nothing meanwhile.
    pub fn reserve(
        &self,
        class: Class,
        needs: &[(Resource, Need)],
    ) -> Result<Reservation, Exhausted> {
        let mut table = self.shared.lock();
        let (blocked, granted) = table.grant_reservations(&self.shared.resources);
        let reserved = match (self.shared.resources.check(class, needs), blocked.first(&self.shared.resources, class, needs)) {
            (Err(exhausted), _) if exhausted.never => Err(exhausted),
            (_, Some(resource)) => Err(Exhausted {
                resource,
                never: false,
            }),
            (_, None) => table.reserve_past(&self.shared.resources, class, needs),
        };
        if granted {
            self.shared.wake_granted(&mut table);
        }
        drop(table);
        reserved
    }

    /// Waits for a codec unit of the one codec capacity
    /// (`Resource::Codecs`) and returns it, or `None` once a stop is
    /// requested, whether before or during the wait. A unit free beside what
    /// older capacity waiters keep is taken at once; otherwise the body waits
    /// among them, oldest first, whether they are continuations or other
    /// bodies. The unit is released when the grant is dropped, which the
    /// caller does only after its codec process has been reaped. The
    /// execution slot and project grant stay held either way: the waiting
    /// body keeps its worker, as unconverted synchronous bodies do.
    pub fn codec_grant(&self) -> Option<CodecGrant<'_>> {
        let ledger = &self.shared.resources;
        let mut table = self.shared.lock();
        let mut waiting = false;
        loop {
            // Checked under the lock that `cancel` and `shutdown` hold when
            // they set the stop, and they notify after it; a release by any
            // holder wakes the wait too, and the wait is bounded besides.
            if self.stop_requested() {
                let abandoned = table.jobs.get_mut(&self.id).map(|job| {
                    std::mem::replace(&mut job.codec, CodecWait::Idle)
                });
                if waiting {
                    table.reserving.retain(|waiter| *waiter != self.id);
                }
                drop(table);
                drop(abandoned);
                return None;
            }
            let (blocked, granted) = table.grant_reservations(ledger);
            if granted {
                self.shared.wake_granted(&mut table);
            }
            let job = table.jobs.get_mut(&self.id)?;
            if matches!(job.codec, CodecWait::Granted(_)) {
                let CodecWait::Granted(reservation) = std::mem::replace(&mut job.codec, CodecWait::Idle) else {
                    unreachable!("matched above");
                };
                return Some(CodecGrant {
                    _job: std::marker::PhantomData,
                    _unit: reservation,
                });
            }
            if !waiting {
                if blocked.first(ledger, Class::Ordinary, &CODEC_NEED).is_none()
                    && let Ok(reservation) = table.reserve_past(ledger, Class::Ordinary, &CODEC_NEED)
                {
                    return Some(CodecGrant {
                        _job: std::marker::PhantomData,
                        _unit: reservation,
                    });
                }
                let job = table.jobs.get_mut(&self.id)?;
                job.codec = CodecWait::Waiting { aged: false };
                table.reserving.push_back(self.id);
                waiting = true;
            }
            table = unpoisoned(self.shared.codec_free.wait_timeout(table, CAPACITY_RECHECK)).0;
        }
    }
}

/// Why [`Execution::enter_protected`] entered nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryRefused {
    /// The session's retirement has begun: nothing new enters.
    Retiring,
    /// The ownership handed over is not this job's.
    Foreign,
    /// The reservation is not this engine's protected capacity holding a
    /// started-continuation unit.
    Unreserved,
    /// A child entry ([`Execution::enter_child`]) by a job still holding its
    /// project's grant, which a joining parent never holds.
    Granted,
}

/// A refused protected entry: what was handed over, unchanged.
pub struct Unentered {
    pub why: EntryRefused,
    pub authority: Authority,
    pub reservation: Reservation,
}

/// The one admitted physical call an issue permit authorizes
/// ([`Execution::issue`]): `count` items from item `first` of the operation
/// `operation` of database generation `generation`, doing exactly `action`.
/// A permit authorizes only the scope it was granted for
/// ([`Issue::authorizes`]), so one granted for an operation's planned
/// effect never authorizes a cleanup action on the same items, nor one
/// cleanup action another, another target or other evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueScope {
    pub generation: String,
    pub operation: String,
    pub first: usize,
    pub count: usize,
    pub action: IssueAction,
}

/// What an issued call does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum IssueAction {
    /// The admitted effect of the operation's own plan: names `count` items.
    #[default]
    Effect,
    /// One cleanup action of the operation's records, on the one item
    /// `first` names (`count` 1), or on the operation's private directory
    /// alone (`count` 0, [`CleanupAction::RemoveDirectory`],
    /// [`CleanupAction::ClearPreparation`]).
    Cleanup {
        action: CleanupAction,
        /// What it acts on: the item's path, or the private directory's
        /// recorded name.
        target: String,
        /// The recorded facts that authorize it and that it changes, as
        /// the records held them when it was admitted: the retention slot
        /// and its kind, a candidate's stage and length, the disposal mode.
        evidence: String,
    },
}

/// The cleanup actions an issue permit distinguishes
/// (`generated::cleanup`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupAction {
    /// The no-replace restoration of a retained original to its path.
    Restore,
    /// The authorized disposal of a retained original, or of an adopted
    /// legacy operation's staged copy (`recovery::legacy`).
    Dispose,
    /// The single removal of an unneeded candidate stage, then its
    /// workspace while empty.
    RemoveCandidate,
    /// The empty-only removal of a withdrawn retention slot.
    RemoveSlot,
    /// The empty-only removal of the operation's private directory.
    RemoveDirectory,
    /// The clearing of an interrupted preparation's private directory,
    /// only where empty or bound to the operation by its marker
    /// (`durable::clear_preparation`).
    ClearPreparation,
    /// The empty-only removal of the directory an exclusive creation made,
    /// after its registration round was definitively refused and closed
    /// (L3-D1).
    Compensate,
}

/// The authorization of one physical call of one running job
/// ([`Execution::issue`]): the call counts as issued, and possibly applied,
/// until this is dropped once it has returned.
pub struct Issue<'a> {
    shared: &'a Shared,
    id: u64,
    scope: IssueScope,
}

impl Issue<'_> {
    /// Whether this permit authorizes exactly the call `scope` of the job
    /// whose ownership `authority` is.
    pub fn authorizes(&self, authority: &Authority, scope: &IssueScope) -> bool {
        self.id == authority.job && self.scope == *scope
    }
}

impl Drop for Issue<'_> {
    fn drop(&mut self) {
        let mut table = self.shared.lock();
        if let Some(job) = table.jobs.get_mut(&self.id) {
            job.issuing = job.issuing.saturating_sub(1);
        }
    }
}

/// Why a physical call was not authorized ([`Execution::issue`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueRefused {
    /// Retirement has begun: no new physical call starts.
    Retiring,
    /// The job does not own the operation the call belongs to (or the call
    /// does not name exactly what its action acts on): nothing authorizes it.
    NotOwned,
    /// The write owner found the recording authority of the call's
    /// generation permanently invalid: nothing the call returned could be
    /// recorded, so it never starts.
    Unrecordable,
}

impl IssueRefused {
    /// Why the admitted call was not issued, as its items record it.
    pub fn reason(self) -> &'static str {
        match self {
            IssueRefused::Retiring => "the session is retiring",
            IssueRefused::NotOwned => "the job does not own the operation",
            IssueRefused::Unrecordable => "the recording authority is permanently invalid",
        }
    }
}

/// A held codec grant of one running job.
/// A codec unit held by one running synchronous body
/// ([`Execution::codec_grant`]); dropping it gives the unit back to the one
/// codec capacity, whose release wakes every capacity waiter.
pub struct CodecGrant<'a> {
    /// Borrows the body's execution, so the grant never outlives it.
    _job: std::marker::PhantomData<&'a ()>,
    _unit: Reservation,
}

pub struct Engine {
    shared: Arc<Shared>,
}

/// The provisional resource capacities of an engine of `limits` (RS-01: not
/// approved limits). Every member outcome a durable operation reserves is
/// bounded by what a recorded item holds, and a declared path records at most
/// `MAX_ITEMS_PER_PATH` items; without durable effects nothing reserves
/// outcomes or execution structure. The execution structure (D2-RES02,
/// D2-RES03) keeps the approved provisional sizing (D2-RES04,
/// `generated::registration::provisional`): its ordinary share holds one
/// maximal supported live operation
/// (`generated::resumable::maximal_structure_bytes`), and its protected share
/// the recovered settlement entries the protected continuation share admits
/// (`generated::registration::recovered_structure_capacity`). What an
/// operation claims of it is its actual bounded representation
/// (`generated::resumable::structure_bytes`,
/// `generated::registration::RECOVERED_STRUCTURE_BYTES`), at most what the
/// sizing counts for it (D2-HIST02).
pub(crate) fn capacities(limits: &Limits) -> Capacities {
    #[cfg(target_os = "linux")]
    let (member_bytes, items_per_path) = (crate::durable::RECORDED_ITEM_BYTES, crate::durable::MAX_ITEMS_PER_PATH);
    #[cfg(not(target_os = "linux"))]
    let (member_bytes, items_per_path) = (0, 1);
    let operation_items = limits.affected_paths.saturating_mul(items_per_path);
    let capacities = Capacities::provisional(
        limits.waiting_jobs,
        operation_items,
        member_bytes,
        limits.codec_slots,
        limits.specification_bytes,
    )
    .with(
        Resource::StagedValidations,
        resources::Capacity::counted(staged_validations(limits.execution_threads), 0),
    );
    #[cfg(target_os = "linux")]
    {
        let ordinary =
            crate::generated::resumable::maximal_structure_bytes(limits.affected_paths, limits.specification_bytes);
        let entries = capacities.get(Resource::Continuations).protected.count;
        let protected = crate::generated::registration::recovered_structure_capacity(operation_items, entries);
        capacities.with(
            Resource::Structures,
            resources::Capacity {
                total: Need::new(0, ordinary.saturating_add(protected)),
                protected: Need::new(0, protected),
            },
        )
    }
    #[cfg(not(target_os = "linux"))]
    capacities
}

impl Engine {
    pub fn new(limits: Limits) -> io::Result<Engine> {
        Engine::with_clock(limits, Arc::new(Instant::now))
    }

    /// `clock` supplies the time used for terminal retention.
    pub fn with_clock(limits: Limits, clock: Clock) -> io::Result<Engine> {
        Engine::with_capacities(limits, clock, capacities(&limits))
    }

    /// An engine with the given resource capacities.
    pub(crate) fn with_capacities(
        limits: Limits,
        clock: Clock,
        capacities: Capacities,
    ) -> io::Result<Engine> {
        // Only a started continuation is ever ready to resume, each at most
        // once, and each holds a unit of this capacity: with storage for all
        // of them, delivering a completion (a recorded outcome among them)
        // never needs the ready queue to grow.
        let mut ready = VecDeque::new();
        ready
            .try_reserve_exact(capacities.get(Resource::Continuations).total.count)
            .map_err(|_| io::Error::other("the ready continuations' storage cannot be allocated"))?;
        // Each started continuation waits in at most one of them at once.
        let (mut claiming, mut settling) = (VecDeque::new(), VecDeque::new());
        claiming
            .try_reserve_exact(capacities.get(Resource::Continuations).total.count)
            .and_then(|()| settling.try_reserve_exact(capacities.get(Resource::Continuations).total.count))
            .map_err(|_| io::Error::other("the authority waiters' storage cannot be allocated"))?;
        let shared = Arc::new_cyclic(|this: &Weak<Shared>| {
            let resources = Arc::new(Ledger::new(capacities, {
                let this = this.clone();
                move || {
                    if let Some(shared) = this.upgrade() {
                        shared.dispatch.notify_all();
                        shared.codec_free.notify_all();
                    }
                }
            }));
            Shared {
            results: Arc::new(ResultSlots {
                taken: std::sync::atomic::AtomicUsize::new(0),
            }),
            // A report that becomes eligible for eviction wakes the idle
            // workers, which relieve any waiter short of report bytes.
            #[cfg(target_os = "linux")]
            reports: crate::reports::ReportStore::new(Arc::clone(&resources), {
                let this = this.clone();
                move || {
                    if let Some(shared) = this.upgrade() {
                        shared.dispatch.notify_all();
                    }
                }
            }),
            resources,
            #[cfg(target_os = "linux")]
            writer: Mutex::new(None),
            #[cfg(target_os = "linux")]
            authentication: Mutex::new(None),
            this: this.clone(),
            threads: Mutex::new(Vec::new()),
            table: Mutex::new(Table {
                jobs: HashMap::new(),
                queue: VecDeque::new(),
                next_id: 1,
                last_submission: None,
                admission: Admission::Open,
                exclusion: Exclusion::None,
                nonce: RandomState::new().hash_one(std::process::id()),
                retired: false,
                retirement: None,
                unrecordable: None,
                operations: HashMap::new(),
                #[cfg(target_os = "linux")]
                background: Vec::new(),
                parked: 0,
                resuming: 0,
                threads: 0,
                started: 0,
                ready,
                reserving: VecDeque::new(),
                claiming,
                settling,
                authority: 0,
                settlements: 0,
                concurrent_scans: concurrent_scans(limits.execution_threads),
                suspended: 0,
                continuations: 0,
                readiness: 0,
                codec_granted: false,
                report_pressure: 0,
            }),
            dispatch: Condvar::new(),
            settled: Condvar::new(),
            codec_free: Condvar::new(),
            gate: Condvar::new(),
            limits,
            clock,
            }
        });
        let engine = Engine { shared };
        {
            let mut table = engine.shared.lock();
            for _ in 0..limits.execution_threads {
                engine.shared.start_thread(&mut table)?;
            }
        }
        Ok(engine)
    }

    /// Admits a job. `submission` is the caller's submission number, which
    /// must be greater than that of the last admitted job; a rejected
    /// submission does not consume its number.
    pub fn submit(
        &self,
        submission: u64,
        project: &str,
        work: Work,
    ) -> Result<Snapshot, AdmissionError> {
        self.admit_as(submission, project, work, Entry::default())
    }

    /// Admits a job as `submit` does, which once selected waits at its gate
    /// for its specification and the client's authorization (see
    /// [`Engine::proceed`]).
    pub fn submit_gated(
        &self,
        submission: u64,
        project: &str,
        work: Work,
    ) -> Result<Snapshot, AdmissionError> {
        self.admit_as(submission, project, work, Entry { gated: true, ..Entry::default() })
    }

    /// Admits a job as `submit_gated` does, unless another job is queued or
    /// running under its grant key: then none is made ([`AdmissionError::Occupied`])
    /// and the submission number is not consumed. Decided under the lock every
    /// other admission takes, so of two such submissions one is refused.
    #[cfg(target_os = "linux")]
    pub fn submit_gated_alone(&self, submission: u64, project: &str, work: Work) -> Result<Snapshot, AdmissionError> {
        self.admit_as(submission, project, work, Entry { gated: true, alone: true, ..Entry::default() })
    }

    /// Admits a gated continuation job as `submit_gated` does, bearing an
    /// owned result (see "Owned results" in the module documentation): its
    /// result's storage and identity are made, and a result slot taken,
    /// before it is accepted, so every way it ends, from a queued
    /// cancellation on, leaves a complete result held until its release,
    /// and nothing more is reserved for it after its physical authorization.
    /// Refused as `CapacityReached`, a temporary overload of new work, while
    /// every result slot is taken; an accepted job is never refused later.
    /// No execution capacity is reserved here: it is selected, runs and
    /// settles as any continuation job.
    pub fn submit_result_bearing(
        &self,
        submission: u64,
        project: &str,
        work: Work,
    ) -> Result<Snapshot, AdmissionError> {
        if !matches!(work, Work::Continuation(_)) {
            return Err(AdmissionError::Invalid("only a continuation job bears an owned result"));
        }
        self.admit_as(submission, project, work, Entry { gated: true, owned: true, ..Entry::default() })
    }

    /// Admits a creation-ticket issuance continuation (NAA-WP5-C-C2). Its
    /// request was admitted under its own authority, which this admission
    /// completes, so it has no gate; being phased, it takes no grant and
    /// holds up no other job. Only a phased continuation is admitted so.
    #[cfg(target_os = "linux")]
    pub fn submit_issuance(&self, submission: u64, project: &str, work: Work) -> Result<Snapshot, AdmissionError> {
        if !matches!(&work, Work::Continuation(continuation) if continuation.phased()) {
            return Err(AdmissionError::Invalid("only a phased continuation is admitted without a gate or grant"));
        }
        self.admit_as(submission, project, work, Entry { ungated_phased: true, ..Entry::default() })
    }

    fn admit_as(&self, submission: u64, project: &str, work: Work, entry: Entry) -> Result<Snapshot, AdmissionError> {
        let Entry { gated, owned, ungated_phased, alone } = entry;
        if project.is_empty() || project.len() > MAX_PROJECT_BYTES {
            return Err(AdmissionError::Invalid(
                "the project must be 1 to 128 bytes",
            ));
        }
        // Made before the table is locked, and dropped after it is unlocked
        // if the job is refused.
        let mut made = owned.then(|| {
            (
                Arc::new(ResultCell {
                    sealed: std::sync::OnceLock::new(),
                    slot: None,
                }),
                String::with_capacity(MAX_FAILURE_BYTES),
                String::with_capacity(MAX_FAILURE_BYTES),
            )
        });
        let (mut table, _) = self.shared.lock_pruned();
        if table.admission != Admission::Open {
            return Err(AdmissionError::Closed);
        }
        match table.exclusion {
            Exclusion::None => {}
            Exclusion::Adopting(kind) if work.kind() == kind => {}
            Exclusion::Adopting(_) | Exclusion::Replacing => return Err(AdmissionError::Excluded),
        }
        if table.last_submission.is_some_and(|last| submission <= last) {
            return Err(AdmissionError::Duplicate);
        }
        if alone && table.jobs.values().any(|job| job.project == project && matches!(job.state, JobState::Queued | JobState::Running)) {
            return Err(AdmissionError::Occupied);
        }
        if table.queue.len() >= self.shared.limits.waiting_jobs {
            return Err(AdmissionError::CapacityReached);
        }
        // A gated continuation whose selection could never be reserved would
        // stay queued for ever; the production capacities hold every
        // continuation's largest claim, so only another configuration
        // refuses one here.
        if gated
            && matches!(work, Work::Continuation(_))
            && let Err(Exhausted { never: true, .. }) =
                self.shared.resources.check(
                    Class::Ordinary,
                    &gated_need(Some(&work), self.shared.limits.specification_bytes, &self.shared.limits),
                )
        {
            return Err(AdmissionError::Invalid(
                "its specification claim exceeds the engine's specification capacity",
            ));
        }
        // Its result slot, taken last, so a job refused for any other reason
        // never held one; set into its cell before the cell is shared.
        if let Some((cell, ..)) = made.as_mut() {
            let Some(slot) = ResultSlots::take(&self.shared.results, self.shared.limits.result_slots) else {
                return Err(AdmissionError::CapacityReached);
            };
            match Arc::get_mut(cell) {
                Some(cell) => cell.slot = Some(slot),
                None => fail_stop("a new result's cell is already shared"),
            }
        }
        let id = table.next_id;
        table.next_id += 1;
        let session = table.nonce;
        let continuation = work.continues();
        let handover = continuation && !matches!(work, Work::Continuation(_));
        // Exact operation authority is for gated continuations, whose gate is
        // where they prepare without a grant, and for issuance continuations,
        // accepted under their request's own authority (`submit_issuance`).
        let phased = (gated || ungated_phased) && matches!(&work, Work::Continuation(continuation) if continuation.phased());
        let ready_at = table.next_readiness();
        let job = Job {
            continuation,
            handover,
            parent: None,
            children: 0,
            joined: 0,
            pending: None,
            step: None,
            unit: None,
            ready_at,
            kind: work.kind(),
            project: project.to_owned(),
            state: JobState::Queued,
            progress: Progress::default(),
            work: Some(work),
            stop: Arc::new(AtomicBool::new(false)),
            settled_at: None,
            codec: CodecWait::Idle,
            specification: None,
            result: None,
            held: false,
            owned: made.map(|(cell, record_text, sealed_text)| Owned {
                id: ResultId { session, job: id },
                cell: Some(cell),
                record_text: Some(record_text),
                sealed_text: Some(sealed_text),
                authorized: false,
                installed: None,
                reading: false,
                released: None,
                #[cfg(target_os = "linux")]
                report: None,
                published: false,
            }),
            gate: gated.then_some(Gate::Pending),
            completed: false,
            write: None,
            issuing: 0,
            grant: !phased && !(gated && continuation),
            phased,
            passed: false,
            footprint: None,
            released: None,
        };
        let snapshot = job.snapshot(id);
        table.jobs.insert(id, job);
        table.queue.push_back(id);
        table.last_submission = Some(submission);
        drop(table);
        self.shared.dispatch.notify_all();
        Ok(snapshot)
    }

    pub fn status(&self, id: u64) -> Result<Snapshot, UnknownJob> {
        let (table, _) = self.shared.lock_pruned();
        Ok(table.job(id)?.snapshot(id))
    }

    /// Cancels a queued job, or asks a running job's body to stop. A running
    /// job stays `running` with `stop_requested`, holding its grants, until
    /// its body returns. A terminal job is returned unchanged.
    pub fn cancel(&self, id: u64) -> Result<Snapshot, UnknownJob> {
        let (mut table, now) = self.shared.lock_pruned();
        let mut discarded = None;
        let mut closed = None;
        let current = table.job(id)?.state.clone();
        match current {
            JobState::Queued => {
                discarded = table.cancel_queued(id, now);
                table.prune(now, &self.shared.limits);
            }
            JobState::Running => {
                table.job(id)?.stop.store(true, Ordering::Release);
                table.interrupt_reserving(Some(id), false);
                closed = table.close_gated(id, now);
            }
            _ => {}
        }
        let snapshot = table.job(id)?.snapshot(id);
        drop(table);
        if discarded.is_some() || closed.is_some() {
            self.shared.settled.notify_all();
        }
        self.shared.dispatch.notify_all();
        self.shared.codec_free.notify_all();
        self.shared.gate.notify_all();
        drop(discarded);
        drop(closed);
        Ok(snapshot)
    }

    /// Abandons job `id` before its execution is accepted (NAA-RQ1-D01 to
    /// D04): the settlement its delivery owner makes of its own incomplete
    /// gated job, which needs no request authority because it can only end
    /// work nothing authorized. Decided under the table lock that
    /// [`Engine::proceed_admitted`] holds to accept the authorizing page, so
    /// the two exclude each other: once abandoned, no page is accepted; once
    /// accepted (the gate `Authorized` or beyond, even before the body takes
    /// the specification), abandonment is refused and changes nothing, so a
    /// stop never overtakes accepted work here, unlike [`Engine::cancel`].
    ///
    /// A queued job settles as cancelled and never runs; one waiting at its
    /// gate is stopped and its gate closed, settling as cancelled without
    /// any step, which returns its slot, grant, specification storage and
    /// claims (`settle_execution`). A synchronous body waiting at its gate
    /// settles once it observes the stop. A job already ended before its gate
    /// passed is answered as it stands, so a repetition changes nothing. A
    /// borne result stays recorded for its owner's release.
    pub fn abandon(&self, id: u64) -> Result<Snapshot, AbandonRefused> {
        let (mut table, now) = self.shared.lock_pruned();
        let job = table.job(id).map_err(AbandonRefused::Unknown)?;
        match &job.gate {
            None => return Err(AbandonRefused::Ungated),
            Some(Gate::Pending | Gate::Waiting { .. } | Gate::Closed) => {}
            Some(_) => return Err(AbandonRefused::Accepted),
        }
        let state = job.state.clone();
        let stop = Arc::clone(&job.stop);
        let mut discarded = None;
        let mut closed = None;
        match state {
            JobState::Queued => {
                discarded = table.cancel_queued(id, now);
                table.prune(now, &self.shared.limits);
            }
            JobState::Running => {
                stop.store(true, Ordering::Release);
                closed = table.close_gated(id, now);
            }
            _ => {}
        }
        let snapshot = table.job(id).map_err(AbandonRefused::Unknown)?.snapshot(id);
        drop(table);
        if discarded.is_some() || closed.is_some() {
            self.shared.settled.notify_all();
        }
        self.shared.dispatch.notify_all();
        self.shared.codec_free.notify_all();
        self.shared.gate.notify_all();
        drop(discarded);
        drop(closed);
        Ok(snapshot)
    }

    /// Delivers one page of the specification of the job waiting at the gate
    /// `token`, starting at byte `offset` of it, and with `authorize` opens
    /// the gate once the declared specification is complete. The first page
    /// the gate accepts carries the `declaration`, unless it authorizes an
    /// empty specification, which declares itself; once accepted, the
    /// declaration is fixed. Every check precedes every change, so a refused
    /// page changes nothing. A job with an accepted stop is no longer
    /// waiting: its gate is closing.
    #[cfg(test)]
    pub fn proceed(
        &self,
        id: u64,
        token: &str,
        declaration: Option<Declared>,
        offset: usize,
        page: &[u8],
        authorize: bool,
    ) -> Result<Snapshot, ProceedError> {
        self.proceed_admitted(id, token, declaration, offset, page, authorize, SpecificationAuthority::Unbound)
    }

    /// [`Engine::proceed`], recording how the authorizing page was admitted
    /// with the specification it completes.
    #[allow(clippy::too_many_arguments)]
    pub fn proceed_admitted(
        &self,
        id: u64,
        token: &str,
        declaration: Option<Declared>,
        offset: usize,
        page: &[u8],
        authorize: bool,
        admission: SpecificationAuthority,
    ) -> Result<Snapshot, ProceedError> {
        let limits = self.shared.limits;
        let (mut table, _) = self.shared.lock_pruned();
        let expired = id > 0 && id < table.next_id;
        let job = table
            .jobs
            .get_mut(&id)
            .ok_or(ProceedError::Unknown(UnknownJob { expired }))?;
        let stopping = job.stop.load(Ordering::Acquire);
        let Some(Gate::Waiting {
            token: expected,
            declared: accepted,
            received,
        }) = job.gate.as_mut().filter(|_| !stopping)
        else {
            return Err(ProceedError::NotWaiting);
        };
        if token != expected {
            return Err(ProceedError::Mismatch);
        }
        #[cfg(target_os = "linux")]
        if authorize
            && matches!(admission, SpecificationAuthority::Authorized(Bound::Creation(_)))
            && !matches!(&job.step, Some(Suspension::Gated(continuation)) if [crate::category::management::KIND, crate::changes::KIND].contains(&continuation.kind()))
        {
            return Err(ProceedError::CreationMisplaced);
        }
        let declared = match (declaration, *accepted) {
            (Some(_), Some(_)) => return Err(ProceedError::AlreadyDeclared),
            (Some(declared), None) => {
                if declared.bytes > limits.specification_bytes {
                    return Err(ProceedError::Exceeds(
                        "the specification exceeds the specification limit",
                    ));
                }
                if declared.paths > limits.affected_paths {
                    return Err(ProceedError::Exceeds(
                        "the specification affects more paths than one operation may",
                    ));
                }
                declared
            }
            (None, Some(declared)) => declared,
            (None, None) if authorize && page.is_empty() => Declared::default(),
            (None, None) => return Err(ProceedError::Undeclared),
        };
        if offset != received.len() {
            return Err(ProceedError::OutOfOrder {
                received: received.len(),
            });
        }
        let total = received.len() + page.len();
        if total > declared.bytes {
            return Err(ProceedError::TooLarge {
                declared: declared.bytes,
            });
        }
        if authorize && total != declared.bytes {
            return Err(ProceedError::Incomplete {
                received: total,
                declared: declared.bytes,
            });
        }
        // A declaration larger than the claim the job was selected with: its
        // buffer is covered by the share of the specification capacity no
        // other work takes from, so receiving it keeps nothing from any other
        // job however long its client takes. The unit and the complete claim
        // follow once it is authorized.
        let claim = match &job.step {
            Some(Suspension::Gated(continuation)) => continuation.specification_claim(declared),
            _ => declared.bytes as u64,
        };
        let mut buffer = None;
        if accepted.is_none()
            && job.specification.as_ref().is_some_and(|storage| claim > storage.holds(Resource::Specifications).bytes)
        {
            let covered = crate::specification::allocation(declared.bytes as u64);
            let reserved = self
                .shared
                .resources
                .reserve(Class::Entry, &[(Resource::Specifications, Need::new(0, covered))])
                .map_err(|_| ProceedError::Unavailable {
                    declared: declared.bytes,
                })?;
            buffer = Some(reserved);
        }
        // The first page that carries bytes reserves the whole declared
        // specification exactly once, so the buffer never grows past the
        // validated declaration: growth by `extend_from_slice` alone could
        // nearly double the capacity it requests.
        if !page.is_empty() && received.capacity() < declared.bytes {
            received
                .try_reserve_exact(declared.bytes - received.len())
                .map_err(|_| ProceedError::Unavailable {
                    declared: declared.bytes,
                })?;
        }
        // The claim the job was selected with is settled once, at its
        // declaration: reduced to that of what it declared, or replaced by
        // what covers a larger buffer.
        if let Some(buffer) = buffer {
            drop(job.specification.replace(buffer));
        } else if accepted.is_none()
            && let Some(storage) = job.specification.as_mut()
        {
            let excess = storage.holds(Resource::Specifications).bytes.saturating_sub(claim);
            drop(storage.split(Resource::Specifications, Need::new(0, excess)));
        }
        *accepted = Some(declared);
        received.extend_from_slice(page);
        if authorize {
            let specification = Specification {
                declared,
                bytes: std::mem::take(received),
                reservation: job.specification.take(),
                admission,
            };
            // Only a larger buffer is covered by the protected share.
            let incomplete = specification
                .reservation
                .as_ref()
                .is_some_and(|reservation| reservation.class() == Class::Protected);
            match job.step.take() {
                // A phased continuation with its complete claim is ready for
                // its first step, with its specification.
                Some(Suspension::Gated(continuation)) if job.phased && !incomplete => {
                    job.gate = Some(Gate::Passed);
                    table.make_ready(id, continuation, Completion::Authorized(specification));
                }
                // Any other waits for what it lacks from here on, holding no
                // worker: the claim, its project's grant, or both.
                Some(Suspension::Gated(continuation)) => {
                    let needs = if incomplete { vec![(Resource::Specifications, Need::new(1, claim))] } else { Vec::new() };
                    job.gate = Some(Gate::Authorized(specification));
                    job.step = Some(Suspension::Reserving {
                        continuation,
                        class: Class::Ordinary,
                        needs,
                        aged: false,
                        footprint: None,
                        eligible: (0, None),
                    });
                    let since = table.next_readiness();
                    if let Some(job) = table.jobs.get_mut(&id) {
                        job.ready_at = since;
                    }
                    table.reserving.push_back(id);
                    table.grant_reservations(&self.shared.resources);
                    self.shared.wake_codec_waits(&mut table);
                }
                step => {
                    job.step = step;
                    job.gate = Some(Gate::Authorized(specification));
                }
            }
        }
        let snapshot = table.job(id).map_err(ProceedError::Unknown)?.snapshot(id);
        drop(table);
        if authorize {
            self.shared.gate.notify_all();
            self.shared.dispatch.notify_all();
        }
        Ok(snapshot)
    }

    /// Reports how the client's attempt to register the round job `id` waits
    /// for at its gate `token` ended. The report must name exactly that
    /// operation and round; a refused report changes nothing. A job whose
    /// stop is accepted still waits for, and takes, its report.
    pub fn registered(
        &self,
        id: u64,
        token: &str,
        operation_id: &str,
        round: u32,
        attempt: Attempt,
    ) -> Result<Snapshot, ProceedError> {
        let (mut table, _) = self.shared.lock_pruned();
        let expired = id > 0 && id < table.next_id;
        let job = table
            .jobs
            .get_mut(&id)
            .ok_or(ProceedError::Unknown(UnknownJob { expired }))?;
        let Some(Gate::Registering {
            token: expected,
            registration,
            gated,
        }) = &job.gate
        else {
            return Err(ProceedError::NotWaiting);
        };
        if token != expected
            || operation_id != registration.operation_id
            || round != registration.round
        {
            return Err(ProceedError::Mismatch);
        }
        job.gate = Some(Gate::Attempted {
            attempt,
            gated: *gated,
        });
        let snapshot = job.snapshot(id);
        drop(table);
        self.shared.gate.notify_all();
        Ok(snapshot)
    }

    /// Ends the hold of a held record; it is then retained or removed like
    /// any other terminal record, and an ownership it carried for its
    /// outstanding request ends with it. Releasing an unheld record changes
    /// nothing.
    pub fn release(&self, id: u64) -> Result<Snapshot, UnknownJob> {
        let (mut table, now) = self.shared.lock_pruned();
        let snapshot = table.job(id)?.snapshot(id);
        let ended = table.end_hold(id);
        table.prune(now, &self.shared.limits);
        if ended {
            drop(table);
            self.shared.dispatch.notify_all();
        }
        Ok(snapshot)
    }

    /// [`Engine::release`] by the delivery owner of job `id`, passing on the
    /// ownership of the result it bears in the same critical section: when
    /// the job is terminal and bears a sealed, unreleased owned result, that
    /// result's identity is handed to `pass`, with a test of whether a result
    /// of this engine is live (recorded and unreleased) read from the same
    /// table, before the record's hold ends. A job that turns terminal can
    /// therefore never have its hold ended without its result passed on.
    /// `pass` returning false changes nothing: the hold stays, and the result
    /// with it. `pass` must not call this engine.
    pub fn release_passing(
        &self,
        id: u64,
        pass: impl FnOnce(ResultId, &dyn Fn(ResultId) -> bool) -> bool,
    ) -> Result<(Snapshot, Passing), UnknownJob> {
        let (mut table, now) = self.shared.lock_pruned();
        let job = table.job(id)?;
        let snapshot = job.snapshot(id);
        let available = job
            .owned
            .as_ref()
            .filter(|owned| job.settled_at.is_some() && owned.released.is_none())
            .map(|owned| owned.id);
        let passing = match available {
            None => Passing::NoResult,
            Some(result) => {
                let table = &*table;
                let live = |held: ResultId| {
                    held.session == table.nonce
                        && table
                            .jobs
                            .get(&held.job)
                            .and_then(|job| job.owned.as_ref())
                            .is_some_and(|owned| owned.id == held && owned.released.is_none())
                };
                if !pass(result, &live) {
                    return Ok((snapshot, Passing::Kept));
                }
                Passing::Passed
            }
        };
        let ended = table.end_hold(id);
        table.prune(now, &self.shared.limits);
        if ended {
            drop(table);
            self.shared.dispatch.notify_all();
        }
        Ok((snapshot, passing))
    }

    /// One coherent observation of job `id` for its compact status: its
    /// snapshot, without what a synchronous body retained, and its owned
    /// result's identity and disposition (`None` for a job that bears
    /// none), both read under the same lock, so neither can contradict the
    /// other. Nothing of a result's payload is read.
    pub fn observe(&self, id: u64) -> Result<(Snapshot, Option<(ResultId, OwnedView)>), UnknownJob> {
        let (table, _) = self.shared.lock_pruned();
        let job = table.job(id)?;
        let snapshot = Snapshot {
            id,
            kind: job.kind,
            project: job.project.clone(),
            state: job.state.clone(),
            stop_requested: job.state == JobState::Running && job.stop.load(Ordering::Acquire),
            progress: job.progress,
            result: None,
            gate: job.gate.as_ref().and_then(Gate::view),
            write: job.write,
        };
        let owned = job
            .owned
            .as_ref()
            .map(|owned| (owned.id, owned.view(job.settled_at.is_some())));
        Ok((snapshot, owned))
    }

    /// The most owned results this engine holds at once
    /// ([`Limits::result_slots`]).
    pub fn result_slot_limit(&self) -> usize {
        self.shared.limits.result_slots
    }

    /// The identity and disposition of job `id`'s owned result; `None` for a
    /// job that bears none.
    pub fn result_status(&self, id: u64) -> Result<Option<(ResultId, OwnedView)>, UnknownJob> {
        let (table, _) = self.shared.lock_pruned();
        let job = table.job(id)?;
        Ok(job
            .owned
            .as_ref()
            .map(|owned| (owned.id, owned.view(job.settled_at.is_some()))))
    }

    /// The owned result `result` of job `id`, checked under the table lock:
    /// its session, its job, and that it is sealed and not released.
    fn owned_result<'t>(
        table: &'t mut Table,
        id: u64,
        result: ResultId,
    ) -> Result<&'t mut Owned, ResultRefused> {
        if result.session != table.nonce {
            return Err(ResultRefused::WrongSession);
        }
        if result.job != id {
            return Err(ResultRefused::Mismatch);
        }
        let Some(job) = table.jobs.get_mut(&id) else {
            return Err(ResultRefused::Unknown);
        };
        let terminal = job.settled_at.is_some();
        let Some(owned) = job.owned.as_mut() else {
            return Err(ResultRefused::Mismatch);
        };
        if let Some(released) = owned.released {
            return Err(ResultRefused::Released(released));
        }
        if !terminal {
            return Err(ResultRefused::Pending);
        }
        Ok(owned)
    }

    /// The one reader of job `id`'s sealed result `result`
    /// ([`ResultReader`]): shared ownership of it, granted only while no
    /// other reader of it is outstanding, holding no lock and reserving
    /// nothing from the capacity that holds the result. Scoped to the crate:
    /// its admission is the protected communication's (D3-2), which bounds
    /// what its readers hold for delivery (`protocol::cursor`).
    pub(crate) fn read_result(&self, id: u64, result: ResultId) -> Result<ResultReader, ResultRefused> {
        let (mut table, _) = self.shared.lock_pruned();
        let owned = Engine::owned_result(&mut table, id, result)?;
        if owned.reading {
            return Err(ResultRefused::Reading);
        }
        let Some(cell) = owned.cell.as_ref().map(Arc::clone) else {
            return Err(ResultRefused::Unknown);
        };
        owned.reading = true;
        Ok(ResultReader {
            id: owned.id,
            cell: Some(cell),
            shared: Weak::clone(&self.shared.this),
        })
    }

    /// Ends the table's ownership of job `id`'s sealed result `result`, as
    /// `how` says: acknowledged by its delivery owner as consumed, or
    /// surrendered. Its record then expires like any terminal record, and
    /// the result is freed, before what covers it, once its outstanding
    /// reader is dropped, or at once. A result already released is refused
    /// with how it was, while its record lasts; an unknown one establishes
    /// nothing. Neither a project grant nor an operation's ownership is
    /// affected ([`Engine::release`] is the existing holds').
    pub(crate) fn release_result(&self, id: u64, result: ResultId, how: Released) -> Result<Released, ResultRefused> {
        let (mut table, now) = self.shared.lock_pruned();
        let owned = Engine::owned_result(&mut table, id, result)?;
        owned.released = Some(how);
        let detached = owned.cell.take();
        // A report never published ends with the result: its facts and
        // reserved bytes are released with it.
        #[cfg(target_os = "linux")]
        let unpublished = owned.report.take();
        // Outstanding report demand, as the last look at the waiters found
        // it; it stays until a look finds it served or gone.
        #[cfg(target_os = "linux")]
        let wanted = table.report_pressure;
        table.prune(now, &self.shared.limits);
        drop(table);
        // The table's share of the result, freed with no lock held, its
        // slot last.
        discard(detached);
        #[cfg(target_os = "linux")]
        {
            drop(unpublished);
            // Only an acknowledgement makes a published report eligible for
            // eviction (EA-05, EA-15); a surrender never does.
            if how == Released::Acknowledged {
                self.shared.reports.acknowledged(result);
                self.shared.reports.relieve(wanted);
            }
        }
        Ok(how)
    }

    /// Publishes the report of job `id`'s sealed result `result` to the
    /// session's store, once (D3-DEC15): built from the sealed result and the
    /// report ownership its job reserved before its physical authorization
    /// ([`Execution::reserve_report`]), so it asks for no capacity. The
    /// publication is the result's one reader while it builds: refused while
    /// another reader is outstanding, and nothing else reads the result
    /// meanwhile. The report is built and dropped with no table lock held. A
    /// second publication of the same result returns the summary of the
    /// first ([`Published::Replayed`]); a result whose job reserved no report
    /// (it ended before its physical authorization) has none
    /// ([`PublishRefused::Absent`]).
    #[cfg(target_os = "linux")]
    pub(crate) fn publish_report(&self, id: u64, result: ResultId) -> Result<Published, PublishRefused> {
        let (share, cell, state, failure) = {
            let (mut table, _) = self.shared.lock_pruned();
            let job_state = table.jobs.get(&id).map(|job| job.state.clone());
            let owned = Engine::owned_result(&mut table, id, result).map_err(PublishRefused::Result)?;
            if owned.published {
                let summary = self.shared.reports.summary(result);
                drop(table);
                return summary.map(Published::Replayed).ok_or(PublishRefused::Absent);
            }
            if owned.reading {
                return Err(PublishRefused::Result(ResultRefused::Reading));
            }
            let Some(share) = owned.report.take() else {
                return Err(PublishRefused::Absent);
            };
            let Some(cell) = owned.cell.as_ref().map(Arc::clone) else {
                owned.report = Some(share);
                return Err(PublishRefused::Result(ResultRefused::Unknown));
            };
            owned.reading = true;
            let (state, failure) = match job_state {
                Some(JobState::Failed(message)) => ("failed", Some(message)),
                Some(state) => (state.name(), None),
                None => ("failed", None),
            };
            (share, cell, state, failure)
        };
        let generated = cell
            .sealed
            .get()
            .and_then(|sealed| sealed.payload.as_ref())
            .and_then(|payload| payload.downcast_ref::<crate::generated::result::Generated>());
        let built = crate::reports::CompletedReport::build(state, failure.as_deref(), generated, *share);
        let published = match built {
            Ok(report) => self.shared.reports.publish(result, report).map_err(|refused| {
                drop(refused);
                PublishRefused::Exists
            }),
            Err((share, why)) => Err(PublishRefused::Exceeded(share, why)),
        };
        let mut table = self.shared.lock();
        let (put_back, outcome) = match published {
            Ok(summary) => (None, Ok(summary)),
            Err(PublishRefused::Exceeded(share, why)) => (Some(share), Err(why)),
            Err(_) => (None, Err("the report of this result is already published".to_owned())),
        };
        let owned = table.jobs.get_mut(&id).and_then(|job| job.owned.as_mut());
        let mut acknowledged = false;
        let refused = match (owned, outcome) {
            (Some(owned), Ok(summary)) => {
                owned.reading = false;
                owned.published = true;
                acknowledged = owned.released == Some(Released::Acknowledged);
                Ok(Published::Published(summary))
            }
            (Some(owned), Err(why)) => {
                owned.reading = false;
                owned.report = put_back.map(Box::new);
                Err(PublishRefused::Failed(why))
            }
            // Released and pruned while it was built: how it was released is
            // no longer known, so its report is never taken as acknowledged.
            (None, outcome) => outcome.map(Published::Published).map_err(PublishRefused::Failed),
        };
        drop(table);
        discard(Some(cell));
        // Acknowledged while it was being built: eligible at once.
        if acknowledged {
            self.shared.reports.acknowledged(result);
        }
        refused
    }

    /// The page of `section` from `cursor` of `result`'s published report,
    /// with its summary, encoded with no table lock held and no capacity
    /// reserved: the page's bytes are bounded by the protected
    /// communication's frame.
    #[cfg(target_os = "linux")]
    pub(crate) fn report_page(
        &self,
        result: ResultId,
        section: crate::reports::Section,
        cursor: crate::reports::Cursor,
    ) -> Result<(crate::reports::ReportSummary, crate::reports::Page), crate::reports::ReportRefused> {
        if result.session != self.session() {
            return Err(crate::reports::ReportRefused::WrongSession);
        }
        self.shared.reports.page(result, section, cursor)
    }

    /// Expires the detail of `result`'s published report ([`crate::reports::ReportStore::expire`]).
    #[cfg(target_os = "linux")]
    pub(crate) fn expire_report(&self, result: ResultId) -> Result<(), crate::reports::ReportRefused> {
        if result.session != self.session() {
            return Err(crate::reports::ReportRefused::WrongSession);
        }
        self.shared.reports.expire(result)
    }

    /// The session's report store.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn reports(&self) -> &crate::reports::ReportStore {
        &self.shared.reports
    }

    /// The result slots taken now ([`Limits::result_slots`]).
    #[cfg(test)]
    pub(crate) fn result_slots_taken(&self) -> usize {
        self.shared.results.taken()
    }

    /// The operations of `generation` that a job owns now, as an
    /// [`Observer`] of this engine reports them.
    #[cfg(test)]
    pub fn owned_operations(&self, generation: &str) -> HashSet<String> {
        owned_operations(&self.shared, generation)
    }

    pub fn summary(&self) -> Summary {
        self.shared.lock_pruned().0.summary(&self.shared.resources)
    }

    /// Execution slots occupied now: running bodies and steps, neither
    /// parked nor waiting between continuation steps.
    #[cfg(test)]
    pub(crate) fn slots_in_use(&self) -> usize {
        self.shared.lock().slots_in_use()
    }

    /// The worker session's identity: the nonce its owned results carry
    /// ([`ResultId::session`]), which a correlated session reports at its
    /// handshake. Fixed for the engine's lifetime.
    pub fn session(&self) -> u64 {
        self.shared.lock().nonce
    }

    /// Closes admission; accepted jobs keep running. Never reopens.
    pub fn drain(&self) -> Summary {
        let (mut table, _) = self.shared.lock_pruned();
        if table.admission == Admission::Open {
            table.admission = Admission::Draining;
        }
        table.summary(&self.shared.resources)
    }

    /// Begins the session's retirement while its client is connected
    /// ([`Engine::shutdown_within`]), with the default budget.
    pub fn shutdown(&self) -> Summary {
        self.shutdown_within(RETIREMENT_BUDGET)
    }

    /// Begins the session's retirement (see "Retirement" in the module
    /// documentation), which must end within `budget` from now unless it
    /// already began with an earlier deadline: closes admission and new
    /// physical issue, cancels every queued job and asks every running body
    /// to stop. Running jobs keep their grants until their bodies return, so
    /// the returned summary is settled only if nothing was running. A body
    /// awaiting a registration report still awaits it: the client remains
    /// connected and its attempt may be outstanding.
    pub fn shutdown_within(&self, budget: Duration) -> Summary {
        self.begin_retirement(Instant::now() + budget, false)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn retirement(&self) -> Option<Retirement> {
        self.shared.lock().retirement
    }

    /// The deadline of the retirement in progress, if it has begun.
    pub fn retirement_deadline(&self) -> Option<Instant> {
        self.shared.lock().retirement.map(|retirement| retirement.deadline)
    }

    /// The one transition that begins retirement, or shortens the deadline of
    /// one in progress; also retiring the session if `retire`, in the same
    /// lock acquisition as the stop requests, so a body that sees the stop its
    /// retirement requested also sees the retirement.
    fn begin_retirement(&self, deadline: Instant, retire: bool) -> Summary {
        self.begin_bounded(|begun| Retirement::new(begun, deadline), retire)
    }

    /// Retires the session within a retirement that began elsewhere, such
    /// as before this engine existed: its drain is kept as given, not
    /// recomputed from the time this call happens to run.
    #[cfg(target_os = "linux")]
    pub(crate) fn retire_within(&self, bound: Retirement) -> Summary {
        self.begin_bounded(|_| bound, true)
    }

    fn begin_bounded(&self, requested: impl FnOnce(Instant) -> Retirement, retire: bool) -> Summary {
        let (mut table, now) = self.shared.lock_pruned();
        let begun = Instant::now();
        let requested = requested(begun);
        let retirement = table.retirement.map_or(requested, |current| current.earliest(requested));
        table.retirement = Some(retirement);
        table.retired |= retire;
        table.admission = Admission::Stopping;
        let queued: Vec<u64> = table.queue.iter().copied().collect();
        let discarded: Vec<Option<Work>> = queued
            .into_iter()
            .map(|id| table.cancel_queued(id, now))
            .collect();
        let mut gated = Vec::new();
        for (id, job) in &table.jobs {
            if job.state == JobState::Running {
                job.stop.store(true, Ordering::Release);
                if matches!(job.step, Some(Suspension::Gated(_))) || job.starting() {
                    gated.push(*id);
                }
            }
        }
        let closed: Vec<Box<dyn Continuation>> = gated
            .into_iter()
            .filter_map(|id| table.close_gated(id, now))
            .collect();
        let expired = table.drained(begun);
        table.interrupt_reserving(None, expired);
        table.prune(now, &self.shared.limits);
        let summary = table.summary(&self.shared.resources);
        drop(table);
        // The write owner goes on attempting what it holds, and accepts
        // settlement, until the drain ends (`writer`). A retirement that
        // begins with its drain already ended (a zero budget, or a deadline
        // already passed) asks the attempt under way to stop at once; before
        // the drain's end this asks nothing.
        #[cfg(target_os = "linux")]
        if let Some(writer) = self.shared.writer() {
            writer.retire(retirement.drain);
            writer.interrupt_drained();
        }
        // The authentication owner interrupts its accepted operations at
        // once and settles its authority by the same deadline.
        #[cfg(target_os = "linux")]
        if let Some(owner) = self.shared.authentication() {
            owner.retire(retirement.drain, retirement.deadline);
        }
        self.shared.dispatch.notify_all();
        self.shared.settled.notify_all();
        self.shared.codec_free.notify_all();
        self.shared.gate.notify_all();
        drop(discarded);
        drop(closed);
        summary
    }

    /// Waits up to `timeout` for the engine to settle and returns the latest
    /// summary, settled or not.
    #[cfg(test)]
    pub fn wait_settled(&self, timeout: Duration) -> Summary {
        let deadline = Instant::now() + timeout;
        let mut table = self.shared.lock();
        loop {
            let summary = table.summary(&self.shared.resources);
            let now = Instant::now();
            if summary.settled() || now >= deadline {
                return summary;
            }
            table = unpoisoned(self.shared.settled.wait_timeout(table, deadline - now)).0;
        }
    }

    /// `(parked bodies, live execution threads)`.
    #[cfg(test)]
    pub(crate) fn parking(&self) -> (usize, usize) {
        let table = self.shared.lock();
        (table.parked, table.threads)
    }

    /// `(live execution threads, threads ever started, thread handles kept)`.
    #[cfg(test)]
    pub(crate) fn workers(&self) -> (usize, usize, usize) {
        let table = self.shared.lock();
        let handles = self.shared.threads_lock().len();
        (table.threads, table.started, handles)
    }

    /// Whether job `id` was admitted as a continuation job, started with a
    /// started-continuation unit: continuation steps, which wait for
    /// capacity holding no worker, or a recovery body that may hand over to
    /// them. Any other job is a synchronous body.
    #[cfg(test)]
    pub(crate) fn executes_as_continuation(&self, id: u64) -> Option<bool> {
        self.shared.lock().jobs.get(&id).map(|job| job.continuation)
    }

    /// What job `id` holds of its project: whether it runs holding the
    /// project's grant, and for a phased job whether it holds a footprint
    /// (`None` for a job that is not phased).
    #[cfg(test)]
    pub(crate) fn authority(&self, id: u64) -> Option<(bool, Option<bool>)> {
        self.shared.lock().jobs.get(&id).map(|job| {
            (
                job.grant && job.state == JobState::Running,
                job.phased.then_some(job.footprint.is_some()),
            )
        })
    }

    /// How many references the engine and others hold to the footprint job
    /// `id` holds, if any (it is one of them).
    #[cfg(test)]
    pub(crate) fn footprint_owners(&self, id: u64) -> Option<usize> {
        self.shared.lock().jobs.get(&id)?.footprint.as_ref().map(Arc::strong_count)
    }

    /// Whether job `id` waits for capacity as an ordinary waiter that a later
    /// reservation has bypassed ([`Table::age_bypassed`]).
    #[cfg(test)]
    pub(crate) fn aged(&self, id: u64) -> Option<bool> {
        match self.shared.lock().jobs.get(&id).map(|job| (&job.step, &job.codec)) {
            Some((Some(Suspension::Reserving { aged, .. }), _)) | Some((_, CodecWait::Waiting { aged })) => Some(*aged),
            _ => None,
        }
    }

    /// Whether capacity waiter `id` takes part in the capacity rules now, as
    /// the engine judges it under its lock ([`Table::competing`]): the
    /// authoritative probe of a waiter's eligibility, so a test observes it
    /// instead of waiting for something not to happen.
    #[cfg(test)]
    pub(crate) fn eligible(&self, id: u64) -> Option<bool> {
        let mut table = self.shared.lock();
        table.reserving.contains(&id).then(|| table.competing(id, &self.shared.resources))
    }

    /// Whether job `id` waits for authority and has been passed ("Bounded
    /// progression" in the module documentation).
    #[cfg(test)]
    pub(crate) fn passed(&self, id: u64) -> Option<bool> {
        self.shared.lock().jobs.get(&id).map(|job| job.passed)
    }

    /// Whether waiting job `id` may start now as far as authority is
    /// concerned ([`Table::startable`]).
    #[cfg(test)]
    pub(crate) fn startable(&self, id: u64) -> Option<bool> {
        let table = self.shared.lock();
        let job = table.jobs.get(&id)?;
        Some(table.startable(id, job, &self.shared.resources))
    }

    /// Whether queued job `id` may start as far as its project is concerned
    /// ([`Table::project_free`]).
    #[cfg(test)]
    pub(crate) fn project_free_for(&self, id: u64) -> Option<bool> {
        let table = self.shared.lock();
        let job = table.jobs.get(&id)?;
        Some(table.project_free(job))
    }

    /// `(claim waiters, settlement waiters)`.
    #[cfg(test)]
    pub(crate) fn authority_waiters(&self) -> (usize, usize) {
        let table = self.shared.lock();
        (table.claiming.len(), table.settling.len())
    }

    /// `(continuations waiting for capacity, ready, suspended, running
    /// continuation jobs)`.
    #[cfg(test)]
    pub(crate) fn continuations(&self) -> (usize, usize, usize, usize) {
        let table = self.shared.lock();
        (
            table.reserving.len(),
            table.ready.len(),
            table.suspended,
            table.continuations,
        )
    }

    /// The engine's resource ledger, which the session's other bounded
    /// services (`crate::reads`) reserve from too, so the session's
    /// resources are accounted in one place.
    pub(crate) fn resources(&self) -> &Arc<Ledger> {
        &self.shared.resources
    }

    /// A handle that observes the engine without keeping it alive, for a
    /// service that serves the session apart from the protocol thread.
    #[cfg(target_os = "linux")]
    pub fn observer(&self) -> Observer {
        Observer {
            shared: Arc::downgrade(&self.shared),
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn writer_stats(&self) -> Option<writer::Stats> {
        self.shared.writer().map(|writer| writer.stats())
    }

    /// Makes the write owner's thread fail outside an attempt.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn fail_writer_outside_attempt(&self) {
        if let Some(writer) = self.shared.writer() {
            writer.fail_outside_attempt();
        }
    }

    /// Starts the session's database write owner for the database at
    /// `database` of `generation`: one thread, independent of the execution
    /// workers, that opens and exclusively owns its own writable store and
    /// attempts the continuations' database writes (`writer`). At most one
    /// per session; refused once the session has retired.
    #[cfg(target_os = "linux")]
    #[cfg_attr(not(test), expect(dead_code, reason = "the worker starts its write owner with the store it opened (`start_writer_with`)"))]
    pub fn start_writer(&self, database: &std::path::Path, generation: &str) -> io::Result<()> {
        self.install_writer(generation, writer::Source::Open(database.to_owned())).map_err(|(error, _)| error)
    }

    /// Starts the write owner with a store opened beforehand, such as by the
    /// session's exclusive startup initialization, which hands it over: the
    /// owner then holds the only handle to it, and makes it report
    /// contention at once before its first attempt, whatever busy timeout it
    /// was opened with (`Store::make_prompt`).
    #[cfg(target_os = "linux")]
    #[cfg_attr(not(test), expect(dead_code, reason = "the worker hands its store over with `start_writer_returning`"))]
    pub fn start_writer_with(&self, store: Store) -> io::Result<()> {
        self.start_writer_returning(store).map_err(|(error, _)| error)
    }

    /// [`Engine::start_writer_with`], handing a refused store back unclosed,
    /// so its caller can close it and confirm the closure. A store the write
    /// owner had already taken when it failed is not handed back.
    #[cfg(target_os = "linux")]
    pub(crate) fn start_writer_returning(&self, store: Store) -> Result<(), (io::Error, Option<Store>)> {
        let generation = store.generation().to_owned();
        self.install_writer(&generation, writer::Source::Store(store)).map_err(|(error, source)| {
            let store = match source {
                Some(writer::Source::Store(store)) => Some(store),
                _ => None,
            };
            (error, store)
        })
    }

    #[cfg(target_os = "linux")]
    fn install_writer(&self, generation: &str, source: writer::Source) -> Result<(), (io::Error, Option<writer::Source>)> {
        let mut slot = self
            .shared
            .writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            return Err((
                io::Error::new(io::ErrorKind::AlreadyExists, "the session's write owner has already started"),
                Some(source),
            ));
        }
        let table = self.shared.lock();
        if table.retirement.is_some() {
            return Err((io::Error::other("the session is retiring"), Some(source)));
        }
        let capacity = self
            .shared
            .resources
            .capacities()
            .get(Resource::DatabaseRequests)
            .total
            .count;
        let writer = writer::Writer::start(
            Arc::downgrade(&self.shared),
            table.nonce,
            generation.to_owned(),
            capacity,
            source,
        )
        .map_err(|error| (error, None))?;
        drop(table);
        *slot = Some(writer);
        Ok(())
    }

    /// Enters `continuation` as a running job of `project` that no client
    /// submitted (see "Background entry" in the module documentation), or
    /// refuses at once.
    #[cfg(target_os = "linux")]
    pub(crate) fn enter_background(&self, project: &str, continuation: Box<dyn Continuation>) -> Result<u64, BackgroundRefused> {
        let kind = continuation.kind();
        let needs = [(Resource::Continuations, Need::count(1))];
        let mut table = self.shared.lock();
        // A refused continuation is dropped after the table is unlocked.
        if table.admission != Admission::Open || table.exclusion != Exclusion::None || table.retirement.is_some() || table.retired {
            drop(table);
            return Err(BackgroundRefused::Closed);
        }
        let granted = table
            .jobs
            .iter()
            .find(|(_, job)| job.state == JobState::Running && (job.grant && job.project == project || job.has_whole(project)))
            .map(|(id, _)| *id);
        if let Some(job) = granted {
            drop(table);
            return Err(BackgroundRefused::Occupied { job });
        }
        let (blocked, woken) = table.grant_reservations(&self.shared.resources);
        let unit = match blocked.first(&self.shared.resources, Class::Entry, &needs) {
            Some(_) => None,
            None => table.reserve_past(&self.shared.resources, Class::Entry, &needs).ok(),
        };
        if woken {
            self.shared.wake_granted(&mut table);
        }
        let Some(unit) = unit else {
            drop(table);
            return Err(BackgroundRefused::Capacity);
        };
        let id = table.next_id;
        table.next_id += 1;
        table.jobs.insert(
            id,
            Job {
                handover: false,
                parent: None,
                children: 0,
                joined: 0,
                pending: None,
                kind,
                project: project.to_owned(),
                state: JobState::Running,
                progress: Progress::default(),
                work: None,
                stop: Arc::new(AtomicBool::new(false)),
                settled_at: None,
                codec: CodecWait::Idle,
                specification: None,
                result: None,
                held: false,
                owned: None,
                gate: None,
                completed: false,
                continuation: true,
                step: None,
                unit: Some(unit),
                ready_at: 0,
                write: None,
                issuing: 0,
                grant: false,
                phased: false,
                passed: false,
                footprint: None,
                released: None,
            },
        );
        table.background_running();
        table.background.push(id);
        table.continuations += 1;
        table.suspended += 1;
        table.make_ready(id, continuation, Completion::Started);
        drop(table);
        self.shared.dispatch.notify_all();
        Ok(id)
    }

    /// Asks every background job, and what it entered, to stop at its next
    /// safe boundary, and waits until `deadline` at the latest for them to
    /// end: whether none is running. Nothing already issued is interrupted,
    /// and what a stopped job leaves stays recorded for a later entry.
    #[cfg(target_os = "linux")]
    pub(crate) fn background_yielded_by(&self, deadline: Instant) -> bool {
        let mut table = self.shared.lock();
        if !table.background_running() {
            return true;
        }
        table.stop_background(None);
        self.shared.dispatch.notify_all();
        loop {
            if !table.background_running() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            table = unpoisoned(self.shared.settled.wait_timeout(table, deadline - now)).0;
        }
    }

    /// Excludes every new admission for a managed Restore's replacement
    /// (`crate::restore`), if job `id` is the only job of the session that
    /// is queued or running; terminal records, retained results among them,
    /// are no conflict. The predicate and the exclusion are decided in one
    /// acquisition of the table lock that every admission takes, so either a
    /// competing submission was admitted first and this returns `false`, or
    /// the exclusion holds and the submission is refused. Refused also once
    /// the session is retiring.
    #[cfg(target_os = "linux")]
    pub(crate) fn exclude_alone(&self, id: u64) -> bool {
        let mut table = self.shared.lock();
        let alone = table.queue.iter().all(|queued| *queued == id)
            && table.jobs.iter().all(|(job, record)| *job == id || !matches!(record.state, JobState::Queued | JobState::Running));
        if !alone || table.retirement.is_some() || table.exclusion != Exclusion::None {
            return false;
        }
        table.exclusion = Exclusion::Replacing;
        true
    }

    /// Excludes every new admission for good: a Restore whose outcome could
    /// not be confirmed.
    #[cfg(target_os = "linux")]
    pub(crate) fn exclude(&self) {
        self.shared.lock().exclusion = Exclusion::Replacing;
    }

    /// Narrows a Restore's exclusion to its adoption: only jobs of `kind`
    /// are admitted until [`Engine::end_exclusion`].
    #[cfg(target_os = "linux")]
    pub(crate) fn exclude_but(&self, kind: &'static str) {
        self.shared.lock().exclusion = Exclusion::Adopting(kind);
    }

    /// Ends a Restore's exclusion: its replacement was refused before
    /// anything closed, or its client settled its adoption.
    #[cfg(target_os = "linux")]
    pub(crate) fn end_exclusion(&self) {
        self.shared.lock().exclusion = Exclusion::None;
    }

    /// The exclusion in force.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn exclusion(&self) -> Exclusion {
        self.shared.lock().exclusion
    }

    /// Tells the write owner, if any, that nothing more comes: it ends as
    /// soon as it holds nothing, closing its store. Only a managed Restore
    /// does this outside retirement, once it is the session's only job.
    #[cfg(target_os = "linux")]
    pub(crate) fn close_writer(&self) {
        if let Some(writer) = self.shared.writer() {
            writer.close();
        }
    }

    /// `None` while the write owner closed by [`Engine::close_writer`] has
    /// not ended by `deadline`, waiting until then at the latest without
    /// holding its slot; once it has, its thread is joined, its slot emptied
    /// for [`Engine::reopen_writer`], and whether it closed its store cleanly
    /// with nothing abandoned. `Some(true)` with no write owner.
    #[cfg(target_os = "linux")]
    pub(crate) fn writer_close_settled_by(&self, deadline: Instant) -> Option<bool> {
        let Some(writer) = self.shared.writer() else { return Some(true) };
        if !writer.join_by(deadline) {
            return None;
        }
        let clean = writer.closed_cleanly() && writer.abandoned().is_empty();
        let mut slot = self.shared.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if clean && slot.as_ref().is_some_and(|held| Arc::ptr_eq(held, &writer)) {
            *slot = None;
        }
        Some(clean)
    }

    /// Starts a write owner on `store` after [`Engine::writer_close_settled_by`]
    /// confirmed the previous one closed: a managed Restore's adopted (or
    /// recovered) database. Refused once the session is retiring.
    #[cfg(target_os = "linux")]
    pub(crate) fn reopen_writer(&self, store: Store) -> Result<(), (io::Error, Option<Store>)> {
        self.start_writer_returning(store)
    }

    /// Retires the session, once its client can no longer report anything,
    /// with the default budget unless an earlier deadline is in force
    /// ([`Engine::retire_by`]).
    pub fn retire(&self) -> Summary {
        self.retire_by(Instant::now() + RETIREMENT_BUDGET)
    }

    /// Retires the session, once its client can no longer report anything:
    /// begins retirement, or shortens its deadline to `deadline`, and also
    /// ends every registration and legacy-body wait, whose body then settles
    /// from the durable records. Releasing its grants then lets no other job
    /// be selected, as admission is closed and the queue empty. The bodies'
    /// stop requests carry the retirement, so none mistakes the session's
    /// loss for a requested stop. Returns the summary as `shutdown` does.
    pub fn retire_by(&self, deadline: Instant) -> Summary {
        self.begin_retirement(deadline, true)
    }

    /// Retires the session with the default budget ([`Engine::join_by`]).
    #[cfg(test)]
    pub fn join(&self) -> Retired {
        self.join_by(Instant::now() + RETIREMENT_BUDGET)
    }

    /// Retires the session ([`Engine::retire_by`]) and waits, until the
    /// retirement's deadline at the latest, for every execution thread to
    /// end, which happens only after every running body has returned and
    /// settled; once the drain has ended, waits for protected capacity end
    /// too. Then lets the write owner end once it holds nothing more, and
    /// waits for it within the same deadline. A thread or write owner still
    /// running at the deadline is reported, not joined: the process's exit
    /// is what ends it.
    pub fn join_by(&self, deadline: Instant) -> Retired {
        self.join_until(deadline, true)
    }

    /// Polling must not shorten the drain just to observe pending workers.
    pub(crate) fn join_until(&self, deadline: Instant, wait: bool) -> Retired {
        self.retire_by(deadline);
        let Some(retirement) = self.shared.lock().retirement else {
            unreachable!("retirement began above");
        };
        // Taken before the table: the writer's slot is never locked while
        // the table is.
        #[cfg(target_os = "linux")]
        let writer = self.shared.writer();
        let mut expired = false;
        let mut table = self.shared.lock();
        loop {
            if table.threads == 0 {
                break;
            }
            let now = Instant::now();
            if !expired && now >= retirement.drain {
                expired = true;
                table.interrupt_reserving(None, true);
                self.shared.dispatch.notify_all();
                self.shared.gate.notify_all();
            }
            // Once the drain has ended, the write owner's attempt under way is
            // asked to stop, and asked again while it runs (`writer`).
            #[cfg(target_os = "linux")]
            let renew = (expired && writer.as_ref().is_some_and(|writer| writer.interrupt_drained()))
                .then(|| now + writer::INTERRUPT_AGAIN);
            #[cfg(not(target_os = "linux"))]
            let renew: Option<Instant> = None;
            if !wait || now >= retirement.deadline {
                break;
            }
            let until = if expired {
                renew.map_or(retirement.deadline, |at| at.min(retirement.deadline))
            } else {
                retirement.drain
            };
            table = unpoisoned(self.shared.settled.wait_timeout(table, until - now)).0;
        }
        let until = if wait { retirement.deadline } else { Instant::now() };
        let workers_joined = table.threads == 0;
        let unfinished = table.unfinished();
        drop(table);
        // Only threads that have ended are joined: no thread starts once the
        // session has retired, and one started before was recorded before
        // the retirement could take the lock.
        let handles = std::mem::take(&mut *self.shared.threads_lock());
        let mut running = Vec::new();
        for handle in handles {
            if workers_joined || handle.is_finished() {
                if let Err(_payload) = handle.join() {
                    fail_stop("an execution thread terminated abnormally");
                }
            } else {
                running.push(handle);
            }
        }
        *self.shared.threads_lock() = running;
        // Once every continuation has settled the write owner is told that
        // nothing more comes; it ends as soon as it holds nothing.
        #[cfg(target_os = "linux")]
        let (writer_joined, abandoned) = match self.shared.writer() {
            Some(writer) => {
                if workers_joined {
                    writer.close();
                }
                (writer.join_by(until), writer.abandoned())
            }
            None => (true, Vec::new()),
        };
        #[cfg(not(target_os = "linux"))]
        let writer_joined = true;
        // The authentication owner settles by the same deadline whether or
        // not every continuation has; once they have, nothing more comes.
        // Its custody stays with its handle's holder: the session only
        // reports whether the authority was released.
        #[cfg(target_os = "linux")]
        let authentication = self.shared.authentication().map(|owner| {
            if workers_joined {
                owner.close();
            }
            let released = owner.released_by(until);
            let (custody, report) = owner.report();
            AuthenticationRetired { released, custody, report }
        });
        Retired {
            summary: self.summary(),
            workers_joined,
            writer_joined,
            unfinished,
            #[cfg(target_os = "linux")]
            abandoned,
            #[cfg(target_os = "linux")]
            authentication,
        }
    }

    /// Installs the session's authentication owner
    /// (`crate::authentication::owner`), started over this engine's ledger:
    /// at most one per session; refused once the session has retired. The
    /// session is lent a submitter; custody stays with `owner`'s holder,
    /// whom neither a refusal nor the session's destruction deprives of
    /// it. The owner is retired with the session and settles by its
    /// deadline.
    #[cfg(target_os = "linux")]
    pub(crate) fn install_authentication(&self, owner: &crate::authentication::owner::AuthenticationOwner) -> io::Result<()> {
        if !Arc::ptr_eq(owner.ledger(), &self.shared.resources) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the authentication owner reserves in another ledger"));
        }
        let mut slot = self.shared.authentication.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the session's authentication owner is installed"));
        }
        if self.shared.lock().retirement.is_some() {
            return Err(io::Error::other("the session is retiring"));
        }
        *slot = Some(owner.submitter());
        Ok(())
    }

    /// What the session holds of its installed authentication owner, if
    /// any: submission and observation, never custody. A protocol session
    /// asks for it per request, since installation follows the owner's
    /// asynchronous opening (`crate::lifecycle::ready`).
    #[cfg(target_os = "linux")]
    pub(crate) fn authentication(&self) -> Option<crate::authentication::owner::Submitter> {
        self.shared.authentication()
    }

    /// The engine's ledger, for a component that reserves in it.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn ledger(&self) -> Arc<Ledger> {
        Arc::clone(&self.shared.resources)
    }

    /// After [`Engine::join_by`]: whether the write owner, if the session
    /// had one, ended and closed its store without failure.
    #[cfg(target_os = "linux")]
    pub fn writer_closed(&self) -> bool {
        self.shared.writer().is_none_or(|writer| writer.closed_cleanly())
    }
}

/// Observes an engine from another thread ([`Engine::observer`]); answers as
/// an empty engine once the engine is gone.
#[cfg(target_os = "linux")]
#[derive(Clone)]
pub struct Observer {
    shared: Weak<Shared>,
}

#[cfg(target_os = "linux")]
impl Observer {
    /// The operations of `generation` that a job owns now, for a records-only
    /// view to tell live work from interrupted work. Read only: it grants
    /// nothing, and an operation may be owned or released right after.
    pub fn owned_operations(&self, generation: &str) -> HashSet<String> {
        self.shared
            .upgrade()
            .map_or_else(HashSet::new, |shared| owned_operations(&shared, generation))
    }
}

#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
fn owned_operations(shared: &Shared, generation: &str) -> HashSet<String> {
    shared
        .lock()
        .operations
        .keys()
        .filter(|(owned, _)| owned == generation)
        .map(|(_, operation)| operation.clone())
        .collect()
}

impl Drop for Engine {
    // Signals only: blocking here could hang on a body that never returns.
    fn drop(&mut self) {
        self.retire();
    }
}

/// One worker: serves the steps [`Table::claim`] selects, a synchronous body
/// to its end or one continuation step, until the session no longer needs
/// it.
fn execute(shared: &Shared) {
    let slots = shared.limits.execution_threads;
    let mut table = shared.lock();
    loop {
        let claimed = table.claim(&shared.limits, &shared.resources);
        shared.wake_codec_waits(&mut table);
        match claimed {
            Some(Dispatch::Fresh {
                id,
                work,
                stop,
                gated,
            }) => {
                drop(table);
                let execution = Execution {
                    shared,
                    id,
                    stop,
                    specification: Mutex::new(None),
                };
                // Containing a panic lets the job settle and release its
                // grants; a continuation it held is dropped while unwinding,
                // releasing what it reserved.
                let stepped = panic::catch_unwind(AssertUnwindSafe(|| {
                    if gated {
                        let Some(specification) = execution.wait_at_gate() else {
                            // Stopped before execution was authorized: the
                            // body never runs, and the accepted stop settles
                            // the job as cancelled.
                            drop(work);
                            return Next::Done(Ok(()));
                        };
                        *execution
                            .specification
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = Some(specification);
                    }
                    match work {
                        Work::Continuation(continuation) => {
                            continuation.resume(&execution, Completion::Started)
                        }
                        work => Next::Done(work.run_body(&execution)),
                    }
                }));
                let panicked = stepped.is_err();
                let next = stepped.unwrap_or_else(|_| Next::Done(Err("execution panicked".to_owned())));
                table = shared.finish_step(id, next, panicked);
            }
            Some(Dispatch::Resumed {
                id,
                continuation,
                completion,
                stop,
                released,
            }) => {
                drop(table);
                drop(released);
                let execution = Execution {
                    shared,
                    id,
                    stop,
                    specification: Mutex::new(None),
                };
                let stepped = panic::catch_unwind(AssertUnwindSafe(|| {
                    continuation.resume(&execution, completion)
                }));
                let panicked = stepped.is_err();
                let next = stepped.unwrap_or_else(|_| Next::Done(Err("execution panicked".to_owned())));
                table = shared.finish_step(id, next, panicked);
            }
            None if (table.admission == Admission::Stopping && table.continuations == 0)
                || table.threads > table.parked + slots =>
            {
                // Shutdown emptied the queue, admission stays closed and no
                // continuation is left to resume, or this idle thread was
                // started for a slot a parked body lent out and has since
                // taken back. `join_by` waits for the last one.
                table.threads -= 1;
                shared.settled.notify_all();
                return;
            }
            None if !table.reserving.is_empty() => {
                // EA-15: a waiter short of report bytes; eligible reports are
                // evicted with no table lock held, and their release wakes the
                // waiters through the ledger's notification. The demand is
                // read, not taken: each look at the waiters (the claim above)
                // recomputes it, so it lasts until served, stopped or gone,
                // and a report that becomes eligible later wakes this thread
                // through the store's notification.
                #[cfg(target_os = "linux")]
                {
                    let wanted = table.report_pressure;
                    if wanted > 0 {
                        drop(table);
                        let evicted = shared.reports.relieve(wanted);
                        table = shared.lock();
                        if evicted > 0 {
                            continue;
                        }
                    }
                }
                table = unpoisoned(shared.dispatch.wait_timeout(table, CAPACITY_RECHECK)).0;
            }
            None => table = unpoisoned(shared.dispatch.wait(table)),
        }
    }
}

#[cfg(test)]
mod tests {
    mod abandonment;
    mod progression;

    use super::*;
    use std::env;
    use std::process::{Command, Output};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::{self, Receiver, Sender};

    const WAIT: Duration = Duration::from_secs(10);

    fn limits(execution_threads: usize, waiting_jobs: usize) -> Limits {
        Limits {
            execution_threads,
            waiting_jobs,
            retained_terminal: 100,
            terminal_retention: Duration::from_secs(300),
            codec_slots: 1,
            specification_bytes: 64,
            affected_paths: 8,
            result_slots: 4,
        }
    }

    /// The whole outcome capacity of an engine built from [`limits`]: two
    /// members for every item its declared paths may record.
    fn all_outcomes() -> Need {
        #[cfg(target_os = "linux")]
        let items_per_path = crate::durable::MAX_ITEMS_PER_PATH;
        #[cfg(not(target_os = "linux"))]
        let items_per_path = 1;
        Need::count(limits(1, 1).affected_paths * items_per_path * 2)
    }

    fn engine(execution_threads: usize, waiting_jobs: usize) -> Engine {
        Engine::new(limits(execution_threads, waiting_jobs)).unwrap()
    }

    fn work(body: impl FnOnce(&Execution) -> Result<(), String> + Send + 'static) -> Work {
        Work::Test(Box::new(body))
    }

    /// A body that reports its start, then returns whatever the test releases
    /// it with. Dropping the gate releases it with an error, so a failing test
    /// never leaves a body blocked.
    struct Gate {
        started: Receiver<()>,
        release: Sender<Result<(), String>>,
    }

    impl Gate {
        fn wait_started(&self) {
            self.started.recv_timeout(WAIT).expect("job body started");
        }

        fn has_started(&self) -> bool {
            self.started.try_recv().is_ok()
        }

        fn finish(&self, result: Result<(), String>) {
            self.release.send(result).unwrap();
        }
    }

    fn gated() -> (Work, Gate) {
        let (started_tx, started) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<Result<(), String>>();
        let body = work(move |_| {
            started_tx.send(()).unwrap();
            release_rx
                .recv_timeout(WAIT)
                .unwrap_or_else(|_| Err("gate released by drop".into()))
        });
        (body, Gate { started, release })
    }

    fn state(engine: &Engine, id: u64) -> JobState {
        engine.status(id).unwrap().state
    }

    fn wait_for_state(engine: &Engine, id: u64, expected: JobState) {
        let deadline = Instant::now() + WAIT;
        while state(engine, id) != expected {
            assert!(
                Instant::now() < deadline,
                "job {id} never reached {expected:?}"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    struct ManualClock {
        base: Instant,
        offset: Mutex<Duration>,
    }

    impl ManualClock {
        fn new() -> Arc<ManualClock> {
            Arc::new(ManualClock {
                base: Instant::now(),
                offset: Mutex::new(Duration::ZERO),
            })
        }

        fn advance(&self, by: Duration) {
            *self.offset.lock().unwrap() += by;
        }

        fn clock(self: &Arc<Self>) -> Clock {
            let clock = Arc::clone(self);
            Arc::new(move || clock.base + *clock.offset.lock().unwrap())
        }
    }

    #[test]
    fn executes_work_with_unique_ids_and_monotonic_progress() {
        let engine = engine(2, 16);
        let (observed_tx, observed) = mpsc::channel();
        let first = engine
            .submit(
                1,
                "p",
                work(move |execution| {
                    execution.progress(1, 4);
                    execution.progress(3, 4);
                    execution.progress(2, 4);
                    execution.progress(5, 4);
                    observed_tx.send(()).unwrap();
                    Ok(())
                }),
            )
            .unwrap();
        assert_eq!(first.id, 1);
        assert_eq!(first.state, JobState::Queued);
        assert_eq!(first.kind, "test");
        observed.recv_timeout(WAIT).unwrap();
        wait_for_state(&engine, 1, JobState::Succeeded);
        let settled = engine.status(1).unwrap();
        assert_eq!(
            settled.progress,
            Progress {
                completed: 3,
                total: 4
            }
        );
        assert!(!settled.stop_requested);

        let ids: Vec<u64> = (2..=4)
            .map(|n| engine.submit(n, "q", work(|_| Ok(()))).unwrap().id)
            .collect();
        assert_eq!(ids, [2, 3, 4]);
        assert!(engine.wait_settled(WAIT).settled());
        for id in ids {
            assert_eq!(state(&engine, id), JobState::Succeeded);
        }
    }

    #[test]
    fn failures_and_panics_settle_as_failed_and_release_their_grants() {
        let engine = engine(1, 16);
        engine
            .submit(1, "p", work(|_| Err("x".repeat(2000))))
            .unwrap();
        engine
            .submit(2, "p", work(|_| panic!("deliberate test panic")))
            .unwrap();
        engine.submit(3, "p", work(|_| Ok(()))).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        match state(&engine, 1) {
            JobState::Failed(message) => assert_eq!(message.len(), MAX_FAILURE_BYTES),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            state(&engine, 2),
            JobState::Failed("execution panicked".into())
        );
        assert_eq!(state(&engine, 3), JobState::Succeeded);
    }

    #[test]
    fn admission_is_validated_and_bounded_by_waiting_jobs() {
        let engine = engine(1, 2);
        for project in ["", &"p".repeat(MAX_PROJECT_BYTES + 1)] {
            assert!(matches!(
                engine.submit(1, project, work(|_| Ok(()))),
                Err(AdmissionError::Invalid(_))
            ));
        }
        let (running, gate) = gated();
        engine.submit(1, "a", running).unwrap();
        gate.wait_started();
        engine.submit(2, "b", work(|_| Ok(()))).unwrap();
        engine.submit(3, "c", work(|_| Ok(()))).unwrap();
        assert_eq!(
            engine.submit(4, "d", work(|_| Ok(()))),
            Err(AdmissionError::CapacityReached)
        );
        let summary = engine.summary();
        assert_eq!((summary.running, summary.queued), (1, 2));

        engine.cancel(2).unwrap();
        // The capacity-rejected number was not consumed.
        assert_eq!(engine.submit(4, "d", work(|_| Ok(()))).unwrap().id, 4);
        gate.finish(Ok(()));
        assert!(engine.wait_settled(WAIT).settled());
    }

    #[test]
    fn duplicate_submissions_are_rejected_without_naming_a_job() {
        let engine = Engine::new(Limits {
            retained_terminal: 1,
            ..limits(1, 1)
        })
        .unwrap();
        let executed = Arc::new(AtomicUsize::new(0));
        let counted = || {
            let executed = Arc::clone(&executed);
            work(move |_| {
                executed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        };
        let never = |what: &'static str| work(move |_| panic!("{what} executed"));

        assert_eq!(engine.submit(5, "p", counted()).unwrap().id, 1);
        assert!(engine.wait_settled(WAIT).settled());
        // An exact repeat, a repeat with other contents or another project,
        // and an older number are all plain duplicates.
        for (submission, project) in [(5, "p"), (5, "other"), (4, "p"), (0, "p")] {
            assert_eq!(
                engine.submit(submission, project, never("duplicate")),
                Err(AdmissionError::Duplicate)
            );
        }
        // Invalid input and a full queue do not consume their number.
        assert!(matches!(
            engine.submit(6, "", never("invalid")),
            Err(AdmissionError::Invalid(_))
        ));
        let (running, gate) = gated();
        assert_eq!(engine.submit(6, "p", running).unwrap().id, 2);
        gate.wait_started();
        assert_eq!(engine.submit(7, "q", counted()).unwrap().id, 3);
        assert_eq!(
            engine.submit(8, "r", never("over capacity")),
            Err(AdmissionError::CapacityReached)
        );
        gate.finish(Ok(()));
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(engine.submit(8, "r", counted()).unwrap().id, 4);
        assert!(engine.wait_settled(WAIT).settled());

        // Job 1's record has been evicted; its number is still not admissible.
        assert_eq!(engine.status(1), Err(UnknownJob { expired: true }));
        assert_eq!(engine.summary().retained, 1);
        for submission in [5, 8] {
            assert_eq!(
                engine.submit(submission, "p", never("evicted duplicate")),
                Err(AdmissionError::Duplicate)
            );
        }

        // Closed admission rejects even a fresh number.
        engine.drain();
        assert_eq!(
            engine.submit(9, "p", never("closed")),
            Err(AdmissionError::Closed)
        );
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(executed.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn concurrency_is_bounded_by_execution_threads() {
        let engine = engine(2, 16);
        let gates: Vec<Gate> = ["a", "b", "c", "d"]
            .iter()
            .enumerate()
            .map(|(n, project)| {
                let (body, gate) = gated();
                engine.submit(n as u64, project, body).unwrap();
                gate
            })
            .collect();
        gates[0].wait_started();
        gates[1].wait_started();
        let summary = engine.summary();
        assert_eq!((summary.running, summary.queued), (2, 2));
        assert!(!gates[2].has_started() && !gates[3].has_started());

        gates[0].finish(Ok(()));
        gates[2].wait_started();
        assert!(!gates[3].has_started());
        for gate in &gates[1..] {
            gate.finish(Ok(()));
        }
        assert!(engine.wait_settled(WAIT).settled());
    }

    #[test]
    fn a_project_runs_one_job_at_a_time_in_submission_order() {
        let engine = engine(2, 16);
        let order = Arc::new(Mutex::new(Vec::new()));
        let in_flight = Arc::new(AtomicUsize::new(0));
        for n in 1..=6u64 {
            let (order, in_flight) = (Arc::clone(&order), Arc::clone(&in_flight));
            engine
                .submit(
                    n,
                    "p",
                    work(move |_| {
                        assert_eq!(in_flight.fetch_add(1, Ordering::SeqCst), 0);
                        thread::sleep(Duration::from_millis(2));
                        order.lock().unwrap().push(n);
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    }),
                )
                .unwrap();
        }
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(*order.lock().unwrap(), [1, 2, 3, 4, 5, 6]);
        for id in 1..=6 {
            assert_eq!(state(&engine, id), JobState::Succeeded);
        }
    }

    #[test]
    fn an_independent_project_proceeds_past_a_blocked_project() {
        let engine = engine(2, 16);
        let (a1, gate_a1) = gated();
        let (a2, gate_a2) = gated();
        let (b1, gate_b1) = gated();
        engine.submit(1, "a", a1).unwrap();
        engine.submit(2, "a", a2).unwrap();
        engine.submit(3, "b", b1).unwrap();
        gate_a1.wait_started();
        gate_b1.wait_started();
        assert_eq!(state(&engine, 2), JobState::Queued);
        assert!(!gate_a2.has_started());

        gate_a1.finish(Ok(()));
        gate_a2.wait_started();
        assert_eq!(state(&engine, 1), JobState::Succeeded);
        gate_a2.finish(Ok(()));
        gate_b1.finish(Ok(()));
        assert!(engine.wait_settled(WAIT).settled());
    }

    #[test]
    fn queued_cancellation_prevents_execution() {
        let engine = engine(1, 16);
        let (running, gate) = gated();
        engine.submit(1, "a", running).unwrap();
        gate.wait_started();
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        engine
            .submit(
                2,
                "b",
                work(move |_| {
                    flag.store(true, Ordering::SeqCst);
                    Ok(())
                }),
            )
            .unwrap();
        let cancelled = engine.cancel(2).unwrap();
        assert_eq!(cancelled.state, JobState::Cancelled);
        assert!(!cancelled.stop_requested);
        assert_eq!(engine.summary().queued, 0);

        gate.finish(Ok(()));
        assert!(engine.wait_settled(WAIT).settled());
        assert!(!ran.load(Ordering::SeqCst));
        assert_eq!(engine.cancel(2).unwrap().state, JobState::Cancelled);
        assert_eq!(engine.cancel(99), Err(UnknownJob { expired: false }));
    }

    #[test]
    fn cancellation_racing_dispatch_never_runs_a_job_cancelled_while_queued() {
        let engine = engine(2, 16);
        for n in 1..=300u64 {
            let ran = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&ran);
            let id = engine
                .submit(
                    n,
                    "p",
                    work(move |_| {
                        flag.store(true, Ordering::SeqCst);
                        Ok(())
                    }),
                )
                .unwrap()
                .id;
            let answer = engine.cancel(id).unwrap();
            assert!(engine.wait_settled(WAIT).settled());
            match answer.state {
                JobState::Queued => panic!("cancel left job {id} queued"),
                // Cancelled while queued: the body must never run.
                JobState::Cancelled => assert!(!ran.load(Ordering::SeqCst)),
                // Already settled before the cancel: the outcome is kept.
                JobState::Succeeded => assert!(ran.load(Ordering::SeqCst)),
                // Stop accepted while running: the late success loses.
                JobState::Running => {
                    assert!(answer.stop_requested);
                    assert_eq!(state(&engine, id), JobState::Cancelled);
                }
                JobState::Failed(m) => panic!("unexpected failure {m}"),
            }
            assert_eq!(engine.cancel(id).unwrap().state, state(&engine, id));
        }
    }

    #[test]
    fn running_cancellation_keeps_grants_until_the_body_returns() {
        let engine = engine(1, 16);
        let (blocked, gate) = gated();
        engine.submit(1, "p", blocked).unwrap();
        gate.wait_started();
        engine.submit(2, "p", work(|_| Ok(()))).unwrap();
        engine.submit(3, "q", work(|_| Ok(()))).unwrap();

        let answer = engine.cancel(1).unwrap();
        assert_eq!(answer.state, JobState::Running);
        assert!(answer.stop_requested);
        // The body ignores the request: slot and project grant stay held.
        let summary = engine.wait_settled(Duration::from_millis(50));
        assert_eq!(
            (summary.running, summary.stopping, summary.queued),
            (1, 1, 2)
        );
        assert!(!summary.settled());
        assert_eq!(state(&engine, 2), JobState::Queued);
        assert_eq!(state(&engine, 3), JobState::Queued);

        // A successful return after the accepted stop does not win.
        gate.finish(Ok(()));
        assert!(engine.wait_settled(WAIT).settled());
        let settled = engine.status(1).unwrap();
        assert_eq!(settled.state, JobState::Cancelled);
        assert!(!settled.stop_requested);
        assert_eq!(state(&engine, 2), JobState::Succeeded);
        assert_eq!(state(&engine, 3), JobState::Succeeded);
    }

    #[test]
    fn an_error_after_an_accepted_stop_settles_as_failed_once_the_body_returns() {
        let engine = engine(1, 16);
        let (blocked, gate) = gated();
        engine.submit(1, "p", blocked).unwrap();
        gate.wait_started();
        engine.submit(2, "p", work(|_| Ok(()))).unwrap();

        assert!(engine.cancel(1).unwrap().stop_requested);
        // The stop is accepted but the body has not returned: both grants stay.
        let summary = engine.wait_settled(Duration::from_millis(50));
        assert_eq!(
            (summary.running, summary.stopping, summary.queued),
            (1, 1, 1)
        );
        assert_eq!(state(&engine, 1), JobState::Running);
        assert_eq!(state(&engine, 2), JobState::Queued);

        gate.finish(Err("private stage cleanup failed".into()));
        assert!(engine.wait_settled(WAIT).settled());
        let failed = JobState::Failed("private stage cleanup failed".into());
        let settled = engine.status(1).unwrap();
        assert_eq!(settled.state, failed);
        assert!(!settled.stop_requested);
        assert_eq!(state(&engine, 2), JobState::Succeeded);
        // A later cancel keeps the terminal outcome.
        assert_eq!(engine.cancel(1).unwrap().state, failed);
    }

    #[test]
    fn a_stop_never_hides_a_failure_or_a_panic() {
        let engine = engine(2, 16);
        let stopping = |panics: bool| {
            let (started_tx, started) = mpsc::channel();
            let body = work(move |execution| {
                started_tx.send(()).unwrap();
                let deadline = Instant::now() + WAIT;
                while !execution.stop_requested() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(1));
                }
                if panics {
                    panic!("deliberate test panic after a stop");
                }
                Err("stop observed, then failed".into())
            });
            (body, started)
        };
        let (error_body, error_started) = stopping(false);
        let (panic_body, panic_started) = stopping(true);
        engine.submit(1, "a", error_body).unwrap();
        engine.submit(2, "b", panic_body).unwrap();
        error_started.recv_timeout(WAIT).unwrap();
        panic_started.recv_timeout(WAIT).unwrap();
        engine.cancel(1).unwrap();
        assert!(engine.join().settled());
        assert_eq!(
            state(&engine, 1),
            JobState::Failed("stop observed, then failed".into())
        );
        assert_eq!(
            state(&engine, 2),
            JobState::Failed("execution panicked".into())
        );
    }

    #[test]
    fn cooperative_bodies_observe_the_stop_signal() {
        let engine = engine(1, 16);
        let (started_tx, started) = mpsc::channel();
        engine
            .submit(
                1,
                "p",
                work(move |execution| {
                    started_tx.send(()).unwrap();
                    let deadline = Instant::now() + WAIT;
                    while !execution.stop_requested() {
                        if Instant::now() > deadline {
                            return Err("stop never observed".into());
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                    Ok(())
                }),
            )
            .unwrap();
        started.recv_timeout(WAIT).unwrap();
        assert!(engine.cancel(1).unwrap().stop_requested);
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(state(&engine, 1), JobState::Cancelled);
    }

    #[test]
    fn terminal_outcomes_are_immutable() {
        let engine = engine(1, 16);
        engine.submit(1, "p", work(|_| Ok(()))).unwrap();
        engine.submit(2, "p", work(|_| Err("no".into()))).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        let succeeded = engine.cancel(1).unwrap();
        assert_eq!(succeeded.state, JobState::Succeeded);
        assert!(!succeeded.stop_requested);
        assert_eq!(
            engine.cancel(2).unwrap().state,
            JobState::Failed("no".into())
        );
        engine.shutdown();
        assert_eq!(state(&engine, 1), JobState::Succeeded);
        assert_eq!(state(&engine, 2), JobState::Failed("no".into()));
    }

    #[test]
    fn terminal_records_are_bounded_by_count() {
        let engine = Engine::new(Limits {
            retained_terminal: 2,
            ..limits(1, 16)
        })
        .unwrap();
        for n in 1..=3 {
            engine.submit(n, "p", work(|_| Ok(()))).unwrap();
            assert!(engine.wait_settled(WAIT).settled());
        }
        assert_eq!(engine.status(1), Err(UnknownJob { expired: true }));
        assert_eq!(state(&engine, 2), JobState::Succeeded);
        assert_eq!(state(&engine, 3), JobState::Succeeded);
        assert_eq!(engine.status(4), Err(UnknownJob { expired: false }));
        assert_eq!(engine.status(0), Err(UnknownJob { expired: false }));
        assert_eq!(engine.summary().retained, 2);
    }

    #[test]
    fn terminal_records_expire_by_age_without_new_work_and_active_jobs_stay() {
        let clock = ManualClock::new();
        let engine = Engine::with_clock(limits(1, 16), clock.clock()).unwrap();
        engine.submit(1, "p", work(|_| Ok(()))).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        let (running, gate) = gated();
        engine.submit(2, "p", running).unwrap();
        gate.wait_started();
        engine.submit(3, "p", work(|_| Ok(()))).unwrap();

        clock.advance(Duration::from_secs(299));
        assert_eq!(state(&engine, 1), JobState::Succeeded);
        clock.advance(Duration::from_secs(1));
        // A status query alone prunes; no new submission is needed.
        assert_eq!(engine.status(1), Err(UnknownJob { expired: true }));
        assert_eq!(state(&engine, 2), JobState::Running);
        assert_eq!(state(&engine, 3), JobState::Queued);
        assert_eq!(engine.summary().retained, 0);

        gate.finish(Ok(()));
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(state(&engine, 2), JobState::Succeeded);
        clock.advance(Duration::from_secs(300));
        assert_eq!(engine.summary().retained, 0);
        assert_eq!(engine.status(2), Err(UnknownJob { expired: true }));
    }

    #[test]
    fn a_retained_result_is_reported_only_once_terminal_and_expires_with_its_record() {
        let clock = ManualClock::new();
        let engine = Engine::with_clock(limits(1, 16), clock.clock()).unwrap();
        let (started_tx, started) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        engine
            .submit(
                1,
                "p",
                work(move |execution| {
                    execution.retain(Arc::new(7_u32));
                    started_tx.send(()).unwrap();
                    release_rx.recv_timeout(WAIT).unwrap();
                    Err("failed after retaining".into())
                }),
            )
            .unwrap();
        started.recv_timeout(WAIT).unwrap();
        assert_eq!(engine.status(1).unwrap().result, None);
        release.send(()).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        let settled = engine.status(1).unwrap();
        assert!(matches!(settled.state, JobState::Failed(_)));
        let Some(Retained(result)) = settled.result else {
            panic!("no retained result");
        };
        assert_eq!(result.downcast_ref::<u32>(), Some(&7));
        // A job that retained nothing reports nothing.
        engine.submit(2, "p", work(|_| Ok(()))).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(engine.status(2).unwrap().result, None);

        clock.advance(Duration::from_secs(300));
        assert_eq!(engine.status(1), Err(UnknownJob { expired: true }));
    }

    /// Runs `probe` as the body of a job of project `project` and returns
    /// what it found once that job has settled.
    fn probe<T: Send + 'static>(
        engine: &Engine,
        submission: u64,
        project: &str,
        probe: impl FnOnce(&Execution) -> T + Send + 'static,
    ) -> T {
        let (tx, rx) = mpsc::channel();
        let id = engine
            .submit(
                submission,
                project,
                work(move |execution| {
                    tx.send(probe(execution)).unwrap();
                    Ok(())
                }),
            )
            .unwrap()
            .id;
        let found = rx.recv_timeout(WAIT).expect("probe ran");
        wait_for_state(engine, id, JobState::Succeeded);
        found
    }

    /// A request retained after its job was asked to stop is given to nobody:
    /// nothing is held, and its operation is free as soon as the call
    /// returns, not only once the job ends. One retained before the stop is
    /// the job's completed work, which the stop leaves as it is.
    #[test]
    fn a_stopped_request_retains_nothing_and_ends_its_ownership() {
        let engine = engine(2, 8);
        let request = |submission: u64, stop_first: bool| {
            let (owned_tx, owned) = mpsc::channel();
            let (go, go_rx) = mpsc::channel::<()>();
            let (done, done_rx) = mpsc::channel::<()>();
            let body = work(move |execution| {
                let authority = execution.own("g", "x").unwrap().into_authority();
                if stop_first {
                    owned_tx.send(true).unwrap();
                    go_rx.recv_timeout(WAIT).unwrap();
                }
                let handed = execution.retain_request(Arc::new(()), authority, "reconcile x".to_owned());
                owned_tx.send(handed).unwrap();
                done_rx.recv_timeout(WAIT).unwrap();
                Ok(())
            });
            let id = engine.submit(submission, "p", body).unwrap().id;
            if stop_first {
                assert!(owned.recv_timeout(WAIT).unwrap());
                engine.cancel(id).unwrap();
                go.send(()).unwrap();
            }
            let handed = owned.recv_timeout(WAIT).unwrap();
            let still_owned = engine.owned_operations("g").len();
            engine.cancel(id).unwrap();
            done.send(()).unwrap();
            (id, handed, still_owned)
        };
        let (stopped, handed, still_owned) = request(1, true);
        assert_eq!((handed, still_owned), (false, 0));
        wait_for_state(&engine, stopped, JobState::Cancelled);
        assert_eq!(engine.status(stopped).unwrap().result, None);

        let (completed, handed, still_owned) = request(2, false);
        assert_eq!((handed, still_owned), (true, 1));
        wait_for_state(&engine, completed, JobState::Succeeded);
        assert_eq!(engine.owned_operations("g").len(), 1);
        engine.release(completed).unwrap();
        assert!(engine.owned_operations("g").is_empty());
    }

    #[test]
    fn an_operation_has_one_owner_until_its_body_ends_or_its_handoff_is_released() {
        let engine = engine(3, 8);
        let held = |job: u64, request: Option<&str>| {
            Some(OwnershipRefused::Held {
                job,
                request: request.map(str::to_owned),
            })
        };
        // Job 1 owns "x" and holds it while its body runs, then panics.
        let (owned_tx, owned_rx) = mpsc::channel();
        let (panic_tx, panic_rx) = mpsc::channel::<()>();
        let owner = engine
            .submit(
                1,
                "p",
                work(move |execution| {
                    let _owned = execution.own("g", "x").unwrap();
                    // Its own operation is not granted to it twice.
                    owned_tx.send(execution.own("g", "x").err()).unwrap();
                    panic_rx.recv_timeout(WAIT).unwrap();
                    panic!("the owner fails while owning");
                }),
            )
            .unwrap()
            .id;
        assert_eq!(owned_rx.recv_timeout(WAIT).unwrap(), held(owner, None));

        // Another job, of another project or the same, is refused "x" at once
        // while the owner's body may still act, takes an unrelated operation
        // of the same generation freely, and cannot take "x" over as if it
        // had been handed off.
        let found = probe(&engine, 2, "q", |execution| {
            (
                execution.own("g", "x").err(),
                execution.own("g", "y").is_ok(),
                execution.own("h", "x").is_ok(),
                execution.take_over("g", "x", 1).err(),
            )
        });
        assert_eq!(
            found,
            (held(owner, None), true, true, held(owner, None))
        );
        assert_eq!(engine.owned_operations("g"), HashSet::from(["x".to_owned()]));

        // The body's end releases it, also by a panic.
        panic_tx.send(()).unwrap();
        wait_for_state(&engine, owner, JobState::Failed("execution panicked".to_owned()));
        assert!(engine.owned_operations("g").is_empty());

        // A handoff outlives its body: refused to others with the request it
        // carries, taken over only from that job, and ended by the record's
        // release.
        let handed = probe(&engine, 3, "p", |execution| {
            let owned = execution.own("g", "x").unwrap();
            assert!(execution.retain_request(Arc::new(()), owned.into_authority(), "reconcile x".to_owned()));
            execution.id
        });
        let found = probe(&engine, 4, "q", move |execution| {
            (
                execution.own("g", "x").err(),
                execution.take_over("g", "x", handed + 1).err(),
            )
        });
        assert_eq!(
            found,
            (
                held(handed, Some("reconcile x")),
                held(handed, Some("reconcile x"))
            )
        );
        assert!(probe(&engine, 5, "q", move |execution| {
            execution.take_over("g", "x", handed).is_ok()
        }));
        // The settlement's own ownership ended with its body.
        assert!(engine.owned_operations("g").is_empty());

        let handed = probe(&engine, 6, "p", |execution| {
            let owned = execution.own("g", "z").unwrap();
            assert!(execution.retain_request(Arc::new(()), owned.into_authority(), "reconcile z".to_owned()));
            execution.id
        });
        assert_eq!(engine.owned_operations("g"), HashSet::from(["z".to_owned()]));
        engine.release(handed).unwrap();
        assert!(engine.owned_operations("g").is_empty());

        // Once the session retires, nothing is granted.
        let (started_tx, started_rx) = mpsc::channel();
        let (retired_tx, retired_rx) = mpsc::channel::<()>();
        let (found_tx, found_rx) = mpsc::channel();
        engine
            .submit(
                7,
                "p",
                work(move |execution| {
                    started_tx.send(()).unwrap();
                    retired_rx.recv_timeout(WAIT).unwrap();
                    found_tx.send(execution.own("g", "w").err()).unwrap();
                    Ok(())
                }),
            )
            .unwrap();
        started_rx.recv_timeout(WAIT).unwrap();
        engine.retire();
        retired_tx.send(()).unwrap();
        assert_eq!(
            found_rx.recv_timeout(WAIT).unwrap(),
            Some(OwnershipRefused::Retired)
        );
    }

    #[test]
    fn held_results_survive_pruning_until_their_own_release() {
        let clock = ManualClock::new();
        let engine = Engine::with_clock(
            Limits {
                retained_terminal: 1,
                ..limits(1, 16)
            },
            clock.clock(),
        )
        .unwrap();
        let held = |n: u32| {
            work(move |execution| {
                execution.retain_held(Arc::new(n));
                Ok(())
            })
        };
        let ordinary = || {
            work(|execution| {
                execution.retain(Arc::new(0_u32));
                Ok(())
            })
        };
        let value = |id: u64| {
            engine
                .status(id)
                .unwrap()
                .result
                .map(|Retained(result)| *result.downcast_ref::<u32>().unwrap())
        };
        // A and then B of project p each hold their own result; q's is a
        // foreign-project control.
        engine.submit(1, "p", held(11)).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(value(1), Some(11));
        engine.submit(2, "p", held(22)).unwrap();
        engine.submit(3, "q", held(33)).unwrap();
        for n in 4..=6 {
            engine.submit(n, "r", ordinary()).unwrap();
        }
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(value(1), Some(11));
        assert_eq!(value(2), Some(22));
        assert_eq!(value(3), Some(33));
        // Ordinary records are evicted by count, not the held ones.
        assert_eq!(engine.status(4), Err(UnknownJob { expired: true }));
        assert_eq!(engine.status(5), Err(UnknownJob { expired: true }));
        assert_eq!(state(&engine, 6), JobState::Succeeded);

        clock.advance(Duration::from_secs(301));
        // Age expires the ordinary record, not the held ones.
        assert_eq!(engine.status(6), Err(UnknownJob { expired: true }));
        assert_eq!(value(1), Some(11));
        assert_eq!(value(2), Some(22));
        assert_eq!(value(3), Some(33));

        // A later hold of project p releases neither A's nor B's.
        engine.submit(7, "p", held(77)).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(value(1), Some(11));
        assert_eq!(value(2), Some(22));
        assert_eq!(value(7), Some(77));

        // Released, a record is an ordinary terminal record again; the other
        // holds are untouched.
        assert_eq!(engine.release(1).unwrap().state, JobState::Succeeded);
        assert_eq!(engine.status(1), Err(UnknownJob { expired: true }));
        assert_eq!(value(2), Some(22));
        assert_eq!(value(3), Some(33));
        assert_eq!(value(7), Some(77));
        assert_eq!(engine.release(2).unwrap().state, JobState::Succeeded);
        assert_eq!(engine.status(2), Err(UnknownJob { expired: true }));
        assert_eq!(value(3), Some(33));
        assert_eq!(value(7), Some(77));
        assert!(engine.release(7).is_ok());
        assert_eq!(value(7), Some(77));
        clock.advance(Duration::from_secs(300));
        assert_eq!(engine.status(7), Err(UnknownJob { expired: true }));
        assert_eq!(engine.release(7), Err(UnknownJob { expired: true }));
        assert_eq!(value(3), Some(33));
    }

    #[test]
    fn drain_closes_admission_and_finishes_accepted_work() {
        let engine = engine(1, 16);
        let (running, gate) = gated();
        engine.submit(1, "p", running).unwrap();
        gate.wait_started();
        engine.submit(2, "p", work(|_| Ok(()))).unwrap();

        let summary = engine.drain();
        assert_eq!(summary.admission, Admission::Draining);
        assert!(!summary.settled());
        assert_eq!(
            engine.submit(3, "q", work(|_| Ok(()))),
            Err(AdmissionError::Closed)
        );
        assert_eq!(state(&engine, 2), JobState::Queued);

        gate.finish(Ok(()));
        let summary = engine.wait_settled(WAIT);
        assert!(summary.settled());
        assert_eq!(summary.admission, Admission::Draining);
        assert_eq!(state(&engine, 2), JobState::Succeeded);
        assert_eq!(engine.shutdown().admission, Admission::Stopping);
        assert_eq!(engine.drain().admission, Admission::Stopping);
        assert_eq!(
            engine.submit(3, "q", work(|_| Ok(()))),
            Err(AdmissionError::Closed)
        );
        engine.join();
    }

    fn waiting_token(engine: &Engine, id: u64) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(GateView::Waiting { token, .. }) = engine.status(id).unwrap().gate {
                return token;
            }
            assert!(Instant::now() < deadline, "job {id} never reached its gate");
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn received(engine: &Engine, id: u64) -> usize {
        match engine.status(id).unwrap().gate {
            Some(GateView::Waiting { received, .. }) => received,
            other => panic!("job {id} is not waiting: {other:?}"),
        }
    }

    /// A body that records that it ran and the specification it was given.
    fn recording(
        ran: &Arc<Mutex<Option<Option<Specification>>>>,
    ) -> Work {
        let ran = Arc::clone(ran);
        work(move |execution| {
            *ran.lock().unwrap() = Some(execution.specification());
            Ok(())
        })
    }

    #[test]
    fn a_gated_job_runs_only_once_its_complete_specification_authorizes_it() {
        let engine = engine(1, 16);
        let ran = Arc::new(Mutex::new(None));
        let declared = Declared { bytes: 6, paths: 2 };
        engine.submit_gated(1, "p", recording(&ran)).unwrap();
        engine.submit(2, "p", work(|_| Ok(()))).unwrap();
        let token = waiting_token(&engine, 1);
        let waiting = engine.status(1).unwrap();
        assert_eq!(waiting.state, JobState::Running);
        // The selected job holds its project grant while it waits.
        assert_eq!(state(&engine, 2), JobState::Queued);

        let other = format!("{:032x}", 1);
        assert_eq!(
            engine.proceed(1, &other, Some(declared), 0, b"abcdef", true),
            Err(ProceedError::Mismatch)
        );
        assert_eq!(
            engine.proceed(9, &token, None, 0, b"", false),
            Err(ProceedError::Unknown(UnknownJob { expired: false }))
        );
        // The queued job has no gate yet, and an ungated one never has.
        assert_eq!(
            engine.proceed(2, &token, None, 0, b"", true),
            Err(ProceedError::NotWaiting)
        );
        assert_eq!(
            engine.proceed(1, &token, Some(declared), 0, b"abc", true),
            Err(ProceedError::Incomplete {
                received: 3,
                declared: 6
            })
        );
        assert_eq!(received(&engine, 1), 0);
        engine
            .proceed(1, &token, Some(declared), 0, b"abc", false)
            .unwrap();
        assert_eq!(
            engine.proceed(1, &token, None, 0, b"abc", false),
            Err(ProceedError::OutOfOrder { received: 3 })
        );
        assert_eq!(
            engine.proceed(1, &token, None, 3, b"defg", true),
            Err(ProceedError::TooLarge { declared: 6 })
        );
        assert_eq!(received(&engine, 1), 3);
        // Nothing of the body has run while the specification is partial.
        thread::sleep(Duration::from_millis(20));
        assert!(ran.lock().unwrap().is_none());

        let authorized = engine
            .proceed(1, &token, None, 3, b"def", true)
            .unwrap();
        assert_eq!(authorized.gate, Some(GateView::Authorized));
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(
            ran.lock().unwrap().take(),
            Some(Some(Specification {
                declared,
                bytes: b"abcdef".to_vec(),
                reservation: None,
                admission: SpecificationAuthority::Unbound,
            }))
        );
        assert_eq!(state(&engine, 1), JobState::Succeeded);
        assert_eq!(state(&engine, 2), JobState::Succeeded);
        // A repeated proceed is stale.
        assert_eq!(
            engine.proceed(1, &token, None, 6, b"", true),
            Err(ProceedError::NotWaiting)
        );
    }

    /// The capacity of the buffer that receives job `id`'s specification at
    /// its gate, or `None` while the job is not waiting there.
    fn specification_capacity(engine: &Engine, id: u64) -> Option<usize> {
        let (table, _) = engine.shared.lock_pruned();
        match table.jobs.get(&id)?.gate.as_ref()? {
            super::Gate::Waiting { received, .. } => Some(received.capacity()),
            _ => None,
        }
    }

    #[test]
    fn a_specification_buffer_is_reserved_once_within_its_declaration() {
        let engine = Engine::new(Limits {
            specification_bytes: usize::MAX,
            ..limits(1, 16)
        })
        .unwrap();
        let ran = Arc::new(Mutex::new(None));
        // An unsatisfiable reservation refuses the page and changes nothing.
        let huge = Declared {
            bytes: isize::MAX as usize + 1,
            paths: 0,
        };
        engine.submit_gated(1, "p", recording(&ran)).unwrap();
        let declared = Declared { bytes: 5, paths: 0 };
        engine.submit_gated(2, "p", recording(&ran)).unwrap();
        let token = waiting_token(&engine, 1);
        assert_eq!(specification_capacity(&engine, 1), Some(0));
        assert_eq!(
            engine.proceed(1, &token, Some(huge), 0, b"a", false),
            Err(ProceedError::Unavailable { declared: huge.bytes })
        );
        assert_eq!(received(&engine, 1), 0);
        assert_eq!(specification_capacity(&engine, 1), Some(0));
        engine.cancel(1).unwrap();

        // A declaration alone reserves nothing; pages of a satisfiable
        // declaration fill exactly one reservation.
        let token = waiting_token(&engine, 2);
        assert_eq!(specification_capacity(&engine, 2), Some(0));
        engine
            .proceed(2, &token, Some(declared), 0, b"", false)
            .unwrap();
        assert_eq!(specification_capacity(&engine, 2), Some(0));
        for (offset, page) in [(0, &b"ab"[..]), (2, b"cd")] {
            engine.proceed(2, &token, None, offset, page, false).unwrap();
            assert_eq!(specification_capacity(&engine, 2), Some(5));
        }
        engine.proceed(2, &token, None, 4, b"e", true).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(state(&engine, 1), JobState::Cancelled);
        let given = ran.lock().unwrap().take().flatten().unwrap();
        assert_eq!((given.bytes.as_slice(), given.bytes.capacity()), (&b"abcde"[..], 5));
    }

    #[test]
    fn a_stop_at_the_gate_closes_it_without_running_the_body_and_releases_the_grants() {
        let engine = engine(1, 16);
        let ran = Arc::new(Mutex::new(None));
        let declared = Declared { bytes: 4, paths: 0 };
        engine.submit_gated(1, "p", recording(&ran)).unwrap();
        engine.submit(2, "p", work(|_| Ok(()))).unwrap();
        let token = waiting_token(&engine, 1);
        engine
            .proceed(1, &token, Some(declared), 0, b"ab", false)
            .unwrap();

        let cancelled = engine.cancel(1).unwrap();
        assert!(cancelled.stop_requested);
        // Once the stop is accepted, the gate no longer accepts anything.
        assert_eq!(
            engine.proceed(1, &token, None, 2, b"cd", true),
            Err(ProceedError::NotWaiting)
        );
        assert!(engine.wait_settled(WAIT).settled());
        let settled = engine.status(1).unwrap();
        assert_eq!(settled.state, JobState::Cancelled);
        assert_eq!(settled.gate, Some(GateView::Closed));
        assert!(ran.lock().unwrap().is_none());
        // Its grants were released: the project's next job ran.
        assert_eq!(state(&engine, 2), JobState::Succeeded);

        // A stop before any declaration refuses a late declaration as well.
        engine.submit_gated(3, "p", recording(&ran)).unwrap();
        let undeclared = waiting_token(&engine, 3);
        assert!(engine.cancel(3).unwrap().stop_requested);
        assert_eq!(
            engine.proceed(3, &undeclared, Some(declared), 0, b"abcd", true),
            Err(ProceedError::NotWaiting)
        );
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(state(&engine, 3), JobState::Cancelled);

        // A shutdown (the session ending) closes a waiting gate, however much
        // of the specification arrived, and cancels the queued gated job.
        engine.submit_gated(4, "p", recording(&ran)).unwrap();
        let token = waiting_token(&engine, 4);
        engine.submit_gated(5, "q", recording(&ran)).unwrap();
        engine
            .proceed(4, &token, Some(declared), 0, b"abcd", false)
            .unwrap();
        engine.join();
        assert_eq!(state(&engine, 4), JobState::Cancelled);
        assert_eq!(state(&engine, 5), JobState::Cancelled);
        assert!(ran.lock().unwrap().is_none());
        assert_eq!(
            engine.proceed(4, &token, None, 4, b"", true),
            Err(ProceedError::NotWaiting)
        );
    }

    /// The registration a body awaits, the token it waits under, once seen.
    fn awaited(engine: &Engine, id: u64) -> (String, Registration) {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(GateView::Registration {
                token,
                registration,
            }) = engine.status(id).unwrap().gate
            {
                return (token, registration);
            }
            assert!(Instant::now() < deadline, "job {id} never awaited a registration");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_registration_wait_holds_the_grants_until_the_report_or_retirement_ends_it() {
        // Two threads, so a queued job of the project waits for its grant
        // alone.
        let engine = engine(2, 16);
        let registration = Registration {
            operation_id: "ab".repeat(16),
            generation: "cd".repeat(16),
            round: 2,
            permit_token: "ef".repeat(16),
        };
        let reports = Arc::new(Mutex::new(Vec::new()));
        let waiting = |reports: &Arc<Mutex<Vec<RegistrationWait>>>| {
            let (reports, registration) = (Arc::clone(reports), registration.clone());
            work(move |execution| {
                let attempt = execution.await_registration(registration);
                reports.lock().unwrap().push(attempt);
                Ok(())
            })
        };
        // A gated job, once proceeded, and an ungated one wait alike.
        engine.submit_gated(1, "p", waiting(&reports)).unwrap();
        engine.submit(2, "p", work(|_| Ok(()))).unwrap();
        let gate = waiting_token(&engine, 1);
        engine.proceed(1, &gate, None, 0, b"", true).unwrap();
        let (token, presented) = awaited(&engine, 1);
        assert_eq!((token.as_str(), &presented), (gate.as_str(), &registration));
        // The project grant is still held.
        assert_eq!(state(&engine, 2), JobState::Queued);

        let op = registration.operation_id.as_str();
        let (other_op, other_token) = ("00".repeat(16), "0".repeat(32));
        for (token, op, round) in [
            (gate.as_str(), other_op.as_str(), 2),
            (gate.as_str(), op, 1),
            (other_token.as_str(), op, 2),
        ] {
            assert_eq!(
                engine.registered(1, token, op, round, Attempt::Committed),
                Err(ProceedError::Mismatch)
            );
        }
        assert_eq!(
            engine.registered(2, &gate, op, 2, Attempt::Committed),
            Err(ProceedError::NotWaiting)
        );
        let reported = engine.registered(1, &gate, op, 2, Attempt::Refused).unwrap();
        assert_eq!(reported.gate, Some(GateView::Attempted));
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(state(&engine, 1), JobState::Succeeded);
        assert_eq!(engine.status(1).unwrap().gate, Some(GateView::Authorized));
        assert_eq!(state(&engine, 2), JobState::Succeeded);
        // The wait is over: a repeated report is stale.
        assert_eq!(
            engine.registered(1, &gate, op, 2, Attempt::Committed),
            Err(ProceedError::NotWaiting)
        );

        // A stop does not end a presented wait, since the attempt may be
        // outstanding: the job keeps its project grant until the attempt is
        // reported, and then settles cancelled.
        engine.submit(3, "p", waiting(&reports)).unwrap();
        engine.submit(4, "p", work(|_| Ok(()))).unwrap();
        let (token, _) = awaited(&engine, 3);
        assert!(engine.cancel(3).unwrap().stop_requested);
        assert!(!engine.wait_settled(Duration::from_millis(50)).settled());
        let stopped = engine.status(3).unwrap();
        assert_eq!(stopped.state, JobState::Running);
        assert!(matches!(stopped.gate, Some(GateView::Registration { .. })));
        assert_eq!(state(&engine, 4), JobState::Queued);
        engine.registered(3, &token, op, 2, Attempt::Committed).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(state(&engine, 3), JobState::Cancelled);
        assert_eq!(engine.status(3).unwrap().gate, None);
        assert_eq!(state(&engine, 4), JobState::Succeeded);

        // A stop accepted before the presentation withholds the round.
        let withheld_body = |reports: &Arc<Mutex<Vec<RegistrationWait>>>, registration: &Registration| {
            let (reports, registration) = (Arc::clone(reports), registration.clone());
            work(move |execution| {
                while !execution.stop_requested() {
                    thread::sleep(Duration::from_millis(1));
                }
                reports.lock().unwrap().push(execution.await_registration(registration));
                Ok(())
            })
        };
        engine.submit(5, "p", withheld_body(&reports, &registration)).unwrap();
        wait_for_state(&engine, 5, JobState::Running);
        assert!(engine.cancel(5).unwrap().stop_requested);
        wait_for_state(&engine, 5, JobState::Cancelled);
        assert_eq!(engine.status(5).unwrap().gate, None);

        // Nor does a shutdown while the client can still report; only the
        // session's retirement ends a wait without a report.
        engine.submit(6, "p", waiting(&reports)).unwrap();
        let (token, _) = awaited(&engine, 6);
        engine.shutdown();
        assert!(!engine.wait_settled(Duration::from_millis(50)).settled());
        engine.join();
        assert_eq!(state(&engine, 6), JobState::Cancelled);
        assert_eq!(
            engine.registered(6, &token, op, 2, Attempt::Committed),
            Err(ProceedError::NotWaiting)
        );
        assert_eq!(
            *reports.lock().unwrap(),
            vec![
                RegistrationWait::Reported(Attempt::Refused),
                RegistrationWait::Reported(Attempt::Committed),
                RegistrationWait::Withheld,
                RegistrationWait::Retired,
            ]
        );

        // The stop a retirement requests is the session's loss, not a stop
        // that withholds the round.
        let engine = self::engine(1, 16);
        engine.submit(1, "p", withheld_body(&reports, &registration)).unwrap();
        wait_for_state(&engine, 1, JobState::Running);
        engine.join();
        assert_eq!(reports.lock().unwrap().last(), Some(&RegistrationWait::Retired));
    }

    /// Authorizes gated job `id`, which carries no specification, at its gate.
    fn authorize(engine: &Engine, id: u64) -> String {
        let token = waiting_token(engine, id);
        engine.proceed(id, &token, None, 0, b"", true).unwrap();
        token
    }

    /// What the gate of waiting job `id` reports as declared.
    fn declared_at(engine: &Engine, id: u64) -> Option<Declared> {
        match engine.status(id).unwrap().gate {
            Some(GateView::Waiting { declared, .. }) => declared,
            other => panic!("job {id} is not waiting: {other:?}"),
        }
    }

    #[test]
    fn a_specification_is_declared_once_at_its_gate_within_the_limits() {
        let engine = engine(1, 16);
        let ran = Arc::new(Mutex::new(None));
        // Admission declares nothing; a queued job reports no gate.
        let admitted = engine.submit_gated(1, "p", recording(&ran)).unwrap();
        assert_eq!(admitted.gate, None);
        let token = waiting_token(&engine, 1);
        assert_eq!(declared_at(&engine, 1), None);

        // Before a declaration, only an empty authorization is accepted.
        for (page, authorize) in [(&b"a"[..], false), (b"a", true), (b"", false)] {
            assert_eq!(
                engine.proceed(1, &token, None, 0, page, authorize),
                Err(ProceedError::Undeclared)
            );
        }
        for beyond in [
            Declared { bytes: 65, paths: 0 },
            Declared { bytes: 0, paths: 9 },
        ] {
            assert!(matches!(
                engine.proceed(1, &token, Some(beyond), 0, b"", false),
                Err(ProceedError::Exceeds(_))
            ));
        }
        // A refused page declares nothing.
        assert_eq!(
            engine.proceed(1, &token, Some(Declared { bytes: 4, paths: 8 }), 1, b"ab", false),
            Err(ProceedError::OutOfOrder { received: 0 })
        );
        assert_eq!(declared_at(&engine, 1), None);

        // The largest declaration the limits admit, then fixed: neither
        // another nor the same declaration replaces it.
        let declared = Declared { bytes: 64, paths: 8 };
        engine
            .proceed(1, &token, Some(declared), 0, b"", false)
            .unwrap();
        assert_eq!(declared_at(&engine, 1), Some(declared));
        for again in [Declared { bytes: 2, paths: 0 }, declared] {
            assert_eq!(
                engine.proceed(1, &token, Some(again), 0, b"ab", true),
                Err(ProceedError::AlreadyDeclared)
            );
        }
        assert_eq!(
            engine.proceed(1, &token, None, 0, b"ab", true),
            Err(ProceedError::Incomplete {
                received: 2,
                declared: 64
            })
        );
        assert_eq!((declared_at(&engine, 1), received(&engine, 1)), (Some(declared), 0));
        let bytes = [b'x'; 64];
        engine.proceed(1, &token, None, 0, &bytes, true).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(
            ran.lock().unwrap().take(),
            Some(Some(Specification {
                declared,
                bytes: bytes.to_vec(),
                reservation: None,
                admission: SpecificationAuthority::Unbound,
            }))
        );

        // Another job's gate is bound to its own token and declaration; an
        // empty authorization declares an empty specification.
        engine.submit_gated(2, "p", recording(&ran)).unwrap();
        let second = waiting_token(&engine, 2);
        assert_eq!(
            engine.proceed(2, &token, Some(declared), 0, b"", false),
            Err(ProceedError::Mismatch)
        );
        assert_eq!(declared_at(&engine, 2), None);
        engine.proceed(2, &second, None, 0, b"", true).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(
            ran.lock().unwrap().take(),
            Some(Some(Specification {
                declared: Declared::default(),
                bytes: Vec::new(),
                reservation: None,
                admission: SpecificationAuthority::Unbound,
            }))
        );
    }

    #[test]
    fn production_limits_are_the_approved_configuration() {
        let limits = Limits::production();
        assert_eq!(
            (
                limits.execution_threads,
                limits.waiting_jobs,
                limits.retained_terminal,
                limits.terminal_retention,
                limits.specification_bytes,
                limits.affected_paths,
            ),
            (4, 100, 100, Duration::from_secs(300), 32 << 20, 60_000)
        );
        assert!((1..=4).contains(&limits.codec_slots));
        for (parallelism, slots) in [(None, 1), (Some(0), 1), (Some(3), 3), (Some(64), 4)] {
            assert_eq!(codec_slots(parallelism), slots);
        }
    }

    /// L4-WP3-D03: staged validations derive from the configured execution
    /// slots, every slot but one, never zero where anything is dispatched.
    #[test]
    fn staged_validations_derive_from_the_execution_slots() {
        for (slots, validations) in [(0, 0), (1, 1), (2, 1), (3, 2), (4, 3), (16, 15)] {
            assert_eq!(staged_validations(slots), validations, "{slots} slots");
            let engine = Engine::new(Limits { execution_threads: slots, ..Limits::QUALIFICATION }).unwrap();
            assert_eq!(engine.resources().capacities().get(Resource::StagedValidations), resources::Capacity::counted(validations, 0));
            assert!(engine.join().settled());
        }
        assert_eq!(super::capacities(&Limits::production()).get(Resource::StagedValidations).total.count, 3);
        assert_eq!(super::capacities(&Limits::QUALIFICATION).get(Resource::StagedValidations).total.count, 1);
    }

    /// NAA-WP3-C4-D05: the container's own CPU quota and memory decide
    /// whether one or two credential computations run at once.
    #[test]
    fn credential_computations_follow_the_container_envelope() {
        use super::envelope::{Envelope, credential_computations, machine_memory, memory_limit, quota_processors};
        assert_eq!(quota_processors("max 100000\n"), None);
        assert_eq!(quota_processors("100000 100000\n"), Some(1));
        assert_eq!(quota_processors("150000 100000"), Some(1), "a fraction is not a processor");
        assert_eq!(quota_processors("50000 100000"), Some(1), "at least one");
        assert_eq!(quota_processors("200000 100000"), Some(2));
        assert_eq!(quota_processors("garbage"), None);
        assert_eq!(quota_processors("100 0"), None);
        assert_eq!(memory_limit("536870912\n"), Some(536_870_912));
        assert_eq!(memory_limit("max\n"), None);
        assert_eq!(machine_memory("MemTotal:        8000000 kB\nMemFree: 1 kB\n"), Some(8_192_000_000));
        assert_eq!(machine_memory("MemFree: 1 kB\n"), None);
        let ancestry = super::envelope::cgroup_ancestry(std::path::Path::new("/sys/fs/cgroup"), "/a/b");
        let ancestry: Vec<_> = ancestry.iter().map(|dir| dir.to_string_lossy().into_owned()).collect();
        assert_eq!(ancestry, ["/sys/fs/cgroup/a/b", "/sys/fs/cgroup/a", "/sys/fs/cgroup"]);
        const MIB: u64 = 1024 * 1024;
        let (computation, beside) = (22 * MIB, 128 * MIB);
        let at = |processors: Option<usize>, memory: Option<u64>| credential_computations(Envelope { processors, memory }, computation, beside);
        assert_eq!(at(Some(1), Some(512 * MIB)), 1, "one CPU: one computation");
        assert_eq!(at(Some(2), Some(512 * MIB)), 2);
        assert_eq!(at(Some(64), Some(64 << 30)), 2, "never more than two");
        assert_eq!(at(Some(2), Some(beside + 2 * computation - 1)), 1, "memory for only one");
        assert_eq!(at(Some(2), Some(beside + 2 * computation)), 2);
        assert_eq!(at(None, Some(512 * MIB)), 1, "processors unknown");
        assert_eq!(at(Some(4), None), 1, "memory unknown");
        let detected = Envelope::detect();
        eprintln!("ENVELOPE detected {detected:?} selects {}", credential_computations(detected, computation, beside));
        assert!(detected.processors.is_some_and(|n| n >= 1));
    }

    #[test]
    fn shutdown_cancels_queued_work_and_reports_unsettled_execution() {
        let engine = engine(1, 16);
        let (running, gate) = gated();
        engine.submit(1, "p", running).unwrap();
        gate.wait_started();
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        engine
            .submit(
                2,
                "q",
                work(move |_| {
                    flag.store(true, Ordering::SeqCst);
                    Ok(())
                }),
            )
            .unwrap();

        let summary = engine.shutdown();
        assert_eq!(summary.admission, Admission::Stopping);
        assert_eq!(
            (summary.queued, summary.running, summary.stopping),
            (0, 1, 1)
        );
        assert!(!summary.settled());
        assert_eq!(state(&engine, 2), JobState::Cancelled);
        assert!(engine.status(1).unwrap().stop_requested);
        assert_eq!(
            engine.submit(3, "r", work(|_| Ok(()))),
            Err(AdmissionError::Closed)
        );
        assert!(!engine.wait_settled(Duration::from_millis(50)).settled());

        gate.finish(Ok(()));
        engine.join();
        assert!(engine.summary().settled());
        assert_eq!(state(&engine, 1), JobState::Cancelled);
        assert!(!ran.load(Ordering::SeqCst));
    }

    /// Runs a control call on another thread and fails, rather than hanging,
    /// if it does not return promptly.
    fn control<T: Send + 'static>(
        engine: &Arc<Engine>,
        call: impl FnOnce(&Engine) -> T + Send + 'static,
    ) -> T {
        let engine = Arc::clone(engine);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(call(&engine));
        });
        rx.recv_timeout(Duration::from_secs(5))
            .expect("control call answered while every execution slot is occupied")
    }

    #[test]
    fn control_stays_responsive_while_every_execution_slot_is_occupied() {
        let engine = Arc::new(engine(2, 1));
        let (a, gate_a) = gated();
        let (b, gate_b) = gated();
        // One waiting place: each job is submitted once the previous one runs.
        engine.submit(1, "a", a).unwrap();
        gate_a.wait_started();
        engine.submit(2, "b", b).unwrap();
        gate_b.wait_started();
        engine.submit(3, "c", work(|_| Ok(()))).unwrap();

        let summary = control(&engine, |e| e.summary());
        assert_eq!((summary.running, summary.queued), (2, 1));
        assert_eq!(control(&engine, |e| state(e, 1)), JobState::Running);
        assert_eq!(
            control(&engine, |e| e.submit(4, "d", work(|_| Ok(())))),
            Err(AdmissionError::CapacityReached)
        );
        assert_eq!(
            control(&engine, |e| e.cancel(3).unwrap().state),
            JobState::Cancelled
        );
        assert!(control(&engine, |e| e.cancel(1).unwrap().stop_requested));
        assert_eq!(
            control(&engine, |e| e.drain().admission),
            Admission::Draining
        );
        let summary = control(&engine, |e| e.summary());
        assert_eq!((summary.running, summary.stopping), (2, 1));

        gate_a.finish(Ok(()));
        gate_b.finish(Ok(()));
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(state(&engine, 1), JobState::Cancelled);
        assert_eq!(state(&engine, 2), JobState::Succeeded);
    }

    /// A body that takes the codec grant, reports it, holds it until the test
    /// releases it, then releases it and keeps running until `finish`.
    fn codec_holder() -> (Work, Gate, Receiver<()>, Sender<()>) {
        let (granted_tx, granted) = mpsc::channel();
        let (release_codec, release_codec_rx) = mpsc::channel::<()>();
        let (started_tx, started) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<Result<(), String>>();
        let body = work(move |execution| {
            started_tx.send(()).unwrap();
            let grant = execution.codec_grant().ok_or("stopped before the codec")?;
            granted_tx.send(()).unwrap();
            let _ = release_codec_rx.recv_timeout(WAIT);
            drop(grant);
            release_rx
                .recv_timeout(WAIT)
                .unwrap_or_else(|_| Err("gate released by drop".into()))
        });
        (body, Gate { started, release }, granted, release_codec)
    }

    #[test]
    fn one_codec_grant_at_a_time_while_preparation_proceeds() {
        let engine = Arc::new(engine(2, 16));
        let (a, gate_a, a_granted, a_release_codec) = codec_holder();
        engine.submit(1, "a", a).unwrap();
        gate_a.wait_started();
        a_granted.recv_timeout(WAIT).unwrap();
        assert_eq!(control(&engine, |e| e.summary().codec), 1);

        // Work that needs no codec, such as input preparation, runs beside it.
        let (prepared_tx, prepared) = mpsc::channel();
        engine
            .submit(
                2,
                "b",
                work(move |_| {
                    prepared_tx.send(()).unwrap();
                    Ok(())
                }),
            )
            .unwrap();
        prepared.recv_timeout(WAIT).unwrap();
        wait_for_state(&engine, 2, JobState::Succeeded);

        // A second codec user waits, holding its slot and project.
        let (b, gate_b, b_granted, b_release_codec) = codec_holder();
        engine.submit(3, "b", b).unwrap();
        gate_b.wait_started();
        assert!(b_granted.recv_timeout(Duration::from_millis(100)).is_err());
        let summary = control(&engine, |e| e.summary());
        assert_eq!((summary.running, summary.codec), (2, 1));

        // Releasing the grant admits the waiter while job 1 still holds its
        // execution slot and project grant.
        a_release_codec.send(()).unwrap();
        b_granted.recv_timeout(WAIT).unwrap();
        assert_eq!(state(&engine, 1), JobState::Running);
        engine.submit(4, "a", work(|_| Ok(()))).unwrap();
        let summary = control(&engine, |e| e.summary());
        assert_eq!((summary.running, summary.codec, summary.queued), (2, 1, 1));

        b_release_codec.send(()).unwrap();
        gate_a.finish(Ok(()));
        gate_b.finish(Ok(()));
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(engine.summary().codec, 0);
        for id in [1, 3, 4] {
            assert_eq!(state(&engine, id), JobState::Succeeded);
        }
    }

    #[test]
    fn a_stop_ends_a_wait_for_the_codec_grant() {
        let engine = Arc::new(engine(2, 16));
        let (a, gate_a, a_granted, a_release_codec) = codec_holder();
        engine.submit(1, "a", a).unwrap();
        a_granted.recv_timeout(WAIT).unwrap();
        let (waiting_tx, waiting) = mpsc::channel();
        engine
            .submit(
                2,
                "b",
                work(move |execution| {
                    waiting_tx.send(()).unwrap();
                    match execution.codec_grant() {
                        None => Ok(()),
                        Some(_) => Err("granted while another job held the codec".into()),
                    }
                }),
            )
            .unwrap();
        waiting.recv_timeout(WAIT).unwrap();
        assert!(control(&engine, |e| e.cancel(2).unwrap().stop_requested));
        wait_for_state(&engine, 2, JobState::Cancelled);
        assert_eq!(state(&engine, 1), JobState::Running);

        // Shutdown also ends a wait.
        engine
            .submit(
                3,
                "c",
                work(|execution| match execution.codec_grant() {
                    None => Ok(()),
                    Some(_) => Err("granted while another job held the codec".into()),
                }),
            )
            .unwrap();
        wait_for_state(&engine, 3, JobState::Running);
        thread::sleep(Duration::from_millis(20));
        engine.shutdown();
        wait_for_state(&engine, 3, JobState::Cancelled);
        a_release_codec.send(()).unwrap();
        gate_a.finish(Ok(()));
        assert!(engine.join().settled());
        assert_eq!(state(&engine, 1), JobState::Cancelled);
    }

    #[test]
    fn ordinary_body_panics_leave_the_engine_usable() {
        let engine = engine(1, 16);
        engine
            .submit(1, "p", work(|_| panic!("deliberate test panic")))
            .unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        engine.submit(2, "p", work(|_| Ok(()))).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        assert!(engine.join().settled());
        assert_eq!(
            state(&engine, 1),
            JobState::Failed("execution panicked".into())
        );
        assert_eq!(state(&engine, 2), JobState::Succeeded);
    }

    /// Fail-stop scenarios abort the process, so each runs in a child copy of
    /// this test binary, selected by this variable, and never in the runner.
    const FAIL_STOP_SCENARIO: &str = "CREATORCRATE_JOBS_FAIL_STOP_SCENARIO";
    const CONTINUED: &str = "engine continued after an internal failure";

    fn run_fail_stop_scenario(scenario: &str) -> (String, String) {
        let output: Output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "jobs::tests::fail_stop_scenario",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(FAIL_STOP_SCENARIO, scenario)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            !output.status.success(),
            "{scenario} exited cleanly: {stdout}{stderr}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(output.status.signal(), Some(6), "{scenario}: {stderr}");
        }
        assert!(!stdout.contains(CONTINUED), "{scenario}: {stdout}");
        (stdout, stderr)
    }

    #[test]
    fn fail_stop_scenario() {
        let Ok(scenario) = env::var(FAIL_STOP_SCENARIO) else {
            return;
        };
        match scenario.as_str() {
            // Exercises the job composition's own shutdown path, which exists
            // only where the job workloads do.
            #[cfg(target_os = "linux")]
            "panicking-payload-destructor" => {
                struct PanicsOnDrop;
                impl Drop for PanicsOnDrop {
                    fn drop(&mut self) {
                        panic!("panic payload destructor panicked");
                    }
                }
                let engine = engine(1, 16);
                let (started_tx, started) = mpsc::channel();
                engine
                    .submit(
                        1,
                        "p",
                        work(move |_| {
                            started_tx.send(()).unwrap();
                            panic::panic_any(PanicsOnDrop)
                        }),
                    )
                    .unwrap();
                started.recv_timeout(WAIT).unwrap();
                // The worker's own retirement path, which reports settlement.
                let code = crate::retire_session(&engine, None, 0, &mut io::stderr());
                println!("{CONTINUED}: code={code} {:?}", engine.summary());
            }
            "poisoned-table" => {
                let engine = engine(2, 16);
                let (poisoning, poisoned) = mpsc::channel();
                engine
                    .submit(
                        1,
                        "p",
                        work(move |execution| {
                            let _table = execution.shared.table.lock().unwrap();
                            poisoning.send(()).unwrap();
                            panic!("injected panic while the job table is locked");
                        }),
                    )
                    .unwrap();
                poisoned.recv_timeout(WAIT).unwrap();
                // Waits for the panicking body to release the lock poisoned.
                let admitted = engine.submit(
                    2,
                    "q",
                    work(|_| {
                        println!("{CONTINUED}: dispatched");
                        Ok(())
                    }),
                );
                println!("{CONTINUED}: admitted {admitted:?}");
                println!("{CONTINUED}: {:?}", engine.wait_settled(WAIT));
            }
            #[cfg(target_os = "linux")]
            "writer-failure" => {
                let scratch = crate::filesystem::workspace::tests::Scratch::new();
                let path = crate::persistence::tests::database(
                    &scratch,
                    "app.db",
                    Some(include_str!("../schema/effects.sql")),
                );
                let engine = engine(1, 16);
                engine
                    .start_writer(&path, crate::persistence::tests::GENERATION)
                    .unwrap();
                // Another connection holds the database, so the owner holds
                // the request deferred.
                let holder = rusqlite::Connection::open(&path).unwrap();
                holder.execute_batch("BEGIN IMMEDIATE").unwrap();
                engine
                    .submit(
                        1,
                        "p",
                        stepped(|execution, completion| match completion {
                            Completion::Started => Ok(Some(Wait::Write {
                                class: WriteClass::Settlement,
                                reservation: execution
                                    .reserve(Class::Ordinary, &[(Resource::DatabaseRequests, Need::count(1))])
                                    .map_err(|e| e.to_string())?,
                            })),
                            other => Err(format!("{other:?}")),
                        }),
                    )
                    .unwrap();
                eventually("the request is held", || {
                    engine.writer_stats().is_some_and(|stats| stats.deferred >= 1)
                });
                engine.fail_writer_outside_attempt();
                thread::sleep(WAIT);
                println!("{CONTINUED}: {:?}", engine.summary());
                drop(holder);
            }
            other => panic!("unknown fail-stop scenario {other}"),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_panicking_panic_payload_destructor_stops_the_process_unsettled() {
        let (_, stderr) = run_fail_stop_scenario("panicking-payload-destructor");
        assert!(
            stderr.contains(
                "job engine failed: an execution thread failed outside a job body; aborting"
            ),
            "{stderr}"
        );
        assert!(!stderr.contains("job engine settled"), "{stderr}");
    }

    #[test]
    fn a_poisoned_job_table_stops_admission_and_dispatch() {
        let (_, stderr) = run_fail_stop_scenario("poisoned-table");
        assert!(
            stderr.contains("job engine failed: the job table lock is poisoned; aborting"),
            "{stderr}"
        );
    }

    /// Waits until `check` holds, or fails the test.
    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting until {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// A body that owns operation `operation` and then waits in a settlement
    /// whose attempts settle only once `available` is set, counting them in
    /// `attempts`; it reports what the wait returned.
    fn settling(
        operation: &'static str,
        available: &Arc<AtomicBool>,
        attempts: &Arc<AtomicUsize>,
        settled: Sender<Option<&'static str>>,
    ) -> Work {
        let (available, attempts) = (Arc::clone(available), Arc::clone(attempts));
        work(move |execution| {
            let owned = execution.own("g", operation).unwrap();
            let outcome = owned.settler().settle(|| {
                attempts.fetch_add(1, Ordering::SeqCst);
                if available.load(Ordering::SeqCst) {
                    Retry::Done(operation)
                } else {
                    Retry::Again
                }
            });
            settled.send(outcome).unwrap();
            outcome.map(|_| ()).ok_or_else(|| "unsettled".to_owned())
        })
    }

    #[test]
    fn a_settlement_wait_lends_its_slot_and_resumes_ahead_of_queued_work() {
        let engine = engine(2, 16);
        let available = Arc::new(AtomicBool::new(false));
        let attempts = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
        let (settled_tx, settled) = mpsc::channel();
        // Every execution slot is taken by a body waiting on settlement.
        let a = engine
            .submit(1, "a", settling("x", &available, &attempts[0], settled_tx.clone()))
            .unwrap()
            .id;
        let b = engine
            .submit(2, "b", settling("y", &available, &attempts[1], settled_tx.clone()))
            .unwrap()
            .id;
        eventually("both bodies are parked", || {
            engine.parking().0 == 2 && attempts.iter().all(|n| n.load(Ordering::SeqCst) > 0)
        });

        // Unrelated work of other projects runs to completion meanwhile, as
        // many bodies at once as there are slots.
        let (c, c_gate) = gated();
        let (d, d_gate) = gated();
        let c = engine.submit(3, "c", c).unwrap().id;
        let d = engine.submit(4, "d", d).unwrap().id;
        c_gate.wait_started();
        d_gate.wait_started();
        assert_eq!(engine.parking(), (2, 4), "one thread per lent slot");
        // A third body would exceed the slots.
        let (e, e_gate) = gated();
        let e = engine.submit(5, "e", e).unwrap().id;
        thread::sleep(Duration::from_millis(50));
        assert!(!e_gate.has_started(), "the slots are all in use");
        assert_eq!(state(&engine, e), JobState::Queued);
        c_gate.finish(Ok(()));
        wait_for_state(&engine, c, JobState::Succeeded);
        e_gate.wait_started();

        // The parked bodies keep their project grants and operations.
        let (a2, a2_gate) = gated();
        let a2 = engine.submit(6, "a", a2).unwrap().id;
        thread::sleep(Duration::from_millis(50));
        assert!(!a2_gate.has_started());
        assert_eq!(state(&engine, a), JobState::Running);
        assert_eq!(state(&engine, b), JobState::Running);
        let owned = engine.owned_operations("g");
        assert!(owned.contains("x") && owned.contains("y"), "{owned:?}");

        // Neither a stop nor many attempts end the wait.
        engine.cancel(a).unwrap();
        thread::sleep(Duration::from_millis(300));
        assert_eq!(state(&engine, a), JobState::Running);
        assert!(attempts[0].load(Ordering::SeqCst) > 1);

        // Once the database takes the step, both resume, each only once it
        // has a free slot again; the queued job of project `a` runs only once
        // `a` has settled, and the threads started for lent slots exit as the
        // bodies settle.
        available.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(100));
        assert!(settled.try_recv().is_err(), "a resuming body waits for a free slot");
        d_gate.finish(Ok(()));
        e_gate.finish(Ok(()));
        let mut outcomes = [
            settled.recv_timeout(WAIT).unwrap(),
            settled.recv_timeout(WAIT).unwrap(),
        ];
        outcomes.sort();
        assert_eq!(outcomes, [Some("x"), Some("y")]);
        // The settlement completed the stopped job's work: it reports success
        // as any stopped body that returned does, cancelled.
        wait_for_state(&engine, a, JobState::Cancelled);
        wait_for_state(&engine, b, JobState::Succeeded);
        a2_gate.wait_started();
        a2_gate.finish(Ok(()));
        wait_for_state(&engine, a2, JobState::Succeeded);
        wait_for_state(&engine, d, JobState::Succeeded);
        wait_for_state(&engine, e, JobState::Succeeded);
        eventually("the spare threads exited", || engine.parking() == (0, 2));
        assert!(engine.owned_operations("g").is_empty());
        assert!(engine.join().settled());
    }

    /// WP2-R1 F1 for the retained synchronous settlement wait: retirement is
    /// not a cancellation of settlement. The wait goes on attempting through
    /// the drain, so a database that becomes available then still settles
    /// the known outcome; one that never does ends the wait when the drain
    /// ends, after attempts made at its own pace, within the deadline.
    #[test]
    fn a_retirement_keeps_a_settlement_wait_attempting_until_its_drain_ends() {
        let engine = engine(2, 16);
        let available = Arc::new(AtomicBool::new(false));
        let never = Arc::new(AtomicBool::new(false));
        let attempts = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
        let (settled_tx, settled) = mpsc::channel();
        let late = engine
            .submit(1, "a", settling("x", &available, &attempts[0], settled_tx.clone()))
            .unwrap()
            .id;
        let unavailable = engine
            .submit(2, "b", settling("y", &never, &attempts[1], settled_tx))
            .unwrap()
            .id;
        eventually("both bodies wait", || attempts.iter().all(|n| n.load(Ordering::SeqCst) > 0));
        engine.shutdown_within(Duration::from_secs(30));
        thread::sleep(Duration::from_millis(200));
        assert_eq!(state(&engine, late), JobState::Running);
        let before = attempts[0].load(Ordering::SeqCst);
        // The database becomes available during the drain: recorded.
        available.store(true, Ordering::SeqCst);
        assert_eq!(settled.recv_timeout(WAIT).unwrap(), Some("x"));
        assert!(attempts[0].load(Ordering::SeqCst) > before);
        wait_for_state(&engine, late, JobState::Cancelled);
        // The other never is: its wait ends with the drain.
        let began = Instant::now();
        let retired = engine.join_by(began + Duration::from_millis(800));
        assert!(began.elapsed() < Duration::from_millis(1100), "{:?}", began.elapsed());
        assert!(retired.settled(), "{retired:?}");
        assert_eq!(settled.recv_timeout(WAIT).unwrap(), None);
        assert_eq!(state(&engine, unavailable), JobState::Failed("unsettled".to_owned()));
        assert_eq!(engine.parking(), (0, 0));
    }

    #[test]
    fn a_registration_wait_lends_its_slot() {
        let engine = engine(1, 16);
        let (reported_tx, reported) = mpsc::channel();
        let waiting = engine
            .submit(
                1,
                "a",
                work(move |execution| {
                    let wait = execution.await_registration(Registration {
                        operation_id: "x".to_owned(),
                        generation: "g".to_owned(),
                        round: 1,
                        permit_token: "p".to_owned(),
                    });
                    reported_tx.send(wait).unwrap();
                    Ok(())
                }),
            )
            .unwrap()
            .id;
        let token = loop {
            let gate = engine.status(waiting).unwrap().gate;
            if let Some(GateView::Registration { token, .. }) = gate {
                break token;
            }
            thread::sleep(Duration::from_millis(5));
        };
        // The one slot serves another project's job while the client attempts
        // the registration.
        let (other, other_gate) = gated();
        let other = engine.submit(2, "b", other).unwrap().id;
        other_gate.wait_started();
        other_gate.finish(Ok(()));
        wait_for_state(&engine, other, JobState::Succeeded);
        engine
            .registered(waiting, &token, "x", 1, Attempt::Committed)
            .unwrap();
        assert_eq!(
            reported.recv_timeout(WAIT).unwrap(),
            RegistrationWait::Reported(Attempt::Committed)
        );
        wait_for_state(&engine, waiting, JobState::Succeeded);
        eventually("the spare thread exited", || engine.parking() == (0, 1));
        assert!(engine.join().settled());
    }

    /// Capacities for the owned-result tests: `units` started-continuation
    /// units (and request units), `protected` of them protected; outcome
    /// units, four of them protected; specification storage for one gated
    /// selection per unit at [`limits`]' specification bound.
    fn owned_capacities(units: usize, protected: usize) -> Capacities {
        Capacities::new([
            (Resource::Continuations, resources::Capacity::counted(units, protected)),
            (Resource::DatabaseRequests, resources::Capacity::counted(units, protected)),
            (Resource::Outcomes, resources::Capacity::counted(16, 4)),
            (
                Resource::Specifications,
                resources::Capacity {
                    total: Need::new(units, 64 * units as u64),
                    protected: Need::default(),
                },
            ),
            (Resource::Codecs, resources::Capacity::counted(1, 0)),
        ])
    }

    /// A payload that reports, as it is freed, what its ledger still holds
    /// of the outcome capacity covering it.
    struct Freed {
        ledger: Arc<Ledger>,
        freed: Sender<Need>,
    }

    impl Drop for Freed {
        fn drop(&mut self) {
            let _ = self.freed.send(self.ledger.in_use(Resource::Outcomes));
        }
    }

    /// A result-bearing continuation that, once authorized, installs
    /// `payload` covered by `outcomes` ordinary outcome units, then tries to
    /// install another, reports both on `installed` and ends.
    fn owning(
        outcomes: usize,
        payload: Freed,
        installed: Sender<(Result<ResultId, NotInstalled>, NotInstalled)>,
    ) -> Work {
        let mut payload = Some(payload);
        stepped(move |execution, completion| match completion {
            Completion::Authorized(_) => {
                let coverage = execution
                    .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(outcomes))])
                    .map_err(|exhausted| exhausted.to_string())?;
                let payload: Box<dyn Any + Send + Sync> = Box::new(payload.take().ok_or("installed twice")?);
                let first = execution.install(payload, coverage).map_err(|refused| refused.why);
                let again = match execution.install(Box::new(7u8), Reservation::empty(Class::Ordinary)) {
                    Ok(_) => return Err("a second result was installed".to_owned()),
                    Err(refused) => {
                        assert!(refused.payload.is::<u8>() && refused.coverage.holds(Resource::Outcomes).is_zero());
                        refused.why
                    }
                };
                installed.send((first, again)).unwrap();
                Ok(None)
            }
            other => Err(format!("{other:?}")),
        })
    }

    /// D3-1 lifecycle (§33 A-J): an owned result is made with its job's
    /// admission, sealed with its terminal state, kept through age and count
    /// pruning and through the existing holds' release, read by one exact
    /// reader at a time without a copy or a reservation, acknowledged while
    /// that reader is held, its record then expiring as any terminal record,
    /// and freed by its last holder before the reservations covering it.
    #[test]
    fn an_owned_result_is_sealed_with_its_job_and_released_exactly_once() {
        let clock = ManualClock::new();
        let mut short = limits(1, 4);
        short.retained_terminal = 1;
        short.terminal_retention = Duration::from_secs(1);
        let engine = Engine::with_capacities(short, clock.clock(), owned_capacities(4, 1)).unwrap();
        let ledger = Arc::clone(engine.resources());
        let (freed_tx, freed) = mpsc::channel();
        let (installed_tx, installed) = mpsc::channel();
        let payload = Freed {
            ledger: Arc::clone(&ledger),
            freed: freed_tx,
        };
        let id = engine.submit_result_bearing(1, "p", owning(2, payload, installed_tx)).unwrap().id;
        // Owned before it was accepted: its slot is taken, its result made
        // and not visible; queued, it holds no execution unit.
        assert_eq!(engine.result_slots_taken(), 1);
        let (result, view) = engine.result_status(id).unwrap().expect("a result-bearing job");
        assert_eq!((result.job, view), (id, OwnedView::Pending));
        assert_eq!(engine.read_result(id, result).unwrap_err(), ResultRefused::Pending);
        authorize(&engine, id);
        // J: installed once; a second installation is refused, handed back.
        assert_eq!(installed.recv_timeout(WAIT).unwrap(), (Ok(result), NotInstalled::Installed));
        wait_for_state(&engine, id, JobState::Succeeded);
        // A: sealed with its terminal state; nothing retained beside it; its
        // slot and its coverage held, and no execution unit.
        assert_eq!(engine.result_status(id).unwrap(), Some((result, OwnedView::Available)));
        assert!(engine.status(id).unwrap().result.is_none());
        assert_eq!(ledger.in_use(Resource::Continuations), Need::default());
        assert_eq!(engine.result_slots_taken(), 1);
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::count(2));
        assert_eq!(ledger.in_use(Resource::Specifications), Need::default());
        // B, C: age and count pruning remove other terminal records, never
        // it; the existing holds' release does not detach it.
        for n in 2..5 {
            let other = engine.submit(n, "q", work(|_| Ok(()))).unwrap().id;
            wait_for_state(&engine, other, JobState::Succeeded);
        }
        clock.advance(Duration::from_secs(5));
        engine.release(id).unwrap();
        assert!(engine.status(2).is_err() && engine.status(4).is_err(), "unowned terminal records expire");
        assert_eq!(engine.result_status(id).unwrap(), Some((result, OwnedView::Available)));
        // I: another session's, another job's or an unknown identity
        // releases nothing.
        let foreign = ResultId {
            session: result.session.wrapping_add(1),
            ..result
        };
        assert_eq!(engine.read_result(id, foreign).unwrap_err(), ResultRefused::WrongSession);
        assert_eq!(engine.release_result(id, foreign, Released::Acknowledged), Err(ResultRefused::WrongSession));
        assert_eq!(engine.release_result(2, result, Released::Acknowledged), Err(ResultRefused::Mismatch));
        let unknown = ResultId { job: 99, ..result };
        assert_eq!(engine.release_result(99, unknown, Released::Acknowledged), Err(ResultRefused::Unknown));
        // D: the exact reader, sharing the result, reserving nothing; one at
        // a time.
        let reader = engine.read_result(id, result).unwrap();
        assert_eq!((reader.id(), reader.state()), (result, &JobState::Succeeded));
        assert!(reader.payload().is_some_and(|payload| payload.is::<Freed>()));
        assert_eq!(engine.read_result(id, result).unwrap_err(), ResultRefused::Reading);
        assert_eq!(ledger.in_use(Resource::Continuations), Need::default(), "a reader reserves nothing");
        // E: acknowledged with the reader held.
        assert_eq!(engine.release_result(id, result, Released::Acknowledged), Ok(Released::Acknowledged));
        // F, H: its record, older than the retention period, expired with its
        // release, so later retrieval and release establish nothing (a
        // record still within it keeps how it was released: see
        // `every_accepted_result_bearing_job_owns_its_outcome_from_admission`).
        assert_eq!(engine.read_result(id, result).unwrap_err(), ResultRefused::Unknown);
        assert_eq!(engine.release_result(id, result, Released::Surrendered), Err(ResultRefused::Unknown));
        assert!(engine.result_status(id).is_err());
        assert!(reader.payload().is_some_and(|payload| payload.is::<Freed>()), "the held reader still reads");
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::count(2));
        assert_eq!(engine.result_slots_taken(), 1, "the outstanding reader keeps the slot");
        assert!(freed.try_recv().is_err());
        // G: the last holder frees the storage while it is still covered,
        // then the coverage is released, then the slot.
        drop(reader);
        assert_eq!(freed.recv_timeout(WAIT).unwrap(), Need::count(2), "freed before its coverage");
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
        assert_eq!(engine.result_slots_taken(), 0);
        // Released, the record is an ordinary terminal record and expires;
        // its absence then establishes nothing.
        clock.advance(Duration::from_secs(5));
        let _ = engine.summary();
        assert!(engine.status(id).is_err());
        assert_eq!(engine.release_result(id, result, Released::Acknowledged), Err(ResultRefused::Unknown));
        assert!(engine.join().settled());
    }

    /// D3-1 pre-effect outcomes (§33 K): a queued cancellation, a gate closed
    /// by a stop and a failure before anything was installed each leave the
    /// job's terminal state as its owned result, held with the slot taken
    /// at its admission until released, and no execution unit; protected
    /// capacity is never authorized or installed as a result's coverage
    /// (D3-R1), refused before any effect; only a continuation job bears an
    /// owned result.
    #[test]
    fn every_accepted_result_bearing_job_owns_its_outcome_from_admission() {
        let engine = Engine::with_capacities(limits(0, 4), Arc::new(Instant::now), owned_capacities(4, 1)).unwrap();
        let ledger = Arc::clone(engine.resources());
        let queued = engine.submit_result_bearing(1, "p", stepped(|_, _| Ok(None))).unwrap().id;
        assert_eq!(ledger.in_use(Resource::Continuations), Need::default(), "queued, it holds no unit");
        assert_eq!(engine.result_slots_taken(), 1);
        assert_eq!(engine.cancel(queued).unwrap().state, JobState::Cancelled);
        let (result, view) = engine.result_status(queued).unwrap().unwrap();
        assert_eq!(view, OwnedView::Available);
        let reader = engine.read_result(queued, result).unwrap();
        assert_eq!(reader.state(), &JobState::Cancelled);
        assert!(reader.payload().is_none(), "nothing physical is made up");
        drop(reader);
        assert_eq!(engine.result_slots_taken(), 1, "held until released");
        assert_eq!(engine.release_result(queued, result, Released::Surrendered), Ok(Released::Surrendered));
        assert_eq!(engine.result_slots_taken(), 0);
        assert_eq!(ledger.in_use(Resource::Continuations), Need::default());
        // Repeated: refused with how it was, while its record lasts.
        let surrendered = ResultRefused::Released(Released::Surrendered);
        assert_eq!(engine.release_result(queued, result, Released::Acknowledged), Err(surrendered));
        assert_eq!(engine.read_result(queued, result).unwrap_err(), surrendered);
        assert_eq!(
            engine.result_status(queued).unwrap(),
            Some((result, OwnedView::Released(Released::Surrendered)))
        );
        assert!(matches!(
            engine.submit_result_bearing(2, "p", work(|_| Ok(()))),
            Err(AdmissionError::Invalid(_))
        ));
        assert!(engine.join().settled());

        let engine = Engine::with_capacities(limits(1, 4), Arc::new(Instant::now), owned_capacities(4, 1)).unwrap();
        let closed = engine.submit_result_bearing(1, "p", stepped(|_, _| Ok(None))).unwrap().id;
        waiting_token(&engine, closed);
        engine.cancel(closed).unwrap();
        wait_for_state(&engine, closed, JobState::Cancelled);
        let (refused_tx, refused) = mpsc::channel();
        let failing = engine
            .submit_result_bearing(
                2,
                "q",
                stepped(move |execution, completion| match completion {
                    Completion::Authorized(_) => {
                        let protected = execution
                            .reserve(Class::Protected, &[(Resource::Outcomes, Need::count(1))])
                            .map_err(|exhausted| exhausted.to_string())?;
                        // Refused at the pre-effect boundary, changing
                        // nothing: the job stays unauthorized.
                        let authority = execution.authorize_result(&protected);
                        let bears = execution.bears_result();
                        let why = execution.install(Box::new(()), protected).map(|_| ()).map_err(|refused| refused.why);
                        refused_tx.send((authority, bears, why)).unwrap();
                        Err("failed before its effects".to_owned())
                    }
                    other => Err(format!("{other:?}")),
                }),
            )
            .unwrap()
            .id;
        authorize(&engine, failing);
        assert_eq!(
            refused.recv_timeout(WAIT).unwrap(),
            (Err(NotInstalled::Coverage), false, Err(NotInstalled::Coverage))
        );
        let failed = JobState::Failed("failed before its effects".to_owned());
        wait_for_state(&engine, failing, failed.clone());
        for (id, state) in [(closed, JobState::Cancelled), (failing, failed)] {
            let (result, _) = engine.result_status(id).unwrap().unwrap();
            let reader = engine.read_result(id, result).unwrap();
            assert_eq!(reader.state(), &state);
            assert!(reader.payload().is_none());
            drop(reader);
            assert_eq!(engine.release_result(id, result, Released::Acknowledged), Ok(Released::Acknowledged));
        }
        for resource in Resource::ALL {
            assert_eq!(ledger.in_use(resource), Need::default(), "{}", resource.name());
        }
        assert_eq!(engine.result_slots_taken(), 0);
        assert!(engine.join().settled());
    }

    /// D3-1-C1 independent progression (D3-DEC06, D3-DEC07): result slots
    /// are no execution resource. Accepted result-bearing jobs queue holding
    /// no started-continuation unit, are selected with one as any
    /// continuation job and give it back as they settle; their retained
    /// results hold their slots alone. With every slot taken only new
    /// result-bearing admission is refused (a temporary overload); every
    /// ordinary continuation the units allow runs while the results are
    /// retained, as does unrelated work, and the protected share stays free;
    /// a release gives a slot back to new result-bearing work.
    #[test]
    fn retained_results_constrain_only_new_work_and_never_protected_capacity() {
        // Two result slots; two ordinary started-continuation units and one
        // protected.
        let mut two = limits(2, 4);
        two.result_slots = 2;
        let engine = Engine::with_capacities(two, Arc::new(Instant::now), owned_capacities(3, 1)).unwrap();
        let ledger = Arc::clone(engine.resources());
        let owned: Vec<u64> = (1..=2)
            .map(|n| engine.submit_result_bearing(n, &format!("p{n}"), stepped(|_, _| Ok(None))).unwrap().id)
            .collect();
        assert!(matches!(
            engine.submit_result_bearing(3, "p3", stepped(|_, _| Ok(None))),
            Err(AdmissionError::CapacityReached)
        ));
        for id in &owned {
            authorize(&engine, *id);
            wait_for_state(&engine, *id, JobState::Succeeded);
        }
        // Completed: the results hold their slots, and no execution unit.
        assert_eq!(engine.result_slots_taken(), 2);
        assert_eq!(ledger.in_use(Resource::Continuations), Need::default());
        assert!(matches!(
            engine.submit_result_bearing(4, "p4", stepped(|_, _| Ok(None))),
            Err(AdmissionError::CapacityReached)
        ));
        // Both ordinary units serve ordinary continuations at once while the
        // results are retained.
        let (ran_tx, ran) = mpsc::channel();
        let (go_tx, go) = mpsc::channel::<()>();
        let go = Arc::new(Mutex::new(go));
        let waiting: Vec<u64> = (5..=6)
            .map(|n| {
                let (ran_tx, go) = (ran_tx.clone(), Arc::clone(&go));
                engine
                    .submit(n, &format!("w{n}"), stepped(move |_, _| {
                        ran_tx.send(()).unwrap();
                        go.lock().unwrap().recv_timeout(WAIT).map_err(|e| e.to_string())?;
                        Ok(None)
                    }))
                    .unwrap()
                    .id
            })
            .collect();
        for _ in &waiting {
            ran.recv_timeout(WAIT).expect("an ordinary continuation runs beside the retained results");
        }
        assert_eq!(ledger.in_use(Resource::Continuations), Need::count(2));
        let entry = ledger
            .reserve(Class::Entry, &[(Resource::Continuations, Need::count(1))])
            .expect("the protected share stays free");
        drop(entry);
        for _ in &waiting {
            go_tx.send(()).unwrap();
        }
        for id in &waiting {
            wait_for_state(&engine, *id, JobState::Succeeded);
        }
        let unrelated = engine.submit(7, "u", work(|_| Ok(()))).unwrap().id;
        wait_for_state(&engine, unrelated, JobState::Succeeded);
        // A release gives its slot back to new result-bearing work.
        let (result, _) = engine.result_status(owned[0]).unwrap().unwrap();
        assert_eq!(engine.release_result(owned[0], result, Released::Acknowledged), Ok(Released::Acknowledged));
        assert_eq!(engine.result_slots_taken(), 1);
        let again = engine.submit_result_bearing(8, "p8", stepped(|_, _| Ok(None))).unwrap().id;
        assert_eq!(engine.result_slots_taken(), 2);
        engine.cancel(again).unwrap();
        for id in [owned[1], again] {
            let (result, _) = engine.result_status(id).unwrap().unwrap();
            assert_eq!(engine.release_result(id, result, Released::Surrendered), Ok(Released::Surrendered));
        }
        assert_eq!(engine.result_slots_taken(), 0);
        assert_eq!(ledger.in_use(Resource::Continuations), Need::default());
        assert!(engine.join().settled());
    }

    /// D3-DEC10 metadata (amended by L4-WP3-D05): the fixed metadata of one
    /// result slot, every part of it source-derived from the actual types
    /// (with the table's resize, old and new tables at once, and the texts
    /// made at admission, heap included), fits the approved 17 107-byte
    /// allowance, and 256 of them with the table's once-per-engine share the
    /// approved 4 390 602 bytes;
    /// the texts made at admission are exactly the compact failure bound,
    /// and a sealed failure leaves the record and the result exactly those
    /// texts, whatever storage the failure arrived in. Reported for the
    /// record; not measured (RS-01).
    #[test]
    fn a_result_slot_fits_its_approved_metadata_allowance() {
        assert!(RESULT_OWNER_BYTES <= RESULT_SLOT_METADATA_BYTES);
        assert_eq!(PRODUCTION_RESULT_SLOTS, 256);
        assert_eq!(Limits::production().result_slots, 256);
        assert_eq!(Limits::QUALIFICATION.result_slots, 0);
        assert_eq!((RESULT_SLOT_METADATA_BYTES, RESULT_SLOTS_METADATA_BYTES), (17_107, 4_390_602));
        assert_eq!(RESULT_SLOTS_METADATA_BYTES - RESULT_SLOT_METADATA_BYTES * PRODUCTION_RESULT_SLOTS as u64, 11_210);
        let aggregate = RESULT_OWNER_BYTES * PRODUCTION_RESULT_SLOTS as u64 + RESULT_ENGINE_BYTES;
        assert!(aggregate <= RESULT_SLOTS_METADATA_BYTES);
        assert!(RESULT_SLOT_METADATA_BYTES * PRODUCTION_RESULT_SLOTS as u64 + RESULT_ENGINE_BYTES <= RESULT_SLOTS_METADATA_BYTES);
        let engine = Engine::with_capacities(limits(1, 4), Arc::new(Instant::now), owned_capacities(4, 1)).unwrap();
        let long = "x".repeat(4 * MAX_FAILURE_BYTES);
        let failing = engine
            .submit_result_bearing(
                1,
                "p",
                stepped(move |_, completion| match completion {
                    Completion::Authorized(_) => {
                        let mut message = String::with_capacity(16 * MAX_FAILURE_BYTES);
                        message.push_str(&long);
                        Err(message)
                    }
                    other => Err(format!("{other:?}")),
                }),
            )
            .unwrap()
            .id;
        authorize(&engine, failing);
        wait_for_state(&engine, failing, JobState::Failed("x".repeat(MAX_FAILURE_BYTES)));
        {
            let table = engine.shared.lock();
            let job = &table.jobs[&failing];
            let JobState::Failed(record) = &job.state else {
                panic!("{:?}", job.state);
            };
            assert_eq!((record.len(), record.capacity()), (MAX_FAILURE_BYTES, MAX_FAILURE_BYTES));
            let owned = job.owned.as_ref().unwrap();
            assert!(owned.record_text.is_none() && owned.sealed_text.is_none());
        }
        let (result, _) = engine.result_status(failing).unwrap().unwrap();
        let reader = engine.read_result(failing, result).unwrap();
        let JobState::Failed(sealed) = reader.state() else {
            panic!("{:?}", reader.state());
        };
        assert_eq!((sealed.len(), sealed.capacity()), (MAX_FAILURE_BYTES, MAX_FAILURE_BYTES));
        drop(reader);
        assert_eq!(engine.release_result(failing, result, Released::Acknowledged), Ok(Released::Acknowledged));
        assert_eq!(engine.result_slots_taken(), 0);
        let word = std::mem::size_of::<usize>();
        let terms = [
            ("table share", (TABLE_BUCKET_BYTES * 48).div_ceil(7)),
            ("project", allocated(MAX_PROJECT_BYTES)),
            ("stop flag", allocated(padded(std::mem::size_of::<AtomicBool>() + 2 * word, std::mem::align_of::<usize>()))),
            ("gate token", allocated(32)),
            ("record failure text", allocated(MAX_FAILURE_BYTES)),
            ("last step failure text", allocated(MAX_FAILURE_BYTES)),
            ("result cell", allocated(2 * word + std::mem::size_of::<ResultCell>())),
            ("sealed failure text", allocated(MAX_FAILURE_BYTES)),
            ("reader", allocated(std::mem::size_of::<ResultReader>())),
        ];
        assert_eq!(terms.iter().map(|(_, bytes)| bytes).sum::<u64>(), RESULT_OWNER_BYTES);
        let engine_terms = [
            ("two control groups and overheads", 2 * (16 + crate::specification::ALLOCATION_OVERHEAD)),
            ("smallest tables' excess", (TABLE_BUCKET_BYTES * 36).div_ceil(7)),
        ];
        assert_eq!(engine_terms.iter().map(|(_, bytes)| bytes).sum::<u64>(), RESULT_ENGINE_BYTES);
        println!(
            "result slot metadata {RESULT_OWNER_BYTES} <= {RESULT_SLOT_METADATA_BYTES}; 256 slots and engine share \
             {RESULT_ENGINE_BYTES}: {aggregate} <= {RESULT_SLOTS_METADATA_BYTES}; record entry {} job {} cell {} \
             reader {} owned {}; bucket {TABLE_BUCKET_BYTES}; reservation {} with {} ledger dimensions; per slot \
             {terms:?}; once per engine {engine_terms:?}",
            std::mem::size_of::<(u64, Job)>(),
            std::mem::size_of::<Job>(),
            std::mem::size_of::<ResultCell>(),
            std::mem::size_of::<ResultReader>(),
            std::mem::size_of::<Option<Owned>>(),
            std::mem::size_of::<resources::Reservation>(),
            Resource::ALL.len(),
        );
        assert!(engine.join().settled());
    }

    /// L4-WP3-D06: the consequential figures of the ledger's twelfth
    /// dimension, measured as this build lays them out (the test layout,
    /// which differs from the worker's where a type has test-only fields).
    /// The production formulas stay derived from the representations; this
    /// only pins the approved results of those derivations for review.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_consequential_accounting_figures_are_the_approved_ones() {
        use crate::generated::{cleanup, registration, result};
        use std::mem::size_of;
        let overhead = crate::specification::ALLOCATION_OVERHEAD;
        let allocated = |bytes: usize| bytes as u64 + overhead;
        let freed = allocated(size_of::<cleanup::Cleanup>()) + allocated(size_of::<registration::Register>());
        let shared = (size_of::<Job>(), size_of::<Blocked>(), size_of::<Execution<'_>>());
        let generated = (
            cleanup::SUCCESSOR_BYTES,
            registration::FURTHER_ROUND_BYTES,
            registration::RECOVERED_STRUCTURE_BYTES,
            result::NORMAL_RESULT_BYTES,
            freed,
            result::INTERRUPTED_FIXED_BYTES,
        );
        let reports = (
            size_of::<crate::reports::ReportShare>(),
            size_of::<crate::reports::CompletedReport>(),
            crate::reports::REPORT_FIXED_BYTES,
        );
        let backup = crate::backup::Backing::structure_bytes(std::path::Path::new(""));
        let management = crate::category::management::FIXED_BYTES;
        println!(
            "D06 figures (test layout): job {} blocked {} execution {}; successor {} further round {} recovered entry {} \
             normal result {} freed register and cleanup {} interrupted fixed {}; report share {} completed report {} \
             report fixed {}; backup structure (empty directory) {backup}; category management fixed {management}",
            shared.0, shared.1, shared.2, generated.0, generated.1, generated.2, generated.3, generated.4, generated.5,
            reports.0, reports.1, reports.2,
        );
        assert_eq!(shared, (2_152, 576, 320));
        assert_eq!(generated, (478_260, 487_752, 968_612, 568, 3_624, 79_124));
        assert_eq!(reports, (360, 600, 1_354));
        assert_eq!(management, 8_309, "beside the request");
        // A Backup job's claim: six paths of 312 bytes each beside the
        // directory's length, and the fixed part, which in the worker lacks
        // the test control's two fields of `Backing` (16 bytes): 69,267.
        assert_eq!(backup - 6 * 312 - 16, 69_267);
        // The generated coverage the derivations rest on still holds.
        assert!(result::NORMAL_RESULT_BYTES <= freed && result::INTERRUPTED_FIXED_BYTES <= cleanup::SUCCESSOR_BYTES);
    }

    /// EA-15, D3-DEC15: a result-bearing job's report ownership is reserved
    /// before its effects and published once, after its result is sealed,
    /// as the result's one reader, asking for no capacity; a same-session
    /// replay returns the same summary and another session is refused. A
    /// later waiter for report bytes that does not fit waits, accepted,
    /// while the report is unacknowledged or pinned by a page being read,
    /// and is served by the report's eviction once it is acknowledged and
    /// unpinned, whose last owner then returns its bytes.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_report_is_published_once_and_evicted_only_once_eligible() {
        use crate::reports::{Cursor, Members, OriginalFacts, ReportRefused, ReportShare, Section};
        const REPORTS: u64 = 1 << 20;
        let capacities = owned_capacities(4, 1).with(
            Resource::Reports,
            resources::Capacity {
                total: Need::new(0, REPORTS),
                protected: Need::default(),
            },
        );
        let engine = Engine::with_capacities(limits(2, 4), Arc::new(Instant::now), capacities).unwrap();
        let ledger = Arc::clone(engine.resources());
        let facts = || {
            OriginalFacts::new(
                "archive_create",
                7,
                Some(&"b".repeat(64)),
                [(Some(i64::MAX), "a/x.png")].into_iter(),
                [("out.zip".to_owned(), "{}".to_owned(), "jpg")].into_iter(),
                Members::Derived,
            )
            .unwrap()
        };
        let reporting = stepped(move |execution, completion| match completion {
            Completion::Authorized(_) => {
                let kept = facts();
                let need = crate::reports::report_need(kept.retained_bytes(), [7usize].into_iter());
                let reservation =
                    execution.reserve(Class::Ordinary, &[(Resource::Reports, need)]).map_err(|e| e.to_string())?;
                let held = execution.reserve_report(Box::new(ReportShare::new(kept, reservation)));
                assert_eq!(held.ok(), Some(true));
                let again = execution.reserve_report(Box::new(ReportShare::new(
                    facts(),
                    Reservation::empty(Class::Ordinary),
                )));
                assert!(again.is_err(), "one report share per result");
                let coverage = execution
                    .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(1))])
                    .map_err(|e| e.to_string())?;
                execution.install(Box::new(7u8), coverage).map_err(|refused| format!("{:?}", refused.why))?;
                Ok(None)
            }
            other => Err(format!("{other:?}")),
        });
        let id = engine.submit_result_bearing(1, "p", reporting).unwrap().id;
        let (result, _) = engine.result_status(id).unwrap().unwrap();
        assert!(matches!(engine.publish_report(id, result), Err(PublishRefused::Result(ResultRefused::Pending))));
        authorize(&engine, id);
        wait_for_state(&engine, id, JobState::Succeeded);
        let reserved = ledger.in_use(Resource::Reports).bytes;
        assert!(reserved > 0, "reserved before the job's effects");
        // The publication is the result's one reader.
        let reader = engine.read_result(id, result).unwrap();
        assert!(matches!(engine.publish_report(id, result), Err(PublishRefused::Result(ResultRefused::Reading))));
        drop(reader);
        let Ok(Published::Published(summary)) = engine.publish_report(id, result) else {
            panic!("published once");
        };
        assert_eq!((summary.sources, summary.members, summary.state, summary.project), (1, 1, "succeeded", 7));
        let kept = ledger.in_use(Resource::Reports).bytes;
        assert!(kept <= reserved, "no second grant: publication keeps part of what was reserved");
        assert!(matches!(
            engine.publish_report(id, result),
            Ok(Published::Replayed(ref replayed)) if *replayed == summary
        ));
        let foreign = ResultId {
            session: result.session.wrapping_add(1),
            ..result
        };
        assert!(matches!(
            engine.publish_report(id, foreign),
            Err(PublishRefused::Result(ResultRefused::WrongSession))
        ));
        assert!(matches!(
            engine.report_page(foreign, Section::Members, Cursor::default()),
            Err(ReportRefused::WrongSession)
        ));
        let (_, page) = engine.report_page(result, Section::Members, Cursor::default()).unwrap();
        assert!(String::from_utf8(page.items).unwrap().contains("a/x.jpg"));
        assert_eq!(engine.expire_report(result), Err(ReportRefused::Ineligible), "unacknowledged");
        // A later waiter for report bytes that cannot fit beside it waits,
        // accepted and holding nothing.
        let (granted_tx, granted) = mpsc::channel();
        let wanted = REPORTS - kept + 1;
        let waiter = engine
            .submit(
                2,
                "q",
                stepped(move |_, completion| match completion {
                    Completion::Started => Ok(Some(Wait::Reserve {
                        class: Class::Ordinary,
                        needs: vec![(Resource::Reports, Need::new(0, wanted))],
                    })),
                    Completion::Reserved(reservation) => {
                        granted_tx.send(reservation.holds(Resource::Reports)).unwrap();
                        Ok(None)
                    }
                    other => Err(format!("{other:?}")),
                }),
            )
            .unwrap()
            .id;
        assert!(granted.recv_timeout(Duration::from_millis(200)).is_err(), "unacknowledged: not evicted");
        assert_eq!(state(&engine, waiter), JobState::Running);
        // Acknowledged while a page pins it: still not evicted.
        let pin = engine.reports().read(result).unwrap();
        assert_eq!(engine.release_result(id, result, Released::Acknowledged), Ok(Released::Acknowledged));
        assert!(granted.recv_timeout(Duration::from_millis(200)).is_err(), "pinned: not evicted");
        drop(pin);
        // Eligible: evicted for the waiter through the existing waits.
        assert_eq!(granted.recv_timeout(WAIT).unwrap(), Need::new(0, wanted));
        wait_for_state(&engine, waiter, JobState::Succeeded);
        assert!(matches!(
            engine.report_page(result, Section::Sources, Cursor::default()),
            Err(ReportRefused::Unknown)
        ));
        assert_eq!(ledger.in_use(Resource::Reports), Need::default(), "the last owner returned its bytes");
        assert!(engine.join().settled());
    }

    /// EA-05, EA-15: a surrendered result's report is never evicted or
    /// expired, however long a waiter for report bytes waits; the waiter
    /// stays accepted, holding nothing, and independent work proceeds. A
    /// stop ends the waiter, and its demand with it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_surrendered_results_report_is_never_evicted() {
        let wait_until = |done: &dyn Fn() -> bool| {
            let end = Instant::now() + WAIT;
            while !done() {
                assert!(Instant::now() < end, "timed out");
                thread::sleep(Duration::from_millis(5));
            }
        };
        use crate::reports::{Members, OriginalFacts, ReportRefused, ReportShare};
        const REPORTS: u64 = 1 << 20;
        let capacities = owned_capacities(4, 1).with(
            Resource::Reports,
            resources::Capacity {
                total: Need::new(0, REPORTS),
                protected: Need::default(),
            },
        );
        let engine = Engine::with_capacities(limits(3, 4), Arc::new(Instant::now), capacities).unwrap();
        let ledger = Arc::clone(engine.resources());
        let reporting = stepped(move |execution, completion| match completion {
            Completion::Authorized(_) => {
                let kept = OriginalFacts::new(
                    "archive_create",
                    7,
                    None,
                    [(Some(1), "a/x.png")].into_iter(),
                    [("out.zip".to_owned(), "{}".to_owned(), "jpg")].into_iter(),
                    Members::Derived,
                )
                .map_err(|e| e.clone())?;
                let need = crate::reports::report_need(kept.retained_bytes(), [7usize].into_iter());
                let reservation =
                    execution.reserve(Class::Ordinary, &[(Resource::Reports, need)]).map_err(|e| e.to_string())?;
                assert_eq!(execution.reserve_report(Box::new(ReportShare::new(kept, reservation))).ok(), Some(true));
                assert_eq!(execution.report_identity_limit(), Some(2));
                let coverage = execution
                    .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(1))])
                    .map_err(|e| e.to_string())?;
                execution.install(Box::new(7u8), coverage).map_err(|refused| format!("{:?}", refused.why))?;
                Ok(None)
            }
            other => Err(format!("{other:?}")),
        });
        let id = engine.submit_result_bearing(1, "p", reporting).unwrap().id;
        let (result, _) = engine.result_status(id).unwrap().unwrap();
        authorize(&engine, id);
        wait_for_state(&engine, id, JobState::Succeeded);
        assert!(matches!(engine.publish_report(id, result), Ok(Published::Published(_))));
        let kept = ledger.in_use(Resource::Reports).bytes;
        assert_eq!(engine.release_result(id, result, Released::Surrendered), Ok(Released::Surrendered));
        assert_eq!(engine.expire_report(result), Err(ReportRefused::Ineligible), "surrendered, not acknowledged");
        let wanted = REPORTS - kept + 1;
        let waiter = engine
            .submit(
                2,
                "q",
                stepped(move |_, completion| match completion {
                    Completion::Started => Ok(Some(Wait::Reserve {
                        class: Class::Ordinary,
                        needs: vec![(Resource::Reports, Need::new(0, wanted))],
                    })),
                    other => Err(format!("{other:?}")),
                }),
            )
            .unwrap()
            .id;
        wait_until(&|| engine.shared.lock().report_pressure == wanted);
        // Independent work is admitted and completes meanwhile.
        let independent = engine.submit(3, "r", stepped(|_, _| Ok(None))).unwrap().id;
        wait_for_state(&engine, independent, JobState::Succeeded);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(state(&engine, waiter), JobState::Running, "accepted and waiting");
        assert_eq!(engine.reports().len(), 1, "never evicted");
        assert_eq!(ledger.in_use(Resource::Reports).bytes, kept);
        // A stop ends the waiter; no demand is left behind it.
        assert!(engine.cancel(waiter).is_ok());
        wait_until(&|| engine.status(waiter).is_ok_and(|job| job.state != JobState::Running));
        wait_until(&|| engine.shared.lock().report_pressure == 0);
        assert_eq!(engine.reports().len(), 1);
        assert!(engine.join().settled());
    }

    /// A continuation whose every step is `step`: `Ok(Some(wait))` waits,
    /// `Ok(None)` and `Err` end the job.
    struct Stepped<F> {
        step: F,
    }

    impl<F> Continuation for Stepped<F>
    where
        F: FnMut(&Execution<'_>, Completion) -> Result<Option<Wait>, String> + Send + 'static,
    {
        fn kind(&self) -> &'static str {
            "stepped"
        }

        fn identity(&self) -> Identity {
            Identity::default()
        }

        fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
            match (self.step)(execution, completion) {
                Ok(Some(wait)) => Next::Await(self, wait),
                Ok(None) => Next::Done(Ok(())),
                Err(message) => Next::Done(Err(message)),
            }
        }
    }

    fn stepped(
        step: impl FnMut(&Execution<'_>, Completion) -> Result<Option<Wait>, String>
        + Send
        + 'static,
    ) -> Work {
        Work::Continuation(Box::new(Stepped { step }))
    }

    fn outcomes(count: usize) -> Wait {
        Wait::Reserve {
            class: Class::Ordinary,
            needs: vec![(Resource::Outcomes, Need::count(count))],
        }
    }

    /// A continuation that waits for `count` outcome units, reports how
    /// that wait ended on `reported` and ends.
    fn awaiting_outcomes(
        count: usize,
        class: Class,
        reported: Sender<(&'static str, String)>,
        name: &'static str,
    ) -> Work {
        stepped(move |_, completion| match completion {
            Completion::Started => Ok(Some(Wait::Reserve {
                class,
                needs: vec![(Resource::Outcomes, Need::count(count))],
            })),
            ended => {
                // A granted reservation is held until the grant is reported,
                // so the reports follow the order of the grants: a waiter
                // served by its release can only report after it.
                let mut held = None;
                let ended = match ended {
                    Completion::Reserved(reservation) => {
                        assert_eq!(reservation.class(), class);
                        let granted = format!("reserved {}", reservation.holds(Resource::Outcomes).count);
                        held = Some(reservation);
                        granted
                    }
                    Completion::Unreservable(exhausted) => {
                        format!("unreservable {}", exhausted.never)
                    }
                    other => format!("{other:?}"),
                };
                reported.send((name, ended)).unwrap();
                drop(held);
                Ok(None)
            }
        })
    }

    fn capacities(continuations: usize, outcomes: usize, protected: usize) -> Capacities {
        use resources::Capacity;
        Capacities::new([
            (Resource::Continuations, Capacity::counted(continuations, 0)),
            (Resource::DatabaseRequests, Capacity::counted(continuations, 0)),
            (Resource::Outcomes, Capacity::counted(outcomes, protected)),
            (Resource::Reads, Capacity::counted(0, 0)),
            (
                Resource::Specifications,
                Capacity {
                    total: Need::new(continuations, 1 << 40),
                    protected: Need::default(),
                },
            ),
            (Resource::Codecs, Capacity::counted(1, 0)),
        ])
    }

    fn engine_with(
        execution_threads: usize,
        waiting_jobs: usize,
        capacities: Capacities,
    ) -> Engine {
        Engine::with_capacities(
            limits(execution_threads, waiting_jobs),
            Arc::new(Instant::now),
            capacities,
        )
        .unwrap()
    }

    #[test]
    fn continuation_steps_reuse_the_fixed_workers_across_waves() {
        let engine = engine(2, 64);
        assert_eq!(engine.workers(), (2, 2, 2));
        let steps = Arc::new(AtomicUsize::new(0));
        let mut submission = 0;
        for wave in 0..20 {
            let mut ids = Vec::new();
            for job in 0..6 {
                submission += 1;
                let steps = Arc::clone(&steps);
                let mut held = None;
                let work = stepped(move |_, completion| {
                    steps.fetch_add(1, Ordering::SeqCst);
                    match completion {
                        Completion::Started => Ok(Some(Wait::Yield)),
                        Completion::Resumed if held.is_none() => Ok(Some(outcomes(2))),
                        Completion::Reserved(reservation) => {
                            // Kept across a further wait, then released.
                            held = Some(reservation);
                            Ok(Some(Wait::Yield))
                        }
                        Completion::Resumed => Ok(None),
                        other => Err(format!("unexpected {other:?}")),
                    }
                });
                let project = format!("w{wave}-{job}");
                ids.push(engine.submit(submission, &project, work).unwrap().id);
            }
            for id in ids {
                wait_for_state(&engine, id, JobState::Succeeded);
            }
            // The same two workers served every step: none was started for
            // a waiting continuation, and no handle accumulates.
            assert_eq!(engine.workers(), (2, 2, 2), "wave {wave}");
            assert_eq!(engine.continuations(), (0, 0, 0, 0));
            assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
            assert_eq!(
                engine.resources().in_use(Resource::Continuations),
                Need::default()
            );
        }
        assert_eq!(steps.load(Ordering::SeqCst), 20 * 6 * 4);
        assert!(engine.join().settled());
        assert_eq!(engine.workers(), (0, 2, 0));
    }

    #[test]
    fn waiting_continuations_hold_no_worker() {
        let engine = engine(1, 16);
        let holder = engine
            .resources()
            .reserve(Class::Protected, &[(Resource::Outcomes, all_outcomes())])
            .unwrap();
        let (reported_tx, reported) = mpsc::channel();
        for (submission, project) in ["a", "b", "c", "d"].into_iter().enumerate() {
            engine
                .submit(
                    submission as u64 + 1,
                    project,
                    awaiting_outcomes(1, Class::Ordinary, reported_tx.clone(), project),
                )
                .unwrap();
        }
        eventually("four continuations wait for capacity", || {
            engine.continuations() == (4, 0, 4, 4)
        });
        // The one worker is free: an unrelated job runs to completion.
        let (other, other_gate) = gated();
        let other = engine.submit(5, "e", other).unwrap().id;
        other_gate.wait_started();
        other_gate.finish(Ok(()));
        wait_for_state(&engine, other, JobState::Succeeded);
        assert_eq!(engine.workers(), (1, 1, 1));
        assert!(reported.try_recv().is_err());
        drop(holder);
        let mut ended: Vec<_> = (0..4).map(|_| reported.recv_timeout(WAIT).unwrap()).collect();
        ended.sort();
        assert_eq!(
            ended,
            [
                ("a", "reserved 1".to_owned()),
                ("b", "reserved 1".to_owned()),
                ("c", "reserved 1".to_owned()),
                ("d", "reserved 1".to_owned()),
            ]
        );
        assert!(engine.join().settled());
        assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
    }

    #[test]
    fn ineligible_work_never_holds_up_eligible_work() {
        let engine = engine_with(2, 16, capacities(2, 10, 0));
        let holder = engine
            .resources()
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(6))])
            .unwrap();
        let (reported_tx, reported) = mpsc::channel();
        // The oldest waiter needs more outcome capacity than is free; a later
        // one for another resource is served past it, and one that could
        // never fit is told at once.
        let big = engine
            .submit(1, "a", awaiting_outcomes(8, Class::Ordinary, reported_tx.clone(), "big"))
            .unwrap()
            .id;
        eventually("the big need waits", || engine.continuations().0 == 1);
        engine
            .submit(
                2,
                "b",
                stepped({
                    let reported_tx = reported_tx.clone();
                    move |_, completion| match completion {
                        Completion::Started => Ok(Some(Wait::Reserve {
                            class: Class::Ordinary,
                            needs: vec![(Resource::DatabaseRequests, Need::count(1))],
                        })),
                        Completion::Reserved(reservation) => {
                            let held = reservation.holds(Resource::DatabaseRequests).count;
                            reported_tx.send(("unrelated", format!("reserved {held}"))).unwrap();
                            Ok(None)
                        }
                        other => Err(format!("unexpected {other:?}")),
                    }
                }),
            )
            .unwrap();
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("unrelated", "reserved 1".to_owned()));
        let huge = engine
            .submit(3, "c", awaiting_outcomes(11, Class::Ordinary, reported_tx.clone(), "huge"))
            .unwrap()
            .id;
        assert_eq!(
            reported.recv_timeout(WAIT).unwrap(),
            ("huge", "unreservable true".to_owned())
        );
        assert_eq!(state(&engine, big), JobState::Running);
        // Jobs 2 and 3 report from inside their last step and hold their
        // started-continuation units until they settle, which releases them
        // in the same transition that makes them terminal (WP3A-R1 F7).
        wait_for_state(&engine, 2, JobState::Succeeded);
        wait_for_state(&engine, huge, JobState::Succeeded);

        // Both started-continuation units are held (the big waiter and one
        // more): a further continuation job cannot start, but is skipped,
        // and the ordinary job queued behind it runs.
        let mut waiting = engine
            .resources()
            .reserve(Class::Ordinary, &[(Resource::Continuations, Need::count(1))])
            .unwrap();
        let blocked = engine
            .submit(4, "d", awaiting_outcomes(1, Class::Ordinary, reported_tx.clone(), "blocked"))
            .unwrap()
            .id;
        let (plain, plain_gate) = gated();
        let plain = engine.submit(5, "e", plain).unwrap().id;
        plain_gate.wait_started();
        plain_gate.finish(Ok(()));
        wait_for_state(&engine, plain, JobState::Succeeded);
        assert_eq!(state(&engine, blocked), JobState::Queued);
        // Its unit is released: the skipped job starts, and its outcome need,
        // which fits, is served past the older one, once (EA-09).
        drop(waiting.split(Resource::Continuations, Need::count(1)).unwrap());
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("blocked", "reserved 1".to_owned()));
        wait_for_state(&engine, blocked, JobState::Succeeded);
        assert_eq!(state(&engine, big), JobState::Running);
        drop(holder);
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("big", "reserved 8".to_owned()));
        assert!(engine.join().settled());
    }

    /// WP1-R1 F7 (AP-05): fresh and resumed steps are served together in one
    /// order, oldest ready first, neither kind ahead of the other; a queued
    /// job whose project is busy is skipped, not waited behind.
    #[test]
    fn the_oldest_eligible_step_is_served_first_whether_fresh_or_resumed() {
        for resumed_first in [false, true] {
            let engine = engine(2, 16);
            let (order_tx, order) = mpsc::channel::<&'static str>();
            // Two gated continuations take their grants at their gates,
            // holding no worker.
            let mut tokens = Vec::new();
            for (n, name) in [(1u64, "g1"), (2, "g2")] {
                let order_tx = order_tx.clone();
                let work = stepped(move |_, completion| match completion {
                    Completion::Authorized(_) => {
                        order_tx.send(name).unwrap();
                        Ok(None)
                    }
                    other => Err(format!("unexpected {other:?}")),
                });
                let id = engine.submit_gated(n, name, work).unwrap().id;
                tokens.push((id, waiting_token(&engine, id)));
            }
            // Both workers are busy.
            let (busy_a, gate_a) = gated();
            engine.submit(3, "busy-a", busy_a).unwrap();
            gate_a.wait_started();
            let (busy_b, gate_b) = gated();
            engine.submit(4, "busy-b", busy_b).unwrap();
            gate_b.wait_started();
            // The oldest queued job cannot start while its project is busy.
            let skipped_tx = order_tx.clone();
            engine
                .submit(
                    5,
                    "busy-b",
                    work(move |_| {
                        skipped_tx.send("skipped").unwrap();
                        Ok(())
                    }),
                )
                .unwrap();
            let fresh = |submission: u64, name: &'static str| {
                let order_tx = order_tx.clone();
                engine
                    .submit(
                        submission,
                        name,
                        work(move |_| {
                            order_tx.send(name).unwrap();
                            Ok(())
                        }),
                    )
                    .unwrap();
            };
            let authorize = |(id, token): &(u64, String)| {
                engine.proceed(*id, token, None, 0, &[], true).unwrap();
            };
            if resumed_first {
                authorize(&tokens[0]);
                authorize(&tokens[1]);
                fresh(6, "f1");
                fresh(7, "f2");
            } else {
                fresh(6, "f1");
                fresh(7, "f2");
                authorize(&tokens[0]);
                authorize(&tokens[1]);
            }
            // One worker is free; the other stays busy.
            gate_a.finish(Ok(()));
            let served: Vec<&str> = (0..4).map(|_| order.recv_timeout(WAIT).unwrap()).collect();
            let expected = if resumed_first {
                ["g1", "g2", "f1", "f2"]
            } else {
                ["f1", "f2", "g1", "g2"]
            };
            assert_eq!(served, expected, "resumed first: {resumed_first}");
            gate_b.finish(Ok(()));
            assert_eq!(order.recv_timeout(WAIT).unwrap(), "skipped");
            assert!(engine.join().settled());
        }
    }

    #[test]
    fn reservations_and_ownership_are_reclaimed_after_success_failure_and_panic() {
        let engine = engine_with(2, 16, capacities(4, 15, 0));
        let mut ids = Vec::new();
        for (n, ending) in ["succeed", "fail", "panic"].into_iter().enumerate() {
            let mut held: Option<(Reservation, Authority)> = None;
            let work = stepped(move |execution, completion| match completion {
                Completion::Started => {
                    let operation = format!("op-{ending}");
                    let owned = execution.own("g", &operation).unwrap();
                    let reserved = execution
                        .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(5))])
                        .unwrap();
                    held = Some((reserved, owned.into_authority()));
                    Ok(Some(Wait::Yield))
                }
                Completion::Resumed => {
                    let (reserved, authority) = held.as_ref().unwrap();
                    assert!(authority.covers("g", &format!("op-{ending}")));
                    assert_eq!(
                        (authority.generation(), authority.operation()),
                        ("g", format!("op-{ending}").as_str())
                    );
                    assert!(execution.shared.lock().operations.contains_key(&(
                        "g".to_owned(),
                        format!("op-{ending}")
                    )));
                    assert_eq!(reserved.holds(Resource::Outcomes), Need::count(5));
                    match ending {
                        "succeed" => Ok(None),
                        "fail" => Err("the step failed".to_owned()),
                        _ => panic!("the step panicked"),
                    }
                }
                other => Err(format!("unexpected {other:?}")),
            });
            ids.push(engine.submit(n as u64 + 1, ending, work).unwrap().id);
        }
        wait_for_state(&engine, ids[0], JobState::Succeeded);
        wait_for_state(&engine, ids[1], JobState::Failed("the step failed".to_owned()));
        wait_for_state(&engine, ids[2], JobState::Failed("execution panicked".to_owned()));
        assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
        assert_eq!(engine.resources().in_use(Resource::Continuations), Need::default());
        assert!(engine.owned_operations("g").is_empty());
        assert_eq!(engine.continuations(), (0, 0, 0, 0));
        assert!(engine.join().settled());
    }

    #[test]
    fn protected_capacity_serves_completion_at_ordinary_limits() {
        let engine = engine_with(1, 1, capacities(4, 10, 4));
        // Ordinary capacity is exhausted, and so, for now, is the protected
        // share.
        let ordinary = engine
            .resources()
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(6))])
            .unwrap();
        let mut protected = engine
            .resources()
            .reserve(Class::Protected, &[(Resource::Outcomes, Need::count(4))])
            .unwrap();
        let (reported_tx, reported) = mpsc::channel();
        engine
            .submit(1, "a", awaiting_outcomes(1, Class::Ordinary, reported_tx.clone(), "ordinary"))
            .unwrap();
        eventually("the ordinary need waits", || engine.continuations().0 == 1);
        engine
            .submit(2, "b", awaiting_outcomes(1, Class::Protected, reported_tx.clone(), "settlement"))
            .unwrap();
        eventually("both wait", || engine.continuations().0 == 2);
        // Admission is at its limit: the worker is busy and one job waits.
        let (busy, busy_gate) = gated();
        engine.submit(3, "c", busy).unwrap();
        busy_gate.wait_started();
        let (queued, queued_gate) = gated();
        let queued = engine.submit(4, "d", queued).unwrap().id;
        let (refused, _refused_gate) = gated();
        assert_eq!(
            engine.submit(5, "e", refused).unwrap_err(),
            AdmissionError::CapacityReached
        );
        // Protected capacity returns: the settlement continuation is served
        // (after the queued job, whose turn it is) without any new
        // admission; the ordinary waiter still waits.
        drop(protected.split(Resource::Outcomes, Need::count(1)).unwrap());
        busy_gate.finish(Ok(()));
        queued_gate.wait_started();
        queued_gate.finish(Ok(()));
        wait_for_state(&engine, queued, JobState::Succeeded);
        assert_eq!(
            reported.recv_timeout(WAIT).unwrap(),
            ("settlement", "reserved 1".to_owned())
        );
        thread::sleep(Duration::from_millis(50));
        assert!(reported.try_recv().is_err(), "ordinary work never takes the protected share");
        drop(ordinary);
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("ordinary", "reserved 1".to_owned()));
        drop(protected);
        assert!(engine.join().settled());
    }

    #[test]
    fn a_stop_or_the_retirement_ends_a_capacity_wait_and_join_reclaims_everything() {
        let engine = engine(2, 16);
        let holder = engine
            .resources()
            .reserve(Class::Protected, &[(Resource::Outcomes, all_outcomes())])
            .unwrap();
        let (reported_tx, reported) = mpsc::channel();
        let stopped = engine
            .submit(1, "a", awaiting_outcomes(1, Class::Ordinary, reported_tx.clone(), "stopped"))
            .unwrap()
            .id;
        let retired = engine
            .submit(2, "b", awaiting_outcomes(1, Class::Ordinary, reported_tx.clone(), "retired"))
            .unwrap()
            .id;
        eventually("both wait", || engine.continuations().0 == 2);
        engine.cancel(stopped).unwrap();
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("stopped", "Stopped".to_owned()));
        // The body returned successfully after an accepted stop.
        wait_for_state(&engine, stopped, JobState::Cancelled);
        let summary = engine.join();
        assert!(summary.settled());
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("retired", "Retired".to_owned()));
        assert_eq!(state(&engine, retired), JobState::Cancelled);
        // Every worker exited and was joined; nothing stays reserved but what
        // the test itself holds.
        assert_eq!(engine.workers(), (0, 2, 0));
        assert_eq!(engine.continuations(), (0, 0, 0, 0));
        assert_eq!(engine.resources().in_use(Resource::Continuations), Need::default());
        assert_eq!(engine.resources().in_use(Resource::Outcomes), all_outcomes());
        drop(holder);
        assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
    }

    /// WP1-R1 F2 and EA-09: an older, larger need that does not fit yet is
    /// overtaken by one later smaller ordinary need that takes what it
    /// needs, and from then on by none of a continuing stream of them,
    /// waiting or immediate, as capacity is released bit by bit, so it is
    /// served once its whole need has returned; protected completion and
    /// needs for other resources go on.
    #[test]
    fn an_older_larger_need_is_overtaken_once_then_never_by_later_smaller_ones() {
        let engine = engine_with(2, 32, capacities(32, 10, 2));
        // Ordinary work may use 8; 6 of it are held by work under way.
        let mut held = engine
            .resources()
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(6))])
            .unwrap();
        let (reported_tx, reported) = mpsc::channel();
        engine
            .submit(1, "big", awaiting_outcomes(8, Class::Ordinary, reported_tx.clone(), "big"))
            .unwrap();
        eventually("the big need waits", || engine.continuations().0 == 1);
        let mut submission = 1;
        let mut small = |name: &'static str| {
            submission += 1;
            engine
                .submit(
                    submission,
                    &format!("{name}-{submission}"),
                    awaiting_outcomes(1, Class::Ordinary, reported_tx.clone(), name),
                )
                .unwrap();
        };
        // Smaller needs keep arriving while capacity returns bit by bit:
        // each would fit; the first is served past the big one, which then
        // keeps its need, so no later one goes before it.
        for round in 0..3 {
            small("small");
            small("small");
            if round == 0 {
                assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("small", "reserved 1".to_owned()));
            }
            thread::sleep(Duration::from_millis(30));
            assert!(reported.try_recv().is_err(), "nothing overtakes the older need again");
            drop(held.split(Resource::Outcomes, Need::count(1)).unwrap());
        }
        // An immediate ordinary reservation of the same resource waits too.
        let (immediate_tx, immediate) = mpsc::channel();
        submission += 1;
        engine
            .submit(
                submission,
                "immediate",
                work(move |execution| {
                    let refused = execution
                        .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(1))])
                        .is_err();
                    // Needs for other resources and completion of work under
                    // way are still served.
                    let unrelated = execution
                        .reserve(Class::Ordinary, &[(Resource::DatabaseRequests, Need::count(1))])
                        .is_ok();
                    let protected = execution
                        .reserve(Class::Protected, &[(Resource::Outcomes, Need::count(1))])
                        .is_ok();
                    immediate_tx.send((refused, unrelated, protected)).unwrap();
                    Ok(())
                }),
            )
            .unwrap();
        assert_eq!(immediate.recv_timeout(WAIT).unwrap(), (true, true, true));
        assert!(reported.try_recv().is_err());
        // The last held units return: the older need is served first, and
        // the five smaller ones still waiting once it releases its capacity.
        drop(held);
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("big", "reserved 8".to_owned()));
        for _ in 0..5 {
            assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("small", "reserved 1".to_owned()));
        }
        assert!(engine.join().settled());
        assert!(reported.try_recv().is_err(), "every wait ended exactly once");
        assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
    }

    /// A waiter for protected capacity keeps ordinary needs of the resource
    /// out, so new work never takes what work under way waits for, while an
    /// ordinary waiter never holds up a protected one.
    #[test]
    fn protected_waiters_hold_ordinary_needs_back_but_never_the_reverse() {
        // 10 outcomes, 4 of them only for work under way: ordinary work may
        // use 6.
        let engine = engine_with(2, 16, capacities(8, 10, 4));
        let ordinary = engine
            .resources()
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(2))])
            .unwrap();
        let mut protected = engine
            .resources()
            .reserve(Class::Protected, &[(Resource::Outcomes, Need::count(7))])
            .unwrap();
        let (reported_tx, reported) = mpsc::channel();
        // One is free: a protected need of 2 waits, and a later ordinary
        // need of 1, which would fit, waits behind it.
        engine
            .submit(1, "p1", awaiting_outcomes(2, Class::Protected, reported_tx.clone(), "protected"))
            .unwrap();
        eventually("the protected need waits", || engine.continuations().0 == 1);
        engine
            .submit(2, "o1", awaiting_outcomes(1, Class::Ordinary, reported_tx.clone(), "ordinary"))
            .unwrap();
        eventually("both wait", || engine.continuations().0 == 2);
        thread::sleep(Duration::from_millis(30));
        assert!(reported.try_recv().is_err(), "the ordinary need did not take the free unit");
        // One more returns: the protected waiter is served first.
        drop(protected.split(Resource::Outcomes, Need::count(1)).unwrap());
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("protected", "reserved 2".to_owned()));
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("ordinary", "reserved 1".to_owned()));

        // An ordinary waiter that does not fit never holds up work under
        // way: the ordinary share is in use, 2 are free.
        drop(protected.split(Resource::Outcomes, Need::count(4)).unwrap());
        let more = engine
            .resources()
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(4))])
            .unwrap();
        engine
            .submit(3, "o2", awaiting_outcomes(1, Class::Ordinary, reported_tx.clone(), "ordinary"))
            .unwrap();
        eventually("the ordinary need waits", || engine.continuations().0 == 1);
        engine
            .submit(4, "p2", awaiting_outcomes(2, Class::Protected, reported_tx.clone(), "protected"))
            .unwrap();
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("protected", "reserved 2".to_owned()));
        drop((ordinary, more, protected));
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("ordinary", "reserved 1".to_owned()));
        assert!(engine.join().settled());
    }

    /// A stop ends a wait for ordinary capacity, not a wait for protected
    /// capacity, which completes work already under way. Retirement ends
    /// neither before its drain ends: capacity released during the drain is
    /// still granted, oldest first, and a wait it never satisfies ends with
    /// the drain, within the retirement's deadline.
    #[test]
    fn a_stop_never_ends_a_wait_for_protected_capacity() {
        let engine = engine_with(2, 16, capacities(4, 2, 2));
        let mut holder = engine
            .resources()
            .reserve(Class::Protected, &[(Resource::Outcomes, Need::count(2))])
            .unwrap();
        let (reported_tx, reported) = mpsc::channel();
        let settling = engine
            .submit(1, "a", awaiting_outcomes(1, Class::Protected, reported_tx.clone(), "settling"))
            .unwrap()
            .id;
        // The oldest waiter is served first, so `settling` must wait first.
        eventually("the settling need waits", || engine.continuations().0 == 1);
        let later = engine
            .submit(2, "b", awaiting_outcomes(2, Class::Protected, reported_tx.clone(), "later"))
            .unwrap()
            .id;
        eventually("both wait", || engine.continuations().0 == 2);
        engine.cancel(settling).unwrap();
        thread::sleep(Duration::from_millis(50));
        assert!(reported.try_recv().is_err(), "the stop did not end the wait");
        assert_eq!(state(&engine, settling), JobState::Running);
        engine.shutdown_within(Duration::from_secs(30));
        thread::sleep(Duration::from_millis(50));
        assert!(reported.try_recv().is_err(), "retirement did not end the waits");
        drop(holder.split(Resource::Outcomes, Need::count(1)).unwrap());
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("settling", "reserved 1".to_owned()));
        let began = Instant::now();
        let retired = engine.join_by(began + Duration::from_millis(600));
        assert!(retired.settled(), "{retired:?}");
        assert!(began.elapsed() < Duration::from_millis(900), "{:?}", began.elapsed());
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("later", "Retired".to_owned()));
        assert_eq!(state(&engine, later), JobState::Cancelled);
        drop(holder);
    }

    /// AR-04: a body that never returns by the deadline is reported unfinished,
    /// with what it may still have under way, and never taken for stopped:
    /// `join_by` returns at the deadline without joining its worker. The
    /// deadline set when retirement began is not renewed by polls, a later
    /// longer shutdown or a later join.
    #[test]
    fn a_body_still_running_at_the_deadline_is_reported_never_assumed_stopped() {
        let engine = engine(1, 16);
        let (release, released) = mpsc::channel::<()>();
        let (started_tx, started) = mpsc::channel();
        let stuck = engine
            .submit(
                1,
                "p",
                work(move |execution| {
                    let _owned = execution.own("g", "op").unwrap();
                    let issue = execution.issue(issue_scope("op")).unwrap();
                    started_tx.send(()).unwrap();
                    // A non-interruptible call: it ignores the stop.
                    let _ = released.recv_timeout(WAIT);
                    drop(issue);
                    Ok(())
                }),
            )
            .unwrap()
            .id;
        started.recv_timeout(WAIT).unwrap();
        let began = Instant::now();
        let summary = engine.shutdown_within(Duration::from_millis(400));
        assert_eq!((summary.issuing, summary.stopping), (1, 1));
        let deadline = engine.retirement_deadline().unwrap();
        for _ in 0..10 {
            let _ = engine.summary();
            let _ = engine.status(stuck);
        }
        engine.shutdown_within(Duration::from_secs(60));
        let retired = engine.join_by(Instant::now() + Duration::from_secs(60));
        assert_eq!(engine.retirement_deadline(), Some(deadline));
        let elapsed = began.elapsed();
        assert!(elapsed >= Duration::from_millis(350) && elapsed < Duration::from_millis(900), "{elapsed:?}");
        assert!(!retired.workers_joined && !retired.settled() && !retired.complete());
        assert_eq!(
            retired.unfinished,
            [Unfinished {
                id: stuck,
                kind: "test",
                project: "p".to_owned(),
                issuing: 1,
                write: None,
                operations: vec!["op".to_owned()],
            }]
        );
        assert_eq!(state(&engine, stuck), JobState::Running);
        // Once it returns, a later join finds everything ended.
        release.send(()).unwrap();
        wait_for_state(&engine, stuck, JobState::Cancelled);
        eventually("its worker ended", || engine.workers().0 == 0);
        let later = engine.join_by(Instant::now() + WAIT);
        assert!(later.settled() && later.complete(), "{later:?}");
        assert!(engine.owned_operations("g").is_empty());
    }

    /// AR-04: the transition that begins retirement closes physical issue
    /// atomically: a permit taken before it stays counted until dropped,
    /// and none is granted after it.
    #[test]
    fn retirement_closes_physical_issue_in_its_own_transition() {
        let engine = engine(2, 16);
        let (step_tx, step) = mpsc::channel::<()>();
        let (seen_tx, seen) = mpsc::channel();
        let id = engine
            .submit(
                1,
                "p",
                work(move |execution| {
                    let _owned = execution.own("g", "op").unwrap();
                    let first = execution.issue(issue_scope("op"));
                    seen_tx.send(first.is_ok()).unwrap();
                    let _ = step.recv_timeout(WAIT);
                    seen_tx.send(execution.issue(issue_scope("op")).is_ok()).unwrap();
                    drop(first);
                    Ok(())
                }),
            )
            .unwrap()
            .id;
        assert!(seen.recv_timeout(WAIT).unwrap(), "issue is open before retirement");
        assert_eq!(engine.shutdown_within(Duration::from_secs(30)).issuing, 1);
        step_tx.send(()).unwrap();
        assert!(!seen.recv_timeout(WAIT).unwrap(), "no issue after the transition");
        wait_for_state(&engine, id, JobState::Cancelled);
        assert_eq!(engine.summary().issuing, 0);
        assert!(engine.join().complete());
    }

    /// The call `count` items from item 0 of operation `operation` of
    /// generation `g`.
    fn issue_scope(operation: &str) -> IssueScope {
        IssueScope {
            generation: "g".to_owned(),
            operation: operation.to_owned(),
            first: 0,
            count: 1,
            action: IssueAction::Effect,
        }
    }

    /// WP3B-R1 F3: a permit authorizes exactly one admitted call of an
    /// operation its job owns, and only for that job's ownership: not an
    /// operation it does not own, an empty call, another call of the same
    /// operation or the same call of another job.
    #[test]
    fn an_issue_permit_authorizes_exactly_one_call_of_an_owned_operation() {
        let engine = engine(2, 16);
        let (tx, rx) = mpsc::channel();
        let (other_tx, other_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        engine
            .submit(
                1,
                "p",
                work(move |execution| {
                    let authority = execution.own("g", "other").unwrap().into_authority();
                    other_tx.send(authority).unwrap();
                    let _ = done_rx.recv_timeout(WAIT);
                    Ok(())
                }),
            )
            .unwrap();
        let foreign = other_rx.recv_timeout(WAIT).unwrap();
        engine
            .submit(
                2,
                "q",
                work(move |execution| {
                    let unowned = execution.issue(issue_scope("op")).err();
                    let authority = execution.own("g", "op").unwrap().into_authority();
                    let empty = execution.issue(IssueScope { count: 0, ..issue_scope("op") }).err();
                    let elsewhere = execution.issue(issue_scope("other")).err();
                    let issue = execution.issue(issue_scope("op")).unwrap();
                    let exact = issue.authorizes(&authority, &issue_scope("op"));
                    let later = issue.authorizes(&authority, &IssueScope { first: 1, ..issue_scope("op") });
                    let other_job = issue.authorizes(&foreign, &issue_scope("op"));
                    tx.send((unowned, empty, elsewhere, exact, later, other_job)).unwrap();
                    Ok(())
                }),
            )
            .unwrap();
        let refused = Some(IssueRefused::NotOwned);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), (refused, refused, refused, true, false, false));
        done_tx.send(()).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
    }

    /// E2D-B2 R3: a cleanup permit authorizes exactly one action on exactly
    /// its target with exactly its evidence. A permit granted for the
    /// operation's planned effect on an item authorizes no cleanup action on
    /// it, and a cleanup permit neither another action, another target, other
    /// evidence nor an effect. An item action names one item; the directory
    /// action none.
    #[test]
    fn a_cleanup_permit_authorizes_only_its_exact_action_target_and_evidence() {
        let engine = engine(1, 16);
        let (tx, rx) = mpsc::channel();
        let cleanup = |action: CleanupAction, count: usize, target: &str, evidence: &str| IssueScope {
            count,
            action: IssueAction::Cleanup {
                action,
                target: target.to_owned(),
                evidence: evidence.to_owned(),
            },
            ..issue_scope("op")
        };
        engine
            .submit(
                1,
                "p",
                work(move |execution| {
                    let authority = execution.own("g", "op").unwrap().into_authority();
                    let dispose = cleanup(CleanupAction::Dispose, 1, "a.7z", "slot-1/file/file");
                    let effect = execution.issue(issue_scope("op")).unwrap();
                    let effect_as_cleanup = effect.authorizes(&authority, &dispose);
                    drop(effect);
                    let issue = execution.issue(dispose.clone()).unwrap();
                    let exact = issue.authorizes(&authority, &dispose);
                    let as_effect = issue.authorizes(&authority, &issue_scope("op"));
                    let restore = issue.authorizes(&authority, &cleanup(CleanupAction::Restore, 1, "a.7z", "slot-1/file/file"));
                    let target = issue.authorizes(&authority, &cleanup(CleanupAction::Dispose, 1, "b.7z", "slot-1/file/file"));
                    let evidence = issue.authorizes(&authority, &cleanup(CleanupAction::Dispose, 1, "a.7z", "slot-2/file/file"));
                    drop(issue);
                    let two = execution.issue(cleanup(CleanupAction::Dispose, 2, "a.7z", "slot-1/file/file")).err();
                    let directory_item = execution.issue(cleanup(CleanupAction::RemoveDirectory, 1, "op-x", "op-x")).err();
                    let directory = execution.issue(cleanup(CleanupAction::RemoveDirectory, 0, "op-x", "op-x")).is_ok();
                    tx.send((effect_as_cleanup, exact, as_effect, restore, target, evidence, two, directory_item, directory))
                        .unwrap();
                    Ok(())
                }),
            )
            .unwrap();
        let refused = Some(IssueRefused::NotOwned);
        assert_eq!(
            rx.recv_timeout(WAIT).unwrap(),
            (false, true, false, false, false, false, refused, refused, true)
        );
        assert!(engine.wait_settled(WAIT).settled());
    }

    /// AP-01 (WP1-R1 O1): a gated continuation job waits for its
    /// specification in its record, holding neither its project's grant nor a
    /// worker, and its first step receives the specification; a stop at the
    /// gate settles it as cancelled without any step.
    #[test]
    fn a_gated_continuation_waits_for_its_specification_without_a_worker() {
        let engine = engine(1, 16);
        let (steps_tx, steps) = mpsc::channel();
        let work = stepped(move |_, completion| {
            steps_tx.send(format!("{completion:?}")).unwrap();
            Ok(None)
        });
        let id = engine.submit_gated(1, "p", work).unwrap().id;
        let token = waiting_token(&engine, id);
        assert_eq!(engine.workers(), (1, 1, 1));
        // The only worker is free: another project's job runs meanwhile, and
        // so does the project's own next one, as nothing of it is held.
        for (submission, project) in [(2, "q"), (3, "p")] {
            let (other, other_gate) = gated();
            let other = engine.submit(submission, project, other).unwrap().id;
            other_gate.wait_started();
            assert_eq!(engine.authority(id), Some((false, None)));
            other_gate.finish(Ok(()));
            wait_for_state(&engine, other, JobState::Succeeded);
        }
        assert!(steps.try_recv().is_err(), "no step before authorization");
        let declared = Declared { bytes: 5, paths: 1 };
        engine.proceed(id, &token, Some(declared), 0, b"hello", true).unwrap();
        let step = steps.recv_timeout(WAIT).unwrap();
        assert!(step.starts_with("Authorized(") && step.contains("[104, 101, 108, 108, 111]"), "{step}");
        wait_for_state(&engine, id, JobState::Succeeded);

        let (never_tx, never) = mpsc::channel::<()>();
        let stopped = engine
            .submit_gated(
                4,
                "r",
                stepped(move |_, _| {
                    never_tx.send(()).unwrap();
                    Ok(None)
                }),
            )
            .unwrap()
            .id;
        waiting_token(&engine, stopped);
        engine.cancel(stopped).unwrap();
        wait_for_state(&engine, stopped, JobState::Cancelled);
        assert!(never.try_recv().is_err());
        assert_eq!(engine.continuations(), (0, 0, 0, 0));
        assert_eq!(engine.resources().in_use(Resource::Continuations), Need::default());
        assert!(engine.join().settled());
    }

    fn work_ok() -> Work {
        work(|_| Ok(()))
    }

    /// Old and new execution share the execution slots: a parked synchronous
    /// body and a continuation waiting at its gate or for capacity each hold
    /// no slot, so the one slot still serves a further job, and every unit
    /// and ownership is reclaimed.
    #[test]
    fn parked_bodies_and_waiting_continuations_share_the_slots() {
        let engine = engine(1, 16);
        let holder = engine
            .resources()
            .reserve(Class::Protected, &[(Resource::Outcomes, all_outcomes())])
            .unwrap();
        let (reported_tx, reported) = mpsc::channel();
        engine
            .submit(1, "c", awaiting_outcomes(1, Class::Ordinary, reported_tx, "waiting"))
            .unwrap();
        eventually("the continuation waits", || engine.continuations().0 == 1);
        let gated_id = engine.submit_gated(2, "g", stepped(|_, _| Ok(None))).unwrap().id;
        let token = waiting_token(&engine, gated_id);
        let available = Arc::new(AtomicBool::new(false));
        let attempts = Arc::new(AtomicUsize::new(0));
        let (settled_tx, settled) = mpsc::channel();
        let parked = engine
            .submit(3, "s", settling("op-s", &available, &attempts, settled_tx))
            .unwrap()
            .id;
        eventually("the body parked", || engine.parking().0 == 1);
        let (free, free_gate) = gated();
        let free = engine.submit(4, "f", free).unwrap().id;
        free_gate.wait_started();
        free_gate.finish(Ok(()));
        wait_for_state(&engine, free, JobState::Succeeded);
        available.store(true, Ordering::SeqCst);
        assert_eq!(settled.recv_timeout(WAIT).unwrap(), Some("op-s"));
        wait_for_state(&engine, parked, JobState::Succeeded);
        assert!(engine.owned_operations("g").is_empty());
        engine.proceed(gated_id, &token, None, 0, &[], true).unwrap();
        wait_for_state(&engine, gated_id, JobState::Succeeded);
        drop(holder);
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("waiting", "reserved 1".to_owned()));
        assert!(engine.join().settled());
        assert_eq!(engine.continuations(), (0, 0, 0, 0));
        assert_eq!(engine.resources().in_use(Resource::Continuations), Need::default());
        assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
    }

    /// WP1-R1 F5: a failure of the write owner's thread outside an attempt,
    /// with a request it holds, stops the process instead of leaving the
    /// request waiting.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_failure_of_the_write_owner_outside_an_attempt_stops_the_process() {
        let (_, stderr) = run_fail_stop_scenario("writer-failure");
        assert!(
            stderr.contains(
                "job engine failed: the database write owner failed outside a write attempt; aborting"
            ),
            "{stderr}"
        );
    }

    fn specifications(engine: &Engine) -> Need {
        engine.resources().in_use(Resource::Specifications)
    }

    /// A gated continuation that reports what its specification holds of the
    /// specification capacity when its first step receives it, then drops it.
    fn reporting_gate(reported: Sender<(u64, Option<Need>)>, name: u64) -> Work {
        stepped(move |_, completion| match completion {
            Completion::Authorized(specification) => {
                let held = specification
                    .reservation
                    .as_ref()
                    .map(|reservation| reservation.holds(Resource::Specifications));
                reported.send((name, held)).unwrap();
                Ok(None)
            }
            other => Err(format!("unexpected {other:?}")),
        })
    }

    /// A gated continuation is selected only with the storage of
    /// the largest specification it may declare, so its client's pages are
    /// never refused for capacity; the storage is reduced to the declared
    /// size at the declaration and handed to the first step with the
    /// specification. Once the capacity is taken, a further gated
    /// continuation is skipped, never waited behind, while other work runs;
    /// a stop at the gate and the first step's release give it back.
    #[test]
    fn a_gated_continuation_is_selected_with_its_specification_storage() {
        let engine = engine(2, 16);
        let maximal = limits(2, 16).specification_bytes as u64;
        let shares = resources::RETAINED_SPECIFICATIONS as usize;
        let (reported_tx, reported) = mpsc::channel();
        let mut ids = Vec::new();
        for n in 0..=shares {
            let id = engine
                .submit_gated(n as u64 + 1, &format!("p{n}"), reporting_gate(reported_tx.clone(), n as u64))
                .unwrap()
                .id;
            ids.push(id);
        }
        let tokens: Vec<String> = ids[..shares].iter().map(|id| waiting_token(&engine, *id)).collect();
        assert_eq!(specifications(&engine), Need::new(shares, shares as u64 * maximal));
        // Every share is taken: the last is skipped, holding nothing, and an
        // unrelated job runs past it.
        let last = ids[shares];
        let (plain, plain_gate) = gated();
        let plain = engine.submit(100, "plain", plain).unwrap().id;
        plain_gate.wait_started();
        plain_gate.finish(Ok(()));
        wait_for_state(&engine, plain, JobState::Succeeded);
        assert_eq!(state(&engine, last), JobState::Queued);
        assert_eq!(engine.status(last).unwrap().gate, None);

        // The first declares 10 bytes: its storage is reduced at once. The
        // capacity freed is still less than a maximal specification.
        let declared = Declared { bytes: 10, paths: 1 };
        engine
            .proceed(ids[0], &tokens[0], Some(declared), 0, b"01234", false)
            .unwrap();
        assert_eq!(
            specifications(&engine),
            Need::new(shares, (shares as u64 - 1) * maximal + 10)
        );
        assert_eq!(state(&engine, last), JobState::Queued);
        // The second declares an empty specification: now a maximal one fits,
        // and the skipped job is selected with its own storage.
        engine
            .proceed(ids[1], &tokens[1], Some(Declared { bytes: 0, paths: 0 }), 0, b"", false)
            .unwrap();
        let last_token = waiting_token(&engine, last);
        assert_eq!(
            specifications(&engine),
            Need::new(shares + 1, (shares as u64 - 1) * maximal + 10)
        );

        // The first step receives exactly the declared storage with the
        // specification, and releases it with it.
        engine
            .proceed(ids[0], &tokens[0], None, 5, b"56789", true)
            .unwrap();
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), (0, Some(Need::new(1, 10))));
        wait_for_state(&engine, ids[0], JobState::Succeeded);
        assert_eq!(
            specifications(&engine),
            Need::new(shares, (shares as u64 - 1) * maximal)
        );
        // A stop at the gate gives the storage back without any step.
        engine.cancel(ids[2]).unwrap();
        wait_for_state(&engine, ids[2], JobState::Cancelled);
        assert_eq!(
            specifications(&engine),
            Need::new(shares - 1, (shares as u64 - 2) * maximal)
        );
        engine.proceed(ids[1], &tokens[1], None, 0, b"", true).unwrap();
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), (1, Some(Need::new(1, 0))));
        engine.proceed(last, &last_token, Some(Declared { bytes: 3, paths: 1 }), 0, b"abc", true).unwrap();
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), (shares as u64, Some(Need::new(1, 3))));
        for (id, token) in ids[3..shares].iter().zip(&tokens[3..]) {
            engine.proceed(*id, token, Some(Declared { bytes: 1, paths: 1 }), 0, b"x", true).unwrap();
        }
        for _ in 3..shares {
            assert!(reported.recv_timeout(WAIT).is_ok());
        }
        assert!(engine.join().settled());
        assert_eq!(specifications(&engine), Need::default());
    }

    /// A continuation that waits for `needs` of `class`, reports its grant
    /// and holds it until `release` ends, then ends.
    fn holding(
        needs: Vec<(Resource, Need)>,
        class: Class,
        reported: Sender<&'static str>,
        name: &'static str,
        release: Receiver<()>,
    ) -> Work {
        let mut needs = Some(needs);
        stepped(move |_, completion| match completion {
            Completion::Started => Ok(Some(Wait::Reserve {
                class,
                needs: needs.take().unwrap_or_default(),
            })),
            Completion::Reserved(reservation) => {
                reported.send(name).unwrap();
                let _ = release.recv_timeout(WAIT);
                drop(reservation);
                Ok(None)
            }
            other => Err(format!("unexpected {other:?}")),
        })
    }

    /// A waiter for several resources that lacks only one: a later request
    /// that takes only a surplus of the resource it does not lack goes on
    /// without aging it; the first that takes what it needs of that resource
    /// is served past it once and ages it. From then on it keeps its whole
    /// need, in the resource it lacks and in the one it does not, as if
    /// reserved, but no more: a later request beside that need goes on, one
    /// that would take part of it waits, and when capacity returns the older
    /// waiter is served first.
    #[test]
    fn a_multi_resource_waiter_is_bypassed_once_then_keeps_only_its_own_need() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let ledger = engine.resources();
        let holder = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(8))])
            .unwrap();
        let (reported_tx, reported) = mpsc::channel();
        let submit = |submission: u64, needs: Vec<(Resource, Need)>, name: &'static str| {
            let (release, release_rx) = mpsc::channel::<()>();
            let id = engine
                .submit(submission, name, holding(needs, Class::Ordinary, reported_tx.clone(), name, release_rx))
                .unwrap()
                .id;
            (id, release)
        };
        let database = |count| vec![(Resource::DatabaseRequests, Need::count(count))];
        // Lacks outcomes (2 free), not its database request (8 free).
        let (older, release_older) = submit(
            1,
            vec![
                (Resource::DatabaseRequests, Need::count(1)),
                (Resource::Outcomes, Need::count(5)),
            ],
            "older",
        );
        eventually("the older need waits", || engine.continuations().0 == 1);
        // Five of the eight database requests leave three beside its one:
        // a surplus, no bypass.
        let (_, release_beside) = submit(2, database(5), "beside");
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "beside");
        // Three more would leave none for it: served past it once.
        let (_, release_taking) = submit(3, database(3), "taking");
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "taking");
        assert_eq!(ledger.in_use(Resource::DatabaseRequests), Need::count(8));
        drop(release_beside);
        eventually("five database requests are free", || ledger.in_use(Resource::DatabaseRequests) == Need::count(3));
        // Now it keeps its whole need: five would take its one, and waits;
        // four leave it, and goes on.
        let (_, release_again) = submit(4, database(5), "again");
        eventually("the later database need waits", || engine.continuations().0 == 2);
        let (_, release_fits) = submit(5, database(4), "fits");
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "fits");
        // The outcomes it lacks are kept for it too.
        let (_, release_outcome) = submit(6, vec![(Resource::Outcomes, Need::count(1))], "outcome");
        eventually("three needs wait", || engine.continuations().0 == 3);
        thread::sleep(Duration::from_millis(30));
        assert!(reported.try_recv().is_err());
        assert_eq!(ledger.in_use(Resource::DatabaseRequests), Need::count(7));
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::count(8), "nothing is held for a waiter");
        drop(holder);
        let mut served = [reported.recv_timeout(WAIT).unwrap(), reported.recv_timeout(WAIT).unwrap()];
        served.sort_unstable();
        assert_eq!(served, ["older", "outcome"]);
        thread::sleep(Duration::from_millis(30));
        assert!(reported.try_recv().is_err(), "the later database need would take the older's");
        // Holders of database requests end: the waiting one fits.
        drop((release_taking, release_fits));
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "again");
        drop((release_older, release_again, release_outcome));
        wait_for_state(&engine, older, JobState::Succeeded);
        assert!(engine.join().settled());
        assert!(reported.try_recv().is_err(), "every wait ended exactly once");
        assert_eq!(ledger.in_use(Resource::DatabaseRequests), Need::default());
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
    }

    /// The one codec capacity: a synchronous body's grant and a
    /// continuation's unit are drawn from it alike, never more than its
    /// slots at once. A continuation waiting for a unit holds no worker, so
    /// unrelated work runs meanwhile; a body that asks later waits behind it
    /// and is served after it, oldest first, whichever mechanism asks.
    #[test]
    fn bodies_and_continuations_share_the_one_codec_capacity_oldest_first() {
        let engine = Arc::new(engine(2, 16));
        let codecs = || engine.resources().in_use(Resource::Codecs).count;
        let (events_tx, events) = mpsc::channel::<String>();
        let (release_a, release_a_rx) = mpsc::channel::<()>();
        let events_a = events_tx.clone();
        let a = engine
            .submit(
                1,
                "a",
                work(move |execution| {
                    let grant = execution.codec_grant().ok_or("stopped")?;
                    events_a.send("a granted".to_owned()).unwrap();
                    let _ = release_a_rx.recv_timeout(WAIT);
                    drop(grant);
                    Ok(())
                }),
            )
            .unwrap()
            .id;
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "a granted");
        assert_eq!(engine.summary().codec, 1);
        let (release_b, release_b_rx) = mpsc::channel();
        let (granted_tx, granted) = mpsc::channel();
        let b = engine
            .submit(
                2,
                "b",
                holding(vec![(Resource::Codecs, Need::count(1))], Class::Ordinary, granted_tx, "b granted", release_b_rx),
            )
            .unwrap()
            .id;
        eventually("the continuation waits for a unit", || engine.continuations() == (1, 0, 1, 1));
        // It holds no worker: the second worker serves an unrelated job.
        let (plain, plain_gate) = gated();
        let plain = engine.submit(3, "c", plain).unwrap().id;
        plain_gate.wait_started();
        plain_gate.finish(Ok(()));
        wait_for_state(&engine, plain, JobState::Succeeded);
        // A body asking later waits behind the continuation.
        let events_d = events_tx.clone();
        let d = engine
            .submit(
                4,
                "d",
                work(move |execution| {
                    let grant = execution.codec_grant().ok_or("stopped")?;
                    events_d.send("d granted".to_owned()).unwrap();
                    drop(grant);
                    Ok(())
                }),
            )
            .unwrap()
            .id;
        eventually("both wait", || engine.continuations().0 == 2);
        assert_eq!(codecs(), 1);
        drop(release_a);
        wait_for_state(&engine, a, JobState::Succeeded);
        assert_eq!(granted.recv_timeout(WAIT).unwrap(), "b granted");
        assert_eq!(codecs(), 1);
        assert!(events.try_recv().is_err(), "the later body was served first");
        drop(release_b);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "d granted");
        wait_for_state(&engine, b, JobState::Succeeded);
        wait_for_state(&engine, d, JobState::Succeeded);
        assert_eq!(codecs(), 0);
        assert_eq!(engine.summary().codec, 0);
        assert!(engine.join().settled());
    }

    /// A body that makes the immediate ordinary reservation `needs`
    /// (`Execution::reserve`), reports whether it was made and, if it was,
    /// holds it until `release` ends.
    fn reserving_body(needs: Vec<(Resource, Need)>, reported: Sender<bool>, release: Receiver<()>) -> Work {
        work(move |execution| {
            let reservation = execution.reserve(Class::Ordinary, &needs);
            reported.send(reservation.is_ok()).unwrap();
            if reservation.is_ok() {
                let _ = release.recv_timeout(WAIT);
            }
            drop(reservation);
            Ok(())
        })
    }

    /// EA-09: one reservation served past two waiting needs ages both;
    /// each then keeps its need from later requests, the younger behind the
    /// older, and neither is kept from its own need: the older is served as
    /// soon as exactly its need is free, the younger after it.
    #[test]
    fn aged_waiters_are_served_oldest_first_and_never_held_back_by_their_own_need() {
        let engine = engine_with(4, 16, capacities(8, 10, 0));
        let ledger = engine.resources();
        let mut holder = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(8))])
            .unwrap();
        let (reported_tx, reported) = mpsc::channel();
        let (release_first, first_rx) = mpsc::channel::<()>();
        let (release_second, second_rx) = mpsc::channel::<()>();
        let outcomes = |count| vec![(Resource::Outcomes, Need::count(count))];
        engine
            .submit(1, "first", holding(outcomes(6), Class::Ordinary, reported_tx.clone(), "first", first_rx))
            .unwrap();
        eventually("the first waits", || engine.continuations().0 == 1);
        engine
            .submit(2, "second", holding(outcomes(3), Class::Ordinary, reported_tx.clone(), "second", second_rx))
            .unwrap();
        eventually("both wait", || engine.continuations().0 == 2);
        // The two free units are taken past both by an immediate request.
        let (made_tx, made) = mpsc::channel();
        let (release_bypass, bypass_rx) = mpsc::channel::<()>();
        engine
            .submit(3, "bypass", reserving_body(outcomes(2), made_tx.clone(), bypass_rx))
            .unwrap();
        assert!(made.recv_timeout(WAIT).unwrap());
        // Four return: the second would fit, but the first is kept ahead of
        // it, and both are kept from a later request.
        drop(holder.split(Resource::Outcomes, Need::count(4)).unwrap());
        let (_release_probe, probe_rx) = mpsc::channel::<()>();
        engine
            .submit(4, "probe", reserving_body(outcomes(1), made_tx.clone(), probe_rx))
            .unwrap();
        assert!(!made.recv_timeout(WAIT).unwrap(), "a later need is kept from both");
        thread::sleep(Duration::from_millis(30));
        assert!(reported.try_recv().is_err(), "the younger waits behind the older");
        // Two more return: exactly the first's need is free.
        drop(release_bypass);
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "first");
        thread::sleep(Duration::from_millis(30));
        assert!(reported.try_recv().is_err());
        drop(release_first);
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "second");
        drop((release_second, holder));
        assert!(engine.join().settled());
        assert!(reported.try_recv().is_err(), "every wait ended exactly once");
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
    }

    /// EA-09 safeguard: work under way that holds part of what an aged
    /// waiter needs completes and releases it while the waiter's need is
    /// kept: its codec unit (a resource the waiter does not ask for), a
    /// synchronous body's codec grant and its protected completion capacity
    /// (of the resource the waiter does ask for) are served though an
    /// ordinary request for that capacity is not, and the waiter is served
    /// once the holders have released.
    #[test]
    fn an_aged_waiter_never_holds_up_the_completion_of_work_holding_what_it_needs() {
        let engine = engine_with(4, 16, capacities(8, 10, 2));
        let ledger = Arc::clone(engine.resources());
        let (events_tx, events) = mpsc::channel::<String>();
        let (go_tx, go) = mpsc::channel::<()>();
        let mut settlement = None;
        let holder = engine
            .submit(
                1,
                "holder",
                stepped(move |_, completion| match completion {
                    Completion::Started => Ok(Some(Wait::Reserve {
                        class: Class::Ordinary,
                        needs: vec![(Resource::Outcomes, Need::count(6))],
                    })),
                    Completion::Reserved(reservation) if settlement.is_none() => {
                        settlement = Some(reservation);
                        events_tx.send("settlement".to_owned()).unwrap();
                        go.recv_timeout(WAIT).map_err(|error| error.to_string())?;
                        Ok(Some(Wait::Reserve {
                            class: Class::Ordinary,
                            needs: vec![(Resource::Codecs, Need::count(1))],
                        }))
                    }
                    Completion::Reserved(unit) if unit.holds(Resource::Codecs).count == 1 => {
                        events_tx.send("codec".to_owned()).unwrap();
                        drop(unit);
                        Ok(Some(Wait::Reserve {
                            class: Class::Protected,
                            needs: vec![(Resource::Outcomes, Need::count(2))],
                        }))
                    }
                    Completion::Reserved(completion) => {
                        events_tx
                            .send(format!("completed {}", completion.holds(Resource::Outcomes).count))
                            .unwrap();
                        drop((completion, settlement.take()));
                        Ok(None)
                    }
                    other => Err(format!("unexpected {other:?}")),
                }),
            )
            .unwrap()
            .id;
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "settlement");
        // Two ordinary outcomes are free; the waiter needs eight.
        let (waiter_tx, waiter) = mpsc::channel();
        engine
            .submit(2, "waiter", awaiting_outcomes(8, Class::Ordinary, waiter_tx, "waiter"))
            .unwrap();
        eventually("the waiter waits", || engine.continuations().0 == 1);
        let outcome = || vec![(Resource::Outcomes, Need::count(1))];
        let (made_tx, made) = mpsc::channel();
        let (release_bypass, bypass_rx) = mpsc::channel::<()>();
        engine
            .submit(3, "bypass", reserving_body(outcome(), made_tx.clone(), bypass_rx))
            .unwrap();
        assert!(made.recv_timeout(WAIT).unwrap(), "served past the waiter once");
        let (_release_probe, probe_rx) = mpsc::channel::<()>();
        engine
            .submit(4, "probe", reserving_body(outcome(), made_tx, probe_rx))
            .unwrap();
        assert!(!made.recv_timeout(WAIT).unwrap(), "the aged waiter's need is kept");
        // A synchronous body's codec grant is served meanwhile.
        let (codec_tx, codec) = mpsc::channel();
        engine
            .submit(
                5,
                "codec body",
                work(move |execution| {
                    let grant = execution.codec_grant().ok_or("stopped")?;
                    codec_tx.send(()).unwrap();
                    drop(grant);
                    Ok(())
                }),
            )
            .unwrap();
        codec.recv_timeout(WAIT).unwrap();
        // The holder goes on: its codec unit, then its protected completion
        // of the outcomes the waiter needs, then its release of all of it.
        go_tx.send(()).unwrap();
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "codec");
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "completed 2");
        wait_for_state(&engine, holder, JobState::Succeeded);
        thread::sleep(Duration::from_millis(30));
        assert!(waiter.try_recv().is_err(), "the bypassing unit is still held");
        drop(release_bypass);
        assert_eq!(waiter.recv_timeout(WAIT).unwrap(), ("waiter", "reserved 8".to_owned()));
        assert!(engine.join().settled());
        for resource in [Resource::Outcomes, Resource::Codecs, Resource::Continuations] {
            assert_eq!(ledger.in_use(resource), Need::default(), "{resource:?}");
        }
    }

    /// EA-09 on the codec route: a synchronous body's immediate codec grant
    /// is served past an older waiter that needs a codec unit and other
    /// capacity, once; a later body's codec wait is then served only after
    /// that waiter, though a unit is free while the waiter still lacks its
    /// other capacity.
    #[test]
    fn a_codec_grant_is_served_past_a_waiter_once_then_waits_behind_it() {
        let engine = engine_with(4, 16, capacities(8, 10, 0));
        let ledger = Arc::clone(engine.resources());
        let holder = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(8))])
            .unwrap();
        let (events_tx, events) = mpsc::channel::<String>();
        let (release_waiter, waiter_rx) = mpsc::channel::<()>();
        let (waiter_tx, waiter) = mpsc::channel();
        engine
            .submit(
                1,
                "waiter",
                holding(
                    vec![(Resource::Codecs, Need::count(1)), (Resource::Outcomes, Need::count(5))],
                    Class::Ordinary,
                    waiter_tx,
                    "waiter",
                    waiter_rx,
                ),
            )
            .unwrap();
        eventually("the waiter waits", || engine.continuations().0 == 1);
        let body = |name: &'static str, release: Option<Receiver<()>>| {
            let events = events_tx.clone();
            work(move |execution| {
                let grant = execution.codec_grant().ok_or("stopped")?;
                events.send(format!("{name} granted")).unwrap();
                if let Some(release) = release {
                    let _ = release.recv_timeout(WAIT);
                }
                drop(grant);
                Ok(())
            })
        };
        let (release_first, first_rx) = mpsc::channel::<()>();
        engine.submit(2, "first", body("first", Some(first_rx))).unwrap();
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "first granted");
        engine.submit(3, "second", body("second", None)).unwrap();
        eventually("the second body waits", || engine.continuations().0 == 2);
        drop(release_first);
        eventually("the unit is free", || ledger.in_use(Resource::Codecs) == Need::default());
        thread::sleep(Duration::from_millis(60));
        assert!(events.try_recv().is_err(), "the free unit is kept for the waiter");
        drop(holder);
        assert_eq!(waiter.recv_timeout(WAIT).unwrap(), "waiter");
        assert!(events.try_recv().is_err());
        drop(release_waiter);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "second granted");
        assert!(engine.join().settled());
        assert_eq!(ledger.in_use(Resource::Codecs), Need::default());
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
    }

    /// EA-09, per quantity: a waiter for one resource named twice (summed)
    /// and another it lacks is aged only by a reservation that takes some
    /// count or byte quantity it needs beyond the surplus: not by one that
    /// fails, is unreservable or takes another resource, nor by one that
    /// takes only a surplus. Once aged, a later request may still take a
    /// surplus of the count while the bytes are kept, and nothing is held
    /// for the waiter until its whole need is reserved at once.
    #[test]
    fn only_a_reservation_taking_what_a_waiter_needs_ages_it() {
        use resources::Capacity;
        let engine = engine_with(
            4,
            16,
            Capacities::new([
                (Resource::Continuations, Capacity::counted(8, 0)),
                (Resource::DatabaseRequests, Capacity::counted(2, 0)),
                (
                    Resource::Outcomes,
                    Capacity {
                        total: Need::new(10, 1000),
                        protected: Need::default(),
                    },
                ),
                (
                    Resource::Specifications,
                    Capacity {
                        total: Need::new(8, 1 << 40),
                        protected: Need::default(),
                    },
                ),
                (Resource::Codecs, Capacity::counted(1, 0)),
            ]),
        );
        let ledger = Arc::clone(engine.resources());
        let requests = ledger
            .reserve(Class::Ordinary, &[(Resource::DatabaseRequests, Need::count(2))])
            .unwrap();
        let (granted_tx, granted) = mpsc::channel();
        let (release_waiter, waiter_rx) = mpsc::channel::<()>();
        engine
            .submit(
                1,
                "waiter",
                stepped(move |_, completion| match completion {
                    Completion::Started => {
                        Ok(Some(Wait::Reserve {
                            class: Class::Ordinary,
                            needs: vec![
                                (Resource::Outcomes, Need::new(3, 300)),
                                (Resource::DatabaseRequests, Need::count(1)),
                                (Resource::Outcomes, Need::new(2, 200)),
                            ],
                        }))
                    }
                    Completion::Reserved(reservation) => {
                        granted_tx
                            .send((
                                reservation.holds(Resource::Outcomes),
                                reservation.holds(Resource::DatabaseRequests),
                            ))
                            .unwrap();
                        let _ = waiter_rx.recv_timeout(WAIT);
                        drop(reservation);
                        Ok(None)
                    }
                    other => Err(format!("unexpected {other:?}")),
                }),
            )
            .unwrap();
        eventually("the waiter waits", || engine.continuations().0 == 1);
        let (results_tx, results) = mpsc::channel();
        let (release_body, body_rx) = mpsc::channel::<()>();
        let probes = ledger.clone();
        engine
            .submit(
                2,
                "probes",
                work(move |execution| {
                    let mut held = Vec::new();
                    let mut outcomes = Vec::new();
                    let probes_made: Vec<(Resource, Need)> = vec![
                        (Resource::Outcomes, Need::new(11, 0)),
                        (Resource::DatabaseRequests, Need::count(1)),
                        (Resource::Codecs, Need::count(1)),
                        (Resource::Outcomes, Need::new(3, 0)),
                        (Resource::Outcomes, Need::new(0, 400)),
                        (Resource::Outcomes, Need::new(1, 0)),
                        (Resource::Outcomes, Need::new(0, 101)),
                        (Resource::Outcomes, Need::new(1, 0)),
                        (Resource::Outcomes, Need::new(1, 0)),
                        (Resource::Outcomes, Need::new(0, 1)),
                    ];
                    for need in probes_made {
                        outcomes.push(match execution.reserve(Class::Ordinary, &[need]) {
                            Ok(reservation) => {
                                held.push(reservation);
                                "made"
                            }
                            Err(exhausted) if exhausted.never => "never",
                            Err(_) => "refused",
                        });
                    }
                    results_tx.send((outcomes, probes.in_use(Resource::Outcomes))).unwrap();
                    let _ = body_rx.recv_timeout(WAIT);
                    drop(held);
                    Ok(())
                }),
            )
            .unwrap();
        let (outcomes, in_use) = results.recv_timeout(WAIT).unwrap();
        assert_eq!(
            outcomes,
            [
                "never",   // more than the class could ever be given
                "refused", // a failed probe: no request unit free
                "made",    // another resource
                "made",    // (3, 0): leaves (7, 1000), a surplus beyond (5, 500)
                "made",    // (0, 400): leaves (7, 600), a surplus
                "made",    // (1, 0): leaves (6, 600), a surplus
                "made",    // (0, 101): still not aged, so served; leaves 499 bytes, ages it
                "made",    // (1, 0): the count's surplus (6 > 5); bytes it does not take
                "refused", // (1, 0): would leave 4 of the 5 kept
                "refused", // (0, 1): would leave 498 of the 500 kept
            ]
        );
        assert_eq!(in_use, Need::new(5, 501), "nothing was held for the waiter");
        thread::sleep(Duration::from_millis(30));
        assert!(granted.try_recv().is_err());
        drop(release_body);
        thread::sleep(Duration::from_millis(30));
        assert!(granted.try_recv().is_err(), "it still lacks a request unit");
        drop(requests);
        assert_eq!(
            granted.recv_timeout(WAIT).unwrap(),
            (Need::new(5, 500), Need::count(1)),
            "its whole summed need, at once"
        );
        drop(release_waiter);
        assert!(engine.join().settled());
        for resource in Resource::ALL {
            assert_eq!(ledger.in_use(resource), Need::default(), "{resource:?}");
        }
    }

    /// EA-09 on the selection route: selecting a queued continuation job
    /// (its started-continuation unit) is served past an older waiter for
    /// such units once and ages it; a later queued job is then left queued,
    /// though a unit is free, until the waiter has been served.
    #[test]
    fn a_selection_is_served_past_a_waiter_once_then_waits_behind_it() {
        let engine = engine_with(4, 16, capacities(4, 10, 0));
        let ledger = Arc::clone(engine.resources());
        let holder = ledger
            .reserve(Class::Ordinary, &[(Resource::Continuations, Need::count(2))])
            .unwrap();
        let (granted_tx, granted) = mpsc::channel();
        let (release_waiter, waiter_rx) = mpsc::channel::<()>();
        engine
            .submit(
                1,
                "waiter",
                holding(
                    vec![(Resource::Continuations, Need::count(2))],
                    Class::Ordinary,
                    granted_tx,
                    "waiter",
                    waiter_rx,
                ),
            )
            .unwrap();
        // It holds its own unit and waits for two of the one left.
        eventually("the waiter waits", || engine.continuations().0 == 1);
        let ended = || stepped(|_, _| Ok(None));
        let first = engine.submit(2, "first", ended()).unwrap().id;
        wait_for_state(&engine, first, JobState::Succeeded);
        let second = engine.submit(3, "second", ended()).unwrap().id;
        thread::sleep(Duration::from_millis(60));
        assert_eq!(state(&engine, second), JobState::Queued, "the free unit is kept for the waiter");
        assert_eq!(ledger.in_use(Resource::Continuations), Need::count(3));
        drop(holder);
        assert_eq!(granted.recv_timeout(WAIT).unwrap(), "waiter");
        wait_for_state(&engine, second, JobState::Succeeded);
        drop(release_waiter);
        assert!(engine.join().settled());
        assert_eq!(ledger.in_use(Resource::Continuations), Need::default());
    }

    /// EA-09: what an aged waiter keeps ends with its wait. A stop ends it
    /// once and a later need it held back is served at once, with no
    /// release; a stop racing the release that would serve it ends the wait
    /// exactly once either way, with nothing left held; retirement ends it
    /// as any ordinary wait.
    #[test]
    fn what_an_aged_waiter_keeps_ends_once_with_its_stop_or_retirement() {
        let outcome = || vec![(Resource::Outcomes, Need::count(1))];
        // Returns the engine, the holder of eight of the ten outcomes, the
        // waiter's report and the bypassing body's release.
        let aged = || {
            let engine = engine_with(4, 16, capacities(8, 10, 0));
            let holder = engine
                .resources()
                .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(8))])
                .unwrap();
            let (reported_tx, reported) = mpsc::channel();
            let waiter = engine
                .submit(1, "waiter", awaiting_outcomes(8, Class::Ordinary, reported_tx.clone(), "waiter"))
                .unwrap()
                .id;
            eventually("the waiter waits", || engine.continuations().0 == 1);
            let (made_tx, made) = mpsc::channel();
            let (release, release_rx) = mpsc::channel::<()>();
            engine.submit(2, "bypass", reserving_body(outcome(), made_tx, release_rx)).unwrap();
            assert!(made.recv_timeout(WAIT).unwrap());
            (engine, holder, waiter, reported_tx, reported, release)
        };

        let (engine, holder, waiter, reported_tx, reported, release) = aged();
        engine
            .submit(3, "small", awaiting_outcomes(1, Class::Ordinary, reported_tx, "small"))
            .unwrap();
        eventually("the small need waits behind it", || engine.continuations().0 == 2);
        engine.cancel(waiter).unwrap();
        let mut ended = [reported.recv_timeout(WAIT).unwrap(), reported.recv_timeout(WAIT).unwrap()];
        ended.sort_unstable();
        assert_eq!(
            ended,
            [("small", "reserved 1".to_owned()), ("waiter", "Stopped".to_owned())]
        );
        wait_for_state(&engine, waiter, JobState::Cancelled);
        drop((release, holder));
        assert!(engine.join().settled());
        assert!(reported.try_recv().is_err(), "each wait ended exactly once");
        assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());

        for _ in 0..10 {
            let (engine, holder, waiter, _reported_tx, reported, release) = aged();
            thread::scope(|scope| {
                scope.spawn(|| engine.cancel(waiter).unwrap());
                scope.spawn(move || drop(holder));
            });
            let (name, how) = reported.recv_timeout(WAIT).unwrap();
            assert_eq!(name, "waiter");
            assert!(how == "Stopped" || how == "reserved 8", "{how}");
            drop(release);
            assert!(engine.join().settled());
            assert!(reported.try_recv().is_err(), "the wait ended exactly once");
            assert_eq!(engine.continuations(), (0, 0, 0, 0));
            assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
        }

        let (engine, holder, _waiter, _reported_tx, reported, release) = aged();
        drop(release);
        eventually("the bypassing unit returns", || {
            engine.resources().in_use(Resource::Outcomes) == Need::count(8)
        });
        assert!(engine.join().settled());
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), ("waiter", "Retired".to_owned()));
        drop(holder);
        assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
    }

    /// R1-NBF-1: a job still holding its project's grant enters no child,
    /// since a joining parent holds none; the ownership and reservation are
    /// handed back unchanged, and the same obligation can still be entered
    /// as a protected entry, which nobody joins.
    #[test]
    fn a_job_keeping_its_project_grant_enters_no_child() {
        let engine = engine_with(2, 8, capacities(2, 4, 2));
        let (reports, reported) = mpsc::channel();
        let parent = engine
            .submit(
                1,
                "p",
                work(move |execution| {
                    let unit = [(Resource::Continuations, Need::count(1))];
                    let authority = execution.own("g", "op").map_err(|e| format!("{e:?}"))?.into_authority();
                    let protected = execution.reserve(Class::Protected, &unit).map_err(|e| e.to_string())?;
                    let refused = execution.enter_child(authority, protected, |_, _| unreachable!()).err().unwrap();
                    let covers = refused.authority.covers("g", "op");
                    let units = refused.reservation.holds(Resource::Continuations).count;
                    reports.send(format!("{:?} {covers} {units}", refused.why)).unwrap();
                    let entered = execution.enter_protected(refused.authority, refused.reservation, |_, _| {
                        Box::new(Stepped {
                            step: |_: &Execution<'_>, _: Completion| Ok(None),
                        })
                    });
                    reports.send(format!("protected {}", entered.is_ok())).unwrap();
                    Ok(())
                }),
            )
            .unwrap()
            .id;
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "Granted true 1");
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "protected true");
        assert_eq!(settled_state(&engine, parent), JobState::Succeeded);
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
    }

    /// E2D-B2-WP1 §8, §11 H, J: an obligation a running job owns, entered as
    /// a job of its own (`Execution::enter_protected`), takes the ownership
    /// and a protected started-continuation unit in one transition, and is
    /// neither queued nor given its project's grant: while it waits for
    /// capacity, a later job of the same project runs and completes. An
    /// ordinary reservation, or one without a started-continuation unit, is
    /// refused with the ownership and reservation handed back unchanged; once
    /// retirement has begun nothing enters. Everything is released after.
    #[test]
    fn a_protected_entry_holds_no_project_grant_and_refuses_what_it_cannot_take() {
        use resources::Capacity;
        let base = capacities(2, 4, 2);
        let capacities = Capacities::new(Resource::ALL.map(|resource| {
            let capacity = if resource == Resource::Continuations {
                Capacity::counted(2, 1)
            } else {
                base.get(resource)
            };
            (resource, capacity)
        }));
        let engine = engine_with(2, 8, capacities);
        // The entered job waits for four outcomes while two are held here.
        let held = engine.resources().reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(2))]).unwrap();
        let (reports, reported) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let parent = engine
            .submit(
                1,
                "p",
                work(move |execution| {
                    let unit = [(Resource::Continuations, Need::count(1))];
                    let authority = execution.own("g", "op").map_err(|e| format!("{e:?}"))?.into_authority();
                    let ordinary = execution.reserve(Class::Ordinary, &unit).map_err(|e| e.to_string())?;
                    let refused = execution.enter_protected(authority, ordinary, |_, _| unreachable!()).err().unwrap();
                    let (why, authority) = (refused.why, refused.authority);
                    let outcome = execution
                        .reserve(Class::Protected, &[(Resource::Outcomes, Need::count(1))])
                        .map_err(|e| e.to_string())?;
                    let refused = execution.enter_protected(authority, outcome, |_, _| unreachable!()).err().unwrap();
                    reports.send(format!("{why:?} {:?}", refused.why)).unwrap();
                    let authority = refused.authority;
                    let protected = execution.reserve(Class::Protected, &unit).map_err(|e| e.to_string())?;
                    let child_reports = reports.clone();
                    let entered = execution
                        .enter_protected(authority, protected, move |authority, rest| {
                            let reports = child_reports;
                            let mut held = Some(authority);
                            Box::new(Stepped {
                                step: move |_: &Execution<'_>, completion| match completion {
                                    Completion::Started => {
                                        let rest = rest.holds(Resource::Continuations).count;
                                        let covers = held.as_ref().is_some_and(|a| a.covers("g", "op"));
                                        reports.send(format!("started {covers} {rest}")).unwrap();
                                        Ok(Some(Wait::Reserve {
                                            class: Class::Protected,
                                            needs: vec![(Resource::Outcomes, Need::count(4))],
                                        }))
                                    }
                                    Completion::Reserved(_) => {
                                        drop(held.take());
                                        finished.send(()).unwrap();
                                        Ok(None)
                                    }
                                    other => Err(format!("{other:?}")),
                                },
                            })
                        })
                        .map_err(|refused| format!("{:?}", refused.why))?;
                    reports.send(format!("entered {entered}")).unwrap();
                    Ok(())
                }),
            )
            .unwrap()
            .id;
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "Unreserved Unreserved");
        // The entered job may start before its entry returns.
        let mut next = [reported.recv_timeout(WAIT).unwrap(), reported.recv_timeout(WAIT).unwrap()];
        next.sort();
        let child: u64 = next[0].strip_prefix("entered ").unwrap().parse().unwrap();
        assert_eq!(next[1], "started true 0");
        wait_for_state(&engine, parent, JobState::Succeeded);
        let snapshot = engine.status(child).unwrap();
        assert_eq!((snapshot.kind, snapshot.project.as_str(), snapshot.state), ("stepped", "p", JobState::Running));
        assert!(engine.owned_operations("g").contains("op"), "the entered job owns it");
        let sibling = engine.submit(2, "p", work(|_| Ok(()))).unwrap().id;
        wait_for_state(&engine, sibling, JobState::Succeeded);
        assert_eq!(state(&engine, child), JobState::Running, "the same project's job ran beside it");
        drop(held);
        done.recv_timeout(WAIT).unwrap();
        wait_for_state(&engine, child, JobState::Succeeded);
        for resource in [Resource::Continuations, Resource::Outcomes] {
            assert_eq!(engine.resources().in_use(resource), Need::default());
        }
        assert!(engine.owned_operations("g").is_empty());

        let (go, wait) = mpsc::channel::<()>();
        let (results, result) = mpsc::channel();
        let late = engine
            .submit(
                3,
                "p",
                work(move |execution| {
                    let authority = execution.own("g", "op").map_err(|e| format!("{e:?}"))?.into_authority();
                    let unit = execution
                        .reserve(Class::Protected, &[(Resource::Continuations, Need::count(1))])
                        .map_err(|e| e.to_string())?;
                    wait.recv_timeout(WAIT).unwrap();
                    let refused = execution.enter_protected(authority, unit, |_, _| unreachable!()).err().unwrap();
                    results.send(refused.why).unwrap();
                    Ok(())
                }),
            )
            .unwrap()
            .id;
        wait_for_state(&engine, late, JobState::Running);
        engine.shutdown_within(WAIT);
        go.send(()).unwrap();
        assert_eq!(result.recv_timeout(WAIT).unwrap(), EntryRefused::Retiring);
        assert!(engine.join().settled());
    }

    /// E2D-B2-WP1-R1, E2D-B2-WP2 §15 P: a protected entry of an ownership
    /// that is another job's is refused as foreign, the ownership and the
    /// reservation handed back unchanged: the operation stays its owner's,
    /// no job is entered, and nothing is released or transferred.
    #[test]
    fn a_protected_entry_of_another_jobs_ownership_is_refused_as_foreign() {
        let engine = engine(2, 8);
        let (handed, foreign) = mpsc::channel();
        let (finish, finished) = mpsc::channel::<()>();
        let owner = engine
            .submit(
                1,
                "p",
                work(move |execution| {
                    let authority = execution.own("g", "op").map_err(|e| format!("{e:?}"))?.into_authority();
                    handed.send(authority).unwrap();
                    let _ = finished.recv_timeout(WAIT);
                    Ok(())
                }),
            )
            .unwrap()
            .id;
        let authority = foreign.recv_timeout(WAIT).unwrap();
        let (results, result) = mpsc::channel();
        let entering = engine
            .submit(
                2,
                "q",
                work(move |execution| {
                    let unit = execution
                        .reserve(Class::Protected, &[(Resource::Continuations, Need::count(1))])
                        .map_err(|e| e.to_string())?;
                    let refused = execution.enter_protected(authority, unit, |_, _| unreachable!()).err().unwrap();
                    let kept = refused.reservation.holds(Resource::Continuations).count;
                    let covers = refused.authority.covers("g", "op");
                    results.send((refused.why, covers, kept, refused.authority)).unwrap();
                    Ok(())
                }),
            )
            .unwrap()
            .id;
        let (why, covers, kept, authority) = result.recv_timeout(WAIT).unwrap();
        assert_eq!((why, covers, kept), (EntryRefused::Foreign, true, 1));
        wait_for_state(&engine, entering, JobState::Succeeded);
        assert!(engine.owned_operations("g").contains("op"), "still its owner's");
        drop(authority);
        finish.send(()).unwrap();
        wait_for_state(&engine, owner, JobState::Succeeded);
        assert_eq!(engine.resources().in_use(Resource::Continuations), Need::default());
        assert!(engine.join().settled());
    }

    /// Counts a child's settlement when its continuation is dropped, however
    /// it ends: as the domain's delivery through storage the parent made.
    struct Settles(Arc<AtomicUsize>);

    impl Drop for Settles {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A job that enters children ([`Execution::enter_child`]) for
    /// obligations it owns, then joins them: they start at once, take a
    /// protected started-continuation unit each and nothing of the parent's,
    /// and whichever way each ends (its last step, a failure, a panic) its
    /// settlement resumes the joining parent ([`Completion::Joined`]). The
    /// parent stays running, so stays non-terminal to its submitter, until
    /// the last child settles; nothing is held afterwards.
    fn joining_parent(
        names: &'static [&'static str],
        entered: Sender<(&'static str, u64)>,
        joins: Sender<usize>,
    ) -> Work {
        let settled = Arc::new(AtomicUsize::new(0));
        stepped(move |execution, completion| match completion {
            Completion::Started => {
                for &name in names {
                    let authority = execution.own("g", name).map_err(|e| format!("{e:?}"))?.into_authority();
                    let unit = execution
                        .reserve(Class::Protected, &[(Resource::Continuations, Need::count(1))])
                        .map_err(|e| e.to_string())?;
                    let guard = Settles(Arc::clone(&settled));
                    let id = execution
                        .enter_child(authority, unit, move |authority, _| {
                            let mut held = Some(authority);
                            Box::new(Stepped {
                                step: move |_: &Execution<'_>, completion| {
                                    let _ = &guard;
                                    match (name, completion) {
                                        ("panics", Completion::Started) => panic!("the child panics"),
                                        ("fails", Completion::Started) => Err("the child fails".to_owned()),
                                        (_, Completion::Started) => Ok(Some(outcomes(4))),
                                        (_, _) => {
                                            drop(held.take());
                                            Ok(None)
                                        }
                                    }
                                },
                            })
                        })
                        .map_err(|refused| format!("{:?}", refused.why))?;
                    entered.send((name, id)).unwrap();
                }
                Ok(Some(Wait::Join))
            }
            Completion::Joined => {
                let settled = settled.load(Ordering::SeqCst);
                joins.send(settled).unwrap();
                Ok((settled < names.len()).then_some(Wait::Join))
            }
            other => Err(format!("{other:?}")),
        })
    }

    /// A parent that holds no project grant, as the check that enters its
    /// obligations as children holds none once its recovery body has handed
    /// its job over (R1-NBF-1): `work`'s continuation admitted gated as a
    /// phased job, started once authorized at its gate, never claiming.
    struct Ungranted(Box<dyn Continuation>);

    impl Continuation for Ungranted {
        fn kind(&self) -> &'static str {
            self.0.kind()
        }

        fn identity(&self) -> Identity {
            self.0.identity()
        }

        fn resume(self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
            let completion = match completion {
                Completion::Authorized(_) => Completion::Started,
                completion => completion,
            };
            match self.0.resume(execution, completion) {
                Next::Await(continuation, wait) => Next::Await(Box::new(Ungranted(continuation)), wait),
                done => done,
            }
        }

        fn phased(&self) -> bool {
            true
        }
    }

    fn submit_ungranted(engine: &Engine, submission: u64, work: Work) -> u64 {
        let Work::Continuation(continuation) = work else {
            unreachable!("a continuation");
        };
        let id = engine.submit_gated(submission, "p", Work::Continuation(Box::new(Ungranted(continuation)))).unwrap().id;
        authorize_gated(engine, id);
        id
    }

    fn join_capacities() -> Capacities {
        use resources::Capacity;
        let base = capacities(4, 4, 0);
        Capacities::new(Resource::ALL.map(|resource| {
            let capacity = if resource == Resource::Continuations {
                Capacity::counted(4, 3)
            } else {
                base.get(resource)
            };
            (resource, capacity)
        }))
    }

    /// E2D-B2-WP3-C1 REC-03, REC-02: a joining job stays running until every
    /// child it entered settles, whether a child ends, fails or panics; each
    /// settlement is delivered, and the ownerships and units are all released
    /// afterwards.
    #[test]
    fn a_joining_job_stays_running_until_every_child_settles_however_it_ends() {
        let engine = engine_with(2, 8, join_capacities());
        // The waiting child needs every outcome unit, held here until the
        // other two children have settled.
        let held = engine.resources().reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(4))]).unwrap();
        let (entered, entries) = mpsc::channel();
        let (joins, joined) = mpsc::channel();
        let parent = submit_ungranted(&engine, 1, joining_parent(&["waits", "panics", "fails"], entered, joins));
        let children: Vec<(&str, u64)> = (0..3).map(|_| entries.recv_timeout(WAIT).unwrap()).collect();
        let child = |name: &str| children.iter().find(|(n, _)| *n == name).unwrap().1;
        assert!(matches!(settled_state(&engine, child("panics")), JobState::Failed(_)));
        assert_eq!(settled_state(&engine, child("fails")), JobState::Failed("the child fails".to_owned()));
        eventually("both settlements are delivered", || {
            joined.try_iter().any(|settled| settled == 2) || state(&engine, parent) != JobState::Running
        });
        assert_eq!(state(&engine, parent), JobState::Running, "the parent outlives none of its children");
        assert_eq!(state(&engine, child("waits")), JobState::Running);
        assert!(engine.owned_operations("g").contains("waits"));

        drop(held);
        wait_for_state(&engine, child("waits"), JobState::Succeeded);
        wait_for_state(&engine, parent, JobState::Succeeded);
        assert_eq!(joined.try_iter().last(), Some(3));
        assert!(engine.owned_operations("g").is_empty());
        for resource in [Resource::Continuations, Resource::Outcomes] {
            assert_eq!(engine.resources().in_use(resource), Need::default());
        }
        assert!(engine.join().settled());
    }

    /// E2D-B2-WP3-C1 REC-03: a join never holds up retirement. A child
    /// waiting for ordinary capacity is ended by the retirement, its
    /// settlement resumes the joining parent, which ends as the stopped job
    /// it is, and the session drains.
    #[test]
    fn a_join_never_outlasts_retirement() {
        let engine = engine_with(2, 8, join_capacities());
        let held = engine.resources().reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(4))]).unwrap();
        let (entered, entries) = mpsc::channel();
        let (joins, joined) = mpsc::channel();
        let parent = submit_ungranted(&engine, 1, joining_parent(&["waits"], entered, joins));
        let (_, child) = entries.recv_timeout(WAIT).unwrap();
        wait_for_state(&engine, child, JobState::Running);
        engine.shutdown_within(WAIT);
        assert!(engine.join().settled());
        assert_eq!(joined.try_iter().last(), Some(1));
        assert_eq!(state(&engine, parent), JobState::Cancelled);
        drop(held);
    }

    /// A job that enters one child for the obligation "issuing", which it
    /// owns: the child takes the physical-issue permit of its call
    /// ([`Execution::issue`]) and keeps the call outstanding until `release`
    /// is signalled, as a call still in flight (simulated: nothing physical
    /// is done). After the entry the parent panics (`panics`) or joins.
    fn issuing_parent(panics: bool, entered: Sender<u64>, release: Receiver<()>) -> Work {
        let mut release = Some(release);
        stepped(move |execution, completion| match completion {
            Completion::Started => {
                let authority = execution.own("g", "issuing").map_err(|e| format!("{e:?}"))?.into_authority();
                let unit = execution
                    .reserve(Class::Protected, &[(Resource::Continuations, Need::count(1))])
                    .map_err(|e| e.to_string())?;
                let release = release.take().ok_or("started twice")?;
                let id = execution
                    .enter_child(authority, unit, move |authority, _| {
                        let mut held = Some(authority);
                        Box::new(Stepped {
                            step: move |execution: &Execution<'_>, _| {
                                let issue = execution.issue(issue_scope("issuing")).map_err(|e| format!("{e:?}"))?;
                                let _ = release.recv_timeout(WAIT);
                                drop(issue);
                                drop(held.take());
                                Ok(None)
                            },
                        })
                    })
                    .map_err(|refused| format!("{:?}", refused.why))?;
                entered.send(id).unwrap();
                if panics {
                    panic!("the coordinator panics");
                }
                Ok(Some(Wait::Join))
            }
            Completion::Joined => Ok(None),
            other => Err(format!("{other:?}")),
        })
    }

    /// E2D-B2-WP3-C2 K1: a coordinator that panics while a child it entered
    /// still has a physical call outstanding is not terminal: it stays
    /// running, holding no worker (another project's job runs on the other
    /// worker), no unit and no grant, and settles as the panic failed it
    /// only once the child has settled.
    #[test]
    fn a_coordinator_that_panics_stays_running_until_its_issuing_child_settles() {
        let engine = engine_with(2, 8, join_capacities());
        let (entered, entries) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let parent = submit_ungranted(&engine, 1, issuing_parent(true, entered, released));
        let child = entries.recv_timeout(WAIT).unwrap();
        eventually("the coordinator's body has ended", || engine.continuations().3 == 1);
        assert_eq!(engine.summary().issuing, 1);
        assert_eq!(state(&engine, parent), JobState::Running, "not terminal while its child is issuing");
        assert_eq!(state(&engine, child), JobState::Running);
        assert_eq!(engine.resources().in_use(Resource::Continuations), Need::count(1), "the child's unit alone");
        let other = engine.submit(2, "p", Work::Test(Box::new(|_| Ok(())))).unwrap().id;
        wait_for_state(&engine, other, JobState::Succeeded);
        assert_eq!(state(&engine, parent), JobState::Running);

        release.send(()).unwrap();
        wait_for_state(&engine, child, JobState::Succeeded);
        wait_for_state(&engine, parent, JobState::Failed("execution panicked".to_owned()));
        assert!(engine.owned_operations("g").is_empty());
        assert_eq!(engine.resources().in_use(Resource::Continuations), Need::default());
        assert!(engine.join().settled());
    }

    /// E2D-B2-WP3-C2 K1: the end of a retirement's drain does not end a
    /// join while the child still has a physical call outstanding. The
    /// retirement keeps its deadline: `join_by` returns by it, reporting the
    /// parent and the issuing child unfinished, never settled. Once the call
    /// returns, the child settles, the join ends and the parent settles as
    /// the stopped job it is.
    #[test]
    fn a_drain_that_ends_never_ends_a_join_while_its_child_is_issuing() {
        let engine = engine_with(2, 8, join_capacities());
        let (entered, entries) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let parent = submit_ungranted(&engine, 1, issuing_parent(false, entered, released));
        let child = entries.recv_timeout(WAIT).unwrap();
        eventually("the child is issuing and the parent joins", || {
            engine.summary().issuing == 1 && engine.continuations().2 == 1
        });
        let begun = Instant::now();
        let deadline = begun + Duration::from_millis(200);
        engine.retire_by(deadline);
        let retired = engine.join_by(deadline);
        assert!(Instant::now() < deadline + Duration::from_secs(1), "the deadline is kept");
        assert!(!retired.settled() && !retired.workers_joined, "{retired:?}");
        let unfinished: Vec<(u64, usize)> = retired.unfinished.iter().map(|job| (job.id, job.issuing)).collect();
        assert_eq!(unfinished, [(parent, 0), (child, 1)]);
        assert_eq!(state(&engine, parent), JobState::Running, "not terminal while its child is issuing");

        release.send(()).unwrap();
        wait_for_state(&engine, child, JobState::Cancelled);
        wait_for_state(&engine, parent, JobState::Cancelled);
        assert!(engine.owned_operations("g").is_empty());
        assert_eq!(engine.resources().in_use(Resource::Continuations), Need::default());
    }

    /// E2D-B2-WP3-C2 K2: a child's result delivered with its unit
    /// ([`Execution::deliver_unit`]) keeps that unit reserved after the
    /// child has settled, until the receiver releases it; a child that fails
    /// before delivering leaves its unit to the engine, which releases it as
    /// the child settles. The parent, whose body ended at once, is terminal
    /// only once both children have settled.
    #[test]
    fn a_delivered_unit_stays_reserved_until_its_receiver_releases_it() {
        let engine = engine_with(2, 8, join_capacities());
        let (delivered, deliveries) = mpsc::channel::<Option<Reservation>>();
        let (release, released) = mpsc::channel::<()>();
        let released = Arc::new(Mutex::new(released));
        let parent = submit_ungranted(
            &engine,
            1,
                stepped(move |execution, _| {
                    for name in ["delivers", "fails"] {
                        let authority = execution.own("g", name).map_err(|e| format!("{e:?}"))?.into_authority();
                        let unit = execution
                            .reserve(Class::Protected, &[(Resource::Continuations, Need::count(1))])
                            .map_err(|e| e.to_string())?;
                        let (delivered, released) = (delivered.clone(), Arc::clone(&released));
                        execution
                            .enter_child(authority, unit, move |authority, _| {
                                let mut held = Some(authority);
                                Box::new(Stepped {
                                    step: move |execution: &Execution<'_>, _| {
                                        drop(held.take());
                                        if name == "fails" {
                                            let _ = released.lock().unwrap().recv_timeout(WAIT);
                                            return Err("failed before delivering".to_owned());
                                        }
                                        delivered.send(execution.deliver_unit()).unwrap();
                                        Ok(None)
                                    },
                                })
                            })
                            .map_err(|refused| format!("{:?}", refused.why))?;
                    }
                    Ok(None)
                }),
        );
        let unit = deliveries.recv_timeout(WAIT).unwrap().expect("its unit");
        assert_eq!(unit.holds(Resource::Continuations), Need::count(1));
        eventually("the delivering child settles", || engine.continuations().3 == 1);
        assert_eq!(state(&engine, parent), JobState::Running, "the failing child is still running");
        assert_eq!(engine.resources().in_use(Resource::Continuations), Need::count(2), "delivered and running");

        release.send(()).unwrap();
        wait_for_state(&engine, parent, JobState::Succeeded);
        assert_eq!(engine.resources().in_use(Resource::Continuations), Need::count(1), "the delivered unit alone");
        drop(unit);
        assert_eq!(engine.resources().in_use(Resource::Continuations), Need::default());
        assert!(engine.join().settled());
    }

    fn settled_state(engine: &Engine, id: u64) -> JobState {
        eventually("the job settles", || !matches!(state(engine, id), JobState::Queued | JobState::Running));
        state(engine, id)
    }

    /// A gated continuation under phase-specific authority
    /// ([`Continuation::phased`]), stepped by `step`.
    struct Phased<F> {
        step: F,
    }

    impl<F> Continuation for Phased<F>
    where
        F: FnMut(&Execution<'_>, Completion) -> Result<Option<Wait>, String> + Send + 'static,
    {
        fn kind(&self) -> &'static str {
            "phased"
        }

        fn identity(&self) -> Identity {
            Identity::default()
        }

        fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
            match (self.step)(execution, completion) {
                Ok(Some(wait)) => Next::Await(self, wait),
                Ok(None) => Next::Done(Ok(())),
                Err(message) => Next::Done(Err(message)),
            }
        }

        fn phased(&self) -> bool {
            true
        }
    }

    fn phased(
        step: impl FnMut(&Execution<'_>, Completion) -> Result<Option<Wait>, String> + Send + 'static,
    ) -> Work {
        Work::Continuation(Box::new(Phased { step }))
    }

    /// A representative participant's footprint for the engine's own tests:
    /// the reads and planned writes a later receiver would declare in the
    /// binding of `project`'s directory beneath root `projects`, folding
    /// case; no migrated application caller.
    struct Paths {
        project: &'static str,
        root: &'static str,
        directory: &'static str,
        names: crate::durable::Names,
        whole: bool,
        reads: Vec<&'static str>,
        writes: Vec<(&'static str, bool)>,
        held: Vec<AtomicBool>,
        released: AtomicBool,
    }

    impl Paths {
        fn new(project: &'static str, reads: &[&'static str], writes: &[(&'static str, bool)]) -> Paths {
            Paths {
                project,
                root: "projects",
                directory: project,
                names: crate::durable::Names::Folded,
                whole: false,
                reads: reads.to_vec(),
                writes: writes.to_vec(),
                held: writes.iter().map(|_| AtomicBool::new(false)).collect(),
                released: AtomicBool::new(false),
            }
        }

        fn shared(mut self) -> Arc<dyn Footprint> {
            self.reads.sort_unstable_by(|a, b| authority::order(a, b, crate::durable::Names::Folded));
            Arc::new(self)
        }
    }

    impl Footprint for Paths {
        fn binding(&self) -> Binding<'_> {
            Binding {
                project: self.project,
                root: self.root,
                directory: self.directory,
                names: self.names,
            }
        }

        fn whole(&self) -> bool {
            self.whole
        }

        fn reads(&self, path: &str, beneath: bool, names: crate::durable::Names) -> bool {
            !self.released.load(Ordering::Acquire) && authority::holds(&self.reads, |read| *read, path, beneath, names)
        }

        fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
            self.writes
                .iter()
                .zip(&self.held)
                .any(|(&(path, vacates), held)| held.load(Ordering::Acquire) && visit(path, vacates))
        }

        fn planned(&self, index: usize) -> Option<(&str, bool)> {
            self.writes.get(index).copied()
        }

        fn hold_write(&self, _: &Engaged, index: usize, held: bool) {
            if let Some(flag) = self.held.get(index) {
                flag.store(held, Ordering::Release);
            }
        }

        fn release_reads(&self, _: &Engaged) {
            self.released.store(true, Ordering::Release);
        }

        fn grant_reads(&self, _: &Engaged) {
            self.released.store(false, Ordering::Release);
        }
    }

    /// What a [`driven`] participant does next, once it holds its claims.
    enum Act {
        Claim(usize),
        /// Waits for planned write `n`'s claim ([`Wait::Claim`]).
        WaitClaim(usize),
        /// Waits for planned write 0's claim of the footprint given, to be
        /// installed with it.
        WaitClaimWith(Arc<dyn Footprint>),
        Unclaim(usize),
        Unread,
        Authorize(Arc<dyn Footprint>),
        End,
    }

    /// A phased participant holding `footprint`: authorized at its gate, it
    /// reports `"<name> prepared"` and waits for `needs` outcome units with
    /// the footprint's claims; each completion is reported (`"<name> held
    /// <count>"` for a reservation, kept until it ends, else `"<name>
    /// <completion>"`), and then each act, its outcome reported, until it is
    /// told to end or to wait for authority again.
    fn driven(
        footprint: Arc<dyn Footprint>,
        needs: usize,
        name: &'static str,
        events: Sender<String>,
        acts: Receiver<Act>,
    ) -> Work {
        driven_with(footprint, vec![(Resource::Outcomes, Need::count(needs))], name, events, acts)
    }

    /// [`driven`], waiting for `needs` with its claims.
    fn driven_with(
        footprint: Arc<dyn Footprint>,
        needs: Vec<(Resource, Need)>,
        name: &'static str,
        events: Sender<String>,
        acts: Receiver<Act>,
    ) -> Work {
        let mut kept = Vec::new();
        phased(move |execution, completion| {
            match completion {
                Completion::Authorized(specification) => {
                    drop(specification);
                    events.send(format!("{name} prepared")).unwrap();
                    return Ok(Some(Wait::Authorize {
                        needs: needs.clone(),
                        footprint: Arc::clone(&footprint),
                    }));
                }
                Completion::Reserved(reservation) => {
                    events
                        .send(format!("{name} held {}", reservation.holds(Resource::Outcomes).count))
                        .unwrap();
                    kept.push(reservation);
                }
                other => events.send(format!("{name} {other:?}")).unwrap(),
            }
            loop {
                match acts.recv_timeout(WAIT) {
                    Ok(Act::Claim(index)) => events
                        .send(format!("{name} claim {index} {:?}", execution.claim_write(index)))
                        .unwrap(),
                    // EA-11: a refused claim is waited for, holding nothing.
                    Ok(Act::WaitClaim(index)) => {
                        return Ok(Some(Wait::Claim { index, footprint: None }));
                    }
                    Ok(Act::WaitClaimWith(footprint)) => {
                        return Ok(Some(Wait::Claim { index: 0, footprint: Some(footprint) }));
                    }
                    Ok(Act::Unclaim(index)) => {
                        execution.release_write(index);
                        events.send(format!("{name} unclaimed {index}")).unwrap();
                    }
                    Ok(Act::Unread) => {
                        execution.release_reads();
                        events.send(format!("{name} unread")).unwrap();
                    }
                    Ok(Act::Authorize(footprint)) => {
                        return Ok(Some(Wait::Authorize {
                            needs: vec![(Resource::Outcomes, Need::count(1))],
                            footprint,
                        }));
                    }
                    Ok(Act::End) | Err(_) => {
                        kept.clear();
                        return Ok(None);
                    }
                }
            }
        })
    }

    /// A phased job of project `p` reading one shared source: authorized at
    /// its gate, it reports `"<name> prepared"` and waits for `needs` outcome
    /// units with its claims ([`Wait::Authorize`]); granted, it reports
    /// `"<name> held <count>"` and holds both until `release` ends; a wait
    /// ended otherwise is reported as `"<name> <completion>"`.
    fn phased_work(needs: usize, name: &'static str, events: Sender<String>, release: Receiver<()>) -> Work {
        phased_on("p", needs, name, events, release)
    }

    fn phased_on(
        project: &'static str,
        needs: usize,
        name: &'static str,
        events: Sender<String>,
        release: Receiver<()>,
    ) -> Work {
        let footprint = Paths::new(project, &["shared/source.png"], &[]).shared();
        phased(move |_, completion| match completion {
                Completion::Authorized(specification) => {
                    drop(specification);
                    events.send(format!("{name} prepared")).unwrap();
                    Ok(Some(Wait::Authorize {
                        needs: vec![(Resource::Outcomes, Need::count(needs))],
                        footprint: Arc::clone(&footprint),
                    }))
                }
                Completion::Reserved(reservation) => {
                    events
                        .send(format!("{name} held {}", reservation.holds(Resource::Outcomes).count))
                        .unwrap();
                    let _ = release.recv_timeout(WAIT);
                    drop(reservation);
                    Ok(None)
                }
                other => {
                    events.send(format!("{name} {other:?}")).unwrap();
                    Ok(None)
                }
        })
    }

    /// Delivers a small specification to gated job `id`, authorizing it.
    fn authorize_gated(engine: &Engine, id: u64) {
        let token = waiting_token(engine, id);
        let declared = Declared { bytes: 2, paths: 1 };
        engine.proceed(id, &token, Some(declared), 0, b"{}", true).unwrap();
    }

    fn assert_nothing_in_use(engine: &Engine) {
        for resource in Resource::ALL {
            assert_eq!(engine.resources().in_use(resource), Need::default(), "{resource:?}");
        }
    }

    /// EA-02-WP2 A, B, C, E: a phased job is selected, receives and
    /// validates its specification and waits for capacity while its
    /// project's granted job runs, holding no project grant, no exact
    /// authority, no worker and nothing of the capacity it waits for; a
    /// granted job of its project admitted after it is selected and runs
    /// meanwhile. Capacity returning while that job runs serves nothing and
    /// debits nothing; once it settles, the waiter is granted its capacity
    /// and its project's exact authority in one transition, ahead of the
    /// granted job queued after it, which is selected only once the holder
    /// settles, and whose settlement releases the authority.
    #[test]
    fn a_phased_job_prepares_and_waits_without_its_projects_grant_then_takes_capacity_and_authority_together() {
        let engine = engine_with(4, 16, capacities(8, 10, 0));
        let ledger = Arc::clone(engine.resources());
        let holder = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(8))])
            .unwrap();
        let (first, first_gate) = gated();
        let g1 = engine.submit(1, "p", first).unwrap().id;
        first_gate.wait_started();
        assert_eq!(engine.authority(g1), Some((true, None)));
        let (events_tx, events) = mpsc::channel();
        let (release_p, p_rx) = mpsc::channel::<()>();
        let p = engine.submit_gated(2, "p", phased_work(4, "p", events_tx, p_rx)).unwrap().id;
        // Selected at its gate although its project's granted job runs.
        authorize_gated(&engine, p);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "p prepared");
        eventually("p waits for capacity", || engine.continuations().0 == 1);
        assert_eq!(engine.authority(p), Some((false, Some(false))));
        assert_eq!(engine.continuations().2, 1, "suspended, holding no worker");
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::count(8), "nothing of its need");
        assert_eq!(ledger.in_use(Resource::Codecs), Need::default());
        assert_eq!(ledger.in_use(Resource::DatabaseRequests), Need::default());
        assert_eq!(ledger.in_use(Resource::Continuations), Need::count(1), "its own unit");
        // Independent eligible work of its project progresses meanwhile.
        first_gate.finish(Ok(()));
        wait_for_state(&engine, g1, JobState::Succeeded);
        let (second, second_gate) = gated();
        let g2 = engine.submit(3, "p", second).unwrap().id;
        second_gate.wait_started();
        assert_eq!(engine.authority(g2), Some((true, None)));
        // Its capacity returns while its project's granted job runs: it is
        // not served, and nothing is debited or kept for it.
        drop(holder);
        // F7: the engine's own judgement that it takes no part in the
        // capacity rules, not a quiet period.
        assert_eq!(engine.eligible(p), Some(false), "excluded by its project's granted job");
        assert!(events.try_recv().is_err(), "served while a granted job of its project runs");
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
        assert_eq!(engine.authority(p), Some((false, Some(false))));
        assert_eq!(engine.aged(p), Some(false));
        let (third, third_gate) = gated();
        let g3 = engine.submit(4, "p", third).unwrap().id;
        let (other, other_gate) = gated();
        let independent = engine.submit(5, "q", other).unwrap().id;
        other_gate.wait_started();
        // The granted job ends: the capacity and the authority are granted
        // together, before the later granted job of the project can start.
        second_gate.finish(Ok(()));
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "p held 4");
        assert_eq!(engine.authority(p), Some((false, Some(true))));
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::count(4));
        assert_eq!(engine.project_free_for(g3), Some(false), "a granted job waits for the holder");
        assert_eq!(state(&engine, g3), JobState::Queued, "a granted job waits for the holder");
        assert!(!third_gate.has_started());
        other_gate.finish(Ok(()));
        wait_for_state(&engine, independent, JobState::Succeeded);
        drop(release_p);
        wait_for_state(&engine, p, JobState::Succeeded);
        assert_eq!(engine.authority(p), Some((false, Some(false))), "released with its settlement");
        third_gate.wait_started();
        third_gate.finish(Ok(()));
        wait_for_state(&engine, g3, JobState::Succeeded);
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
    }

    /// EA-02-WP2 D, E: holders of one project's exact authority do not
    /// exclude each other, whichever is granted first; a granted job of the
    /// project waits for both, and starts once the last has settled.
    #[test]
    fn exact_holders_of_one_project_progress_together_in_either_order() {
        for first_granted in ["a", "b"] {
            let engine = engine_with(4, 16, capacities(8, 10, 0));
            let (events_tx, events) = mpsc::channel();
            let (release_a, a_rx) = mpsc::channel::<()>();
            let (release_b, b_rx) = mpsc::channel::<()>();
            let a = engine.submit_gated(1, "p", phased_work(2, "a", events_tx.clone(), a_rx)).unwrap().id;
            let b = engine.submit_gated(2, "p", phased_work(3, "b", events_tx, b_rx)).unwrap().id;
            let order = if first_granted == "a" { [(a, "a"), (b, "b")] } else { [(b, "b"), (a, "a")] };
            for (id, name) in order {
                authorize_gated(&engine, id);
                assert_eq!(events.recv_timeout(WAIT).unwrap(), format!("{name} prepared"));
                let held = events.recv_timeout(WAIT).unwrap();
                assert!(held.starts_with(&format!("{name} held")), "{held}");
            }
            assert_eq!(engine.authority(a), Some((false, Some(true))));
            assert_eq!(engine.authority(b), Some((false, Some(true))));
            assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::count(5));
            let (granted, granted_gate) = gated();
            let g = engine.submit(3, "p", granted).unwrap().id;
            assert_eq!(engine.project_free_for(g), Some(false));
            assert_eq!(state(&engine, g), JobState::Queued);
            drop(release_a);
            wait_for_state(&engine, a, JobState::Succeeded);
            assert_eq!(engine.project_free_for(g), Some(false), "one holder is left");
            assert_eq!(state(&engine, g), JobState::Queued, "one holder is left");
            drop(release_b);
            granted_gate.wait_started();
            granted_gate.finish(Ok(()));
            wait_for_state(&engine, g, JobState::Succeeded);
            assert!(engine.join().settled());
            assert_nothing_in_use(&engine);
        }
    }

    /// EA-02-WP2-R1 B2/L: no queued-project preference is left. A granted
    /// job queued behind a holder keeps nothing from a phased job admitted
    /// after it, which is granted its claims while the granted job is
    /// queued; the granted job starts once no footprint of its project is
    /// held. The later phased job is not refused on the queued job's
    /// account: nothing orders conflicting requests beyond what is held (the
    /// fairness choice this leaves open is recorded, not decided).
    #[test]
    fn a_queued_granted_job_keeps_nothing_from_a_later_phased_job() {
        let engine = engine_with(4, 16, capacities(8, 10, 0));
        let (events_tx, events) = mpsc::channel();
        let (release_holder, holder_rx) = mpsc::channel::<()>();
        let (release_late, late_rx) = mpsc::channel::<()>();
        let holder = engine.submit_gated(1, "p", phased_work(1, "holder", events_tx.clone(), holder_rx)).unwrap().id;
        authorize_gated(&engine, holder);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "holder prepared");
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "holder held 1");
        let (granted, granted_gate) = gated();
        let g = engine.submit(2, "p", granted).unwrap().id;
        let late = engine.submit_gated(3, "p", phased_work(1, "late", events_tx, late_rx)).unwrap().id;
        authorize_gated(&engine, late);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "late prepared");
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "late held 1", "kept back by a queued granted job");
        assert_eq!(engine.authority(late), Some((false, Some(true))));
        assert_eq!(state(&engine, g), JobState::Queued);
        drop(release_holder);
        wait_for_state(&engine, holder, JobState::Succeeded);
        assert_eq!(engine.project_free_for(g), Some(false), "a footprint of its project is still held");
        assert_eq!(state(&engine, g), JobState::Queued, "a footprint of its project is still held");
        assert!(!granted_gate.has_started());
        drop(release_late);
        granted_gate.wait_started();
        assert_eq!(state(&engine, late), JobState::Succeeded);
        granted_gate.finish(Ok(()));
        wait_for_state(&engine, g, JobState::Succeeded);
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
    }

    /// EA-02-WP2 I: a stop ends a phased job at its gate, in its wait for
    /// capacity, in its wait for its project's authority and while it holds
    /// it, each once, leaving no grant, authority, waiter, reservation or
    /// continuation behind; the project's granted work goes on.
    #[test]
    fn a_stop_ends_a_phased_job_in_every_phase_and_leaves_nothing() {
        let engine = engine_with(4, 16, capacities(8, 10, 0));
        let ledger = Arc::clone(engine.resources());
        let holder = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(8))])
            .unwrap();
        let (events_tx, events) = mpsc::channel();
        let keep = |name: &'static str, needs: usize, submission: u64| {
            let (release, release_rx) = mpsc::channel::<()>();
            let id = engine
                .submit_gated(submission, "p", phased_work(needs, name, events_tx.clone(), release_rx))
                .unwrap()
                .id;
            (id, release)
        };
        // At its gate.
        let (gate, _release_gate) = keep("gate", 1, 1);
        waiting_token(&engine, gate);
        engine.cancel(gate).unwrap();
        wait_for_state(&engine, gate, JobState::Cancelled);
        // Waiting for capacity it lacks.
        let (capacity, _release_capacity) = keep("capacity", 4, 2);
        authorize_gated(&engine, capacity);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "capacity prepared");
        eventually("it waits", || engine.continuations().0 == 1);
        engine.cancel(capacity).unwrap();
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "capacity Stopped");
        wait_for_state(&engine, capacity, JobState::Cancelled);
        // Waiting for its project's authority, its capacity free.
        let (granted, granted_gate) = gated();
        let g = engine.submit(3, "p", granted).unwrap().id;
        granted_gate.wait_started();
        let (blocked, _release_blocked) = keep("blocked", 1, 4);
        authorize_gated(&engine, blocked);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "blocked prepared");
        eventually("it waits", || engine.continuations().0 == 1);
        engine.cancel(blocked).unwrap();
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "blocked Stopped");
        wait_for_state(&engine, blocked, JobState::Cancelled);
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::count(8), "nothing was debited for it");
        granted_gate.finish(Ok(()));
        wait_for_state(&engine, g, JobState::Succeeded);
        // Holding it: the stop is the body's to observe; its settlement
        // releases the authority, and a granted job then starts.
        let (held, release_held) = keep("held", 1, 5);
        authorize_gated(&engine, held);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "held prepared");
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "held held 1");
        let (later, later_gate) = gated();
        let after = engine.submit(6, "p", later).unwrap().id;
        engine.cancel(held).unwrap();
        // F7: the engine's own judgement, not a quiet period: the footprint
        // the cancelled holder still holds keeps its project from the
        // granted job.
        assert_eq!(engine.project_free_for(after), Some(false));
        assert_eq!(state(&engine, after), JobState::Queued);
        drop(release_held);
        wait_for_state(&engine, held, JobState::Cancelled);
        assert_eq!(engine.authority(held), Some((false, Some(false))));
        later_gate.wait_started();
        later_gate.finish(Ok(()));
        wait_for_state(&engine, after, JobState::Succeeded);
        for id in [gate, capacity, blocked, held] {
            assert_eq!(engine.authority(id), Some((false, Some(false))));
        }
        assert_eq!(engine.continuations(), (0, 0, 0, 0));
        drop(holder);
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
        assert!(events.try_recv().is_err(), "every phase ended once");
    }

    /// EA-02-WP2 J: the session's retirement ends a phased job's wait for
    /// capacity and its wait for its project's authority, as any ordinary
    /// wait, and a holder's authority ends with its body; nothing survives
    /// the confirmed end of the session.
    #[test]
    fn retirement_ends_exact_waits_and_a_holder_settles_with_its_body() {
        let engine = engine_with(4, 16, capacities(8, 10, 0));
        let ledger = Arc::clone(engine.resources());
        let holder = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(6))])
            .unwrap();
        let (events_tx, events) = mpsc::channel();
        let (release_held, held_rx) = mpsc::channel::<()>();
        let held = engine.submit_gated(1, "p", phased_work(1, "held", events_tx.clone(), held_rx)).unwrap().id;
        authorize_gated(&engine, held);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "held prepared");
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "held held 1");
        let (granted, granted_gate) = gated();
        let g = engine.submit(2, "q", granted).unwrap().id;
        granted_gate.wait_started();
        let (_release_capacity, capacity_rx) = mpsc::channel::<()>();
        let capacity = engine.submit_gated(3, "p", phased_work(8, "capacity", events_tx.clone(), capacity_rx)).unwrap().id;
        let (_release_blocked, blocked_rx) = mpsc::channel::<()>();
        let blocked = engine.submit_gated(4, "q", phased_on("q", 1, "blocked", events_tx, blocked_rx)).unwrap().id;
        authorize_gated(&engine, capacity);
        authorize_gated(&engine, blocked);
        let mut prepared = vec![events.recv_timeout(WAIT).unwrap(), events.recv_timeout(WAIT).unwrap()];
        prepared.sort();
        assert_eq!(prepared, ["blocked prepared", "capacity prepared"]);
        eventually("both wait", || engine.continuations().0 == 2);
        engine.shutdown_within(Duration::from_secs(30));
        let mut ended = vec![events.recv_timeout(WAIT).unwrap(), events.recv_timeout(WAIT).unwrap()];
        ended.sort();
        assert_eq!(ended, ["blocked Retired", "capacity Retired"]);
        assert_eq!(engine.authority(held), Some((false, Some(true))), "its body has not returned");
        drop(release_held);
        granted_gate.finish(Ok(()));
        for id in [held, capacity, blocked] {
            assert_eq!(settled_state(&engine, id), JobState::Cancelled);
            assert_eq!(engine.authority(id), Some((false, Some(false))));
        }
        // Its body returned after the retirement's stop.
        wait_for_state(&engine, g, JobState::Cancelled);
        drop(holder);
        let retired = engine.join_by(Instant::now() + WAIT);
        assert!(retired.settled() && retired.complete(), "{retired:?}");
        assert_nothing_in_use(&engine);
    }

    /// EA-02-WP2-R1 B1 (correcting WP2 K, which expected the waiter to age
    /// and an unrelated request to be refused): a waiter for claims a
    /// running granted job of its project excludes is not aged by an
    /// unrelated reservation and keeps nothing from it, and the holder's
    /// protected completion is served; only once the holder has released
    /// everything is the waiter granted its capacity with its claims. No
    /// wait closes a cycle.
    #[test]
    fn an_authority_blocked_waiter_never_holds_up_the_holders_protected_completion() {
        let engine = engine_with(4, 16, capacities(8, 10, 2));
        let ledger = Arc::clone(engine.resources());
        let (events_tx, events) = mpsc::channel::<String>();
        let (go_tx, go) = mpsc::channel::<()>();
        let holder_events = events_tx.clone();
        let mut settlement = None;
        let granted = engine
            .submit(
                1,
                "p",
                stepped(move |_, completion| match completion {
                    Completion::Started => Ok(Some(Wait::Reserve {
                        class: Class::Ordinary,
                        needs: vec![(Resource::Outcomes, Need::count(6))],
                    })),
                    Completion::Reserved(reservation) if settlement.is_none() => {
                        settlement = Some(reservation);
                        holder_events.send("settlement".to_owned()).unwrap();
                        go.recv_timeout(WAIT).map_err(|error| error.to_string())?;
                        Ok(Some(Wait::Reserve {
                            class: Class::Protected,
                            needs: vec![(Resource::Outcomes, Need::count(2))],
                        }))
                    }
                    Completion::Reserved(completion) => {
                        holder_events
                            .send(format!("completed {}", completion.holds(Resource::Outcomes).count))
                            .unwrap();
                        drop((completion, settlement.take()));
                        Ok(None)
                    }
                    other => Err(format!("unexpected {other:?}")),
                }),
            )
            .unwrap()
            .id;
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "settlement");
        assert_eq!(engine.authority(granted), Some((true, None)));
        let (release_waiter, waiter_rx) = mpsc::channel::<()>();
        let waiter = engine.submit_gated(2, "p", phased_work(6, "waiter", events_tx, waiter_rx)).unwrap().id;
        authorize_gated(&engine, waiter);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "waiter prepared");
        eventually("the waiter waits", || engine.continuations().0 == 1);
        // A reservation taking what it needs is no bypass while it could not
        // have been served: it does not age, and keeps nothing.
        let outcome = || vec![(Resource::Outcomes, Need::count(1))];
        let (made_tx, made) = mpsc::channel();
        let (release_bypass, bypass_rx) = mpsc::channel::<()>();
        engine.submit(3, "q", reserving_body(outcome(), made_tx.clone(), bypass_rx)).unwrap();
        assert!(made.recv_timeout(WAIT).unwrap());
        assert_eq!(engine.aged(waiter), Some(false));
        let (release_probe, probe_rx) = mpsc::channel::<()>();
        engine.submit(4, "r", reserving_body(outcome(), made_tx, probe_rx)).unwrap();
        assert!(made.recv_timeout(WAIT).unwrap(), "nothing is kept for it");
        drop(release_probe);
        // The granted holder completes with protected capacity of what the
        // waiter needs and releases everything.
        go_tx.send(()).unwrap();
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "completed 2");
        wait_for_state(&engine, granted, JobState::Succeeded);
        drop(release_bypass);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "waiter held 6");
        assert_eq!(engine.authority(waiter), Some((false, Some(true))));
        drop(release_waiter);
        assert!(engine.join().settled());
        for resource in [Resource::Outcomes, Resource::Continuations] {
            assert_eq!(ledger.in_use(resource), Need::default(), "{resource:?}");
        }
    }

    /// EA-02-WP2 L: a phased result-bearing job's exact authority ends with
    /// its settlement; its owned result, kept until its delivery owner
    /// releases it, holds none, so the project's granted work starts while
    /// the result is still unreleased.
    #[test]
    fn an_owned_result_kept_after_settlement_holds_no_authority() {
        let engine = engine_with(4, 16, capacities(8, 10, 0));
        let (events_tx, events) = mpsc::channel();
        let (release_p, p_rx) = mpsc::channel::<()>();
        let p = engine
            .submit_result_bearing(1, "p", phased_work(1, "p", events_tx, p_rx))
            .unwrap()
            .id;
        authorize_gated(&engine, p);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "p prepared");
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "p held 1");
        let (granted, granted_gate) = gated();
        let g = engine.submit(2, "p", granted).unwrap().id;
        assert_eq!(engine.project_free_for(g), Some(false));
        assert_eq!(state(&engine, g), JobState::Queued);
        drop(release_p);
        wait_for_state(&engine, p, JobState::Succeeded);
        let (result, view) = engine.result_status(p).unwrap().expect("it bears an owned result");
        assert_eq!(view, OwnedView::Available);
        assert_eq!(engine.authority(p), Some((false, Some(false))));
        granted_gate.wait_started();
        granted_gate.finish(Ok(()));
        wait_for_state(&engine, g, JobState::Succeeded);
        assert_eq!(engine.release_result(p, result, Released::Acknowledged), Ok(Released::Acknowledged));
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
    }

    /// EA-02-WP2 N: a job that is not phased never takes the exact
    /// authority: its execution wait ([`Wait::Authorize`]) is an ordinary
    /// capacity wait under the project grant it holds, and production
    /// admission paths stay granted.
    #[test]
    fn an_unphased_job_holds_its_grant_and_its_execution_wait_is_an_ordinary_one() {
        let engine = engine_with(4, 16, capacities(8, 10, 0));
        let (granted_tx, granted) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let job = engine
            .submit_gated(
                1,
                "p",
                stepped(move |_, completion| match completion {
                    Completion::Authorized(_) => Ok(Some(Wait::Authorize {
                        needs: vec![(Resource::Outcomes, Need::count(2))],
                        // Even a footprint of another project: the grant
                        // covers the job's whole project.
                        footprint: Paths::new("q", &["x.png"], &[]).shared(),
                    })),
                    Completion::Reserved(reservation) => {
                        granted_tx.send(reservation.holds(Resource::Outcomes)).unwrap();
                        let _ = release_rx.recv_timeout(WAIT);
                        drop(reservation);
                        Ok(None)
                    }
                    other => Err(format!("unexpected {other:?}")),
                }),
            )
            .unwrap()
            .id;
        authorize_gated(&engine, job);
        assert_eq!(granted.recv_timeout(WAIT).unwrap(), Need::count(2));
        assert_eq!(engine.authority(job), Some((true, None)));
        drop(release);
        wait_for_state(&engine, job, JobState::Succeeded);
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
    }

    /// EA-02-WP1-R1 N2 A: in one look at the waiters, a release lets a
    /// younger waiter's reservation take what an older, not yet aged
    /// ordinary waiter needs; the older waiter is aged in that same look, so
    /// the next younger waiter, which the free capacity would fit, is not
    /// served past it.
    #[test]
    fn a_bypass_in_a_look_at_the_waiters_ages_the_older_waiter_before_the_next_one() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let ledger = Arc::clone(engine.resources());
        let mut holder = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(10))])
            .unwrap();
        let (reported_tx, reported) = mpsc::channel();
        let (release_old, old_rx) = mpsc::channel::<()>();
        let (release_y1, y1_rx) = mpsc::channel::<()>();
        let (release_y2, y2_rx) = mpsc::channel::<()>();
        let outcomes = |count| vec![(Resource::Outcomes, Need::count(count))];
        let old = engine
            .submit(1, "old", holding(outcomes(6), Class::Ordinary, reported_tx.clone(), "old", old_rx))
            .unwrap()
            .id;
        eventually("old waits", || engine.continuations().0 == 1);
        engine
            .submit(2, "y1", holding(outcomes(2), Class::Ordinary, reported_tx.clone(), "y1", y1_rx))
            .unwrap();
        eventually("y1 waits", || engine.continuations().0 == 2);
        let y2 = engine
            .submit(3, "y2", holding(outcomes(2), Class::Ordinary, reported_tx, "y2", y2_rx))
            .unwrap()
            .id;
        eventually("y2 waits", || engine.continuations().0 == 3);
        assert_eq!(engine.aged(old), Some(false));
        // Four return: old (6) does not fit; y1 (2) is served past it and
        // leaves 2, less than old needs, so old ages; y2 (2) would fit the
        // 2 left, but old's need is kept from it in the same look.
        drop(holder.split(Resource::Outcomes, Need::count(4)).unwrap());
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "y1");
        thread::sleep(Duration::from_millis(60));
        assert!(reported.try_recv().is_err(), "y2 was served past the aged waiter");
        assert_eq!(engine.aged(old), Some(true));
        assert_eq!(engine.aged(y2), Some(false));
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::count(8));
        // Old is served once its whole need is free, then y2.
        drop(holder.split(Resource::Outcomes, Need::count(4)).unwrap());
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "old");
        drop(release_y1);
        drop(release_old);
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "y2");
        drop((release_y2, holder));
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
    }

    /// EA-02-WP1-R1 N2 B: a protected reservation of the capacity an
    /// ordinary waiter needs does not age it: its one competing ordinary
    /// bypass is still to come, and after that bypass a later ordinary
    /// request is refused while a protected one is still served.
    #[test]
    fn a_protected_grant_never_ages_an_ordinary_waiter() {
        let engine = engine_with(6, 16, capacities(8, 10, 4));
        let ledger = Arc::clone(engine.resources());
        let mut holder = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(5))])
            .unwrap();
        let (reported_tx, reported) = mpsc::channel();
        let (release_waiter, waiter_rx) = mpsc::channel::<()>();
        let waiter = engine
            .submit(1, "waiter", holding(vec![(Resource::Outcomes, Need::count(3))], Class::Ordinary, reported_tx, "waiter", waiter_rx))
            .unwrap()
            .id;
        eventually("the waiter waits", || engine.continuations().0 == 1);
        let probe = |submission: u64, class: Class, count: usize| {
            let (made_tx, made) = mpsc::channel();
            let (release, release_rx) = mpsc::channel::<()>();
            engine
                .submit(submission, &format!("probe {submission}"), work(move |execution| {
                    let reservation = execution.reserve(class, &[(Resource::Outcomes, Need::count(count))]);
                    made_tx.send(reservation.is_ok()).unwrap();
                    if reservation.is_ok() {
                        let _ = release_rx.recv_timeout(WAIT);
                    }
                    drop(reservation);
                    Ok(())
                }))
                .unwrap();
            (made.recv_timeout(WAIT).unwrap(), release)
        };
        // Protected capacity of the waiter's resource is taken: no ageing.
        let (made, _protected) = probe(2, Class::Protected, 2);
        assert!(made);
        assert_eq!(engine.aged(waiter), Some(false), "a protected grant is no competing ordinary bypass");
        // One unit returns: two ordinary are left, the waiter needs three.
        drop(holder.split(Resource::Outcomes, Need::count(1)).unwrap());
        assert!(reported.try_recv().is_err());
        let (made, _bypass) = probe(3, Class::Ordinary, 1);
        assert!(made, "its one competing bypass");
        assert_eq!(engine.aged(waiter), Some(true));
        let (made, _refused) = probe(4, Class::Ordinary, 1);
        assert!(!made, "no second bypass");
        let (made, _second_protected) = probe(5, Class::Protected, 1);
        assert!(made, "protected precedence is unchanged");
        drop(holder);
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "waiter");
        drop(release_waiter);
        drop((_protected, _bypass, _second_protected));
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
    }

    /// EA-02-WP1-R1 N2 C: protected and entry waiters keep their need per
    /// count and byte quantity, from a dual-dimension resource. A later
    /// request taking only a quantity the waiter does not need is served;
    /// one taking a quantity it needs is held back; entries never take what
    /// a protected waiter needs, an entry waiter holds back later entries
    /// but never protected work, and both waiters are served at release.
    #[test]
    fn protected_and_entry_waiters_keep_only_the_quantities_they_need() {
        use resources::Capacity;
        let engine = engine_with(
            6,
            16,
            Capacities::new([
                (Resource::Continuations, Capacity::counted(8, 0)),
                (Resource::DatabaseRequests, Capacity::counted(2, 0)),
                (
                    Resource::Outcomes,
                    Capacity {
                        total: Need::new(10, 1000),
                        protected: Need::new(6, 600),
                    },
                ),
                (
                    Resource::Specifications,
                    Capacity {
                        total: Need::new(8, 1 << 40),
                        protected: Need::default(),
                    },
                ),
                (Resource::Codecs, Capacity::counted(1, 0)),
            ]),
        );
        let ledger = Arc::clone(engine.resources());
        let ordinary = ledger.reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(4, 400))]).unwrap();
        let protected = ledger.reserve(Class::Protected, &[(Resource::Outcomes, Need::new(2, 0))]).unwrap();
        let (reported_tx, reported) = mpsc::channel();
        let (release_protected_waiter, protected_rx) = mpsc::channel::<()>();
        let (release_entry_waiter, entry_rx) = mpsc::channel::<()>();
        // Free (4, 600): the protected waiter's 700 bytes do not fit.
        engine
            .submit(1, "protected waiter", holding(vec![(Resource::Outcomes, Need::new(0, 700))], Class::Protected, reported_tx.clone(), "protected", protected_rx))
            .unwrap();
        eventually("the protected waiter waits", || engine.continuations().0 == 1);
        let probes = |submission: u64, made: Vec<(Class, Need)>| {
            let (results_tx, results) = mpsc::channel();
            let (release, release_rx) = mpsc::channel::<()>();
            engine
                .submit(submission, &format!("probes {submission}"), work(move |execution| {
                    let mut held = Vec::new();
                    let mut outcomes = Vec::new();
                    for (class, need) in made {
                        outcomes.push(match execution.reserve(class, &[(Resource::Outcomes, need)]) {
                            Ok(reservation) => {
                                held.push(reservation);
                                "made"
                            }
                            Err(exhausted) if exhausted.never => "never",
                            Err(_) => "refused",
                        });
                    }
                    results_tx.send(outcomes).unwrap();
                    let _ = release_rx.recv_timeout(WAIT);
                    drop(held);
                    Ok(())
                }))
                .unwrap();
            (results.recv_timeout(WAIT).unwrap(), release)
        };
        let (outcomes, first) = probes(
            2,
            vec![
                (Class::Protected, Need::new(1, 0)),
                (Class::Protected, Need::new(0, 100)),
                (Class::Entry, Need::new(1, 0)),
                (Class::Entry, Need::new(0, 50)),
            ],
        );
        assert_eq!(
            outcomes,
            [
                "made",    // a count only: the waiter's bytes are not taken
                "refused", // bytes the waiter needs
                "made",    // an entry's count, beside the waiter's bytes
                "refused", // an entry never takes what settlement waits for
            ]
        );
        // The protected share left to entries is two counts: an entry
        // waiter for three waits and keeps them from later entries only.
        engine
            .submit(3, "entry waiter", holding(vec![(Resource::Outcomes, Need::new(3, 0))], Class::Entry, reported_tx, "entry", entry_rx))
            .unwrap();
        eventually("the entry waiter waits", || engine.continuations().0 == 2);
        let (outcomes, second) = probes(4, vec![(Class::Entry, Need::new(1, 0)), (Class::Protected, Need::new(1, 0))]);
        assert_eq!(outcomes, ["refused", "made"]);
        assert!(reported.try_recv().is_err());
        // Released, the protected waiter is served first. The entry waiter
        // is served only once protected use is within the protected share
        // in every quantity (the ledger's entry limit), so not while the
        // protected waiter holds 700 of its 600 bytes, then at once.
        drop(ordinary);
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "protected");
        drop((first, second, protected));
        thread::sleep(Duration::from_millis(60));
        assert!(reported.try_recv().is_err(), "an entry beside protected use beyond its share");
        drop(release_protected_waiter);
        assert_eq!(reported.recv_timeout(WAIT).unwrap(), "entry");
        drop(release_entry_waiter);
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
    }

    /// EA-02-WP2-R1 B1, failure A: a waiter that cannot obtain its project's
    /// authority is not aged by an unrelated allocation and keeps nothing, so
    /// the incompatible holder it waits for obtains the ordinary capacity it
    /// needs to finish; the waiter is served once the holder has settled.
    #[test]
    fn an_authority_blocked_waiter_never_holds_up_the_holders_ordinary_completion() {
        let engine = engine_with(4, 16, capacities(8, 10, 0));
        let (events_tx, events) = mpsc::channel::<String>();
        let (go_tx, go) = mpsc::channel::<()>();
        let holder_events = events_tx.clone();
        let mut first = None;
        let granted = engine
            .submit(
                1,
                "p",
                stepped(move |_, completion| match completion {
                    Completion::Started => Ok(Some(Wait::Reserve {
                        class: Class::Ordinary,
                        needs: vec![(Resource::Outcomes, Need::count(6))],
                    })),
                    Completion::Reserved(reservation) if first.is_none() => {
                        first = Some(reservation);
                        holder_events.send("first".to_owned()).unwrap();
                        go.recv_timeout(WAIT).map_err(|error| error.to_string())?;
                        Ok(Some(Wait::Reserve {
                            class: Class::Ordinary,
                            needs: vec![(Resource::Outcomes, Need::count(2))],
                        }))
                    }
                    Completion::Reserved(more) => {
                        holder_events
                            .send(format!("completed {}", more.holds(Resource::Outcomes).count))
                            .unwrap();
                        drop((more, first.take()));
                        Ok(None)
                    }
                    other => {
                        holder_events.send(format!("holder {other:?}")).unwrap();
                        Ok(None)
                    }
                }),
            )
            .unwrap()
            .id;
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "first");
        let (release_waiter, waiter_rx) = mpsc::channel::<()>();
        let waiter = engine.submit_gated(2, "p", phased_work(6, "waiter", events_tx, waiter_rx)).unwrap().id;
        authorize_gated(&engine, waiter);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "waiter prepared");
        eventually("the waiter waits", || engine.continuations().0 == 1);
        // An allocation of an unrelated project takes some of what the
        // waiter needs, leaving less than its need.
        let (made_tx, made) = mpsc::channel();
        let (release_bypass, bypass_rx) = mpsc::channel::<()>();
        engine
            .submit(3, "q", reserving_body(vec![(Resource::Outcomes, Need::count(1))], made_tx, bypass_rx))
            .unwrap();
        assert!(made.recv_timeout(WAIT).unwrap());
        let aged = engine.aged(waiter);
        // The holder asks for two more of what the waiter needs; three are
        // free.
        go_tx.send(()).unwrap();
        let completed = events.recv_timeout(Duration::from_secs(2));
        if completed.is_err() {
            // Break the cycle so the engine can settle, then report.
            engine.cancel(waiter).unwrap();
        }
        assert_eq!(
            completed.as_deref(),
            Ok("completed 2"),
            "the holder's completion was held up by its waiter (waiter aged: {aged:?})"
        );
        assert_eq!(aged, Some(false), "a failed authority acquisition aged the waiter");
        wait_for_state(&engine, granted, JobState::Succeeded);
        drop(release_bypass);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "waiter held 6");
        drop(release_waiter);
        wait_for_state(&engine, waiter, JobState::Succeeded);
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
    }

    /// EA-02-WP2-R1 B1, failure B: while it cannot obtain its project's
    /// authority, a waiter withholds no capacity from other projects, also
    /// once all of it is free, and is served with its authority afterwards.
    #[test]
    fn an_authority_blocked_waiter_withholds_nothing_from_other_projects() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let ledger = Arc::clone(engine.resources());
        let (granted_work, granted_gate) = gated();
        let granted = engine.submit(1, "p", granted_work).unwrap().id;
        granted_gate.wait_started();
        let (events_tx, events) = mpsc::channel();
        let (release_waiter, waiter_rx) = mpsc::channel::<()>();
        let waiter = engine.submit_gated(2, "p", phased_work(6, "waiter", events_tx, waiter_rx)).unwrap().id;
        authorize_gated(&engine, waiter);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "waiter prepared");
        eventually("the waiter waits", || engine.continuations().0 == 1);
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
        let outcomes = |count| vec![(Resource::Outcomes, Need::count(count))];
        let (made_tx, made) = mpsc::channel();
        let (release_q, q_rx) = mpsc::channel::<()>();
        engine.submit(3, "q", reserving_body(outcomes(5), made_tx.clone(), q_rx)).unwrap();
        assert!(made.recv_timeout(WAIT).unwrap(), "q refused");
        assert_eq!(engine.aged(waiter), Some(false), "aged while it could not be authorized");
        let (release_r, r_rx) = mpsc::channel::<()>();
        engine.submit(4, "r", reserving_body(outcomes(5), made_tx.clone(), r_rx)).unwrap();
        assert!(made.recv_timeout(WAIT).unwrap(), "r refused beside free capacity");
        drop((release_q, release_r));
        eventually("q and r released", || ledger.in_use(Resource::Outcomes) == Need::default());
        // All capacity free, the authority still unavailable.
        let (release_s, s_rx) = mpsc::channel::<()>();
        engine.submit(5, "s", reserving_body(outcomes(10), made_tx, s_rx)).unwrap();
        assert!(made.recv_timeout(WAIT).unwrap(), "s refused beside free capacity");
        assert!(events.try_recv().is_err());
        drop(release_s);
        granted_gate.finish(Ok(()));
        wait_for_state(&engine, granted, JobState::Succeeded);
        assert_eq!(events.recv_timeout(WAIT).unwrap(), "waiter held 6");
        drop(release_waiter);
        wait_for_state(&engine, waiter, JobState::Succeeded);
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
    }

    fn next(events: &Receiver<String>) -> String {
        events.recv_timeout(WAIT).unwrap()
    }

    /// The next two events, in either order, sorted.
    fn two(events: &Receiver<String>) -> [String; 2] {
        let mut two = [next(events), next(events)];
        two.sort();
        two
    }

    /// Submits a [`driven`] participant of `footprint`'s project and
    /// authorizes it at its gate.
    fn drive(
        engine: &Engine,
        submission: u64,
        footprint: Arc<dyn Footprint>,
        needs: usize,
        name: &'static str,
        events: &Sender<String>,
    ) -> (u64, Sender<Act>) {
        drive_with(engine, submission, footprint, vec![(Resource::Outcomes, Need::count(needs))], name, events)
    }

    /// [`drive`], waiting for `needs` with its claims.
    fn drive_with(
        engine: &Engine,
        submission: u64,
        footprint: Arc<dyn Footprint>,
        needs: Vec<(Resource, Need)>,
        name: &'static str,
        events: &Sender<String>,
    ) -> (u64, Sender<Act>) {
        let (acts, acts_rx) = mpsc::channel();
        let project = footprint.binding().project.to_owned();
        let id = engine
            .submit_gated(submission, &project, driven_with(footprint, needs, name, events.clone(), acts_rx))
            .unwrap()
            .id;
        authorize_gated(engine, id);
        (id, acts)
    }

    /// Ends every driven participant and checks that nothing is left.
    fn end_all(engine: &Engine, participants: &[(u64, &Sender<Act>)]) {
        for (id, acts) in participants {
            let _ = acts.send(Act::End);
            eventually("it settles", || !matches!(state(engine, *id), JobState::Queued | JobState::Running));
            assert_eq!(engine.authority(*id).and_then(|(_, held)| held), Some(false), "claims left behind");
        }
        assert!(engine.join().settled());
        assert_nothing_in_use(engine);
    }

    /// EA-02-WP2-C1 D (B, D, H, N2): a held read excludes replacing or
    /// creating its entry and vacating an ancestor of it, whichever comes
    /// first. A write claimed while the read is held is refused at once,
    /// holding nothing; a read requested while such a write is held waits,
    /// keeping and aged by nothing, and is granted once the write is given up
    /// (released, or its holder ended), with no timer.
    #[test]
    fn a_read_excludes_writes_of_its_entry_and_vacating_an_ancestor_in_either_order() {
        let source = "art/a/cover.png";
        for (write, vacates) in [(source, true), (source, false), ("art", true), ("ART/A", true)] {
            // The read first.
            let engine = engine_with(6, 16, capacities(8, 10, 0));
            let (events_tx, events) = mpsc::channel();
            let (reader, read) = drive(&engine, 1, Paths::new("p", &[source], &[]).shared(), 1, "r", &events_tx);
            assert_eq!(next(&events), "r prepared");
            assert_eq!(next(&events), "r held 1");
            let (writer, writes) =
                drive(&engine, 2, Paths::new("p", &[], &[(write, vacates)]).shared(), 1, "w", &events_tx);
            assert_eq!(next(&events), "w prepared");
            assert_eq!(next(&events), "w held 1", "a planned write is no claim");
            writes.send(Act::Claim(0)).unwrap();
            assert_eq!(next(&events), format!("w claim 0 Err(Conflict {{ job: {reader} }})"), "{write}");
            read.send(Act::End).unwrap();
            wait_for_state(&engine, reader, JobState::Succeeded);
            writes.send(Act::Claim(0)).unwrap();
            assert_eq!(next(&events), "w claim 0 Ok(())");
            end_all(&engine, &[(writer, &writes)]);

            // The write first.
            let engine = engine_with(6, 16, capacities(8, 10, 0));
            let (events_tx, events) = mpsc::channel();
            let (writer, writes) =
                drive(&engine, 1, Paths::new("p", &[], &[(write, vacates)]).shared(), 1, "w", &events_tx);
            assert_eq!(next(&events), "w prepared");
            assert_eq!(next(&events), "w held 1");
            writes.send(Act::Claim(0)).unwrap();
            assert_eq!(next(&events), "w claim 0 Ok(())");
            let (reader, read) = drive(&engine, 2, Paths::new("p", &[source], &[]).shared(), 1, "r", &events_tx);
            assert_eq!(next(&events), "r prepared");
            // F7: it reached its wait and the engine judges it excluded.
            eventually("r waits", || engine.continuations().0 == 1);
            assert_eq!(engine.eligible(reader), Some(false), "{write}: excluded by the write");
            assert!(events.try_recv().is_err(), "{write}: granted beside the write");
            assert_eq!(engine.authority(reader), Some((false, Some(false))));
            assert_eq!(engine.aged(reader), Some(false));
            assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::count(1), "nothing debited");
            if vacates {
                writes.send(Act::Unclaim(0)).unwrap();
                assert_eq!(two(&events), ["r held 1".to_owned(), "w unclaimed 0".to_owned()]);
            } else {
                writes.send(Act::End).unwrap();
                assert_eq!(next(&events), "r held 1");
            }
            end_all(&engine, &[(writer, &writes), (reader, &read)]);
        }
    }

    /// EA-02-WP2-C1 D (A, C, E): reads share; a sibling's replacement, an
    /// ancestor's creation and two writes of one destination exclude nothing
    /// here (who wins a destination stays the durable admission's),
    /// whichever is claimed first.
    #[test]
    fn shared_reads_independent_children_and_one_destination_never_exclude_each_other() {
        for reader_first in [true, false] {
            let engine = engine_with(6, 16, capacities(8, 10, 0));
            let (events_tx, events) = mpsc::channel();
            let reader = || Paths::new("p", &["art/a/cover.png", "art/b.png"], &[]).shared();
            let writer = Paths::new("p", &["art/b.png"], &[("art/a/back.png", true), ("art", false), ("out/x.7z", false)]);
            let other = Paths::new("p", &["art/a/cover.png"], &[("out/x.7z", false)]);
            let mut started = Vec::new();
            if reader_first {
                started.push(drive(&engine, 1, reader(), 1, "r", &events_tx));
                assert_eq!(next(&events), "r prepared");
                assert_eq!(next(&events), "r held 1");
            }
            let (w, writes) = drive(&engine, 2, writer.shared(), 1, "w", &events_tx);
            assert_eq!(next(&events), "w prepared");
            assert_eq!(next(&events), "w held 1");
            for index in 0..3 {
                writes.send(Act::Claim(index)).unwrap();
                assert_eq!(next(&events), format!("w claim {index} Ok(())"));
            }
            if !reader_first {
                started.push(drive(&engine, 4, reader(), 1, "r", &events_tx));
                assert_eq!(next(&events), "r prepared");
                assert_eq!(next(&events), "r held 1");
            }
            let (o, others) = drive(&engine, 5, other.shared(), 1, "o", &events_tx);
            assert_eq!(next(&events), "o prepared");
            assert_eq!(next(&events), "o held 1");
            others.send(Act::Claim(0)).unwrap();
            assert_eq!(next(&events), "o claim 0 Ok(())");
            let (r, read) = started.pop().unwrap();
            end_all(&engine, &[(r, &read), (w, &writes), (o, &others)]);
        }
    }

    /// EA-02-WP2-C1 D (F): a whole-binding claim excludes every claim of its
    /// binding, whichever is held first, and nothing of another binding.
    #[test]
    fn a_whole_binding_claim_excludes_its_binding_only_in_either_order() {
        for whole_first in [true, false] {
            let engine = engine_with(6, 16, capacities(8, 10, 0));
            let (events_tx, events) = mpsc::channel();
            let lifecycle = || {
                Paths {
                    whole: true,
                    ..Paths::new("p", &[], &[])
                }
                .shared()
            };
            let reader = || Paths::new("p", &["art/x.png"], &[]).shared();
            let (first, second) = if whole_first {
                ((lifecycle(), "l"), (reader(), "r"))
            } else {
                ((reader(), "r"), (lifecycle(), "l"))
            };
            let (a, a_acts) = drive(&engine, 1, first.0, 1, first.1, &events_tx);
            assert_eq!(next(&events), format!("{} prepared", first.1));
            assert_eq!(next(&events), format!("{} held 1", first.1));
            let (b, b_acts) = drive(&engine, 2, second.0, 1, second.1, &events_tx);
            assert_eq!(next(&events), format!("{} prepared", second.1));
            let (e, e_acts) = drive(&engine, 3, Paths::new("q", &["art/x.png"], &[]).shared(), 1, "e", &events_tx);
            assert_eq!(next(&events), "e prepared");
            assert_eq!(next(&events), "e held 1", "another binding is never excluded");
            assert_eq!(engine.authority(b), Some((false, Some(false))));
            a_acts.send(Act::End).unwrap();
            assert_eq!(next(&events), format!("{} held 1", second.1));
            end_all(&engine, &[(a, &a_acts), (b, &b_acts), (e, &e_acts)]);
        }
    }

    /// EA-02-WP2-C1 G: footprints are compared within one binding only: one
    /// projects root and directories naming one entry as the binding
    /// compares names, so two project records aliasing on storage that folds
    /// case are one binding; established case-sensitive, or under another
    /// root, they are two.
    #[test]
    fn bindings_compare_by_root_and_directory_as_their_names_grant() {
        use crate::durable::Names;
        for (names, root, excluded) in
            [(Names::Folded, "projects", true), (Names::Exact, "projects", false), (Names::Folded, "elsewhere", false)]
        {
            let engine = engine_with(6, 16, capacities(8, 10, 0));
            let (events_tx, events) = mpsc::channel();
            let reader = Paths {
                directory: "Seven",
                names,
                ..Paths::new("7", &["x.png"], &[])
            };
            let writer = Paths {
                directory: "seven",
                names,
                root,
                ..Paths::new("8", &[], &[("x.png", true)])
            };
            let (r, read) = drive(&engine, 1, reader.shared(), 1, "r", &events_tx);
            assert_eq!(next(&events), "r prepared");
            assert_eq!(next(&events), "r held 1");
            let (w, writes) = drive(&engine, 2, writer.shared(), 1, "w", &events_tx);
            assert_eq!(next(&events), "w prepared");
            assert_eq!(next(&events), "w held 1");
            writes.send(Act::Claim(0)).unwrap();
            let expected = if excluded {
                format!("w claim 0 Err(Conflict {{ job: {r} }})")
            } else {
                "w claim 0 Ok(())".to_owned()
            };
            assert_eq!(next(&events), expected, "{names:?} {root}");
            end_all(&engine, &[(r, &read), (w, &writes)]);
        }
    }

    /// EA-02-WP2-C1 B: eligibility transitions. A waiter for claims, while
    /// grantable, ages by a competing bypass and then keeps its need (EA-09);
    /// once a held write excludes its read, that earned ageing is inert (a
    /// later request is served beside it), neither reset nor discarded, and
    /// applies again as soon as the write is given up. It is served with its
    /// claims once its capacity returns.
    #[test]
    fn earned_ageing_is_inert_while_a_waiter_is_not_authorizable_and_applies_again() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let ledger = Arc::clone(engine.resources());
        let (events_tx, events) = mpsc::channel();
        let (w, writes) = drive(&engine, 1, Paths::new("p", &[], &[("art/s.png", true)]).shared(), 1, "w", &events_tx);
        assert_eq!(next(&events), "w prepared");
        assert_eq!(next(&events), "w held 1");
        let holder = ledger.reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(4))]).unwrap();
        let (p, reads) = drive(&engine, 2, Paths::new("p", &["art/s.png"], &[]).shared(), 6, "p", &events_tx);
        assert_eq!(next(&events), "p prepared");
        eventually("p waits", || engine.continuations().0 == 1);
        let outcome = || vec![(Resource::Outcomes, Need::count(1))];
        let (made_tx, made) = mpsc::channel();
        let (release_q, q_rx) = mpsc::channel::<()>();
        engine.submit(3, "q", reserving_body(outcome(), made_tx.clone(), q_rx)).unwrap();
        assert!(made.recv_timeout(WAIT).unwrap());
        assert_eq!(engine.aged(p), Some(true), "a grantable waiter ages as EA-09 says");
        let (_release_r1, r1_rx) = mpsc::channel::<()>();
        engine.submit(4, "r1", reserving_body(outcome(), made_tx.clone(), r1_rx)).unwrap();
        assert!(!made.recv_timeout(WAIT).unwrap(), "its earned need is kept");
        writes.send(Act::Claim(0)).unwrap();
        assert_eq!(next(&events), "w claim 0 Ok(())", "a waiter holds no claim");
        let (release_r2, r2_rx) = mpsc::channel::<()>();
        engine.submit(5, "r2", reserving_body(outcome(), made_tx.clone(), r2_rx)).unwrap();
        assert!(made.recv_timeout(WAIT).unwrap(), "inert while it is not grantable");
        assert_eq!(engine.aged(p), Some(true), "neither reset nor discarded");
        writes.send(Act::Unclaim(0)).unwrap();
        assert_eq!(next(&events), "w unclaimed 0");
        let (_release_r3, r3_rx) = mpsc::channel::<()>();
        engine.submit(6, "r3", reserving_body(outcome(), made_tx, r3_rx)).unwrap();
        assert!(!made.recv_timeout(WAIT).unwrap(), "applied again once grantable");
        drop((holder, release_q, release_r2));
        assert_eq!(next(&events), "p held 6");
        assert_eq!(engine.authority(p), Some((false, Some(true))));
        end_all(&engine, &[(w, &writes), (p, &reads)]);
    }

    /// EA-02-WP2-C1 (claim lifetimes): reads released once nothing is left
    /// to read no longer exclude a write of their entry, while the holder
    /// goes on holding its job's other claims.
    #[test]
    fn released_reads_no_longer_exclude_a_write() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let (events_tx, events) = mpsc::channel();
        let (r, read) = drive(
            &engine,
            1,
            Paths::new("p", &["art/x.png"], &[("out/x.7z", false)]).shared(),
            1,
            "r",
            &events_tx,
        );
        assert_eq!(next(&events), "r prepared");
        assert_eq!(next(&events), "r held 1");
        read.send(Act::Claim(0)).unwrap();
        assert_eq!(next(&events), "r claim 0 Ok(())");
        let (w, writes) = drive(&engine, 2, Paths::new("p", &["out/x.7z"], &[("art/x.png", true)]).shared(), 1, "w", &events_tx);
        assert_eq!(next(&events), "w prepared");
        // F7: observed in the engine, not inferred from a quiet period.
        eventually("w waits", || engine.continuations().0 == 1);
        assert_eq!(engine.eligible(w), Some(false), "its read of r's held write");
        assert!(events.try_recv().is_err(), "its read of r's held write");
        read.send(Act::Unread).unwrap();
        assert_eq!(next(&events), "r unread");
        assert_eq!(engine.eligible(w), Some(false), "r's write is still held");
        assert!(events.try_recv().is_err(), "r's write is still held");
        read.send(Act::Unclaim(0)).unwrap();
        assert_eq!(two(&events), ["r unclaimed 0".to_owned(), "w held 1".to_owned()]);
        writes.send(Act::Claim(0)).unwrap();
        assert_eq!(next(&events), "w claim 0 Ok(())", "r's reads were released");
        assert_eq!(engine.authority(r), Some((false, Some(true))));
        end_all(&engine, &[(r, &read), (w, &writes)]);
    }

    /// EA-02-WP2-C1 H (N1): asked again with the footprint it holds, a job
    /// waits for capacity under it, never for its own claims; asked with
    /// another footprint while it holds one, or with one of another project,
    /// it is refused at once and keeps what it held, so no holder ever waits
    /// holding claims.
    #[test]
    fn a_repeated_authorization_reuses_its_claims_and_never_waits_holding_them() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let (events_tx, events) = mpsc::channel();
        let footprint = Paths::new("p", &["art/x.png"], &[]).shared();
        let (h, held) = drive(&engine, 1, Arc::clone(&footprint), 1, "h", &events_tx);
        assert_eq!(next(&events), "h prepared");
        assert_eq!(next(&events), "h held 1");
        held.send(Act::Authorize(Arc::clone(&footprint))).unwrap();
        assert_eq!(next(&events), "h held 1", "its own claims never hold it up");
        assert_eq!(engine.authority(h), Some((false, Some(true))));
        let (w, writes) = drive(&engine, 2, Paths::new("p", &[], &[("art/x.png", true)]).shared(), 1, "w", &events_tx);
        assert_eq!(next(&events), "w prepared");
        assert_eq!(next(&events), "w held 1");
        writes.send(Act::Claim(0)).unwrap();
        assert_eq!(next(&events), format!("w claim 0 Err(Conflict {{ job: {h} }})"));
        held.send(Act::Authorize(Paths::new("p", &["art/y.png"], &[]).shared())).unwrap();
        assert_eq!(next(&events), "h Unauthorized");
        assert_eq!(engine.authority(h), Some((false, Some(true))), "it keeps what it held");
        writes.send(Act::Claim(0)).unwrap();
        assert_eq!(next(&events), format!("w claim 0 Err(Conflict {{ job: {h} }})"));
        let (other_tx, other_rx) = mpsc::channel();
        let x = engine
            .submit_gated(3, "p", driven(Paths::new("q", &["z.png"], &[]).shared(), 1, "x", events_tx.clone(), other_rx))
            .unwrap()
            .id;
        authorize_gated(&engine, x);
        assert_eq!(next(&events), "x prepared");
        assert_eq!(next(&events), "x Unauthorized", "a footprint of another project");
        assert_eq!(engine.authority(x), Some((false, Some(false))));
        assert_eq!(engine.footprint_owners(h), Some(3), "the engine's, its continuation's and the test's: nothing copied");
        end_all(&engine, &[(h, &held), (w, &writes), (x, &other_tx)]);
    }

    /// A footprint of `paths` that reports, as its last owner drops it,
    /// whether the engine's table was locked by the dropping thread: never
    /// free in that case, while another thread holds it only briefly.
    struct Witness {
        paths: Paths,
        shared: Arc<Shared>,
        dropped: Sender<bool>,
    }

    impl Witness {
        fn new(engine: &Engine, paths: Paths, dropped: &Sender<bool>) -> Arc<dyn Footprint> {
            Arc::new(Witness {
                paths,
                shared: Arc::clone(&engine.shared),
                dropped: dropped.clone(),
            })
        }
    }

    impl Drop for Witness {
        fn drop(&mut self) {
            let free = (0..500).any(|_| {
                let free = !matches!(self.shared.table.try_lock(), Err(std::sync::TryLockError::WouldBlock));
                if !free {
                    thread::sleep(Duration::from_millis(1));
                }
                free
            });
            let _ = self.dropped.send(!free);
        }
    }

    impl Footprint for Witness {
        fn binding(&self) -> Binding<'_> {
            self.paths.binding()
        }

        fn whole(&self) -> bool {
            self.paths.whole()
        }

        fn reads(&self, path: &str, beneath: bool, names: crate::durable::Names) -> bool {
            self.paths.reads(path, beneath, names)
        }

        fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
            self.paths.writes(visit)
        }

        fn planned(&self, index: usize) -> Option<(&str, bool)> {
            self.paths.planned(index)
        }

        fn hold_write(&self, engaged: &Engaged, index: usize, held: bool) {
            self.paths.hold_write(engaged, index, held);
        }

        fn release_reads(&self, engaged: &Engaged) {
            self.paths.release_reads(engaged);
        }

        fn grant_reads(&self, engaged: &Engaged) {
            self.paths.grant_reads(engaged);
        }
    }

    /// A footprint a wait carried and the job will never hold is dropped by
    /// the worker after it unlocks the table, never under the lock, on each
    /// of the waits' early exits: a wait for authority by a job that is not
    /// phased (a capacity wait), one refused as unauthorized, and a claim
    /// wait a stop ended.
    #[test]
    fn a_footprint_the_job_will_not_hold_is_never_dropped_under_the_lock() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let (dropped_tx, dropped) = mpsc::channel();

        let mut carried = Some(Witness::new(&engine, Paths::new("p", &["a.png"], &[]), &dropped_tx));
        let unphased = engine
            .submit(
                1,
                "p",
                stepped(move |_, completion| match completion {
                    Completion::Started => Ok(Some(Wait::Authorize {
                        needs: vec![(Resource::Outcomes, Need::count(1))],
                        footprint: carried.take().unwrap(),
                    })),
                    Completion::Reserved(_) => Ok(None),
                    other => Err(format!("{other:?}")),
                }),
            )
            .unwrap()
            .id;
        assert_eq!(dropped.recv_timeout(WAIT), Ok(false), "a job that is not phased");
        assert_eq!(settled_state(&engine, unphased), JobState::Succeeded);

        let (events_tx, events) = mpsc::channel();
        let (h, held) = drive(&engine, 2, Paths::new("p", &["art/x.png"], &[("out/x.7z", false)]).shared(), 1, "h", &events_tx);
        assert_eq!(next(&events), "h prepared");
        assert_eq!(next(&events), "h held 1");
        held.send(Act::Authorize(Witness::new(&engine, Paths::new("p", &["art/y.png"], &[]), &dropped_tx))).unwrap();
        assert_eq!(next(&events), "h Unauthorized");
        assert_eq!(dropped.recv_timeout(WAIT), Ok(false), "an unauthorized wait for authority");

        engine.cancel(h).unwrap();
        held.send(Act::WaitClaimWith(Witness::new(&engine, Paths::new("p", &["art/x.png"], &[("out/x.7z", false)]), &dropped_tx)))
            .unwrap();
        assert_eq!(next(&events), "h Stopped");
        assert_eq!(dropped.recv_timeout(WAIT), Ok(false), "a claim wait a stop ended");
        end_all(&engine, &[(h, &held)]);
    }

    /// R1-NBF-6: a claim wait installing a footprint bound to another
    /// project than the job's is refused as unauthorized, as a wait for
    /// authority is, whatever its claims' paths, and installs nothing.
    #[test]
    fn a_claim_never_installs_a_footprint_of_another_project() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let (events_tx, events) = mpsc::channel();
        let (acts, acts_rx) = mpsc::channel();
        let x = engine
            .submit_gated(1, "p", driven(Paths::new("p", &["a.png"], &[]).shared(), 1, "x", events_tx.clone(), acts_rx))
            .unwrap()
            .id;
        authorize_gated(&engine, x);
        assert_eq!(next(&events), "x prepared");
        assert_eq!(next(&events), "x held 1");
        acts.send(Act::Unread).unwrap();
        assert_eq!(next(&events), "x unread");
        let mut table = engine.shared.lock();
        let held = table.jobs.get_mut(&x).unwrap().footprint.take();
        let foreign = Paths::new("q", &[], &[("out/x.7z", false)]).shared();
        assert_eq!(table.try_claim(x, 0, Some(&foreign)), Err(ClaimRefused::Unauthorized));
        assert!(table.jobs[&x].footprint.is_none(), "nothing installed");
        table.jobs.get_mut(&x).unwrap().footprint = held;
        drop(table);
        drop(foreign);
        end_all(&engine, &[(x, &acts)]);
    }

    /// EA-02-WP2-C1 J: declaring the phase authorizes nothing physical. A
    /// phased job holding no footprint is refused every write claim and
    /// every physical call of an operation it owns; holding its footprint,
    /// the call is authorized. A granted job's claims are its grant's.
    #[test]
    fn declaring_the_phase_authorizes_no_physical_call_or_write_claim() {
        let engine = engine_with(4, 16, capacities(8, 10, 0));
        let (tx, rx) = mpsc::channel();
        let footprint = Paths::new("p", &["x.png"], &[]).shared();
        let mut owned = None;
        let id = engine
            .submit_gated(
                1,
                "p",
                phased(move |execution, completion| match completion {
                    Completion::Authorized(_) => {
                        owned = Some(execution.own("g", "x").map_err(|error| format!("{error:?}"))?.into_authority());
                        let unheld = (execution.claim_write(0), execution.issue(issue_scope("x")).err());
                        tx.send(format!("{unheld:?}")).unwrap();
                        Ok(Some(Wait::Authorize {
                            needs: vec![(Resource::Outcomes, Need::count(1))],
                            footprint: Arc::clone(&footprint),
                        }))
                    }
                    Completion::Reserved(reservation) => {
                        tx.send(format!("{:?}", execution.issue(issue_scope("x")).err())).unwrap();
                        drop((reservation, owned.take()));
                        Ok(None)
                    }
                    other => Err(format!("{other:?}")),
                }),
            )
            .unwrap()
            .id;
        authorize_gated(&engine, id);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), "(Err(Unauthorized), Some(NotOwned))");
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), "None", "authorized under its footprint");
        wait_for_state(&engine, id, JobState::Succeeded);
        let (granted_tx, granted_rx) = mpsc::channel();
        let g = engine
            .submit(
                2,
                "p",
                stepped(move |execution, _| {
                    granted_tx.send(execution.claim_write(0)).unwrap();
                    Ok(None)
                }),
            )
            .unwrap()
            .id;
        assert_eq!(granted_rx.recv_timeout(WAIT).unwrap(), Ok(()));
        wait_for_state(&engine, g, JobState::Succeeded);
        assert!(engine.join().settled());
    }

    /// EA-11: a write claim refused for a conflict is waited for, holding
    /// nothing and no worker; the wait is decided again as soon as the
    /// excluding read is released, and a cancelled waiter is stopped at once.
    #[test]
    fn a_refused_claim_is_waited_for_and_granted_once_the_excluding_read_is_released() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let (events_tx, events) = mpsc::channel();
        let (r, read) = drive(&engine, 1, Paths::new("p", &["art/x.png"], &[]).shared(), 1, "r", &events_tx);
        assert_eq!(next(&events), "r prepared");
        assert_eq!(next(&events), "r held 1");
        let writer = || Paths::new("p", &[], &[("art/x.png", true)]).shared();
        let (w, writes) = drive(&engine, 2, writer(), 1, "w", &events_tx);
        assert_eq!(next(&events), "w prepared");
        assert_eq!(next(&events), "w held 1");
        let (v, cancelled) = drive(&engine, 3, writer(), 1, "v", &events_tx);
        assert_eq!(next(&events), "v prepared");
        assert_eq!(next(&events), "v held 1");
        writes.send(Act::WaitClaim(0)).unwrap();
        cancelled.send(Act::WaitClaim(0)).unwrap();
        eventually("both wait for their claims", || engine.authority_waiters() == (2, 0));
        assert!(events.try_recv().is_err(), "granted beside the read");
        engine.cancel(v).unwrap();
        assert_eq!(next(&events), "v Stopped");
        assert_eq!(engine.authority_waiters(), (1, 0));
        read.send(Act::Unread).unwrap();
        assert_eq!(two(&events), ["r unread".to_owned(), "w Claimed".to_owned()]);
        assert_eq!(engine.authority_waiters(), (0, 0));
        end_all(&engine, &[(r, &read), (w, &writes), (v, &cancelled)]);
    }

    /// A continuation that reads the settlement epoch, reports
    /// `"observed"`, waits for `gate` (the records it would read), and then
    /// waits for the settlement of operation `x` of generation `g`,
    /// reporting how the wait ended.
    fn awaiting_settlement(gate: Receiver<()>, events: Sender<String>) -> Work {
        stepped(move |execution, completion| match completion {
            Completion::Started => {
                let observed = execution.settlement_epoch();
                events.send("observed".to_owned()).unwrap();
                gate.recv_timeout(WAIT).map_err(|error| error.to_string())?;
                Ok(Some(Wait::Settle {
                    generation: Arc::from("g"),
                    operation: Arc::from("x"),
                    observed,
                }))
            }
            other => {
                events.send(format!("{other:?}")).unwrap();
                Ok(None)
            }
        })
    }

    /// A job owning operation `x` of generation `g` until `end` ends.
    fn owning_x(engine: &Engine, submission: u64, end: Receiver<()>) -> u64 {
        let (owned_tx, owned) = mpsc::channel();
        let id = engine
            .submit(
                submission,
                "q",
                work(move |execution| {
                    let _owned = execution.own("g", "x").unwrap();
                    owned_tx.send(()).unwrap();
                    let _ = end.recv_timeout(WAIT);
                    Ok(())
                }),
            )
            .unwrap()
            .id;
        owned.recv_timeout(WAIT).unwrap();
        id
    }

    /// EA-13: a settlement wait ends at once where no job owns the
    /// operation, else when its ownership ends (or one of its writes
    /// commits), holding no worker meanwhile; an ownership ended between the
    /// waiter's read and its wait is never missed; a cancelled waiter is
    /// stopped.
    #[test]
    fn a_settlement_wait_ends_with_the_owner_and_never_misses_an_earlier_end() {
        let engine = engine_with(4, 16, capacities(8, 10, 0));
        let (events_tx, events) = mpsc::channel::<String>();
        let open = || {
            let (go, gate) = mpsc::channel::<()>();
            go.send(()).unwrap();
            gate
        };
        let s = engine.submit(1, "p", awaiting_settlement(open(), events_tx.clone())).unwrap().id;
        assert_eq!(next(&events), "observed");
        assert_eq!(next(&events), "Unowned", "nothing can settle an unowned obligation");
        wait_for_state(&engine, s, JobState::Succeeded);

        let (end_owner, end) = mpsc::channel::<()>();
        let o = owning_x(&engine, 2, end);
        let s = engine.submit(3, "p", awaiting_settlement(open(), events_tx.clone())).unwrap().id;
        assert_eq!(next(&events), "observed");
        eventually("it waits", || engine.authority_waiters() == (0, 1));
        assert!(events.try_recv().is_err());
        drop(end_owner);
        assert_eq!(next(&events), "Settled");
        wait_for_state(&engine, o, JobState::Succeeded);
        wait_for_state(&engine, s, JobState::Succeeded);

        // The ownership ends after the waiter read the records it acts on
        // and before it waits: the advanced epoch settles it, not Unowned.
        let (end_owner, end) = mpsc::channel::<()>();
        let o = owning_x(&engine, 4, end);
        let (go, gate) = mpsc::channel::<()>();
        let s = engine.submit(5, "p", awaiting_settlement(gate, events_tx.clone())).unwrap().id;
        assert_eq!(next(&events), "observed");
        drop(end_owner);
        wait_for_state(&engine, o, JobState::Succeeded);
        go.send(()).unwrap();
        assert_eq!(next(&events), "Settled");
        wait_for_state(&engine, s, JobState::Succeeded);

        let (end_owner, end) = mpsc::channel::<()>();
        let o = owning_x(&engine, 6, end);
        let s = engine.submit(7, "p", awaiting_settlement(open(), events_tx.clone())).unwrap().id;
        assert_eq!(next(&events), "observed");
        eventually("it waits", || engine.authority_waiters() == (0, 1));
        engine.cancel(s).unwrap();
        assert_eq!(next(&events), "Stopped");
        assert_eq!(engine.authority_waiters(), (0, 0));
        drop(end_owner);
        wait_for_state(&engine, o, JobState::Succeeded);
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
    }

    /// F1: a footprint granted past an older waiter is installed before
    /// anything is aged, so a waiter it excludes is not aged by that grant;
    /// it becomes eligible again, unaged, once the footprint is given up.
    #[test]
    fn a_grant_excluding_an_older_waiter_never_ages_it() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let ledger = Arc::clone(engine.resources());
        let (events_tx, events) = mpsc::channel();
        let holder = ledger.reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(5))]).unwrap();
        let (p, reads) = drive(&engine, 1, Paths::new("p", &["art/s.png"], &[]).shared(), 6, "p", &events_tx);
        assert_eq!(next(&events), "p prepared");
        eventually("p waits", || engine.continuations().0 == 1);
        let whole = Paths {
            whole: true,
            ..Paths::new("p", &[], &[])
        };
        let (l, lifecycle) = drive(&engine, 2, whole.shared(), 1, "l", &events_tx);
        assert_eq!(next(&events), "l prepared");
        assert_eq!(next(&events), "l held 1");
        assert_eq!(engine.eligible(p), Some(false));
        assert_eq!(engine.aged(p), Some(false), "not aged by the grant that excludes it");
        let outcome = || vec![(Resource::Outcomes, Need::count(1))];
        let (made_tx, made) = mpsc::channel();
        let (release_r, r_rx) = mpsc::channel::<()>();
        engine.submit(3, "r", reserving_body(outcome(), made_tx.clone(), r_rx)).unwrap();
        assert!(made.recv_timeout(WAIT).unwrap(), "an excluded waiter keeps nothing");
        lifecycle.send(Act::End).unwrap();
        wait_for_state(&engine, l, JobState::Succeeded);
        assert_eq!(engine.eligible(p), Some(true));
        assert_eq!(engine.aged(p), Some(false));
        drop((holder, release_r));
        assert_eq!(next(&events), "p held 6");
        end_all(&engine, &[(p, &reads), (l, &lifecycle)]);
    }

    /// F1: when a grant in a look installs a footprint excluding an older
    /// aged waiter whose need the look was keeping, what the look keeps is
    /// rebuilt, so the excluded waiter's need is not kept from later
    /// requests by a stale barrier; its earned ageing stays, inert, and
    /// applies again once the footprint is given up.
    #[test]
    fn a_waiter_excluded_within_a_look_keeps_no_stale_barrier() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let ledger = Arc::clone(engine.resources());
        let (events_tx, events) = mpsc::channel();
        let holder = ledger.reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(5))]).unwrap();
        let database = ledger
            .reserve(Class::Ordinary, &[(Resource::DatabaseRequests, Need::count(8))])
            .unwrap();
        let (p, reads) = drive(&engine, 1, Paths::new("p", &["art/s.png"], &[]).shared(), 6, "p", &events_tx);
        assert_eq!(next(&events), "p prepared");
        eventually("p waits", || engine.continuations().0 == 1);
        let outcome = || vec![(Resource::Outcomes, Need::count(1))];
        let (made_tx, made) = mpsc::channel();
        let (release_q, q_rx) = mpsc::channel::<()>();
        engine.submit(2, "q", reserving_body(outcome(), made_tx.clone(), q_rx)).unwrap();
        assert!(made.recv_timeout(WAIT).unwrap());
        assert_eq!(engine.aged(p), Some(true));
        let whole = Paths {
            whole: true,
            ..Paths::new("p", &[], &[])
        };
        let (l, lifecycle) = drive_with(
            &engine,
            3,
            whole.shared(),
            vec![(Resource::DatabaseRequests, Need::count(1))],
            "l",
            &events_tx,
        );
        assert_eq!(next(&events), "l prepared");
        eventually("l waits", || engine.continuations().0 == 2);
        // One look: p is kept ahead, then l is granted and excludes it.
        drop(database);
        assert_eq!(next(&events), "l held 0");
        assert_eq!(engine.eligible(p), Some(false));
        assert_eq!(engine.aged(p), Some(true), "earned ageing is kept, inert");
        let (release_r, r_rx) = mpsc::channel::<()>();
        engine.submit(4, "r", reserving_body(outcome(), made_tx.clone(), r_rx)).unwrap();
        assert!(made.recv_timeout(WAIT).unwrap(), "no stale barrier for the excluded waiter");
        lifecycle.send(Act::End).unwrap();
        wait_for_state(&engine, l, JobState::Succeeded);
        assert_eq!(engine.eligible(p), Some(true));
        let (_release_s, s_rx) = mpsc::channel::<()>();
        engine.submit(5, "s", reserving_body(outcome(), made_tx, s_rx)).unwrap();
        assert!(!made.recv_timeout(WAIT).unwrap(), "the earned ageing applies again");
        drop((holder, release_q, release_r));
        assert_eq!(next(&events), "p held 6");
        end_all(&engine, &[(p, &reads), (l, &lifecycle)]);
    }

    /// EA-14: a protected restoration, not under its project's grant, claims
    /// the write of the entry it recreates before it is issued. While a live
    /// reader holds that entry the claim waits, holding nothing else, and a
    /// stop does not end it (protected work); it is granted once the read is
    /// released, and while it holds the claim a later reader of that entry
    /// waits until the restoration gives the claim up.
    #[test]
    fn a_protected_restoration_claim_waits_for_a_live_reader_and_excludes_later_ones() {
        use resources::Capacity;
        let base = capacities(8, 10, 0);
        let engine = engine_with(
            6,
            16,
            Capacities::new(Resource::ALL.map(|resource| {
                let capacity = if resource == Resource::Continuations {
                    Capacity::counted(8, 3)
                } else {
                    base.get(resource)
                };
                (resource, capacity)
            })),
        );
        let (events_tx, events) = mpsc::channel();
        let entry = "art/x.png";
        let (r, read) = drive(&engine, 1, Paths::new("p", &[entry], &[]).shared(), 1, "r", &events_tx);
        assert_eq!(next(&events), "r prepared");
        assert_eq!(next(&events), "r held 1");

        // A parent holding no grant (phased) enters the restoration as a
        // protected child of an operation it owns, then joins it.
        let (hold_tx, hold) = mpsc::channel::<()>();
        let mut child = Some((events_tx.clone(), hold));
        let parent = engine
            .submit_gated(
                2,
                "p",
                phased(move |execution, completion| match completion {
                    Completion::Authorized(specification) => {
                        drop(specification);
                        let authority = execution.own("g", "x").map_err(|e| format!("{e:?}"))?.into_authority();
                        let unit = execution
                            .reserve(Class::Protected, &[(Resource::Continuations, Need::count(1))])
                            .map_err(|e| e.to_string())?;
                        let (events, hold) = child.take().ok_or("entered twice")?;
                        execution
                            .enter_child(authority, unit, move |authority, _| {
                                let mut held = Some(authority);
                                let restoring = Paths::new("p", &[], &[(entry, false)]).shared();
                                Box::new(Stepped {
                                    step: move |execution: &Execution<'_>, completion: Completion| match completion {
                                        Completion::Started => Ok(Some(Wait::Claim {
                                            index: 0,
                                            footprint: Some(Arc::clone(&restoring)),
                                        })),
                                        other => {
                                            events.send(format!("c {other:?}")).unwrap();
                                            if matches!(other, Completion::Claimed) {
                                                let _ = hold.recv_timeout(WAIT);
                                                execution.release_recovered();
                                            }
                                            drop(held.take());
                                            Ok(None)
                                        }
                                    },
                                })
                            })
                            .map_err(|refused| format!("{:?}", refused.why))?;
                        Ok(Some(Wait::Join))
                    }
                    Completion::Joined => Ok(None),
                    other => Err(format!("{other:?}")),
                }),
            )
            .unwrap()
            .id;
        authorize_gated(&engine, parent);
        eventually("the restoration waits for its claim", || engine.authority_waiters() == (1, 0));
        engine.cancel(parent).unwrap();
        assert_eq!(engine.authority_waiters(), (1, 0), "a stop does not end protected work");
        assert!(events.try_recv().is_err(), "claimed beside the read");

        read.send(Act::Unread).unwrap();
        assert_eq!(two(&events), ["c Claimed".to_owned(), "r unread".to_owned()]);
        let (r2, reads2) = drive(&engine, 3, Paths::new("p", &[entry], &[]).shared(), 1, "r2", &events_tx);
        assert_eq!(next(&events), "r2 prepared");
        eventually("r2 waits", || engine.continuations().0 == 1);
        assert_eq!(engine.eligible(r2), Some(false), "excluded by the restoration's claim");
        drop(hold_tx);
        assert_eq!(next(&events), "r2 held 1");
        eventually("the parent settles", || !matches!(state(&engine, parent), JobState::Queued | JobState::Running));
        end_all(&engine, &[(r, &read), (r2, &reads2)]);
    }

    /// A job holding a grant narrower than its project's (a category
    /// deletion's own grant) is not covered by it for a binding-scoped write
    /// claim naming no project: the vacating of a directory waits while a
    /// live reader holds an entry beneath it, is granted once the read is
    /// released, and while held excludes a later reader beneath it until the
    /// job ends. A reader of an unrelated entry of the same binding is never
    /// excluded.
    #[test]
    fn a_narrow_grants_vacating_claim_and_a_live_reader_exclude_each_other_in_both_orders() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let (events_tx, events) = mpsc::channel();
        let (r, read) = drive(&engine, 1, Paths::new("p", &["cat/x.png"], &[]).shared(), 1, "r", &events_tx);
        assert_eq!(next(&events), "r prepared");
        assert_eq!(next(&events), "r held 1");

        let (hold_tx, hold) = mpsc::channel::<()>();
        let claimer = events_tx.clone();
        let vacating: Arc<dyn Footprint> = Arc::new(Paths {
            project: "",
            directory: "p",
            ..Paths::new("p", &[], &[("cat", true)])
        });
        let granted = engine
            .submit(
                2,
                "category:p:1",
                Work::Continuation(Box::new(Stepped {
                    step: move |_: &Execution<'_>, completion: Completion| match completion {
                        Completion::Started => Ok(Some(Wait::Claim {
                            index: 0,
                            footprint: Some(Arc::clone(&vacating)),
                        })),
                        other => {
                            claimer.send(format!("c {other:?}")).unwrap();
                            let _ = hold.recv_timeout(WAIT);
                            Ok(None)
                        }
                    },
                })),
            )
            .unwrap()
            .id;
        eventually("the claim waits for the live read", || engine.authority_waiters().0 == 1);
        assert!(events.try_recv().is_err(), "never claimed beside the read");
        let (u, unrelated) = drive(&engine, 3, Paths::new("p", &["other/y.png"], &[]).shared(), 1, "u", &events_tx);
        assert_eq!(two(&events), ["u held 1".to_owned(), "u prepared".to_owned()]);

        read.send(Act::Unread).unwrap();
        assert_eq!(two(&events), ["c Claimed".to_owned(), "r unread".to_owned()]);
        let (r2, reads2) = drive(&engine, 4, Paths::new("p", &["cat/z.png"], &[]).shared(), 1, "r2", &events_tx);
        assert_eq!(next(&events), "r2 prepared");
        eventually("r2 waits", || engine.eligible(r2) == Some(false));
        drop(hold_tx);
        assert_eq!(next(&events), "r2 held 1");
        eventually("the granted job settles", || !matches!(state(&engine, granted), JobState::Queued | JobState::Running));
        end_all(&engine, &[(r, &read), (u, &unrelated), (r2, &reads2)]);
    }

    /// F3: authority given up judges again only the waiters the job giving
    /// it up excluded. A waiter excluded by two holders' writes stays
    /// excluded while either holds, whichever is recorded as excluding it;
    /// an unrelated footprint ending leaves it excluded; it is granted once
    /// both holders have given their writes up.
    #[test]
    fn giving_authority_up_judges_again_only_what_the_giver_excluded() {
        let engine = engine_with(6, 16, capacities(8, 10, 0));
        let (events_tx, events) = mpsc::channel();
        let writer = |path: &'static str| Paths::new("p", &[], &[(path, false)]).shared();
        let (a, a_acts) = drive(&engine, 1, writer("art/a.png"), 1, "a", &events_tx);
        assert_eq!(next(&events), "a prepared");
        assert_eq!(next(&events), "a held 1");
        let (b, b_acts) = drive(&engine, 2, writer("art/b.png"), 1, "b", &events_tx);
        assert_eq!(next(&events), "b prepared");
        assert_eq!(next(&events), "b held 1");
        a_acts.send(Act::Claim(0)).unwrap();
        assert_eq!(next(&events), "a claim 0 Ok(())");
        b_acts.send(Act::Claim(0)).unwrap();
        assert_eq!(next(&events), "b claim 0 Ok(())");
        let (r, reads) = drive(&engine, 3, Paths::new("p", &["art/a.png", "art/b.png"], &[]).shared(), 1, "r", &events_tx);
        assert_eq!(next(&events), "r prepared");
        eventually("r waits", || engine.continuations().0 == 1);
        assert_eq!(engine.eligible(r), Some(false));

        let (x, x_acts) = drive(&engine, 4, Paths::new("p", &["x/other.png"], &[]).shared(), 1, "x", &events_tx);
        assert_eq!(next(&events), "x prepared");
        assert_eq!(next(&events), "x held 1");
        x_acts.send(Act::End).unwrap();
        wait_for_state(&engine, x, JobState::Succeeded);
        assert_eq!(engine.eligible(r), Some(false), "an unrelated footprint ended");

        a_acts.send(Act::Unclaim(0)).unwrap();
        assert_eq!(next(&events), "a unclaimed 0");
        assert_eq!(engine.eligible(r), Some(false), "b's write is still held");
        assert!(events.try_recv().is_err(), "granted beside b's write");

        b_acts.send(Act::End).unwrap();
        assert_eq!(next(&events), "r held 1");
        end_all(&engine, &[(a, &a_acts), (b, &b_acts), (r, &reads), (x, &x_acts)]);
    }

    /// F3 measurement, run explicitly (`--ignored --nocapture`): one job
    /// holding 60 000 engaged writes beside 10 and then 50 waiters for
    /// authority, each reading one of those entries. Reports the claims, a
    /// claim and a release made beside the waiters (each release changes the
    /// authority epoch, so the next look judges every waiter again), the
    /// grant latency of a waiter whose entry is released, and an unrelated
    /// reservation. Each time is measured from the request to its reported
    /// effect, so it bounds the table-lock hold of the call and its look.
    #[test]
    #[ignore = "a measurement, run explicitly"]
    fn f3_one_large_footprint_beside_many_authority_waiters() {
        const WRITES: usize = 60_000;
        let paths: Vec<&'static str> =
            (0..=WRITES).map(|i| &*Box::leak(format!("w/{i:05}.png").into_boxed_str())).collect();
        let median = |mut times: Vec<Duration>| {
            times.sort();
            (times[times.len() / 2], times[times.len() - 1])
        };
        for waiters in [10usize, 50] {
            let engine = engine_with(12, 128, capacities(128, 256, 0));
            let (events_tx, events) = mpsc::channel();
            let writes: Vec<(&'static str, bool)> = paths.iter().map(|path| (*path, false)).collect();
            let (h, holder) = drive(&engine, 1, Paths::new("p", &[], &writes).shared(), 1, "h", &events_tx);
            assert_eq!(next(&events), "h prepared");
            assert_eq!(next(&events), "h held 1");
            let started = Instant::now();
            for index in 0..WRITES {
                holder.send(Act::Claim(index)).unwrap();
            }
            for index in 0..WRITES {
                assert_eq!(next(&events), format!("h claim {index} Ok(())"));
            }
            let claims = started.elapsed();

            let started = Instant::now();
            let mut readers = Vec::new();
            for k in 0..waiters {
                let path = paths[k * (WRITES / waiters)];
                let submission = 2 + u64::try_from(k).unwrap();
                readers.push(drive(&engine, submission, Paths::new("p", &[path], &[]).shared(), 1, "r", &events_tx));
            }
            for _ in 0..waiters {
                assert_eq!(next(&events), "r prepared");
            }
            eventually("every reader waits", || engine.continuations().0 == waiters);
            let queued = started.elapsed();
            for (id, _) in &readers {
                assert_eq!(engine.eligible(*id), Some(false));
            }

            // A claim and a release of an entry no waiter reads, beside them.
            let (mut claimed, mut released) = (Vec::new(), Vec::new());
            for _ in 0..9 {
                let started = Instant::now();
                holder.send(Act::Claim(WRITES)).unwrap();
                assert_eq!(next(&events), format!("h claim {WRITES} Ok(())"));
                claimed.push(started.elapsed());
                let started = Instant::now();
                holder.send(Act::Unclaim(WRITES)).unwrap();
                assert_eq!(next(&events), format!("h unclaimed {WRITES}"));
                // The release's look has judged every waiter again.
                assert_eq!(engine.eligible(readers[0].0), Some(false));
                released.push(started.elapsed());
            }

            // A waiter's entry released: it is granted.
            let mut granted = Vec::new();
            for k in 0..5.min(waiters) {
                let index = k * (WRITES / waiters);
                let started = Instant::now();
                holder.send(Act::Unclaim(index)).unwrap();
                assert_eq!(two(&events), ["h unclaimed ".to_owned() + &index.to_string(), "r held 1".to_owned()]);
                granted.push(started.elapsed());
            }

            // Unrelated work beside the waiters.
            let (made_tx, made) = mpsc::channel();
            let (release, release_rx) = mpsc::channel::<()>();
            let started = Instant::now();
            engine
                .submit(1_000, "elsewhere", reserving_body(vec![(Resource::Outcomes, Need::count(1))], made_tx, release_rx))
                .unwrap();
            assert!(made.recv_timeout(WAIT).unwrap());
            let unrelated = started.elapsed();
            drop(release);

            let (claimed, released, granted) = (median(claimed), median(released), median(granted));
            println!(
                "F3 writes={WRITES} waiters={waiters}: {WRITES} claims {claims:?} ({:?} each); {waiters} waiters queued {queued:?}; \
                 claim beside them median {:?} max {:?}; release and re-judge median {:?} max {:?}; \
                 release to grant median {:?} max {:?}; unrelated reservation {unrelated:?}",
                claims / u32::try_from(WRITES).unwrap(),
                claimed.0,
                claimed.1,
                released.0,
                released.1,
                granted.0,
                granted.1,
            );
            let mut participants: Vec<(u64, &Sender<Act>)> = vec![(h, &holder)];
            participants.extend(readers.iter().map(|(id, acts)| (*id, acts)));
            end_all(&engine, &participants);
        }
    }

    /// F3 measurement, run explicitly (`--ignored --nocapture`): authority
    /// waiters with substantial read sets beside one job planning 60 000
    /// writes, first with none of them engaged (the waiters, authorizable,
    /// wait for ordinary capacity held elsewhere), then with all of them
    /// engaged (each waiter also reads one of them, so it waits for its
    /// authority). Reports, each from its request to its reported effect: the
    /// waiters' queuing, status reads, a claim and a release beside them, an
    /// unrelated footprint given up beside them (every waiter judged again in
    /// full at the next look), an unrelated ordinary reservation, a protected
    /// reservation, a waiter's cancellation, and the grant of every remaining
    /// waiter once what held them is given up.
    #[test]
    #[ignore = "a measurement, run explicitly"]
    fn f3_planned_and_engaged_writes_beside_substantial_read_sets() {
        const WRITES: usize = 60_000;
        const OUTCOMES: usize = 256;
        const PROTECTED: usize = 16;
        let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
        let writes: Vec<(&'static str, bool)> = (0..=WRITES).map(|i| (leak(format!("w/{i:05}.png")), false)).collect();
        let median = |mut times: Vec<Duration>| {
            times.sort();
            (times[times.len() / 2], times[times.len() - 1])
        };
        for (waiters, reads_each) in [(10usize, 20_000usize), (50, 4_000)] {
            let sets: Vec<Vec<&'static str>> = (0..waiters)
                .map(|k| {
                    let mut reads: Vec<&'static str> =
                        (0..reads_each - 1).map(|j| leak(format!("r/{k:02}/{j:05}.png"))).collect();
                    reads.push(writes[k * (WRITES / waiters)].0);
                    reads
                })
                .collect();
            for engaged in [false, true] {
                let engine = engine_with(12, 128, capacities(128, OUTCOMES, PROTECTED));
                let ledger = Arc::clone(engine.resources());
                let (events_tx, events) = mpsc::channel();
                let (h, holder) = drive(&engine, 1, Paths::new("p", &[], &writes).shared(), 1, "h", &events_tx);
                assert_eq!(next(&events), "h prepared");
                assert_eq!(next(&events), "h held 1");
                let started = Instant::now();
                if engaged {
                    for index in 0..WRITES {
                        holder.send(Act::Claim(index)).unwrap();
                    }
                    for index in 0..WRITES {
                        assert_eq!(next(&events), format!("h claim {index} Ok(())"));
                    }
                }
                let claims = started.elapsed();
                // Every free ordinary outcome unit, so that authorizable
                // waiters wait for capacity.
                let exhausted = (!engaged).then(|| {
                    ledger
                        .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(OUTCOMES - PROTECTED - 1))])
                        .unwrap()
                });

                // While the waiters arrive, another thread reads a status
                // every half millisecond: its slowest read bounds how long
                // the table lock was held at once during their arrival.
                let mut readers = Vec::new();
                let arriving = AtomicBool::new(true);
                let (queued, (arrival_status, probes)) = thread::scope(|scope| {
                    let probe = scope.spawn(|| {
                        let (mut slowest, mut probes) = (Duration::ZERO, 0u32);
                        while arriving.load(Ordering::Acquire) {
                            let started = Instant::now();
                            engine.status(h).unwrap();
                            slowest = slowest.max(started.elapsed());
                            probes += 1;
                            thread::sleep(Duration::from_micros(500));
                        }
                        (slowest, probes)
                    });
                    let started = Instant::now();
                    for (k, reads) in sets.iter().enumerate() {
                        let submission = 2 + u64::try_from(k).unwrap();
                        readers.push(drive(&engine, submission, Paths::new("p", reads, &[]).shared(), 1, "r", &events_tx));
                    }
                    for _ in 0..waiters {
                        assert_eq!(next(&events), "r prepared");
                    }
                    eventually("every reader waits", || engine.continuations().0 == waiters);
                    let queued = started.elapsed();
                    arriving.store(false, Ordering::Release);
                    (queued, probe.join().unwrap())
                });
                for (id, _) in &readers {
                    assert_eq!(engine.eligible(*id), Some(!engaged));
                }

                let mut status = Vec::new();
                for round in 0..20 {
                    let started = Instant::now();
                    let snapshot = engine.status(readers[round % waiters].0).unwrap();
                    status.push(started.elapsed());
                    assert_eq!(snapshot.state, JobState::Running);
                }

                // A claim and a release of an entry no waiter reads.
                let (mut claimed, mut released) = (Vec::new(), Vec::new());
                for _ in 0..9 {
                    let started = Instant::now();
                    holder.send(Act::Claim(WRITES)).unwrap();
                    assert_eq!(next(&events), format!("h claim {WRITES} Ok(())"));
                    claimed.push(started.elapsed());
                    let started = Instant::now();
                    holder.send(Act::Unclaim(WRITES)).unwrap();
                    assert_eq!(next(&events), format!("h unclaimed {WRITES}"));
                    assert_eq!(engine.eligible(readers[0].0), Some(!engaged));
                    released.push(started.elapsed());
                }

                // An unrelated footprint of the project granted and given up:
                // its end changes the authority epoch without narrowing, so
                // the next look judges every waiter again in full.
                let mut ended = Vec::new();
                for round in 0..5u64 {
                    let (x, acts) = drive_with(
                        &engine,
                        1_000 + round,
                        Paths::new("p", &["x/other.png"], &[]).shared(),
                        vec![(Resource::DatabaseRequests, Need::count(1))],
                        "x",
                        &events_tx,
                    );
                    assert_eq!(next(&events), "x prepared");
                    assert_eq!(next(&events), "x held 0");
                    let started = Instant::now();
                    acts.send(Act::End).unwrap();
                    eventually("x ends", || state(&engine, x) == JobState::Succeeded);
                    assert_eq!(engine.eligible(readers[waiters - 1].0), Some(!engaged));
                    ended.push(started.elapsed());
                }

                let (made_tx, made) = mpsc::channel();
                let (release, release_rx) = mpsc::channel::<()>();
                let started = Instant::now();
                engine
                    .submit(
                        2_000,
                        "elsewhere",
                        reserving_body(vec![(Resource::DatabaseRequests, Need::count(1))], made_tx, release_rx),
                    )
                    .unwrap();
                assert!(made.recv_timeout(WAIT).unwrap());
                let unrelated = started.elapsed();
                drop(release);

                let (served_tx, served) = mpsc::channel();
                let (release, release_rx) = mpsc::channel::<()>();
                let started = Instant::now();
                engine
                    .submit(
                        2_001,
                        "settling",
                        holding(vec![(Resource::Outcomes, Need::count(1))], Class::Protected, served_tx, "protected", release_rx),
                    )
                    .unwrap();
                assert_eq!(served.recv_timeout(WAIT).unwrap(), "protected");
                let protected = started.elapsed();
                drop(release);

                let started = Instant::now();
                engine.cancel(readers[waiters - 1].0).unwrap();
                assert_eq!(next(&events), "r Stopped");
                let cancelled = started.elapsed();

                // Every remaining waiter granted once what held it is given
                // up: the ordinary capacity, or the holder's engaged writes.
                // Timed to the engine's grants, not to the participants'
                // reports: each granted participant then blocks a worker, so
                // more of them than there are workers report only as others
                // end.
                let started = Instant::now();
                match exhausted {
                    Some(exhausted) => drop(exhausted),
                    None => holder.send(Act::End).unwrap(),
                }
                eventually("every remaining waiter is granted", || engine.continuations().0 == 0);
                let granted = started.elapsed();

                let (status, claimed, released, ended) = (median(status), median(claimed), median(released), median(ended));
                println!(
                    "F3b writes={WRITES} engaged={engaged} waiters={waiters} reads={reads_each}: claims {claims:?}; \
                     waiters queued {queued:?} (slowest of {probes} status reads meanwhile {arrival_status:?}); \
                     status median {:?} max {:?}; claim beside median {:?} max {:?}; \
                     release beside median {:?} max {:?}; footprint ended and re-judged median {:?} max {:?}; \
                     unrelated reservation {unrelated:?}; protected reservation {protected:?}; cancellation {cancelled:?}; \
                     {} remaining waiters granted {granted:?}",
                    status.0,
                    status.1,
                    claimed.0,
                    claimed.1,
                    released.0,
                    released.1,
                    ended.0,
                    ended.1,
                    waiters - 1,
                );
                let mut participants: Vec<(u64, &Sender<Act>)> = vec![(h, &holder)];
                participants.extend(readers.iter().map(|(id, acts)| (*id, acts)));
                end_all(&engine, &participants);
            }
        }
    }
}
