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
//! - an execution slot is an execution thread, so at most `execution_threads`
//!   jobs run at once;
//! - a project grant is a running job of that project, so at most one job per
//!   project runs, and a project's jobs start in submission order.
//!
//! A job claims both grants atomically when an execution thread moves it from
//! `queued` to `running`, and holds them until its body has returned and the
//! job is settled. Stop requests, timeouts and a vanished client never release
//! them early.
//!
//! A codec grant is the third resource: a running job that holds one may run a
//! codec process, and at most `codec_slots` jobs hold one at once. A body asks
//! for it only when it is about to start a codec, after its own input
//! preparation, so a job still opening or reading its inputs never keeps
//! another job from the codec. Waiting for it can end only by obtaining it or
//! by a stop request. Every job acquires grants in the same order (execution
//! slot and project together, then the codec) and a codec holder waits for no
//! other grant, so the order cannot deadlock.
//!
//! Lifecycle: `queued` → `running` → `succeeded` | `failed` | `cancelled`, or
//! `queued` → `cancelled`. A terminal state is never changed. A body that
//! returns an error or panics settles as `failed`, even after a stop request,
//! so a stop never hides a failure. A body that returns successfully settles
//! as `cancelled` if a stop was accepted while it ran, else `succeeded`.
//!
//! **Execution gate.** A job admitted gated ([`Engine::submit_gated`]) stops
//! at its gate as soon as an execution thread selects it, holding its
//! execution slot and project grant, before its body runs at all. Only
//! [`Engine::proceed`] opens the gate: it names the job and the gate's token
//! and delivers the job's detailed specification in ordered bounded pages,
//! the last of them authorizing execution. The specification is declared at
//! the gate, not at admission, because the client builds it only once the
//! job holds its grants: the first page declares its size and affected
//! paths, which are validated against the limits and then fixed for that
//! gate, and every page is checked against them. Nothing is reserved for a
//! queued job. A partly delivered specification never authorizes anything. A stop (cancellation
//! or shutdown) while the job waits closes the gate for good: the body is
//! dropped without running, the pages received are released, and the job
//! settles `cancelled`, releasing its grants. Nothing here times out: the
//! client that holds the job decides when it proceeds or cancels. The gate
//! lets a client take further coordination of its own between the native
//! grant and execution; queued jobs hold no such coordination.
//!
//! **Registration wait.** A running body that must have a registration round
//! registered by its client presents the round's authority at the same gate
//! ([`Execution::await_registration`]) and waits there, still holding every
//! grant, until the client reports its attempt ([`Engine::registered`]) or
//! the session retires; a stop accepted before the presentation withholds
//! it. A report says only that the client's transaction attempt is over and how it ended; it is never authority for what the
//! attempt established, which the body reads from the durable records. As at
//! the execution gate nothing times out, so the client that holds the job,
//! and any coordination it took for it, decides when the wait ends.
//!
//! **Legacy bodies.** Until their migration, the Conversion and Workflow
//! Prompt bodies still execute in Node.js (`Work::LegacyBody`), but are
//! admitted, ordered, selected and granted here like every other job, so a
//! project never runs a native job and a legacy body at once. Gated and
//! without a specification, such a job is authorized at its gate as any
//! other; its body then presents an executing wait at the same gate, under
//! the same token, and only from then may the client start the legacy body.
//! A stop accepted before that presentation keeps the legacy body from
//! starting. Once presented, the wait holds every grant until the client
//! reports the legacy body's own outcome ([`Engine::report`]), or until the
//! session retires: a stop never interrupts a legacy body, so it neither ends
//! the wait nor turns a reported success into `cancelled`. Progress is
//! reported the same way while the body executes.
//!
//! A native body whose work completed declares it ([`Execution::complete`]),
//! as a legacy body's report does: a stop accepted after that found nothing
//! left to stop, so it no longer turns the body's success into `cancelled`.
//!
//! A body may retain a result ([`Execution::retain`]), which is reported only
//! once the job is terminal and is kept exactly as long as its terminal
//! record. Only the job's kind interprets it. A result its client must still
//! use after the job settles is retained held ([`Execution::retain_held`]):
//! the record is then exempt from expiry and eviction until the client
//! releases it ([`Engine::release`]). Each hold belongs to its own job:
//! holding a result never releases another job's hold, even in the same
//! project. A hold its client never releases ends with the worker, as the
//! table lives only in its memory.
//!
//! Unexpected internal failures are fail-stop: if the table lock is poisoned
//! or an execution thread fails outside a job body, the authoritative state
//! can no longer be trusted, so the process aborts instead of admitting or
//! dispatching more work. Abort, not exit, so it is never mistaken for a clean
//! settlement and no job is given a fabricated outcome.

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const MAX_PROJECT_BYTES: usize = 128;
/// Keeps a failure message, and so every job status reply, far below the
/// protocol frame limit.
const MAX_FAILURE_BYTES: usize = 512;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Fixed number of execution threads; each is one execution slot. Zero
    /// admits work but never dispatches it, which protocol tests rely on.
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
}

impl Limits {
    /// Initial qualification settings; not approved production capacity.
    /// Qualification sessions admit no gated jobs.
    pub const QUALIFICATION: Limits = Limits {
        execution_threads: 2,
        waiting_jobs: 16,
        retained_terminal: 100,
        terminal_retention: Duration::from_secs(5 * 60),
        codec_slots: 1,
        specification_bytes: 0,
        affected_paths: 0,
    };

    /// The approved production configuration. The specification bound is
    /// provisional.
    pub fn production() -> Limits {
        Limits {
            execution_threads: 4,
            waiting_jobs: 100,
            retained_terminal: 100,
            terminal_retention: Duration::from_secs(5 * 60),
            codec_slots: codec_slots(thread::available_parallelism().ok().map(|n| n.get())),
            specification_bytes: 32 << 20,
            affected_paths: 60_000,
        }
    }
}

/// One to four codec slots from the available parallelism, the policy of
/// `getDefaultProcessingConcurrency` (src/services/processing-concurrency-service.js).
fn codec_slots(parallelism: Option<usize>) -> usize {
    parallelism.unwrap_or(1).clamp(1, 4)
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
    /// Production Archive staging of project grant `project`, admitted only
    /// gated by the production composition, which supplies the roots and the
    /// codec: every planned archive is staged privately and nothing is
    /// published (`crate::archive::run_staging`).
    #[cfg(target_os = "linux")]
    ArchiveStaging {
        composition: Arc<crate::recovery::job::Composition>,
        codec: Arc<crate::codec::Codec>,
        project: String,
    },
    /// Durable production Archive of project grant `project`, admitted only
    /// as `ArchiveStaging` is: every planned archive is staged, then
    /// published or authorizedly replaced and registered through one durable
    /// native operation (`crate::archive::run_create`).
    #[cfg(target_os = "linux")]
    ArchiveCreate {
        composition: Arc<crate::recovery::job::Composition>,
        codec: Arc<crate::codec::Codec>,
        project: String,
    },
    /// Durable production Watermark of project grant `project`, admitted
    /// only as `ArchiveCreate` is: every planned image is staged, then
    /// published or authorizedly replaced and registered through one durable
    /// native operation (`crate::watermark::production::run_create`).
    #[cfg(target_os = "linux")]
    WatermarkCreate {
        composition: Arc<crate::recovery::job::Composition>,
        codec: Arc<crate::codec::Codec>,
        project: String,
    },
    /// Native recovery of one project, admitted only by the recovery
    /// qualification composition, which supplies the database and the roots.
    #[cfg(target_os = "linux")]
    Recovery {
        composition: Arc<crate::recovery::job::Composition>,
        request: crate::recovery::job::Request,
    },
    /// A transitional legacy body executed by Node.js under this job's grants
    /// (see the module documentation). Admitted only gated.
    LegacyBody(LegacyOperation),
    #[cfg(test)]
    Test(Box<dyn FnOnce(&Execution) -> Result<(), String> + Send>),
}

/// The legacy bodies granted here until their approved migration; no other
/// operation runs outside native execution under a native grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyOperation {
    Convert,
    WorkflowPrompt,
}

impl LegacyOperation {
    pub const KINDS: [&'static str; 2] = ["legacy_convert", "legacy_workflow_prompt"];

    pub fn from_kind(kind: &str) -> Option<LegacyOperation> {
        match kind {
            "legacy_convert" => Some(LegacyOperation::Convert),
            "legacy_workflow_prompt" => Some(LegacyOperation::WorkflowPrompt),
            _ => None,
        }
    }

    pub fn kind(self) -> &'static str {
        match self {
            LegacyOperation::Convert => Self::KINDS[0],
            LegacyOperation::WorkflowPrompt => Self::KINDS[1],
        }
    }
}

/// The outcome of a legacy body, as the client that executed it reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyOutcome {
    Succeeded,
    Failed,
}

/// How a legacy body's executing wait ended.
enum LegacyWait {
    /// A stop was accepted before the wait was presented: the legacy body
    /// never started.
    Stopped,
    Reported(LegacyOutcome),
    /// The session ended with the outcome unreported.
    Retired,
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
            Work::ArchiveStaging { .. } => "archive_staging",
            #[cfg(target_os = "linux")]
            Work::ArchiveCreate { .. } => "archive_create",
            #[cfg(target_os = "linux")]
            Work::WatermarkCreate { .. } => "watermark_create",
            #[cfg(target_os = "linux")]
            Work::Recovery { .. } => "recovery",
            Work::LegacyBody(operation) => operation.kind(),
            #[cfg(test)]
            Work::Test(_) => "test",
        }
    }

    #[cfg_attr(not(any(target_os = "linux", test)), allow(unused_variables))]
    fn run(self, execution: &Execution) -> Result<(), String> {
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
            #[cfg(target_os = "linux")]
            Work::ArchiveStaging {
                composition,
                codec,
                project,
            } => crate::archive::run_staging(&composition, &codec, &project, execution),
            #[cfg(target_os = "linux")]
            Work::ArchiveCreate {
                composition,
                codec,
                project,
            } => crate::archive::run_create(&composition, &codec, &project, execution),
            #[cfg(target_os = "linux")]
            Work::WatermarkCreate {
                composition,
                codec,
                project,
            } => crate::watermark::production::run_create(&composition, &codec, &project, execution),
            #[cfg(target_os = "linux")]
            Work::Recovery {
                composition,
                request,
            } => crate::recovery::job::run(&composition, request, execution),
            Work::LegacyBody(_) => match execution.await_legacy_body() {
                // Settles cancelled, as the stop was accepted.
                LegacyWait::Stopped | LegacyWait::Reported(LegacyOutcome::Succeeded) => Ok(()),
                LegacyWait::Reported(LegacyOutcome::Failed) => {
                    Err("the legacy body failed".to_owned())
                }
                LegacyWait::Retired => Err(
                    "the session ended before the legacy body reported; its outcome is unknown"
                        .to_owned(),
                ),
            },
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
#[derive(Debug, PartialEq, Eq)]
pub struct Specification {
    pub declared: Declared,
    pub bytes: Vec<u8>,
}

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
    /// specification.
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
    /// A legacy body may execute in the client, which reports its progress
    /// and outcome under `token`. A stop does not end the wait.
    Executing { token: String },
    /// The client reported the legacy body's outcome; the body has yet to
    /// take it.
    Reported(LegacyOutcome),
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
    /// A legacy body may execute in the client.
    Executing { token: String },
    /// The legacy body's reported outcome awaits the body.
    Reported,
}

impl Gate {
    fn view(&self) -> Option<GateView> {
        match self {
            Gate::Pending => None,
            Gate::Executing { token } => Some(GateView::Executing {
                token: token.clone(),
            }),
            Gate::Reported(_) => Some(GateView::Reported),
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
    /// it is not waiting for a registration or for its legacy body.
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
    /// Running jobs holding a codec grant.
    pub codec: usize,
}

impl Summary {
    /// True only when no job is queued and no body is still executing.
    pub fn settled(&self) -> bool {
        self.queued == 0 && self.running == 0
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum AdmissionError {
    Invalid(&'static str),
    /// The submission number is not above the last admitted one. No job is
    /// named: a repeated number does not show that the request is the same.
    Duplicate,
    CapacityReached,
    Closed,
}

/// The job ID was never issued in this session, or its terminal record is
/// no longer retained (`expired`).
#[derive(Debug, PartialEq, Eq)]
pub struct UnknownJob {
    pub expired: bool,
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
    /// Holds a codec grant; set and cleared only by `CodecGrant`.
    codec: bool,
    result: Option<Retained>,
    /// Exempt from pruning; set only by `Execution::retain_held`.
    held: bool,
    /// Present only for a gated job.
    gate: Option<Gate>,
    /// Set once the job's work completed: its legacy body reported its
    /// outcome, as no stop interrupts one, or its native body declared it
    /// ([`Execution::complete`]).
    completed: bool,
}

impl Job {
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
        }
    }

    fn settle(&mut self, state: JobState, now: Instant) {
        self.state = state;
        self.settled_at = Some(now);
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
    /// Distinguishes this engine's gate tokens from those of any other
    /// worker session, whose job IDs start at 1 as well, so a proceed meant
    /// for another session's job is refused. Not a security mechanism.
    nonce: u64,
    /// Set once the session has ended (see [`Engine::join`]): no client can
    /// report a registration attempt any more, and nothing is selected again.
    retired: bool,
}

impl Table {
    fn job(&self, id: u64) -> Result<&Job, UnknownJob> {
        self.jobs.get(&id).ok_or(UnknownJob {
            expired: id > 0 && id < self.next_id,
        })
    }

    fn codec_holders(&self) -> usize {
        self.jobs.values().filter(|job| job.codec).count()
    }

    fn project_busy(&self, project: &str) -> bool {
        self.jobs
            .values()
            .any(|job| job.state == JobState::Running && job.project == project)
    }

    /// The token of job `id`'s gate, at execution and registration alike.
    fn token(&self, id: u64) -> String {
        format!("{:016x}{id:016x}", self.nonce)
    }

    /// Moves the first queued job whose project holds no grant to `running`,
    /// and a gated one to waiting at its gate in the same transition. Called
    /// with the lock held, so no two threads can claim the same job. Returns
    /// whether the job is gated.
    fn claim(&mut self) -> Option<(u64, Work, Arc<AtomicBool>, bool)> {
        let position = self.queue.iter().position(|id| {
            self.jobs
                .get(id)
                .is_some_and(|job| !self.project_busy(&job.project))
        })?;
        let id = self.queue.remove(position)?;
        let token = self.token(id);
        let job = self.jobs.get_mut(&id)?;
        job.state = JobState::Running;
        if matches!(job.gate, Some(Gate::Pending)) {
            job.gate = Some(Gate::Waiting {
                token,
                declared: None,
                received: Vec::new(),
            });
        }
        Some((
            id,
            job.work.take()?,
            Arc::clone(&job.stop),
            job.gate.is_some(),
        ))
    }

    /// Records the outcome of a body that has returned; its grants are
    /// released by this transition. An error always settles as `failed`; a
    /// stop accepted before this point only turns a success into `cancelled`,
    /// unless the job's work had completed, which no stop interrupted.
    fn settle_execution(&mut self, id: u64, result: Result<(), String>, now: Instant) {
        if let Some(job) = self.jobs.get_mut(&id) {
            let state = match result {
                Err(message) => JobState::Failed(bounded(message)),
                Ok(()) if job.stop.load(Ordering::Acquire) && !job.completed => {
                    JobState::Cancelled
                }
                Ok(()) => JobState::Succeeded,
            };
            job.settle(state, now);
        }
    }

    /// Cancels a queued job so it can never be dispatched; returns its body
    /// so the caller drops it after releasing the lock.
    fn cancel_queued(&mut self, id: u64, now: Instant) -> Option<Work> {
        self.queue.retain(|queued| *queued != id);
        let job = self.jobs.get_mut(&id)?;
        job.settle(JobState::Cancelled, now);
        job.work.take()
    }

    /// Removes terminal records older than the retention period, then the
    /// oldest beyond the count limit. Queued and running jobs and held
    /// records are never removed.
    fn prune(&mut self, now: Instant, limits: &Limits) {
        self.jobs.retain(|_, job| {
            job.held
                || job
                    .settled_at
                    .is_none_or(|at| now.saturating_duration_since(at) < limits.terminal_retention)
        });
        let mut terminal: Vec<(Instant, u64)> = self
            .jobs
            .iter()
            .filter(|(_, job)| !job.held)
            .filter_map(|(id, job)| job.settled_at.map(|at| (at, *id)))
            .collect();
        if terminal.len() > limits.retained_terminal {
            terminal.sort_unstable();
            for (_, id) in &terminal[..terminal.len() - limits.retained_terminal] {
                self.jobs.remove(id);
            }
        }
    }

    fn summary(&self) -> Summary {
        let mut summary = Summary {
            admission: self.admission,
            queued: self.queue.len(),
            running: 0,
            stopping: 0,
            retained: 0,
            codec: self.codec_holders(),
        };
        for job in self.jobs.values() {
            match job.state {
                JobState::Queued => {}
                JobState::Running => {
                    summary.running += 1;
                    if job.stop.load(Ordering::Acquire) {
                        summary.stopping += 1;
                    }
                }
                _ => summary.retained += 1,
            }
        }
        summary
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

/// Ends the process after an unexpected internal engine failure. Writes go to
/// the unlocked stderr handle so this cannot wait on a lock another thread
/// holds.
fn fail_stop(reason: &str) -> ! {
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
    table: Mutex<Table>,
    /// Signalled when a job may have become dispatchable or the engine stops.
    dispatch: Condvar,
    /// Signalled when a job settles.
    settled: Condvar,
    /// Signalled when a codec grant is released or a stop may end a wait for
    /// one.
    codec_free: Condvar,
    /// Signalled when a gate is authorized or a stop may close one.
    gate: Condvar,
    limits: Limits,
    clock: Clock,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Table> {
        unpoisoned(self.table.lock())
    }

    /// Locks the table with expired records already pruned, so callers never
    /// observe a record past its retention.
    fn lock_pruned(&self) -> (MutexGuard<'_, Table>, Instant) {
        let mut table = self.lock();
        let now = (self.clock)();
        table.prune(now, &self.limits);
        (table, now)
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

    /// Takes the specification a gated job received at its gate; `None` for
    /// a job admitted without a gate, and after it was taken.
    #[cfg_attr(
        not(any(test, target_os = "linux")),
        expect(dead_code, reason = "only Linux bodies read a specification")
    )]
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

    /// Presents `registration` at the job's gate and waits, holding every
    /// grant, until the client reports how its registration attempt ended or
    /// the session retires. A stop requested before the presentation returns
    /// `Withheld` without presenting, so nothing can be attempted. Once
    /// presented, the client may have started its
    /// transaction, which no stop can withdraw: releasing the grants before
    /// the report would let another job of the project be selected while it
    /// is outstanding. Either way the caller settles from the durable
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
        loop {
            // Checked under the lock that retirement and `registered` hold,
            // and they notify after it.
            let retired = table.retired;
            let Some(job) = table.jobs.get_mut(&self.id) else {
                return RegistrationWait::Retired;
            };
            match job.gate.take() {
                Some(Gate::Attempted { attempt, gated }) => {
                    job.gate = gated.then_some(Gate::Passed);
                    return RegistrationWait::Reported(attempt);
                }
                Some(Gate::Registering { gated, .. }) if retired => {
                    job.gate = gated.then_some(Gate::Passed);
                    return RegistrationWait::Retired;
                }
                gate => job.gate = gate,
            }
            table = unpoisoned(self.shared.gate.wait(table));
        }
    }

    /// Presents the executing wait of a legacy body at the job's gate and
    /// waits, holding every grant, until the client reports the legacy body's
    /// outcome or the session retires. A stop accepted before the
    /// presentation returns `Stopped` without presenting, so the client never
    /// starts the legacy body. Once presented, the legacy body may be running
    /// in the client, which no stop can interrupt: releasing the grants before
    /// its report would let another job of the project run beside it.
    fn await_legacy_body(&self) -> LegacyWait {
        let mut table = self.shared.lock();
        let token = table.token(self.id);
        let Some(job) = table.jobs.get_mut(&self.id) else {
            return LegacyWait::Retired;
        };
        if self.stop_requested() {
            return LegacyWait::Stopped;
        }
        job.gate = Some(Gate::Executing { token });
        loop {
            // Checked under the lock that retirement and `report` hold, and
            // they notify after it.
            let retired = table.retired;
            let Some(job) = table.jobs.get_mut(&self.id) else {
                return LegacyWait::Retired;
            };
            match job.gate.take() {
                Some(Gate::Reported(outcome)) => {
                    job.gate = Some(Gate::Passed);
                    job.completed = true;
                    return LegacyWait::Reported(outcome);
                }
                Some(Gate::Executing { .. }) if retired => {
                    job.gate = Some(Gate::Passed);
                    return LegacyWait::Retired;
                }
                gate => job.gate = gate,
            }
            table = unpoisoned(self.shared.gate.wait(table));
        }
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
            let mut table = self.shared.lock();
            if let Some(job) = table.jobs.get_mut(&self.id)
                && job.state == JobState::Running
            {
                job.completed = true;
            }
            drop(table);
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
    pub fn retain(&self, result: Arc<dyn Any + Send + Sync>) {
        let mut table = self.shared.lock();
        if let Some(job) = table.jobs.get_mut(&self.id)
            && job.state == JobState::Running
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
        {
            job.result = Some(Retained(result));
            job.held = true;
        }
    }

    /// Waits for a codec grant and returns it, or `None` once a stop is
    /// requested, whether before or during the wait. The grant is released
    /// when it is dropped, which the caller does only after its codec process
    /// has been reaped. The execution slot and project grant stay held either
    /// way.
    pub fn codec_grant(&self) -> Option<CodecGrant<'_>> {
        let mut table = self.shared.lock();
        loop {
            // Checked under the lock that `cancel` and `shutdown` hold when
            // they set the stop, and they notify after it, so no wakeup is
            // lost.
            if self.stop_requested() {
                return None;
            }
            if table.codec_holders() < self.shared.limits.codec_slots {
                let job = table.jobs.get_mut(&self.id)?;
                job.codec = true;
                return Some(CodecGrant {
                    shared: self.shared,
                    id: self.id,
                });
            }
            table = unpoisoned(self.shared.codec_free.wait(table));
        }
    }
}

/// A held codec grant of one running job.
pub struct CodecGrant<'a> {
    shared: &'a Shared,
    id: u64,
}

impl Drop for CodecGrant<'_> {
    fn drop(&mut self) {
        let mut table = self.shared.lock();
        if let Some(job) = table.jobs.get_mut(&self.id) {
            job.codec = false;
        }
        drop(table);
        self.shared.codec_free.notify_all();
    }
}

pub struct Engine {
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Engine {
    pub fn new(limits: Limits) -> io::Result<Engine> {
        Engine::with_clock(limits, Arc::new(Instant::now))
    }

    /// `clock` supplies the time used for terminal retention.
    pub fn with_clock(limits: Limits, clock: Clock) -> io::Result<Engine> {
        let shared = Arc::new(Shared {
            table: Mutex::new(Table {
                jobs: HashMap::new(),
                queue: VecDeque::new(),
                next_id: 1,
                last_submission: None,
                admission: Admission::Open,
                nonce: RandomState::new().hash_one(std::process::id()),
                retired: false,
            }),
            dispatch: Condvar::new(),
            settled: Condvar::new(),
            codec_free: Condvar::new(),
            gate: Condvar::new(),
            limits,
            clock,
        });
        let engine = Engine {
            shared,
            threads: Mutex::new(Vec::new()),
        };
        for n in 1..=limits.execution_threads {
            let shared = Arc::clone(&engine.shared);
            let handle = thread::Builder::new()
                .name(format!("creatorcrate-job-{n}"))
                .spawn(move || {
                    // A panic outside a job body (for example while settling,
                    // or from a panic payload's destructor) would leave its job
                    // `running` with grants that are never released. The
                    // payload is kept alive so its destructor cannot run.
                    if let Err(_payload) =
                        panic::catch_unwind(AssertUnwindSafe(|| execute(&shared)))
                    {
                        fail_stop("an execution thread failed outside a job body");
                    }
                })?;
            engine.threads_lock().push(handle);
        }
        Ok(engine)
    }

    fn threads_lock(&self) -> MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.threads.lock().unwrap_or_else(PoisonError::into_inner)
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
        self.admit(submission, project, work, false)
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
        self.admit(submission, project, work, true)
    }

    fn admit(
        &self,
        submission: u64,
        project: &str,
        work: Work,
        gated: bool,
    ) -> Result<Snapshot, AdmissionError> {
        if project.is_empty() || project.len() > MAX_PROJECT_BYTES {
            return Err(AdmissionError::Invalid(
                "the project must be 1 to 128 bytes",
            ));
        }
        let (mut table, _) = self.shared.lock_pruned();
        if table.admission != Admission::Open {
            return Err(AdmissionError::Closed);
        }
        if table.last_submission.is_some_and(|last| submission <= last) {
            return Err(AdmissionError::Duplicate);
        }
        if table.queue.len() >= self.shared.limits.waiting_jobs {
            return Err(AdmissionError::CapacityReached);
        }
        let id = table.next_id;
        table.next_id += 1;
        let job = Job {
            kind: work.kind(),
            project: project.to_owned(),
            state: JobState::Queued,
            progress: Progress::default(),
            work: Some(work),
            stop: Arc::new(AtomicBool::new(false)),
            settled_at: None,
            codec: false,
            result: None,
            held: false,
            gate: gated.then_some(Gate::Pending),
            completed: false,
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
        let current = table.job(id)?.state.clone();
        match current {
            JobState::Queued => {
                discarded = table.cancel_queued(id, now);
                table.prune(now, &self.shared.limits);
            }
            JobState::Running => table.job(id)?.stop.store(true, Ordering::Release),
            _ => {}
        }
        let snapshot = table.job(id)?.snapshot(id);
        drop(table);
        if discarded.is_some() {
            self.shared.settled.notify_all();
        }
        self.shared.codec_free.notify_all();
        self.shared.gate.notify_all();
        drop(discarded);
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
    pub fn proceed(
        &self,
        id: u64,
        token: &str,
        declaration: Option<Declared>,
        offset: usize,
        page: &[u8],
        authorize: bool,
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
        *accepted = Some(declared);
        received.extend_from_slice(page);
        if authorize {
            let specification = Specification {
                declared,
                bytes: std::mem::take(received),
            };
            job.gate = Some(Gate::Authorized(specification));
        }
        let snapshot = job.snapshot(id);
        drop(table);
        if authorize {
            self.shared.gate.notify_all();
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

    /// Reports, under the gate `token` of job `id`, the progress and, once it
    /// has finished, the outcome of the legacy body the job is waiting for.
    /// Completed work never decreases, as for [`Execution::progress`]. A
    /// stop does not refuse the report: the legacy body ran regardless. A
    /// refused report changes nothing.
    pub fn report(
        &self,
        id: u64,
        token: &str,
        progress: Option<Progress>,
        outcome: Option<LegacyOutcome>,
    ) -> Result<Snapshot, ProceedError> {
        let (mut table, _) = self.shared.lock_pruned();
        let expired = id > 0 && id < table.next_id;
        let job = table
            .jobs
            .get_mut(&id)
            .ok_or(ProceedError::Unknown(UnknownJob { expired }))?;
        let Some(Gate::Executing { token: expected }) = &job.gate else {
            return Err(ProceedError::NotWaiting);
        };
        if token != expected {
            return Err(ProceedError::Mismatch);
        }
        if let Some(progress) = progress
            && progress.completed <= progress.total
            && progress.completed >= job.progress.completed
        {
            job.progress = progress;
        }
        if let Some(outcome) = outcome {
            job.gate = Some(Gate::Reported(outcome));
        }
        let snapshot = job.snapshot(id);
        drop(table);
        if outcome.is_some() {
            self.shared.gate.notify_all();
        }
        Ok(snapshot)
    }

    /// Ends the hold of a held record; it is then retained or removed like
    /// any other terminal record. Releasing an unheld record changes nothing.
    pub fn release(&self, id: u64) -> Result<Snapshot, UnknownJob> {
        let (mut table, now) = self.shared.lock_pruned();
        let snapshot = table.job(id)?.snapshot(id);
        if let Some(job) = table.jobs.get_mut(&id) {
            job.held = false;
        }
        table.prune(now, &self.shared.limits);
        Ok(snapshot)
    }

    pub fn summary(&self) -> Summary {
        self.shared.lock_pruned().0.summary()
    }

    /// Closes admission; accepted jobs keep running. Never reopens.
    pub fn drain(&self) -> Summary {
        let (mut table, _) = self.shared.lock_pruned();
        if table.admission == Admission::Open {
            table.admission = Admission::Draining;
        }
        table.summary()
    }

    /// Closes admission, cancels every queued job and asks every running body
    /// to stop. Running jobs keep their grants until their bodies return, so
    /// the returned summary is settled only if nothing was running. A body
    /// awaiting a registration report still awaits it: the client remains
    /// connected and its attempt may be outstanding.
    pub fn shutdown(&self) -> Summary {
        self.stop_all(false)
    }

    /// `shutdown`, also retiring the session if `retire`, in the same lock
    /// acquisition as the stop requests, so a body that sees the stop its
    /// retirement requested also sees the retirement.
    fn stop_all(&self, retire: bool) -> Summary {
        let (mut table, now) = self.shared.lock_pruned();
        table.retired |= retire;
        table.admission = Admission::Stopping;
        let queued: Vec<u64> = table.queue.iter().copied().collect();
        let discarded: Vec<Option<Work>> = queued
            .into_iter()
            .map(|id| table.cancel_queued(id, now))
            .collect();
        for job in table.jobs.values() {
            if job.state == JobState::Running {
                job.stop.store(true, Ordering::Release);
            }
        }
        table.prune(now, &self.shared.limits);
        let summary = table.summary();
        drop(table);
        self.shared.dispatch.notify_all();
        self.shared.settled.notify_all();
        self.shared.codec_free.notify_all();
        self.shared.gate.notify_all();
        drop(discarded);
        summary
    }

    /// Waits up to `timeout` for the engine to settle and returns the latest
    /// summary, settled or not.
    #[cfg(test)]
    pub fn wait_settled(&self, timeout: Duration) -> Summary {
        let deadline = Instant::now() + timeout;
        let mut table = self.shared.lock();
        loop {
            let summary = table.summary();
            let now = Instant::now();
            if summary.settled() || now >= deadline {
                return summary;
            }
            table = unpoisoned(self.shared.settled.wait_timeout(table, deadline - now)).0;
        }
    }

    /// Retires the session, once its client can no longer report anything:
    /// shuts the engine down and also ends every registration wait, whose
    /// body then settles from the durable records. Releasing its grants then
    /// lets no other job be selected, as admission is closed and the queue
    /// empty. The bodies' stop requests carry the retirement, so none
    /// mistakes the session's loss for a requested stop. Returns the summary
    /// as `shutdown` does.
    pub fn retire(&self) -> Summary {
        self.stop_all(true)
    }

    /// Retires the session (see `retire`) and waits until every execution
    /// thread has exited, which happens only after every running body has
    /// returned and settled. Blocks for as long as a body does. Returns the
    /// final summary.
    pub fn join(&self) -> Summary {
        self.retire();
        let handles = std::mem::take(&mut *self.threads_lock());
        for handle in handles {
            if let Err(_payload) = handle.join() {
                fail_stop("an execution thread terminated abnormally");
            }
        }
        self.summary()
    }
}

impl Drop for Engine {
    // Signals only: blocking here could hang on a body that never returns.
    fn drop(&mut self) {
        self.retire();
    }
}

fn execute(shared: &Shared) {
    let mut table = shared.lock();
    loop {
        if let Some((id, work, stop, gated)) = table.claim() {
            drop(table);
            let execution = Execution {
                shared,
                id,
                stop,
                specification: Mutex::new(None),
            };
            // Containing a panic lets the job settle and release its grants.
            let result = panic::catch_unwind(AssertUnwindSafe(|| {
                if gated {
                    let Some(specification) = execution.wait_at_gate() else {
                        // Stopped before execution was authorized: the body
                        // never runs, and the accepted stop settles the job
                        // as cancelled.
                        drop(work);
                        return Ok(());
                    };
                    *execution
                        .specification
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(specification);
                }
                work.run(&execution)
            }))
            .unwrap_or_else(|_| Err("execution panicked".to_owned()));
            table = shared.lock();
            let now = (shared.clock)();
            table.settle_execution(id, result, now);
            table.prune(now, &shared.limits);
            shared.dispatch.notify_all();
            shared.settled.notify_all();
        } else if table.admission == Admission::Stopping {
            // Shutdown emptied the queue and admission stays closed.
            return;
        } else {
            table = unpoisoned(shared.dispatch.wait(table));
        }
    }
}

#[cfg(test)]
mod tests {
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
        }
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
                bytes: b"abcdef".to_vec()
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

    /// The token of the executing gate job `id` presents for its legacy body.
    fn executing_token(engine: &Engine, id: u64) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(GateView::Executing { token }) = engine.status(id).unwrap().gate {
                return token;
            }
            assert!(Instant::now() < deadline, "job {id} never executed its legacy body");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Authorizes gated job `id`, which carries no specification, at its gate.
    fn authorize(engine: &Engine, id: u64) -> String {
        let token = waiting_token(engine, id);
        engine.proceed(id, &token, None, 0, b"", true).unwrap();
        token
    }

    #[test]
    fn a_legacy_body_shares_the_project_grant_with_native_jobs_until_its_reported_outcome() {
        use LegacyOperation::{Convert, WorkflowPrompt};
        // Two threads, so only the project grant keeps same-project jobs apart.
        let engine = engine(2, 16);
        let legacy = |operation| Work::LegacyBody(operation);

        // A running native job holds the project: a legacy body queued behind
        // it is not selected, so it presents nothing its client could start.
        let (native, body) = gated();
        engine.submit_gated(1, "p", native).unwrap();
        authorize(&engine, 1);
        body.wait_started();
        let admitted = engine.submit_gated(2, "p", legacy(Convert)).unwrap();
        assert_eq!(admitted.kind, "legacy_convert");
        thread::sleep(Duration::from_millis(50));
        let queued = engine.status(2).unwrap();
        assert_eq!((queued.state, queued.gate), (JobState::Queued, None));
        body.finish(Ok(()));
        wait_for_state(&engine, 1, JobState::Succeeded);

        // Selected, the legacy body holds the project while waiting at its
        // gate and while it executes: a native job submitted meanwhile waits.
        let token = authorize(&engine, 2);
        assert_eq!(executing_token(&engine, 2), token);
        let ran = Arc::new(Mutex::new(None));
        engine.submit_gated(3, "p", recording(&ran)).unwrap();
        let progress = Progress {
            completed: 1,
            total: 2,
        };
        assert_eq!(
            engine.report(2, &token, Some(progress), None).unwrap().progress,
            progress
        );
        // A stop, as a shutdown requests, neither ends the execution nor
        // releases the grant: only the legacy body's own outcome does.
        assert!(engine.cancel(2).unwrap().stop_requested);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(state(&engine, 2), JobState::Running);
        assert_eq!(state(&engine, 3), JobState::Queued);
        assert_eq!(
            engine.report(2, &"0".repeat(32), None, Some(LegacyOutcome::Succeeded)),
            Err(ProceedError::Mismatch)
        );
        let reported = engine
            .report(2, &token, None, Some(LegacyOutcome::Succeeded))
            .unwrap();
        assert_eq!(reported.gate, Some(GateView::Reported));
        // The reported success stands despite the stop.
        wait_for_state(&engine, 2, JobState::Succeeded);
        assert_eq!(
            engine.report(2, &token, None, Some(LegacyOutcome::Failed)),
            Err(ProceedError::NotWaiting)
        );
        authorize(&engine, 3);
        wait_for_state(&engine, 3, JobState::Succeeded);
        assert!(ran.lock().unwrap().is_some());

        // A stop accepted at the gate settles the job before its legacy body
        // was ever presented as executing.
        engine.submit_gated(4, "p", legacy(WorkflowPrompt)).unwrap();
        let token = waiting_token(&engine, 4);
        engine.cancel(4).unwrap();
        wait_for_state(&engine, 4, JobState::Cancelled);
        assert_eq!(
            engine.report(4, &token, None, Some(LegacyOutcome::Succeeded)),
            Err(ProceedError::NotWaiting)
        );

        // A reported failure settles failed.
        engine.submit_gated(5, "p", legacy(WorkflowPrompt)).unwrap();
        let token = authorize(&engine, 5);
        executing_token(&engine, 5);
        engine
            .report(5, &token, None, Some(LegacyOutcome::Failed))
            .unwrap();
        wait_for_state(&engine, 5, JobState::Failed("the legacy body failed".into()));

        // Only the session's retirement ends an unreported execution, never
        // with a success; until then the project stays held.
        engine.submit_gated(6, "p", legacy(Convert)).unwrap();
        let token = authorize(&engine, 6);
        executing_token(&engine, 6);
        engine.shutdown();
        assert!(!engine.wait_settled(Duration::from_millis(50)).settled());
        engine.join();
        assert!(matches!(state(&engine, 6), JobState::Failed(_)));
        assert_eq!(
            engine.report(6, &token, None, Some(LegacyOutcome::Succeeded)),
            Err(ProceedError::NotWaiting)
        );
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
                bytes: bytes.to_vec()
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
                bytes: Vec::new()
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
                // The worker's own shutdown path, which reports settlement.
                let settled = crate::settle_jobs(&engine, &mut io::stderr());
                println!("{CONTINUED}: settled={settled} {:?}", engine.summary());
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
}
