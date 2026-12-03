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
//! A body may retain a result ([`Execution::retain`]), which is reported only
//! once the job is terminal and is kept exactly as long as its terminal
//! record. Only the job's kind interprets it. A result its client must still
//! use after the job settles is retained held ([`Execution::retain_held`]):
//! the record is then exempt from expiry and eviction until the client
//! releases it ([`Engine::release`]). A project has at most one held record,
//! the latest, so holds stay bounded even if a client never releases one.
//!
//! Unexpected internal failures are fail-stop: if the table lock is poisoned
//! or an execution thread fails outside a job body, the authoritative state
//! can no longer be trusted, so the process aborts instead of admitting or
//! dispatching more work. Abort, not exit, so it is never mistaken for a clean
//! settlement and no job is given a fabricated outcome.

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::fmt;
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
}

impl Limits {
    /// Initial qualification settings; not approved production capacity.
    pub const QUALIFICATION: Limits = Limits {
        execution_threads: 2,
        waiting_jobs: 16,
        retained_terminal: 100,
        terminal_retention: Duration::from_secs(5 * 60),
        codec_slots: 1,
    };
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
    /// Native recovery of one project, admitted only by the recovery
    /// qualification composition, which supplies the database and the roots.
    #[cfg(target_os = "linux")]
    Recovery {
        composition: Arc<crate::recovery::job::Composition>,
        request: crate::recovery::job::Request,
    },
    #[cfg(test)]
    Test(Box<dyn FnOnce(&Execution) -> Result<(), String> + Send>),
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
            Work::Recovery { .. } => "recovery",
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
            Work::Recovery {
                composition,
                request,
            } => crate::recovery::job::run(&composition, request, execution),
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
    next_id: u64,
    /// Submission number of the last admission. Submission numbers must
    /// increase, so duplicate protection needs no request history and is
    /// unaffected by terminal records expiring.
    last_submission: Option<u64>,
    admission: Admission,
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

    /// Moves the first queued job whose project holds no grant to `running`.
    /// Called with the lock held, so no two threads can claim the same job.
    fn claim(&mut self) -> Option<(u64, Work, Arc<AtomicBool>)> {
        let position = self.queue.iter().position(|id| {
            self.jobs
                .get(id)
                .is_some_and(|job| !self.project_busy(&job.project))
        })?;
        let id = self.queue.remove(position)?;
        let job = self.jobs.get_mut(&id)?;
        job.state = JobState::Running;
        Some((id, job.work.take()?, Arc::clone(&job.stop)))
    }

    /// Records the outcome of a body that has returned; its grants are
    /// released by this transition. An error always settles as `failed`; a
    /// stop accepted before this point only turns a success into `cancelled`.
    fn settle_execution(&mut self, id: u64, result: Result<(), String>, now: Instant) {
        if let Some(job) = self.jobs.get_mut(&id) {
            let state = match result {
                Err(message) => JobState::Failed(bounded(message)),
                Ok(()) if job.stop.load(Ordering::Acquire) => JobState::Cancelled,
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
}

impl Execution<'_> {
    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Acquire)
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
    /// remove it while the client still uses it. Any earlier hold of the same
    /// project is released: only its latest held result is protected.
    pub fn retain_held(&self, result: Arc<dyn Any + Send + Sync>) {
        let mut table = self.shared.lock();
        let Some(project) = table
            .jobs
            .get(&self.id)
            .filter(|job| job.state == JobState::Running)
            .map(|job| job.project.clone())
        else {
            return;
        };
        for (id, job) in table.jobs.iter_mut() {
            job.held = *id == self.id || (job.held && job.project != project);
        }
        if let Some(job) = table.jobs.get_mut(&self.id) {
            job.result = Some(Retained(result));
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
            }),
            dispatch: Condvar::new(),
            settled: Condvar::new(),
            codec_free: Condvar::new(),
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
        drop(discarded);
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
    /// the returned summary is settled only if nothing was running.
    pub fn shutdown(&self) -> Summary {
        let (mut table, now) = self.shared.lock_pruned();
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

    /// Shuts the engine down and waits until every execution thread has
    /// exited, which happens only after every running body has returned and
    /// settled. Blocks for as long as a body does. Returns the final summary.
    pub fn join(&self) -> Summary {
        self.shutdown();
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
        self.shutdown();
    }
}

fn execute(shared: &Shared) {
    let mut table = shared.lock();
    loop {
        if let Some((id, work, stop)) = table.claim() {
            drop(table);
            let execution = Execution { shared, id, stop };
            // Containing a panic lets the job settle and release its grants.
            let result = panic::catch_unwind(AssertUnwindSafe(|| work.run(&execution)))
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
    fn a_held_record_outlives_expiry_and_eviction_until_released_or_superseded() {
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
        engine.submit(1, "p", held(1)).unwrap();
        engine.submit(2, "q", held(2)).unwrap();
        for n in 3..=5 {
            engine.submit(n, "r", ordinary()).unwrap();
        }
        assert!(engine.wait_settled(WAIT).settled());
        clock.advance(Duration::from_secs(301));
        // Neither age nor later records removed the held results.
        for id in [1, 2] {
            assert!(engine.status(id).unwrap().result.is_some());
        }
        assert_eq!(engine.status(5), Err(UnknownJob { expired: true }));

        // A later hold of project p releases p's earlier one, not q's.
        engine.submit(6, "p", held(6)).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(engine.status(1), Err(UnknownJob { expired: true }));
        assert!(engine.status(2).unwrap().result.is_some());

        // Released, a record is an ordinary terminal record again.
        assert_eq!(engine.release(2).unwrap().state, JobState::Succeeded);
        assert_eq!(engine.status(2), Err(UnknownJob { expired: true }));
        assert!(engine.release(6).is_ok());
        assert_eq!(state(&engine, 6), JobState::Succeeded);
        clock.advance(Duration::from_secs(300));
        assert_eq!(engine.status(6), Err(UnknownJob { expired: true }));
        assert_eq!(engine.release(6), Err(UnknownJob { expired: true }));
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
