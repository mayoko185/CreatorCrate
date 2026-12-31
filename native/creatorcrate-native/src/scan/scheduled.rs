//! The application's own project scans: what its timer asks for while no one's
//! request is behind it.
//!
//! **A class of its own.** Like the application's work on notifications
//! (`crate::notifications`) and its observations (`crate::observations`), and
//! apart from both, this work has no request, so it has no authorization, no
//! principal and no purpose. It is asked for with three request types that are
//! no [`Action`](crate::authentication::admission::Action): [`READ`],
//! [`SUBMIT`] and [`PROCEED`]. A request of any other type never becomes one
//! of these for want of an authority, and one of these that carries an
//! authority is refused. A scan a person asks for, and one a recovery needs,
//! stays a `project_scan` job under that request's own authority
//! (`crate::scan`).
//!
//! **Three operations.** They are all there is. `eligible_projects` reads
//! which projects are scanned, in their order, once the adoption of older
//! projects has looked at every project of that database. `project` scans one of them as
//! a diagnostic of the application's. `schedule` records when the scans were
//! last completed and are next due, two settings named here and no other. None
//! names a path, a statement, a setting, a kind of log record or a
//! reconciliation request; a member an operation does not name is refused.
//!
//! **One at a time.** A scan is only as good as the latest one, so none is
//! queued behind another of the same project: while one is, the answer is
//! [`SKIPPED`] and no job is made ([`skipped`]). A scan a person or a recovery
//! asked for is never skipped.
//!
//! **Generation.** Each request names the database generation its caller
//! serves. It is refused in another ([`GENERATION_CHANGED`]) where it arrives,
//! in the snapshot that is read and in the transaction that would write.
//!
//! **Ending.** What becomes of a job is told to its delivery owner alone. No
//! request stands behind a scan whose authority a cancellation could be asked
//! under, so that owner may also end one already accepted (`job_abandon`).

use std::sync::Arc;

use serde_json::{Value, json};

use super::Asked;
use crate::jobs::{
    Class, Completion, Continuation, Decision, Disposition, Execution, Identity, Need, Next, Reservation, Resource, Retained, Wait,
    WriteClass, WriteOutcome, Written,
};
use crate::persistence::PersistenceError;
use crate::persistence::creation::operation_id;
use crate::persistence::records::Write;
use crate::persistence::settings::ScanTiming;
use crate::reads::PagedRead;
use crate::recovery::job::{Composition, MAX_PROJECT_ID};
use crate::specification::json::Node;

/// Reads which projects are scanned.
pub(crate) const READ: &str = "scan_read";
/// Submits a scan or the timing of the scans, whole.
pub(crate) const SUBMIT: &str = "scan_submit";
/// Opens the gate of what was submitted.
pub(crate) const PROCEED: &str = "scan_proceed";
pub(crate) const REQUESTS: [&str; 3] = [READ, SUBMIT, PROCEED];

/// The kind of a scan's job. Its result is told as every project scan's is.
pub(crate) const KIND: &str = "scheduled_scan";
/// The kind of the job that records the timing, and the key of its result.
pub(crate) const SCHEDULE_KIND: &str = "scan_schedule";
/// The engine label of that job: a phased job takes no grant, so it excludes
/// nothing.
pub(crate) const SCHEDULE_GRANT: &str = "scan-schedule";

/// The database is not the one the request is about.
pub(crate) const GENERATION_CHANGED: &str = "generation_changed";
/// The project is being scanned, or is about to be.
pub(crate) const SKIPPED: &str = "skipped_active";

const ELIGIBLE: &str = "eligible_projects";
const PROJECT: &str = "project";
const SCHEDULE: &str = "schedule";

const DETAIL_BYTES: usize = 400;
/// What the job that records the timing holds: itself, its outcome twice and
/// its statements.
const SCHEDULE_BYTES: u64 = (size_of::<Scheduling>() + 2 * size_of::<Outcome>() + 2 * DETAIL_BYTES) as u64 + 8 * 1024;

type Refused = (&'static str, String);

/// The operation a job of this class is of, by its kind.
fn operation_of(kind: &str) -> Option<&'static str> {
    match kind {
        KIND => Some(PROJECT),
        SCHEDULE_KIND => Some(SCHEDULE),
        _ => None,
    }
}

/// Whether a job of `kind` is one of this class.
pub(crate) fn is_scheduled(kind: &str) -> bool {
    operation_of(kind).is_some()
}

/// What a request of this class asks for.
#[derive(Debug)]
pub(crate) enum Asking {
    EligibleProjects,
    Project(Asked),
    Schedule(ScanTiming),
    /// To open the gate of a job of this operation.
    Proceed(&'static str),
}

/// A request, and the database generation it is about.
#[derive(Debug)]
pub(crate) struct Request {
    pub(crate) generation: String,
    pub(crate) asking: Asking,
}

impl Request {
    /// The request `kind` of the accepted JSON `payload`.
    pub(crate) fn parse(kind: &str, payload: &[u8]) -> Result<Request, Refused> {
        let malformed = |message: String| ("malformed_message", message);
        let root = Node::root(payload);
        let [operation, generation, project] = root.fields(["operation", "generation", "project"]);
        let named = operation.and_then(|node| node.string()).ok_or_else(|| malformed(format!("\"{kind}\" requires a string \"operation\"")))?;
        let (operation, members): (&'static str, &[&str]) = match (kind, named.as_str()) {
            (READ, ELIGIBLE) => (ELIGIBLE, &[]),
            (SUBMIT, PROJECT) => (PROJECT, &["submission", "project"]),
            (SUBMIT, SCHEDULE) => (SCHEDULE, &["submission", "last_completed_at", "next_scheduled_at"]),
            (PROCEED, PROJECT) => (PROJECT, &["job_id", "owner", "token", "offset", "proceed"]),
            (PROCEED, SCHEDULE) => (SCHEDULE, &["job_id", "owner", "token", "offset", "proceed"]),
            _ => return Err(malformed(format!("\"{kind}\" has no operation {:?}", crate::specification::shown(&named)))),
        };
        // An operation takes nothing it does not name, so that a caller and
        // this worker never disagree about what was asked.
        for name in root.members().map(|member| member.key.text()) {
            let name = name.unwrap_or_default();
            if !["type", "id", "operation", "generation"].contains(&name.as_ref()) && !members.contains(&name.as_ref()) {
                return Err(malformed(format!("{operation:?} of \"{kind}\" takes no {:?}", crate::specification::shown(&name))));
            }
        }
        let generation = generation
            .and_then(|node| node.string())
            .filter(|generation| operation_id(generation))
            .ok_or_else(|| malformed("\"generation\" must be 32 lowercase hexadecimal digits".to_owned()))?;
        let asking = match (kind, operation) {
            (PROCEED, operation) => Asking::Proceed(operation),
            (_, PROJECT) => {
                let project = project
                    .and_then(|node| node.string())
                    .and_then(|text| text.parse::<i64>().ok().filter(|id| (1..=MAX_PROJECT_ID).contains(id) && id.to_string() == text))
                    .ok_or_else(|| malformed("\"project\" must be a project id".to_owned()))?;
                Asking::Project(Asked { project, log: "diagnostic", request: None, scheduled: Some(generation.clone()) })
            }
            (_, SCHEDULE) => Asking::Schedule(timing(root).map_err(malformed)?),
            _ => Asking::EligibleProjects,
        };
        Ok(Request { generation, asking })
    }
}

/// When the scans were last completed and are next due: each a timestamp in
/// the one form the application writes, or null for none; what is not named
/// stays as it is.
fn timing(root: Node<'_>) -> Result<ScanTiming, String> {
    let [completed, next] = root.fields(["last_completed_at", "next_scheduled_at"]);
    if completed.is_none() && next.is_none() {
        return Err("the timing names nothing to record".to_owned());
    }
    let instant = |name: &str, node: Option<Node<'_>>| match node {
        None => Ok(None),
        Some(node) if node.raw() == b"null" => Ok(Some(None)),
        Some(node) => node
            .string()
            .filter(|text| crate::authentication::service::parse_iso_timestamp(text).is_some())
            .map(|text| Some(Some(text)))
            .ok_or_else(|| format!("{name:?} must be a UTC timestamp (YYYY-MM-DDTHH:MM:SS.sssZ) or null")),
    };
    Ok(ScanTiming { last_completed: instant("last_completed_at", completed)?, next_scheduled: instant("next_scheduled_at", next)? })
}

/// The read of the projects that are scanned, of the database `generation`:
/// or, until the adoption of older projects has looked at all of them in that
/// database (`crate::ownership`), only that it has not.
pub(crate) fn eligible_projects(generation: String) -> PagedRead {
    Box::new(move |store, out| store.browse_scanned_projects(out, &generation))
}

/// Why a request about the database `generation` is refused now, if it is.
pub(crate) fn of_generation(composition: &Composition, generation: &str) -> Result<(), Refused> {
    if composition.generation() == generation {
        return Ok(());
    }
    Err((GENERATION_CHANGED, "the application database is not the one the request is about".to_owned()))
}

/// Why the gate of a job of `kind` is not opened as one of `operation`.
pub(crate) fn mismatched(kind: &str, operation: &str) -> bool {
    operation_of(kind) != Some(operation)
}

/// The answer where no scan is made because the project already has one.
pub(crate) fn skipped(id: u64, project: i64) -> Value {
    json!({ "type": "scan_skipped", "id": id, "project": project.to_string(), "outcome": SKIPPED })
}

/// How recording the timing ended.
#[derive(Debug)]
pub(crate) struct Outcome {
    /// `committed`, `refused`, `failed` (certainly nothing) or `uncertain`.
    outcome: &'static str,
    refusal: Option<&'static str>,
    failure: Option<String>,
}

/// The job's retained result as the job reply reports it.
pub(crate) fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<Outcome>()?;
    Some(json!({ SCHEDULE_KIND: { "outcome": outcome.outcome, "refusal": outcome.refusal, "failure": outcome.failure } }))
}

/// The timing of the scans being recorded, as a job.
pub(crate) struct Scheduling {
    composition: Arc<Composition>,
    generation: String,
    timing: ScanTiming,
    /// Held for its release alone.
    held: Option<Reservation>,
}

impl Scheduling {
    pub(crate) fn new(composition: Arc<Composition>, generation: String, timing: ScanTiming) -> Scheduling {
        Scheduling { composition, generation, timing, held: None }
    }

    fn end(self: Box<Self>, execution: &Execution<'_>, outcome: &'static str, refusal: Option<&'static str>, failure: Option<&str>) -> Next {
        let failure: Option<String> = failure.map(|failure| failure.chars().take(DETAIL_BYTES / 4).collect());
        let settled = execution.settle_processing("the timing of the project scans", matches!(outcome, "committed" | "refused"), failure.as_deref(), || {
            Some(format!("recording the timing of the project scans ended {outcome}"))
        });
        execution.retain_held(Arc::new(Outcome { outcome, refusal, failure }));
        Next::Done(settled)
    }

    fn written(self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let disposition = written.disposition();
        match written.outcome {
            WriteOutcome::Committed(decision) => match decision.take::<Option<&'static str>>() {
                Some(None) => self.end(execution, "committed", None, None),
                Some(refusal) => self.end(execution, "refused", refusal, None),
                None => self.end(execution, "failed", None, Some("the operation decided nothing")),
            },
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => {
                let outcome = if disposition == Disposition::Uncertain { "uncertain" } else { "failed" };
                self.end(execution, outcome, None, Some(&format!("the transaction did not commit ({})", fault.class.name())))
            }
            WriteOutcome::NotAttempted(_) => self.end(execution, "failed", None, Some("not attempted")),
        }
    }
}

impl Continuation for Scheduling {
    fn kind(&self) -> &'static str {
        SCHEDULE_KIND
    }

    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity { generation: Some(self.composition.generation().into()), operation: None, phase: "schedule", item: None }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Authorized(_) => Next::Await(
                self,
                Wait::Reserve {
                    class: Class::Ordinary,
                    needs: vec![(Resource::DatabaseRequests, Need::count(1)), (Resource::Structures, Need::new(0, SCHEDULE_BYTES))],
                },
            ),
            Completion::Reserved(mut reservation) => match reservation.split(Resource::DatabaseRequests, Need::count(1)) {
                Ok(unit) => {
                    self.held = Some(reservation);
                    Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation: unit })
                }
                Err(_) => self.end(execution, "failed", None, Some("the reservation holds no database request unit")),
            },
            Completion::Written(written) => self.written(execution, written),
            Completion::Unreservable(exhausted) => {
                self.end(execution, "failed", None, Some(&format!("its capacity can never be reserved: {exhausted}")))
            }
            Completion::Stopped | Completion::Retired => self.end(execution, "failed", None, Some("stopped before any effect")),
            _ => self.end(execution, "failed", None, Some("recording the timing waits for no claim or settlement")),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        if w.of_generation(&self.generation).is_some() {
            return Ok(Decision::new(Some(GENERATION_CHANGED)));
        }
        w.record_scan_timing(&self.timing)?;
        Ok(Decision::new(None::<&'static str>))
    }

    /// The same two values recorded again are the same two values.
    fn retries_uncertain(&self) -> bool {
        true
    }
}
