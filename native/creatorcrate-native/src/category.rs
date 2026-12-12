//! Deletion of a project category's directory (WP3-D5): the one category
//! management mutation brought forward from RC-11, because a generated output
//! can need the category's directory and its catalogue row between its
//! admission and its registration.
//!
//! **Authority.** The deletion is one durable operation of the project's
//! scope with one item, the capture of the category directory into the
//! operation's own retention slot (`durable::Executing::capture_if`). Its
//! admission, in the existing generation-guarded `IMMEDIATE` transaction,
//! establishes both dimensions at once: physically, the directory is vacated,
//! which is incompatible with any other operation's pending effect on it or
//! beneath it, and from then on keeps every creation beneath it out; in the
//! catalogue, the category row must still be the planned one with no
//! referenced asset, and no admitted, unregistered output of another
//! operation may require the category's identity (its id, not its path, so a
//! future `Exact` naming grant cannot separate the two). A generated output
//! is in turn refused at its own admission while the deletion's capture is
//! pending (`generated::Authorization`). Either refusal is immediate and names
//! what holds the category; nothing waits.
//!
//! **Emptiness at the boundary.** Only an empty directory is deleted, and
//! nothing in it is ever removed: the capture's operation-time check
//! enumerates the directory it is about to move, on the same lookup,
//! immediately before the rename, while the admission keeps every other
//! native effect out of it. A directory holding anything is refused with
//! nothing moved. Writers that do not take part in native admission (the
//! remaining legacy Node.js asset writers) can still add an entry between
//! that check and the rename, so the captured directory is enumerated again
//! in its retention slot: one that is no longer empty is never registered.
//! Its round is closed before anyone is asked to register it, and the
//! directory, with what reached it, is restored. Once captured and
//! registered, the retained entry is disposed of only by the empty-only
//! removal (`DisposalMode::EmptyDirectory`), where the operating system's
//! `rmdir` decides again, and no explicit request can widen that
//! (`recovery::dispose`).
//!
//! **Settlement.** The captured directory is the round's one member, and the
//! existing category deletion transaction of Node.js (the preference reset and
//! the row's deletion with the order compacted) is that round's registration,
//! written atomically with its receipt. Only a committed receipt authorizes
//! disposing of the retained directory ([`disposition`]), through the shared
//! recovery cleanup, which a restart or a registration retry repeats from the
//! records alone. A round whose registration is definitively refused is a
//! removal round and is closed in the transaction that establishes it has no
//! receipt (`Write::close_registration`, decision C1B-D1): no delayed or
//! repeated request can commit it afterwards, and the operation's cleanup
//! restores the original directory to its path through the shared recovery
//! restoration, never over another entry. The deletion then reports a
//! refusal, with the row and the directory as they were. A registration
//! whose outcome is not known keeps its round open for recovery to request
//! again; it is never taken for a refusal.
//!
//! **Absent directory** (decision C1B-D2). A capture whose own lookup finds
//! nothing moves nothing and is recorded `not_applied`, but it keeps the
//! admitted protection of the directory's path and the category's identity,
//! and it is the round's one member: the same registration deletes the row,
//! records only, under the same permit and receipt, and only the operation's
//! settlement afterwards releases the path. No retained material exists, so
//! nothing is restored or disposed of; a closed round of an absent directory
//! only releases its protection, with the row kept.

use std::fmt;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::durable::resumable::{self, Admitted, Admission, Command, Completed, Operation, Prepared};
use crate::durable::{self, ItemSpec, OperationSpec};
use crate::filesystem::directory::require_empty;
use crate::filesystem::movement::{Capture, Checked, DisposalMode};
use crate::filesystem::read::EntryKind;
use crate::filesystem::workspace::{Flow, FsError, FsErrorKind};
use crate::jobs::{
    Class, Completion, Continuation, Decision, Execution, Identity, IssueRefused, Next, Reservation,
    Resource, Retained, Unrecorded, Wait, WriteOutcome, Written,
};
use crate::persistence::records::{
    Effect, ItemRecord, OperationId, OperationRecord, Phase, Write,
};
use crate::persistence::registration::RoundSettlement;
use crate::persistence::{PersistenceError, Store};
use crate::recovery::job::{Composition, Project, register};

/// The operation's label, which Node.js routes the round's registration by.
pub const LABEL: &str = "Category deletion";
/// A capture's or operation's recorded context names the deletion under this
/// member; its presence is the disposal authority, never the label.
const CONTEXT: &str = "category_deletion";
/// Captures stage no bytes; the operation's private directory holds only the
/// retention slot.
const WORKSPACE_BYTES: u64 = 0;
const MAX_DETAIL_BYTES: usize = 512;

/// The engine grant of the deletion of category `category` of `project`: one
/// grant per category, so the deletion never waits behind the project's
/// processing jobs or another category's deletion. What it may change is
/// decided by its durable admission, not by the grant.
pub fn grant(project: i64, category: i64) -> String {
    format!("category:{project}:{category}")
}

/// A validated deletion: the project as the application read it, and the
/// category's identity and directory.
pub struct Deletion {
    project: Project,
    category: i64,
    slug: String,
}

impl Deletion {
    /// `{ "scope": <project>, "category": { "id": n, "slug": one plain
    /// component } }`, which must be exactly what `grant` names.
    pub fn parse(bytes: &[u8], grant: &str) -> Result<Deletion, String> {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|e| format!("the specification is not JSON: {e}"))?;
        let project = Project::parse(value.get("scope"))?;
        let category = value.get("category").and_then(Value::as_object).ok_or(
            "\"category\" must be { \"id\": a positive integer, \"slug\": one plain path component }",
        )?;
        let id = category
            .get("id")
            .and_then(Value::as_i64)
            .filter(|id| *id > 0)
            .ok_or("\"category.id\" must be a positive integer")?;
        let slug = category
            .get("slug")
            .and_then(Value::as_str)
            .ok_or("\"category.slug\" must be a string")?;
        if slug.is_empty() || slug.contains(['/', '\\', '\0']) || slug == "." || slug == ".." {
            return Err(format!("the category directory {slug:?} is not one plain path component"));
        }
        if self::grant(project.id, id) != grant {
            return Err("the specification names another category than the job's grant".to_owned());
        }
        Ok(Deletion {
            project,
            category: id,
            slug: slug.to_owned(),
        })
    }

    fn context(&self) -> String {
        json!({ CONTEXT: {
            "project_id": self.project.id,
            "category_id": self.category,
            "slug": self.slug,
        }})
        .to_string()
    }
}

/// Why the catalogue refused the deletion at its admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    CategoryMissing,
    HasAssets,
    InUse,
}

impl Refusal {
    const ALL: [Refusal; 3] = [Refusal::CategoryMissing, Refusal::HasAssets, Refusal::InUse];

    fn code(self) -> &'static str {
        match self {
            Refusal::CategoryMissing => "category_missing",
            Refusal::HasAssets => "has_assets",
            Refusal::InUse => "in_use",
        }
    }

    /// The precondition's refusal, as its admission records it:
    /// `<code>: <why>`.
    fn reason(self, why: impl fmt::Display) -> String {
        format!("{}: {why}", self.code())
    }

    /// The refusal an admission decision names, read from the decision the
    /// committed admission made or a replay read back from its records
    /// (`not authorized: <code>: <why>`), never from what an attempt that
    /// may have rolled back saw.
    fn decided(decision: &str) -> Option<Refusal> {
        let reason = decision.strip_prefix(durable::NOT_AUTHORIZED)?;
        let (code, _) = reason.split_once(": ")?;
        Refusal::ALL.into_iter().find(|refusal| refusal.code() == code)
    }
}

/// The catalogue precondition of the deletion's admission, evaluated in the
/// admission transaction (`durable::Precondition`): the category row must
/// still be the planned one with no referenced asset, and no admitted,
/// unregistered output of another operation may require the category. Its
/// refusal is returned as its decision, never kept anywhere else, so only the
/// attempt that commits it decides.
fn eligibility(
    w: &Write<'_>,
    project: i64,
    category: i64,
    slug: &str,
    operation: &OperationId,
) -> Result<Result<(), String>, PersistenceError> {
    match w.catalogue_category(project, category)? {
        Some(row) if row.directory_slug == slug => {}
        _ => return Ok(Err(Refusal::CategoryMissing.reason("the category no longer exists"))),
    }
    let assets = w.category_asset_count(project, category)?;
    if assets > 0 {
        return Ok(Err(Refusal::HasAssets.reason(format_args!(
            "the category still has {assets} referenced asset(s)"
        ))));
    }
    let outputs = w.pending_category_references(project, category, operation)?;
    if outputs > 0 {
        return Ok(Err(Refusal::InUse.reason(format_args!(
            "{outputs} admitted output(s) not yet registered require the category"
        ))));
    }
    Ok(Ok(()))
}

/// What the deletion established, retained as the job's result.
#[derive(Debug)]
pub struct DeletionOutcome {
    category: i64,
    operation_id: Option<String>,
    /// `deleted`, `refused`, `unregistered`, `uncertain`, `stopped`,
    /// `failed`, or `unrecorded`: the capture's known outcome (`directory`)
    /// was handed back without its recording committing (`unrecorded`).
    outcome: &'static str,
    /// What the deletion established about the directory: `captured`, or
    /// `absent` (its records are settled with nothing moved).
    directory: Option<&'static str>,
    /// For a refusal: `category_missing`, `has_assets`, `in_use`,
    /// `not_empty`, `wrong_type`, `link`, `changed`, `archived`, or
    /// `not_registered` (the registration was definitively refused and the
    /// directory restored); `null` for another filesystem refusal, which
    /// `reason` classifies.
    refusal: Option<&'static str>,
    reason: Option<FsErrorKind>,
    detail: Option<String>,
    phase: Option<Phase>,
    failure: Option<String>,
    /// The capture whose known outcome the write owner handed back
    /// unrecorded, with its database settlement (SET-01).
    unrecorded: Option<resumable::UnrecordedOutcome>,
}

impl DeletionOutcome {
    fn new(category: i64, outcome: &'static str) -> DeletionOutcome {
        DeletionOutcome {
            category,
            operation_id: None,
            outcome,
            directory: None,
            refusal: None,
            reason: None,
            detail: None,
            phase: None,
            failure: None,
            unrecorded: None,
        }
    }

    /// The deletion's own work is over with a definite outcome, whatever
    /// later cleanup left to recovery.
    fn definite(&self) -> bool {
        matches!(self.outcome, "deleted" | "refused")
    }
}

fn bounded(text: String) -> String {
    if text.len() <= MAX_DETAIL_BYTES {
        return text;
    }
    let mut end = MAX_DETAIL_BYTES - 3;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

/// The job's retained result as the job reply reports it.
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<DeletionOutcome>()?;
    let mut summary = json!({
        "category_id": outcome.category,
        "operation_id": outcome.operation_id,
        "outcome": outcome.outcome,
        "directory": outcome.directory,
        "refusal": outcome.refusal,
        "reason": outcome.reason.map(FsErrorKind::name),
        "detail": outcome.detail,
        "phase": outcome.phase.map(Phase::as_str),
        "failure": outcome.failure,
    });
    if let Some(unrecorded) = &outcome.unrecorded {
        summary["unrecorded"] = unrecorded.summary();
    }
    Some(json!({ CONTEXT: summary }))
}

/// The disposal of a category directory a deletion captured: empty-only, and
/// only for a capture whose recorded context names a category deletion. The
/// recovery pass consults it only for an applied capture of a committed
/// round, that is, once the category's row was deleted.
pub fn disposition(_: &OperationRecord, item: &ItemRecord) -> Option<DisposalMode> {
    let context: Value = serde_json::from_str(item.registration_context.as_deref()?).ok()?;
    (item.effect == Effect::Capture && context.get(CONTEXT).is_some())
        .then_some(DisposalMode::EmptyDirectory)
}

/// The job body of a gated `category_delete` job of grant `grant`.
pub fn run_delete(composition: &Composition, grant: &str, execution: &Execution) -> Result<(), String> {
    let specification = execution
        .specification()
        .ok_or("the job received no specification")?;
    let deletion = Deletion::parse(&specification.bytes, grant)?;
    if specification.declared.paths < 1 {
        return Err("the specification declared no affected path".to_owned());
    }
    drop(specification);
    let outcome = if deletion.project.archived {
        let mut outcome = DeletionOutcome::new(deletion.category, "refused");
        outcome.refusal = Some("archived");
        outcome.detail = Some("mutations are withheld while the project is archived".to_owned());
        outcome
    } else {
        let scope = composition.project_scope(&deletion.project, WORKSPACE_BYTES)?;
        let mut store = composition.store()?;
        let result = delete(&mut store, &scope, &deletion, execution);
        let closed = store
            .close()
            .map_err(|e| format!("the native database connection did not close: {e}"));
        let mut outcome = result?;
        if let Err(error) = closed {
            outcome.failure.get_or_insert(error);
        }
        outcome
    };
    let settled = execution.settle_processing(
        &format!("category deletion {}", outcome.operation_id.as_deref().unwrap_or("-")),
        outcome.definite(),
        outcome.failure.as_deref(),
        || Some(format!("the category deletion ended {}", outcome.outcome)),
    );
    execution.retain(Arc::new(outcome));
    settled
}

/// Captures the category directory under its admission, has the round
/// registered and the operation cleaned up. An error before the operation
/// is recorded is the job's; after that the outcome carries it, with the
/// rest left to the operation's recovery.
fn delete(
    store: &mut Store,
    scope: &durable::Scope,
    deletion: &Deletion,
    execution: &Execution,
) -> Result<DeletionOutcome, String> {
    let mut decide = || {
        if execution.stop_requested() {
            Flow::Stop
        } else {
            Flow::Continue
        }
    };
    let id = store
        .write(|w| w.random_operation_id())
        .map_err(|e| e.to_string())?;
    let owned = execution
        .own(store.generation(), id.as_str())
        .map_err(|refused| format!("the operation could not be owned: {refused:?}"))?;
    let context = deletion.context();
    let spec = OperationSpec {
        id: id.clone(),
        label: LABEL.to_owned(),
        registration_context: Some(context.clone()),
    };
    let (prepared, dir) =
        durable::prepare(store, scope, spec, WORKSPACE_BYTES, &owned).map_err(|e| e.to_string())?;
    let mut executing = prepared
        .begin(vec![ItemSpec {
            effect: Effect::Capture,
            path: deletion.slug.clone(),
            source_path: None,
            registration_context: Some(context),
        }])
        .map_err(|e| e.to_string())?;
    let mut outcome = DeletionOutcome::new(deletion.category, "refused");
    outcome.operation_id = Some(id.as_str().to_owned());

    let (project, category, slug) = (deletion.project.id, deletion.category, deletion.slug.as_str());
    let eligible = |w: &Write<'_>| eligibility(w, project, category, slug, &id);
    let durable::Executed { outcome: checked, recorded } = executing
        .capture_if(
            &dir,
            EntryKind::Directory,
            Some(&eligible),
            |root, path, found| require_empty(root, path, found),
            &mut decide,
        )
        .map_err(|e| e.to_string())?;
    if let Err(error) = recorded {
        // An admission that could not be recorded attempted nothing, and its
        // capture is not pending; otherwise the capture ran and its outcome
        // is unrecorded, so recovery takes it as possibly issued and keeps
        // the directory protected.
        let attempted = !matches!(
            &checked,
            Checked::Capture(Capture::Refused { error, .. }) if error.kind == FsErrorKind::NotAdmitted
        );
        outcome.outcome = if attempted { "uncertain" } else { "failed" };
        outcome.failure = Some(format!(
            "the capture could not be recorded, so the operation is left to recovery: {error}"
        ));
        return Ok(outcome);
    }
    // Moved into the match, so nothing of it outlives the match. `withheld`
    // is why a captured directory must not be registered: the capture's own
    // check found it empty, but something reached it before the rename.
    let mut withheld = None;
    let captured = match { checked } {
        Checked::Absent { error, .. } => {
            outcome.directory = Some("absent");
            outcome.detail = Some(bounded(error.to_string()));
            false
        }
        // The slot stays retained after this value is dropped; recovery
        // reattaches it from the records.
        Checked::Capture(Capture::Captured(retained)) => {
            outcome.directory = Some("captured");
            withheld = match retained.holds_nothing() {
                Ok(true) => None,
                Ok(false) => Some(FsError::new(
                    FsErrorKind::NotEmpty,
                    format!("directory {slug} was no longer empty once captured, so it is restored"),
                )),
                Err(error) => Some(error),
            };
            drop(retained);
            true
        }
        Checked::Capture(Capture::Uncertain { error, retained }) => {
            drop(retained);
            outcome.outcome = "uncertain";
            outcome.reason = Some(error.kind);
            outcome.detail = Some(bounded(error.to_string()));
            false
        }
        Checked::Capture(Capture::Stopped { .. }) => {
            outcome.outcome = "stopped";
            false
        }
        Checked::Capture(Capture::Refused { error, .. }) => {
            refused(&mut outcome, &error);
            false
        }
    };

    let finished = match executing.finish() {
        Ok(finished) => finished,
        Err(error) => {
            outcome.failure = Some(error.to_string());
            return Ok(outcome);
        }
    };
    let mut uncommitted = false;
    if let Some(request) = &finished.registration {
        let settled = match &withheld {
            // The round was never delivered, so nothing can have committed
            // it: it is closed at once, and the directory restored below.
            Some(_) => store
                .write(|w| w.close_registration(&request.operation_id, request.round))
                .map(|()| RoundSettlement::Uncommitted),
            None => register(store, execution, &owned, request, finished.after_registration)
                .map(|settled| settled.round),
        };
        match settled {
            Ok(RoundSettlement::Committed { unsettled, .. }) => {
                outcome.outcome = "deleted";
                if let Some(error) = unsettled {
                    outcome.failure = Some(format!(
                        "the deletion committed, but its operation could not move on: {error}"
                    ));
                    return Ok(outcome);
                }
            }
            Ok(RoundSettlement::Uncommitted) => uncommitted = true,
            Err(error) => {
                outcome.outcome = "unregistered";
                outcome.failure = Some(error.to_string());
                return Ok(outcome);
            }
        }
    } else if captured {
        outcome.outcome = "unregistered";
    }
    drop(dir);
    // The operation's own cleanup, under the ownership it was prepared
    // under: the empty-only disposal once the round committed, or the
    // restoration of the directory once its round was closed, then the
    // private directory's empty-only removal.
    let dispositions: crate::recovery::Dispositions<'_> = &disposition;
    match crate::recovery::recover_operation(store, scope, WORKSPACE_BYTES, dispositions, &mut decide, &owned) {
        Ok(reports) => {
            outcome.phase = match reports.iter().find(|report| report.operation_id == id) {
                Some(report) => Some(report.phase),
                None => store
                    .operation(&id)
                    .ok()
                    .flatten()
                    .map(|record| record.phase)
                    .or(Some(finished.phase)),
            };
        }
        Err(error) => outcome.failure = Some(error.to_string()),
    }
    if uncommitted {
        let closed = store
            .operation(&id)
            .ok()
            .flatten()
            .is_some_and(|record| record.registration_closed());
        if closed && outcome.phase == Some(Phase::Settled) {
            // The deletion definitively did not commit, and nothing of it
            // remains: the row stands and the directory is back, or was
            // never there.
            outcome.outcome = "refused";
            match withheld {
                Some(error) => refused(&mut outcome, &error),
                None => {
                    outcome.refusal = Some("not_registered");
                    outcome.detail = Some(
                        "the category's deletion was refused when it was registered; its directory was kept".to_owned(),
                    );
                }
            }
        } else {
            outcome.outcome = "unregistered";
            outcome.detail = Some(
                if closed {
                    "the category's deletion did not commit; its directory awaits restoration by the operation's recovery"
                } else {
                    "the category's deletion is not registered yet; the operation's recovery registers it"
                }
                .to_owned(),
            );
        }
    }
    Ok(outcome)
}

/// A category deletion executed as continuation steps on the permanent
/// engine (AP-01, AP-07, AR-01), through the shared resumable durable
/// operation (`durable::resumable`): the same operation, items, admission
/// precondition ([`eligibility`]), capture with its operation-time emptiness
/// check and recorded outcomes as [`run_delete`], but it waits for its
/// specification, its capacity and every database command without holding a
/// worker, its commands are attempted by the session's write owner, and the
/// known outcome of its capture is kept until the owner records it.
///
/// It ends once the operation's execution is complete: the registration
/// round that completion issues for a captured or absent directory is left
/// issued and unregistered. Registering it runs the existing Node.js
/// category transaction through `register`'s synchronous wait, which a
/// continuation does not use, and native category registration is L2's
/// (AR-03), so this composition is not activated: `run_delete` remains the
/// production body. The operation's own cleanup pass
/// (`recovery::recover_operation`) is likewise left to recovery.
#[cfg_attr(not(test), expect(dead_code, reason = "the resumable category deletion is not activated: its registration is L2's (AR-03)"))]
pub struct Deleting {
    composition: Arc<Composition>,
    grant: String,
    deletion: Option<Deletion>,
    scope: Option<Arc<durable::Scope>>,
    operation: Option<Operation>,
    /// The database request unit, held between two commands.
    request: Option<Reservation>,
    /// The operation's outcome capacity, held from before its first command
    /// until the job ends.
    outcomes: Option<Reservation>,
    pending: Option<Pending>,
    outcome: Option<DeletionOutcome>,
    /// Why the preparation failed, while its record is settled.
    unprepared: Option<FsError>,
    /// The capture ran, so a failure to record it leaves it uncertain.
    attempted: bool,
}

/// The database command a [`Deleting`] waits for.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(test), expect(dead_code, reason = "the resumable category deletion is not activated: its registration is L2's (AR-03)"))]
enum Pending {
    /// Decides the operation's identifier.
    Identify,
    Operation(Command),
}

#[cfg_attr(not(test), expect(dead_code, reason = "the resumable category deletion is not activated: its registration is L2's (AR-03)"))]
impl Deleting {
    pub fn new(composition: Arc<Composition>, grant: String) -> Deleting {
        Deleting {
            composition,
            grant,
            deletion: None,
            scope: None,
            operation: None,
            request: None,
            outcomes: None,
            pending: None,
            outcome: None,
            unprepared: None,
            attempted: false,
        }
    }

    /// The first step, with the authorized specification: validates it and
    /// waits for the settlement capacity of the operation, reserved at once.
    fn start(mut self: Box<Self>, execution: &Execution<'_>, specification: crate::jobs::Specification) -> Next {
        let deletion = match Deletion::parse(&specification.bytes, &self.grant) {
            Ok(deletion) => deletion,
            Err(error) => return Next::Done(Err(error)),
        };
        if specification.declared.paths < 1 {
            return Next::Done(Err("the specification declared no affected path".to_owned()));
        }
        drop(specification);
        if deletion.project.archived {
            let mut outcome = DeletionOutcome::new(deletion.category, "refused");
            outcome.refusal = Some("archived");
            outcome.detail = Some("mutations are withheld while the project is archived".to_owned());
            self.outcome = Some(outcome);
            return self.end(execution);
        }
        match self.composition.project_scope(&deletion.project, WORKSPACE_BYTES) {
            Ok(scope) => self.scope = Some(Arc::new(scope)),
            Err(error) => return Next::Done(Err(error)),
        }
        self.outcome = Some(DeletionOutcome::new(deletion.category, "refused"));
        self.deletion = Some(deletion);
        Next::Await(
            self,
            Wait::Reserve {
                class: Class::Ordinary,
                needs: resumable::needs(1),
            },
        )
    }

    /// Hands `pending` to the session's write owner with the request unit.
    fn send(mut self: Box<Self>, pending: Pending) -> Next {
        let Some(reservation) = self.request.take() else {
            return Next::Done(Err("the deletion holds no database request unit".to_owned()));
        };
        let class = match pending {
            Pending::Identify => crate::jobs::WriteClass::Ordinary,
            Pending::Operation(command) => command.class(),
        };
        self.pending = Some(pending);
        Next::Await(self, Wait::Write { class, reservation })
    }

    fn outcome(&mut self) -> &mut DeletionOutcome {
        self.outcome
            .get_or_insert_with(|| DeletionOutcome::new(0, "failed"))
    }

    /// Ends the job with what the deletion established, retained as its
    /// result. The operation's ownership ends with the job.
    fn end(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let outcome = self
            .outcome
            .take()
            .unwrap_or_else(|| DeletionOutcome::new(0, "failed"));
        let settled = execution.settle_processing(
            &format!("category deletion {}", outcome.operation_id.as_deref().unwrap_or("-")),
            outcome.definite(),
            outcome.failure.as_deref(),
            || Some(format!("the category deletion ended {}", outcome.outcome)),
        );
        execution.retain(Arc::new(outcome));
        Next::Done(settled)
    }

    /// Ends the job after `command` could not be committed: before anything
    /// was issued that is no outcome of the deletion's own, except where an
    /// admission may have committed, so the records keep it admitted and
    /// recovery takes it as possibly issued. A capture's recording is
    /// [`Deleting::unrecorded`]'s.
    fn unwritten(mut self: Box<Self>, execution: &Execution<'_>, command: &str, why: String) -> Next {
        let attempted = self.attempted;
        if let Some(operation) = self.operation.as_mut() {
            operation.halt();
        }
        let outcome = self.outcome();
        outcome.outcome = if attempted { "uncertain" } else { "failed" };
        outcome.failure = Some(format!(
            "the {command} could not be recorded, so the operation is left to recovery: {why}"
        ));
        self.end(execution)
    }

    /// The write recording the capture's known outcome (or its withholding)
    /// was handed back without a commit (SET-01): the job ends with that
    /// outcome as it is, `unrecorded` once the capture ran and its outcome
    /// is known, never reported as failed or uncertain for the recording's
    /// sake, beside the capture's item outcome with its evidence and the
    /// recording's typed settlement. The records keep the capture admitted
    /// and protected; its ownership, grant and reservations end with the
    /// job, so recovery can acquire the operation again.
    fn unrecorded(mut self: Box<Self>, execution: &Execution<'_>, why: String, recording: Option<Unrecorded>) -> Next {
        let attempted = self.attempted;
        let unrecorded = match (self.operation.as_mut(), recording) {
            (Some(operation), Some(recording)) => operation.unrecorded(recording),
            (Some(operation), None) => {
                operation.halt();
                None
            }
            (None, _) => None,
        };
        let outcome = self.outcome();
        // A capture that applied, or found the directory absent, names its
        // directory; a refused, stopped or uncertain capture keeps that
        // physical outcome as it is.
        if attempted && outcome.directory.is_some() {
            outcome.outcome = "unrecorded";
        }
        let settlement = unrecorded.as_ref().map_or_else(
            || "unknown".to_owned(),
            |unrecorded| {
                format!(
                    "{}, {}",
                    unrecorded.recording.unresolved.name(),
                    unrecorded.recording.disposition.name()
                )
            },
        );
        outcome.failure = Some(format!(
            "the capture's known outcome was handed back unrecorded ({settlement}), so the operation is left to recovery: {why}"
        ));
        outcome.unrecorded = unrecorded;
        self.end(execution)
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let disposition = written.disposition();
        let uncertain = written.uncertain;
        self.request = Some(written.reservation);
        let Some(pending) = self.pending.take() else {
            return Next::Done(Err("a write completed that the deletion did not wait for".to_owned()));
        };
        let decision = match written.outcome {
            WriteOutcome::Committed(decision) => decision,
            not_committed if matches!(pending, Pending::Operation(Command::Record)) => {
                let why = match &not_committed {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => fault.class.name(),
                    _ => "not attempted",
                };
                let recording = Unrecorded::new(not_committed, disposition, uncertain);
                return self.unrecorded(execution, why.to_owned(), recording);
            }
            not_committed => {
                let why = match not_committed {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) if fault.uncertain => {
                        // An uncertain admission may have made the capture
                        // pending without issuing it: recovery reconciles it.
                        format!("{} (its commit is uncertain)", fault.detail)
                    }
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => fault.detail,
                    WriteOutcome::NotAttempted(refusal) => format!("not attempted: {refusal:?}"),
                    WriteOutcome::Committed(_) => unreachable!("matched above"),
                };
                return match pending {
                    Pending::Identify => Next::Done(Err(format!(
                        "the operation's identifier could not be decided: {why}"
                    ))),
                    Pending::Operation(Command::Prepare) => Next::Done(Err(format!(
                        "the operation could not be recorded: {why}"
                    ))),
                    Pending::Operation(Command::Unprepared) => self.failed_preparation(),
                    Pending::Operation(command) => self.unwritten(execution, command.name(), why),
                };
            }
        };
        match pending {
            Pending::Identify => self.identified(execution, decision),
            Pending::Operation(Command::Prepare) => {
                let Some(operation) = self.operation.as_mut() else {
                    return Next::Done(Err("no operation was prepared".to_owned()));
                };
                match operation.prepared() {
                    Prepared::Ready => self.send(Pending::Operation(Command::Begin)),
                    Prepared::Failed { error, settle } => {
                        self.unprepared = Some(error);
                        if settle {
                            self.send(Pending::Operation(Command::Unprepared))
                        } else {
                            self.failed_preparation()
                        }
                    }
                }
            }
            Pending::Operation(Command::Unprepared) => self.failed_preparation(),
            Pending::Operation(Command::Begin) => {
                if let Some(operation) = self.operation.as_mut() {
                    operation.begun();
                }
                self.send(Pending::Operation(Command::Admit(1)))
            }
            Pending::Operation(Command::Admit(count)) => {
                let Some(admission) = decision.take::<Admission>() else {
                    return Next::Done(Err("the admission decided nothing".to_owned()));
                };
                self.admitted(execution, count, admission)
            }
            Pending::Operation(Command::Record) => {
                if let Some(operation) = self.operation.as_mut() {
                    operation.recorded();
                }
                self.send(Pending::Operation(Command::Finish))
            }
            Pending::Operation(Command::Finish) => {
                let Some(Completed(request)) = decision.take::<Completed>() else {
                    return Next::Done(Err("the completion decided nothing".to_owned()));
                };
                let outcome = self.outcome();
                if request.is_some() {
                    outcome.phase = Some(Phase::Registering);
                    if outcome.outcome != "uncertain" {
                        outcome.outcome = "unregistered";
                        outcome.detail = Some(
                            "the deletion's registration round is issued; its registration is not part of this composition"
                                .to_owned(),
                        );
                    }
                }
                if let Some(operation) = self.operation.take() {
                    drop(operation.close());
                }
                self.end(execution)
            }
        }
    }

    /// The operation's identifier is decided: the job takes its ownership
    /// before anything of it is recorded, and records its preparation.
    fn identified(mut self: Box<Self>, execution: &Execution<'_>, decision: Decision) -> Next {
        let (Some(id), Some(deletion), Some(scope)) =
            (decision.take::<OperationId>(), self.deletion.as_ref(), self.scope.as_ref())
        else {
            return Next::Done(Err("the operation's identifier was not decided".to_owned()));
        };
        let generation = self.composition.generation().to_owned();
        // A fresh identifier is owned by nobody; a refusal means only that
        // the session is retiring.
        let authority = match execution.own(&generation, id.as_str()) {
            Ok(owned) => owned.into_authority(),
            Err(refused) => {
                return Next::Done(Err(format!("the operation could not be owned: {refused:?}")));
            }
        };
        let context = deletion.context();
        let spec = OperationSpec {
            id: id.clone(),
            label: LABEL.to_owned(),
            registration_context: Some(context.clone()),
        };
        let items = vec![ItemSpec {
            effect: Effect::Capture,
            path: deletion.slug.clone(),
            source_path: None,
            registration_context: Some(context),
        }];
        match Operation::new(Arc::clone(scope), generation, spec, items, WORKSPACE_BYTES, authority) {
            Ok(operation) => self.operation = Some(operation),
            Err(error) => return Next::Done(Err(error.to_string())),
        }
        self.outcome().operation_id = Some(id.as_str().to_owned());
        self.send(Pending::Operation(Command::Prepare))
    }

    /// The capture's admission committed: issues it at once, in this step,
    /// or records nothing more if it was refused.
    fn admitted(mut self: Box<Self>, execution: &Execution<'_>, count: usize, admission: Admission) -> Next {
        let (Some(operation), Some(deletion)) = (self.operation.as_mut(), self.deletion.as_ref()) else {
            return Next::Done(Err("no operation is executing".to_owned()));
        };
        match operation.admitted(count, admission) {
            Admitted::Refused(error) => {
                refused(self.outcome(), &error);
                self.send(Pending::Operation(Command::Finish))
            }
            Admitted::Issue => {
                let slug = deletion.slug.clone();
                let stop = || {
                    if execution.stop_requested() {
                        Flow::Stop
                    } else {
                        Flow::Continue
                    }
                };
                // Refused (the session is retiring, or the recording
                // authority is permanently invalid): the admitted capture is
                // never issued, and its item is recorded as not applied
                // where the authority allows.
                let issue = match operation.issue_scope().map(|scope| execution.issue(scope)) {
                    Some(Ok(issue)) => issue,
                    refused => {
                        let (reason, state) = match refused {
                            Some(Err(refused @ IssueRefused::Unrecordable)) => (refused.reason(), "failed"),
                            Some(Err(refused)) => (refused.reason(), "stopped"),
                            _ => ("no call is admitted", "stopped"),
                        };
                        if let Err(error) = operation.withhold(reason) {
                            return Next::Done(Err(error.to_string()));
                        }
                        let outcome = self.outcome();
                        outcome.outcome = state;
                        if state == "failed" {
                            outcome.detail = Some(format!("the capture was not issued: {reason}"));
                        }
                        return self.send(Pending::Operation(Command::Record));
                    }
                };
                let captured = operation.capture_checked(
                    issue,
                    EntryKind::Directory,
                    |root, path, found| require_empty(root, path, found),
                    stop,
                    |checked| captured(checked, &slug),
                );
                match captured {
                    Ok(captured) => {
                        self.attempted = true;
                        captured.apply(self.outcome());
                        self.send(Pending::Operation(Command::Record))
                    }
                    // Admitted but never issued: it stays pending for
                    // recovery to reconcile.
                    Err(error) => {
                        let outcome = self.outcome();
                        outcome.outcome = "failed";
                        outcome.failure = Some(error.to_string());
                        self.end(execution)
                    }
                }
            }
        }
    }

    /// The preparation's directory was not created: the job fails as the
    /// synchronous body does, with the record settled or left to recovery.
    fn failed_preparation(mut self: Box<Self>) -> Next {
        let error = self
            .unprepared
            .take()
            .map_or_else(|| "the private directory was not created".to_owned(), |error| error.to_string());
        Next::Done(Err(error))
    }
}

/// What the deletion's capture established, read while its retained
/// capability is open.
#[cfg_attr(not(test), expect(dead_code, reason = "the resumable category deletion is not activated: its registration is L2's (AR-03)"))]
struct Captured {
    directory: Option<&'static str>,
    outcome: Option<&'static str>,
    reason: Option<FsErrorKind>,
    detail: Option<String>,
    refusal: Option<FsError>,
}

#[cfg_attr(not(test), expect(dead_code, reason = "the resumable category deletion is not activated: its registration is L2's (AR-03)"))]
impl Captured {
    fn apply(self, outcome: &mut DeletionOutcome) {
        if let Some(error) = &self.refusal {
            refused(outcome, error);
            return;
        }
        outcome.directory = self.directory;
        if let Some(state) = self.outcome {
            outcome.outcome = state;
        }
        outcome.reason = self.reason.or(outcome.reason);
        if self.detail.is_some() {
            outcome.detail = self.detail;
        }
    }
}

/// Classifies the deletion's capture as [`delete`] does; a captured directory
/// no longer empty is reported as withheld, never as deleted.
#[cfg_attr(not(test), expect(dead_code, reason = "the resumable category deletion is not activated: its registration is L2's (AR-03)"))]
fn captured(checked: &Checked<'_>, slug: &str) -> Captured {
    let mut captured = Captured {
        directory: None,
        outcome: None,
        reason: None,
        detail: None,
        refusal: None,
    };
    match checked {
        Checked::Absent { error, .. } => {
            captured.directory = Some("absent");
            captured.detail = Some(bounded(error.to_string()));
        }
        Checked::Capture(Capture::Captured(retained)) => {
            captured.directory = Some("captured");
            match retained.holds_nothing() {
                Ok(true) => {}
                Ok(false) => {
                    captured.detail = Some(format!(
                        "directory {slug} was no longer empty once captured; its round must not be registered"
                    ));
                }
                Err(error) => captured.detail = Some(bounded(error.to_string())),
            }
        }
        Checked::Capture(Capture::Uncertain { error, .. }) => {
            captured.outcome = Some("uncertain");
            captured.reason = Some(error.kind);
            captured.detail = Some(bounded(error.to_string()));
        }
        Checked::Capture(Capture::Stopped { .. }) => captured.outcome = Some("stopped"),
        Checked::Capture(Capture::Refused { error, .. }) => {
            captured.refusal = Some(FsError::new(error.kind, error.to_string()));
        }
    }
    captured
}

impl Continuation for Deleting {
    fn kind(&self) -> &'static str {
        "category_delete"
    }

    fn identity(&self) -> Identity {
        let operation = self.operation.as_ref();
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: operation.map(|operation| operation.id().as_str().into()),
            phase: match self.pending {
                Some(Pending::Identify) => "identify",
                Some(Pending::Operation(command)) => command.name(),
                None => "between",
            },
            item: operation.map(|operation| operation.next() as u64),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Authorized(specification) => self.start(execution, specification),
            Completion::Started | Completion::Resumed | Completion::Joined => {
                Next::Done(Err("a category deletion is admitted only gated".to_owned()))
            }
            Completion::Reserved(mut reservation) => {
                match reservation.split(Resource::DatabaseRequests, crate::jobs::Need::count(1)) {
                    Ok(request) => {
                        self.request = Some(request);
                        self.outcomes = Some(reservation);
                        self.send(Pending::Identify)
                    }
                    Err(_) => Next::Done(Err("the reservation holds no database request unit".to_owned())),
                }
            }
            Completion::Unreservable(exhausted) => Next::Done(Err(format!(
                "the deletion's settlement capacity can never be reserved: {exhausted}"
            ))),
            // It acts under its own grant and never waits for claims or a
            // durable settlement.
            Completion::Unauthorized | Completion::Claimed | Completion::Settled | Completion::Unowned => {
                Next::Done(Err("a category deletion asks for no claims".to_owned()))
            }
            // Ended before anything was recorded.
            Completion::Stopped | Completion::Retired => {
                self.outcome().outcome = "stopped";
                self.end(execution)
            }
            Completion::Written(written) => self.written(execution, written),
        }
    }

    fn records_outcome(&self) -> bool {
        matches!(self.pending, Some(Pending::Operation(Command::Record)))
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let not_pending = || PersistenceError::Conflict("the deletion has no pending command".to_owned());
        match self.pending.ok_or_else(not_pending)? {
            Pending::Identify => resumable::identify(w),
            Pending::Operation(command) => {
                let (Some(operation), Some(deletion)) = (self.operation.as_ref(), self.deletion.as_ref()) else {
                    return Err(not_pending());
                };
                let eligible = |w: &Write<'_>| {
                    eligibility(w, deletion.project.id, deletion.category, &deletion.slug, operation.id())
                };
                let precondition: Option<durable::Precondition<'_>> =
                    matches!(command, Command::Admit(_)).then_some(&eligible);
                operation.write(command, precondition, w)
            }
        }
    }
}

/// Classifies a capture refused with nothing moved. An admission's refusal
/// is classified from its authoritative decision, the error's text.
fn refused(outcome: &mut DeletionOutcome, error: &FsError) {
    outcome.outcome = "refused";
    outcome.reason = Some(error.kind);
    outcome.detail = Some(bounded(error.to_string()));
    let refusal = match error.kind {
        FsErrorKind::NotAdmitted => Refusal::decided(&error.to_string()),
        _ => None,
    };
    outcome.refusal = match (error.kind, refusal) {
        (FsErrorKind::NotAdmitted, Some(Refusal::CategoryMissing)) => Some("category_missing"),
        (FsErrorKind::NotAdmitted, Some(Refusal::HasAssets)) => Some("has_assets"),
        // A catalogue dependency, or another operation's pending effect on
        // the directory or beneath it.
        (FsErrorKind::NotAdmitted, _) => Some("in_use"),
        (FsErrorKind::NotEmpty, _) => Some("not_empty"),
        (FsErrorKind::WrongType, _) => Some("wrong_type"),
        (FsErrorKind::Link, _) => Some("link"),
        (FsErrorKind::Changed, _) => Some("changed"),
        _ => None,
    };
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::archive::tests::{gated_engine, presented, waiting_token};
    use crate::filesystem::workspace::tests::Scratch;
    use crate::jobs::{Attempt, Declared, Engine, JobState, Snapshot, Work};
    use crate::persistence::records::{ItemState, OperationId};
    use crate::persistence::tests::{GENERATION, application_database};
    use crate::recovery::Condition;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const WAIT: Duration = Duration::from_secs(20);
    const EFFECTS_SQL: &str = include_str!("../schema/effects.sql");

    /// Where the database goes when the scratch directory (TMPDIR) is on
    /// network storage, as for `recovery::tests`: SQLite stays local.
    const LOCAL_DIR: &str = "CREATORCRATE_TEST_LOCAL_DIR";

    /// Project 7 (`7-p`) beneath a projects root, a separate native
    /// workspace area and an application database with the native schema.
    struct Fixture {
        scratch: Scratch,
        composition: Arc<Composition>,
        database: PathBuf,
    }

    impl Fixture {
        fn new() -> Fixture {
            let scratch = Scratch::new();
            let projects = scratch.subdir("projects");
            std::fs::create_dir(projects.join("7-p")).unwrap();
            let native = scratch.subdir("native");
            let name = match std::env::var_os(LOCAL_DIR) {
                Some(local) => {
                    let local = PathBuf::from(local).join(scratch.path.file_name().unwrap());
                    std::fs::create_dir(&local).unwrap();
                    local.join("app.db").to_str().unwrap().to_owned()
                }
                None => "app.db".to_owned(),
            };
            // An absolute name replaces the scratch directory in the join.
            let database = application_database(&scratch, &name, Some(EFFECTS_SQL));
            let composition = Composition::open(&database, GENERATION, &projects, &native, "projects").unwrap();
            Fixture {
                scratch,
                composition: Arc::new(composition),
                database,
            }
        }

        fn path(&self, path: &str) -> PathBuf {
            self.scratch.path.join("projects/7-p").join(path)
        }

        fn database(&self) -> PathBuf {
            self.database.clone()
        }

        /// A category row of project 7, with its directory if `dir`.
        fn category(&self, id: i64, slug: &str, dir: bool) {
            let conn = connection(&self.database());
            conn.execute(
                "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
                 VALUES (?1, 7, ?2, ?2, ?1, 1)",
                rusqlite::params![id, slug],
            )
            .unwrap();
            if dir {
                std::fs::create_dir(self.path(slug)).unwrap();
            }
        }

        fn category_exists(&self, id: i64) -> bool {
            connection(&self.database())
                .query_row("SELECT 1 FROM project_asset_categories WHERE id = ?1", [id], |_| Ok(()))
                .is_ok()
        }

        fn native(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.scratch.path.join("native"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        fn pending(&self) -> usize {
            let store = Store::open_expecting(&self.database(), GENERATION).unwrap();
            store.pending(Some(7), "projects").unwrap().len()
        }

        fn scope(&self) -> durable::Scope {
            self.composition.project_scope(&project(), WORKSPACE_BYTES).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // The local directory this fixture created for its database.
            if let Some(local) = self.database.parent().filter(|dir| !dir.starts_with(&self.scratch.path)) {
                let _ = std::fs::remove_dir_all(local);
            }
        }
    }

    fn project() -> Project {
        Project {
            id: 7,
            directory: "7-p".to_owned(),
            archived: false,
        }
    }

    /// The application's connection, without the projects row the catalogue
    /// rows would otherwise reference.
    pub(crate) fn connection(database: &Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(database).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        conn
    }

    /// Submits a `category_delete` job of project 7 (`7-p`) under its own
    /// grant and authorizes its specification at its gate.
    pub(crate) fn submit_deletion(
        composition: &Arc<Composition>,
        engine: &Engine,
        submission: u64,
        category: i64,
        slug: &str,
    ) -> u64 {
        let grant = grant(7, category);
        let work = Work::CategoryDelete {
            composition: Arc::clone(composition),
            grant: grant.clone(),
        };
        let id = engine.submit_gated(submission, &grant, work).unwrap().id;
        let token = waiting_token(engine, id);
        let spec = json!({
            "scope": { "project_id": 7, "directory": "7-p", "archived": false },
            "category": { "id": category, "slug": slug },
        });
        let bytes = spec.to_string().into_bytes();
        let declared = Declared { bytes: bytes.len(), paths: 1 };
        engine.proceed(id, &token, Some(declared), 0, &bytes, true).unwrap();
        id
    }

    /// The existing category deletion transaction of Node.js, reduced to
    /// what the native side relies on: the category the round's member
    /// names is deleted and the receipt written, atomically.
    pub(crate) fn commit_deletion(database: &Path, operation_id: &str, round: u32, permit: &str) {
        let mut conn = connection(database);
        let tx = conn.transaction().unwrap();
        let context: String = tx
            .query_row(
                "SELECT registration_context FROM native_operation_items WHERE operation_id = ?1 AND registered_round = ?2",
                rusqlite::params![operation_id, round],
                |row| row.get(0),
            )
            .unwrap();
        let context: Value = serde_json::from_str(&context).unwrap();
        let deletion = &context[CONTEXT];
        tx.execute(
            "DELETE FROM project_asset_categories WHERE project_id = ?1 AND id = ?2",
            rusqlite::params![deletion["project_id"].as_i64(), deletion["category_id"].as_i64()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO native_registration_receipts (operation_id, registration_round, permit_token, reply, committed_at)
             VALUES (?1, ?2, ?3, '{\"deleted\":1}', 1)",
            rusqlite::params![operation_id, round, permit],
        )
        .unwrap();
        tx.commit().unwrap();
    }

    /// Answers job `id`'s registration wait as Node.js does after
    /// committing the deletion.
    pub(crate) fn register_deletion(engine: &Engine, database: &Path, id: u64) {
        let (token, registration) = presented(engine, id);
        commit_deletion(database, &registration.operation_id, registration.round, &registration.permit_token);
        engine
            .registered(id, &token, &registration.operation_id, registration.round, Attempt::Committed)
            .unwrap();
    }

    /// Job `id` once terminal, whatever else still runs.
    pub(crate) fn terminal(engine: &Engine, id: u64) -> Snapshot {
        let deadline = Instant::now() + WAIT;
        loop {
            let snapshot = engine.status(id).unwrap();
            if !matches!(snapshot.state, JobState::Queued | JobState::Running) {
                return snapshot;
            }
            assert!(Instant::now() < deadline, "job {id} never settled");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub(crate) fn deletion(snapshot: &Snapshot) -> Value {
        summary(snapshot.result.as_ref().expect("a retained outcome")).expect("a deletion outcome")[CONTEXT].clone()
    }

    fn operations(database: &Path) -> Vec<(String, Option<String>)> {
        crate::archive::tests::operations(database)
    }

    /// An empty category directory is captured only under its admission,
    /// stays retained and protected while the deletion's round is
    /// registered, and is disposed of, empty-only, once the receipt commits
    /// the row's deletion; then nothing of the operation remains.
    #[test]
    fn an_empty_directory_is_disposed_of_only_once_its_row_deletion_commits() {
        let fx = Fixture::new();
        fx.category(40, "wm", true);
        let engine = gated_engine();
        let id = submit_deletion(&fx.composition, &engine, 1, 40, "wm");
        let (token, registration) = presented(&engine, id);
        assert!(!fx.path("wm").exists(), "the directory is captured before the row is deleted");
        assert!(fx.category_exists(40));
        assert_eq!(fx.pending(), 1, "the captured directory's path stays protected");
        commit_deletion(&fx.database(), &registration.operation_id, registration.round, &registration.permit_token);
        engine
            .registered(id, &token, &registration.operation_id, registration.round, Attempt::Committed)
            .unwrap();
        let done = terminal(&engine, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        let outcome = deletion(&done);
        assert_eq!(outcome["outcome"], "deleted");
        assert_eq!(outcome["phase"], "settled");
        assert!(!fx.category_exists(40));
        assert!(!fx.path("wm").exists());
        assert_eq!(operations(&fx.database()), [("settled".to_owned(), Some("resolved".to_owned()))]);
        assert_eq!(fx.pending(), 0);
        assert!(fx.native().is_empty(), "{:?}", fx.native());
    }

    /// The existing refusals move nothing and delete no row: a directory
    /// holding anything, a file or a link in the directory's place, a
    /// category still referenced by an asset, or one already deleted. Each
    /// settles with nothing pending or retained.
    #[test]
    fn ordinary_refusals_move_nothing() {
        let fx = Fixture::new();
        fx.category(40, "full", true);
        std::fs::write(fx.path("full/page.png"), b"page").unwrap();
        fx.category(41, "file", false);
        std::fs::write(fx.path("file"), b"not a directory").unwrap();
        fx.category(42, "linked", false);
        std::fs::create_dir(fx.path("target")).unwrap();
        // The reference SMB share cannot create symbolic links; there the
        // link case is left out.
        let linked = std::os::unix::fs::symlink("target", fx.path("linked")).is_ok();
        fx.category(43, "used", true);
        connection(&fx.database())
            .execute(
                "INSERT INTO assets (id, project_id, relative_path, filename, category_id, is_present)
                 VALUES (900, 7, 'used/gone.png', 'gone.png', 43, 0)",
                [],
            )
            .unwrap();
        std::fs::create_dir(fx.path("orphan")).unwrap();
        let engine = gated_engine();
        let cases = [
            (40, "full", "refused", Some("not_empty")),
            (41, "file", "refused", Some("wrong_type")),
            (42, "linked", "refused", Some("link")),
            (43, "used", "refused", Some("has_assets")),
            (45, "orphan", "refused", Some("category_missing")),
        ];
        let cases = cases.into_iter().filter(|(_, slug, ..)| linked || *slug != "linked");
        for (submission, (category, slug, expected, refusal)) in (1..).zip(cases) {
            let id = submit_deletion(&fx.composition, &engine, submission, category, slug);
            let done = terminal(&engine, id);
            assert_eq!(done.state, JobState::Succeeded, "{slug}: {done:?}");
            let outcome = deletion(&done);
            assert_eq!(outcome["outcome"], expected, "{slug}: {outcome}");
            assert_eq!(outcome["refusal"].as_str(), refusal, "{slug}: {outcome}");
        }
        assert_eq!(std::fs::read(fx.path("full/page.png")).unwrap(), b"page");
        assert!(fx.path("file").is_file());
        assert!(!linked || std::fs::symlink_metadata(fx.path("linked")).unwrap().file_type().is_symlink());
        assert!(fx.path("used").is_dir() && fx.path("orphan").is_dir());
        for category in [40, 41, 42, 43] {
            assert!(fx.category_exists(category), "only Node.js deletes a row, through a receipt");
        }
        assert_eq!(fx.pending(), 0);
        assert!(fx.native().is_empty(), "{:?}", fx.native());
    }

    /// The category's identity, not its directory's path: an admitted,
    /// unregistered output of another operation that names the category in
    /// its recorded authorization refuses the deletion even where its path
    /// is outside the category directory, while a merely planned one, one of
    /// another category or project, and one whose round committed do not.
    /// While the deletion's capture is pending, an output requiring the
    /// category is refused at its own admission.
    #[test]
    fn only_admitted_unregistered_outputs_hold_the_category_identity() {
        let fx = Fixture::new();
        fx.category(40, "wm", true);
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let other = store.write(|w| w.random_operation_id()).unwrap();
        let requires = |category: i64| json!({ "authorization": { "watermark": { "category": category } } }).to_string();
        let (prepared, _dir) = durable::prepare_unsupervised(
            &mut store,
            &scope,
            OperationSpec { id: other.clone(), label: "Watermark".to_owned(), registration_context: None },
            0,
        )
        .unwrap();
        let publication = |path: &str, category: i64| ItemSpec {
            effect: Effect::Publish,
            path: path.to_owned(),
            source_path: None,
            registration_context: Some(requires(category)),
        };
        let mut executing = prepared
            .begin(vec![publication("elsewhere/a.png", 40), publication("elsewhere/b.png", 41)])
            .unwrap();
        let mut reader = Store::open_expecting(&fx.database(), GENERATION).unwrap();
        let references = |store: &mut Store| {
            let asking = OperationId::parse(&"f".repeat(32)).unwrap();
            store.write(|w| w.pending_category_references(7, 40, &asking)).unwrap()
        };
        assert_eq!(references(&mut reader), 0, "a merely planned output holds nothing");
        executing.admit_next(2);
        drop(executing);
        assert_eq!(references(&mut reader), 1, "only the output of category 40");
        reader.close().unwrap();
        assert_eq!(store.write(|w| w.pending_category_references(8, 40, &other)).unwrap(), 0);

        let engine = gated_engine();
        let id = submit_deletion(&fx.composition, &engine, 1, 40, "wm");
        let done = terminal(&engine, id);
        let outcome = deletion(&done);
        assert_eq!((outcome["outcome"].as_str(), outcome["refusal"].as_str()), (Some("refused"), Some("in_use")));
        assert!(outcome["detail"].as_str().unwrap().contains("require the category"), "{outcome}");
        assert!(fx.path("wm").is_dir() && fx.category_exists(40));

        // Its round committed: an ordinary registered reference from here,
        // which the asset count sees, although its path stays pending until
        // the operation's cleanup.
        let conn = connection(&fx.database());
        conn.execute_batch(&format!(
            "UPDATE native_operation_items SET state = 'applied', registered_round = 1 WHERE operation_id = '{0}' AND ordinal = 0;
             UPDATE native_operations SET registration_round = 1, permit_token = '{1}' WHERE operation_id = '{0}';
             INSERT INTO native_registration_receipts (operation_id, registration_round, permit_token, reply, committed_at)
                 VALUES ('{0}', 1, '{1}', '{{}}', 1);",
            other.as_str(),
            "a".repeat(32),
        ))
        .unwrap();
        assert_eq!(references(&mut store), 0);

        // A pending deletion holds the identity for outputs requiring it.
        let id = submit_deletion(&fx.composition, &engine, 2, 40, "wm");
        presented(&engine, id);
        assert!(store.write(|w| w.pending_category_deletion(7, 40)).unwrap());
        assert!(!store.write(|w| w.pending_category_deletion(7, 41)).unwrap());
        let authorization = crate::generated::Authorization::parse(
            Some(&json!({ "watermark": {
                "watermark": { "id": 3, "storage_key": "k" }, "mode": "custom", "variant": null,
                "source": { "id": 5, "path": "a.png" }, "category": 40, "nested_path": "",
                "destination": null,
            }})),
            "wm/a_wm.png",
            None,
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height)
                 VALUES (3, 'test', 'k', '0000000000000000000000000000000000000000000000000000000000000000', 1, 1);
             INSERT INTO assets (id, project_id, relative_path, filename) VALUES (5, 7, 'a.png', 'a.png');",
        )
        .unwrap();
        let checked = store.write(|w| authorization.check(w, 7, "wm/a_wm.png")).unwrap();
        assert_eq!(checked, Err("its category is being deleted".to_owned()));
        register_deletion(&engine, &fx.database(), id);
        assert_eq!(deletion(&terminal(&engine, id))["outcome"], "deleted");
        store.close().unwrap();
    }

    /// The recorded intent of a deletion of `category`, its private
    /// directory created, as `delete` records it.
    fn begin<'s, 'a>(
        store: &'s mut Store,
        scope: &'a durable::Scope,
        category: i64,
        slug: &str,
    ) -> (OperationId, durable::Executing<'s, 'a>, durable::OperationDir<'a>) {
        let id = store.write(|w| w.random_operation_id()).unwrap();
        let context = json!({ CONTEXT: { "project_id": 7, "category_id": category, "slug": slug } }).to_string();
        let (prepared, dir) = durable::prepare_unsupervised(
            store,
            scope,
            OperationSpec { id: id.clone(), label: LABEL.to_owned(), registration_context: Some(context.clone()) },
            WORKSPACE_BYTES,
        )
        .unwrap();
        let executing = prepared
            .begin(vec![ItemSpec {
                effect: Effect::Capture,
                path: slug.to_owned(),
                source_path: None,
                registration_context: Some(context),
            }])
            .unwrap();
        (id, executing, dir)
    }

    /// Interruptions at each consequential boundary, recovered from the
    /// records alone. An intent never admitted settles with nothing done;
    /// an admitted capture that may have been issued stays uncertain and
    /// protected, holding the category, with nothing restored or deleted; a
    /// completed capture is registered by recovery, and once its receipt
    /// commits (the reply lost) the directory is disposed of empty-only and
    /// the operation settles. A round that is definitively refused is
    /// closed, and the original directory restored to its path.
    #[test]
    fn an_interrupted_deletion_is_recovered_at_its_boundaries() {
        let fx = Fixture::new();
        for (id, slug) in [(40, "never"), (41, "maybe"), (42, "taken"), (43, "refused")] {
            fx.category(id, slug, true);
        }
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let (never, executing, dir) = begin(&mut store, &scope, 40, "never");
        drop((executing, dir));
        let (maybe, mut executing, dir) = begin(&mut store, &scope, 41, "maybe");
        executing.admit_next(1);
        drop((executing, dir));
        let mut captured = Vec::new();
        for (category, slug) in [(42, "taken"), (43, "refused")] {
            let (id, mut executing, dir) = begin(&mut store, &scope, category, slug);
            let executed = executing
                .capture_if(&dir, EntryKind::Directory, None, |r, p, f| require_empty(r, p, f), || Flow::Continue)
                .unwrap();
            assert!(executed.recorded.is_ok());
            assert!(matches!(executed.outcome, Checked::Capture(Capture::Captured(_))));
            drop(executed);
            drop((executing, dir));
            captured.push(id);
        }

        let pass = |store: &mut Store| {
            crate::recovery::recover(store, &scope, WORKSPACE_BYTES, &disposition, &mut || Flow::Continue, &crate::jobs::Unsupervised)
                .unwrap()
        };
        let reports = pass(&mut store);
        let report = |id: &OperationId| reports.iter().find(|r| &r.operation_id == id).unwrap();
        assert_eq!(store.operation(&never).unwrap().unwrap().phase, Phase::Settled);
        assert!(report(&maybe).conditions.iter().any(|c| matches!(c, Condition::Uncertain { .. })));
        let maybe_item = &store.items(&maybe).unwrap()[0];
        assert_eq!((maybe_item.state, maybe_item.pending), (ItemState::Uncertain, true));
        assert!(store.write(|w| w.pending_category_deletion(7, 41)).unwrap(), "an uncertain capture holds the category");
        let mut due = Vec::new();
        for id in &captured {
            let request = report(id)
                .conditions
                .iter()
                .find_map(|c| match c {
                    Condition::RegistrationDue(request) => Some(request.clone()),
                    _ => None,
                })
                .expect("recovery issues the captured directory's round");
            due.push(request);
        }
        // The first round commits and its reply is lost; the second is
        // definitively refused, which closes it.
        commit_deletion(&fx.database(), due[0].operation_id.as_str(), due[0].round, &due[0].permit_token);
        store
            .settle_registration(&due[1].operation_id, due[1].round, Phase::Attention, true)
            .unwrap();
        assert!(store.operation(&captured[1]).unwrap().unwrap().registration_closed());
        let reports = pass(&mut store);
        assert_eq!(store.operation(&captured[0]).unwrap().unwrap().phase, Phase::Settled);
        assert!(!fx.category_exists(42) && !fx.path("taken").exists());
        let refused = reports.iter().find(|r| r.operation_id == captured[1]).unwrap();
        assert!(refused.conditions.is_empty(), "{refused:?}");
        assert_eq!(store.operation(&captured[1]).unwrap().unwrap().phase, Phase::Settled);
        let item = &store.items(&captured[1]).unwrap()[0];
        assert!(!item.pending && item.retained_slot.is_none(), "{item:?}");
        assert!(fx.category_exists(43) && fx.path("refused").is_dir(), "the original directory is back");
        assert!(fx.path("never").is_dir() && fx.path("maybe").is_dir() && fx.category_exists(40) && fx.category_exists(41));
        // Only the uncertain capture remains.
        assert_eq!(fx.native().len(), 1, "{:?}", fx.native());
        store.close().unwrap();
    }

    fn operation(database: &Path, id: &str) -> OperationRecord {
        let store = Store::open_expecting(database, GENERATION).unwrap();
        let record = store.operation(&OperationId::parse(id).unwrap()).unwrap().unwrap();
        store.close().unwrap();
        record
    }

    /// Risk A: a definitively refused registration closes its round, in the
    /// transaction that finds no receipt, before the original directory is
    /// restored: the row stays, nothing stays protected or retained, no
    /// notice is left, and the closed round can never be requested,
    /// retried, settled or committed again. A committed round is never
    /// closed.
    #[test]
    fn a_refused_registration_closes_its_round_and_restores_the_directory() {
        let fx = Fixture::new();
        fx.category(40, "wm", true);
        fx.category(41, "done", true);
        let engine = gated_engine();
        let done = submit_deletion(&fx.composition, &engine, 1, 41, "done");
        register_deletion(&engine, &fx.database(), done);
        assert_eq!(deletion(&terminal(&engine, done))["outcome"], "deleted");

        let id = submit_deletion(&fx.composition, &engine, 2, 40, "wm");
        let (token, registration) = presented(&engine, id);
        assert!(!fx.path("wm").exists(), "captured while its registration is requested");
        engine
            .registered(id, &token, &registration.operation_id, registration.round, Attempt::Refused)
            .unwrap();
        let outcome = deletion(&terminal(&engine, id));
        assert_eq!(
            (outcome["outcome"].as_str(), outcome["refusal"].as_str(), outcome["directory"].as_str()),
            (Some("refused"), Some("not_registered"), Some("captured")),
            "{outcome}"
        );
        assert!(fx.path("wm").is_dir() && fx.category_exists(40), "the row and the directory stand");
        assert_eq!(fx.pending(), 0);
        assert!(fx.native().is_empty(), "{:?}", fx.native());

        let record = operation(&fx.database(), &registration.operation_id);
        assert_eq!((record.phase, record.outcome.as_deref()), (Phase::Settled, Some("resolved")));
        assert!(record.registration_closed());
        assert_eq!(record.permit_token.as_deref(), Some(crate::persistence::registration::CLOSED_PERMIT));
        let mut store = fx.composition.store().unwrap();
        let items = store.items(&record.id).unwrap();
        assert!(!crate::recovery::acknowledgeable(&record, &items), "no notice for a restored deletion");
        let op = record.id.clone();
        assert!(store.committed_rounds(&op).unwrap().is_empty(), "no receipt");
        assert!(store.write(|w| w.retry_registration(&op)).is_err());
        assert!(store.write(|w| w.issue_registration(&op)).is_err());
        assert!(store.settle_registration(&op, registration.round, Phase::Cleanup, false).is_err());
        assert!(store.write(|w| w.close_registration(&op, registration.round)).is_err());
        // The committed deletion keeps its receipt and is never closed.
        let committed = store.operation(&OperationId::parse(&operations_of(&fx.database())[0]).unwrap());
        let committed = committed.unwrap().unwrap();
        assert_eq!(store.committed_rounds(&committed.id).unwrap(), [1]);
        assert!(!committed.registration_closed());
        store.close().unwrap();
    }

    fn operations_of(database: &Path) -> Vec<String> {
        let conn = connection(database);
        let mut statement = conn
            .prepare("SELECT operation_id FROM native_operations ORDER BY created_at, operation_id")
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap()
    }

    /// A captured deletion whose round is issued and then closed, as an
    /// interruption right after the closure leaves it.
    fn closed_capture(fx: &Fixture, store: &mut Store, scope: &durable::Scope, category: i64, slug: &str) -> OperationId {
        let (id, mut executing, dir) = begin(store, scope, category, slug);
        let executed = executing
            .capture_if(&dir, EntryKind::Directory, None, |r, p, f| require_empty(r, p, f), || Flow::Continue)
            .unwrap();
        assert!(matches!(executed.outcome, Checked::Capture(Capture::Captured(_))));
        drop(executed);
        let finished = executing.finish().unwrap();
        let request = finished.registration.expect("the capture's round");
        drop(dir);
        store.write(|w| w.close_registration(&id, request.round)).unwrap();
        assert!(!fx.path(slug).exists());
        id
    }

    /// Risk B: recovery after an interruption between the round's closure
    /// and the restoration recognizes the closed round, never requests it
    /// again, and restores through the shared restoration, never over a
    /// different occupant, which is preserved: the directory stays retained
    /// and protected, with Keep, never a retry, offered. Once the occupant
    /// is gone the next pass restores and settles. An interrupted
    /// restoration whose original left its slot unrecorded is uncertain,
    /// protected and kept, never taken as restored.
    #[test]
    fn an_interrupted_rollback_restores_only_into_a_free_name() {
        let fx = Fixture::new();
        fx.category(40, "wm", true);
        fx.category(41, "gone", true);
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let blocked = closed_capture(&fx, &mut store, &scope, 40, "wm");
        let moved = closed_capture(&fx, &mut store, &scope, 41, "gone");
        std::fs::write(fx.path("wm"), b"another entry").unwrap();
        // The restoration's rename completed, unrecorded: the slot is left
        // empty and the directory back at its path.
        let slot = store.items(&moved).unwrap()[0].retained_slot.clone().unwrap();
        let record = store.operation(&moved).unwrap().unwrap();
        let slot_dir = fx.scratch.path.join("native").join(&record.private_dir).join(&slot);
        std::fs::rename(slot_dir.join("gone"), fx.path("gone")).unwrap();

        let pass = |store: &mut Store| {
            crate::recovery::recover(store, &scope, WORKSPACE_BYTES, &disposition, &mut || Flow::Continue, &crate::jobs::Unsupervised)
                .unwrap()
        };
        let reports = pass(&mut store);
        let report = |id: &OperationId| reports.iter().find(|r| &r.operation_id == id).unwrap();
        let conditions = &report(&blocked).conditions;
        assert!(conditions.iter().any(|c| matches!(c, Condition::RestorationRefused { .. })), "{conditions:?}");
        assert!(!conditions.iter().any(|c| matches!(c, Condition::RegistrationDue(_) | Condition::RegistrationRefused { .. })));
        assert_eq!(std::fs::read(fx.path("wm")).unwrap(), b"another entry", "the occupant is preserved");
        let item = &store.items(&blocked).unwrap()[0];
        assert!(item.pending && item.retained_kind.is_some(), "{item:?}");
        let record = store.operation(&blocked).unwrap().unwrap();
        assert_eq!(record.phase, Phase::Attention);
        let view = crate::recovery::projection::project(
            &store,
            Some(7),
            "projects",
            Default::default(),
            &[],
            &Default::default(),
            None,
            crate::recovery::projection::DEFAULT_BUDGET,
        )
        .unwrap();
        let actions = view.to_json().to_string();
        assert!(actions.contains("\"keep\"") && !actions.contains("retry_registration"), "{actions}");

        let item = &store.items(&moved).unwrap()[0];
        assert_eq!((item.state, item.pending), (ItemState::Uncertain, true), "{item:?}");
        assert!(fx.path("gone").is_dir());

        std::fs::remove_file(fx.path("wm")).unwrap();
        pass(&mut store);
        assert_eq!(store.operation(&blocked).unwrap().unwrap().phase, Phase::Settled);
        assert!(fx.path("wm").is_dir() && fx.category_exists(40));
        crate::recovery::keep(&mut store, &moved).unwrap();
        assert_eq!(fx.pending(), 0);
        store.close().unwrap();
    }

    /// Risk C: an absent directory is settled through the deletion's own
    /// round, records only: nothing is captured or created, the path and
    /// the category stay protected from the absence observation until the
    /// receipt commits (a creation beneath it is refused at its admission),
    /// and the row is then deleted with the protection released. A refused
    /// round of an absent directory keeps the row and leaves nothing to
    /// restore.
    #[test]
    fn an_absent_directory_is_settled_by_its_round_under_continuous_protection() {
        let fx = Fixture::new();
        fx.category(44, "absent", false);
        fx.category(46, "kept", false);
        let engine = gated_engine();
        let id = submit_deletion(&fx.composition, &engine, 1, 44, "absent");
        let (token, registration) = presented(&engine, id);
        let mut store = fx.composition.store().unwrap();
        let op = OperationId::parse(&registration.operation_id).unwrap();
        let item = &store.items(&op).unwrap()[0];
        assert_eq!((item.state, item.pending, item.registered_round), (ItemState::NotApplied, true, Some(1)));
        assert!(item.retained_slot.is_none(), "no capture is fabricated");
        assert!(store.write(|w| w.pending_category_deletion(7, 44)).unwrap());
        let scope = fx.scope();
        let other = OperationId::parse(&"e".repeat(32)).unwrap();
        let creation = store
            .write(|w| durable::restoration_conflict(w, &scope, &other, "absent/out.png"))
            .unwrap();
        assert!(creation.is_some(), "a publication beneath the directory is not admitted");
        commit_deletion(&fx.database(), &registration.operation_id, registration.round, &registration.permit_token);
        engine
            .registered(id, &token, &registration.operation_id, registration.round, Attempt::Committed)
            .unwrap();
        let outcome = deletion(&terminal(&engine, id));
        assert_eq!((outcome["outcome"].as_str(), outcome["directory"].as_str()), (Some("deleted"), Some("absent")));
        assert!(!fx.category_exists(44) && !fx.path("absent").exists());
        assert_eq!(fx.pending(), 0);
        assert!(!store.write(|w| w.pending_category_deletion(7, 44)).unwrap());

        let id = submit_deletion(&fx.composition, &engine, 2, 46, "kept");
        let (token, registration) = presented(&engine, id);
        engine
            .registered(id, &token, &registration.operation_id, registration.round, Attempt::Refused)
            .unwrap();
        let outcome = deletion(&terminal(&engine, id));
        assert_eq!((outcome["outcome"].as_str(), outcome["refusal"].as_str()), (Some("refused"), Some("not_registered")));
        assert!(fx.category_exists(46) && !fx.path("kept").exists(), "nothing is restored or created");
        assert_eq!(fx.pending(), 0);
        assert!(fx.native().is_empty(), "{:?}", fx.native());
        store.close().unwrap();
    }

    /// Something that reaches the directory after its emptiness check and
    /// before the rename, from a writer outside native admission, is
    /// captured with it, found by the enumeration in the retention slot,
    /// never registered: the round, never delivered, is closed and the
    /// directory restored with its content.
    #[test]
    fn a_directory_no_longer_empty_once_captured_is_restored_unregistered() {
        let fx = Fixture::new();
        fx.category(40, "wm", true);
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let (id, mut executing, dir) = begin(&mut store, &scope, 40, "wm");
        let request = {
            let late = fx.path("wm/late.png");
            let executed = executing
                .capture_if(
                    &dir,
                    EntryKind::Directory,
                    None,
                    |r, p, f| {
                        let checked = require_empty(r, p, f);
                        std::fs::write(&late, b"late").unwrap();
                        checked
                    },
                    || Flow::Continue,
                )
                .unwrap();
            let durable::Executed { outcome, recorded } = executed;
            recorded.unwrap();
            let retained = match outcome {
                Checked::Capture(Capture::Captured(retained)) => retained,
                _ => panic!("captured"),
            };
            assert!(!retained.holds_nothing().unwrap());
            drop(retained);
            executing.finish().unwrap().registration.unwrap()
        };
        drop(dir);
        store.write(|w| w.close_registration(&id, request.round)).unwrap();
        crate::recovery::recover(&mut store, &scope, WORKSPACE_BYTES, &disposition, &mut || Flow::Continue, &crate::jobs::Unsupervised)
            .unwrap();
        assert_eq!(store.operation(&id).unwrap().unwrap().phase, Phase::Settled);
        assert_eq!(std::fs::read(fx.path("wm/late.png")).unwrap(), b"late");
        assert!(fx.category_exists(40));
        assert_eq!(fx.pending(), 0);
        store.close().unwrap();
    }

    /// Risk E: a committed deletion whose retained directory holds something
    /// is disposed of empty-only, never recursively: the content stays, and
    /// an explicit disposal cannot widen the operation's authority to a
    /// tree, nor does an empty-only one remove anything.
    #[test]
    fn explicit_disposal_never_exceeds_the_empty_only_authority() {
        let fx = Fixture::new();
        fx.category(40, "wm", true);
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let (id, mut executing, dir) = begin(&mut store, &scope, 40, "wm");
        let (held, request) = {
            let executed = executing
                .capture_if(&dir, EntryKind::Directory, None, |r, p, f| require_empty(r, p, f), || Flow::Continue)
                .unwrap();
            let durable::Executed { outcome, recorded } = executed;
            recorded.unwrap();
            let retained = match outcome {
                Checked::Capture(Capture::Captured(retained)) => retained,
                _ => panic!("captured"),
            };
            let held = retained.location().join("unexpected.png");
            drop(retained);
            std::fs::write(&held, b"keep me").unwrap();
            (held, executing.finish().unwrap().registration.unwrap())
        };
        drop(dir);
        commit_deletion(&fx.database(), id.as_str(), request.round, &request.permit_token);
        let pass = |store: &mut Store| {
            crate::recovery::recover(store, &scope, WORKSPACE_BYTES, &disposition, &mut || Flow::Continue, &crate::jobs::Unsupervised)
                .unwrap()
        };
        pass(&mut store);
        assert_eq!(std::fs::read(&held).unwrap(), b"keep me", "the empty-only disposal refused");
        let tree = crate::recovery::dispose(
            &mut store, &scope, &id, 0, DisposalMode::Tree, &disposition, WORKSPACE_BYTES, &mut || Flow::Continue,
        );
        assert!(matches!(tree, Err(durable::DurableError::Refused(ref why)) if why.contains("EmptyDirectory")), "{tree:?}");
        assert_eq!(std::fs::read(&held).unwrap(), b"keep me");
        crate::recovery::dispose(
            &mut store, &scope, &id, 0, DisposalMode::EmptyDirectory, &disposition, WORKSPACE_BYTES, &mut || Flow::Continue,
        )
        .unwrap();
        assert_eq!(std::fs::read(&held).unwrap(), b"keep me");
        assert!(!fx.category_exists(40));
        store.close().unwrap();
    }

    /// Risk F: a category deletion recorded in another database generation
    /// (a restored snapshot) can never register or restore here, and no
    /// scan covers its vacated directory, so it is only observed and keeps
    /// its protection until Keep, which settles it and leaves whatever it
    /// retained in its slot; a historical record with any other pending
    /// item still awaits a covering scan.
    #[test]
    fn a_historical_category_deletion_is_resolved_by_keep() {
        let fx = Fixture::new();
        fx.category(40, "wm", true);
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let (id, mut executing, dir) = begin(&mut store, &scope, 40, "wm");
        let executed = executing
            .capture_if(&dir, EntryKind::Directory, None, |r, p, f| require_empty(r, p, f), || Flow::Continue)
            .unwrap();
        assert!(matches!(executed.outcome, Checked::Capture(Capture::Captured(_))));
        drop(executed);
        executing.finish().unwrap();
        drop(dir);
        let older = "1".repeat(32);
        connection(&fx.database())
            .execute("UPDATE native_operations SET generation = ?1", [&older])
            .unwrap();
        let reports = crate::recovery::recover(
            &mut store, &scope, WORKSPACE_BYTES, &disposition, &mut || Flow::Continue, &crate::jobs::Unsupervised,
        )
        .unwrap();
        assert!(reports[0].conditions.iter().any(|c| matches!(c, Condition::OtherGeneration(_))));
        assert!(store.write(|w| w.pending_category_deletion(7, 40)).unwrap(), "still protected");
        crate::recovery::keep(&mut store, &id).unwrap();
        assert!(!store.write(|w| w.pending_category_deletion(7, 40)).unwrap());
        assert_eq!(fx.pending(), 0);
        let item = &store.items(&id).unwrap()[0];
        assert!(item.retained_slot.is_some() && item.retained_kind.is_some(), "the retained directory is kept");
        assert_eq!(fx.native().len(), 1);

        let (other, mut executing, _dir) = begin(&mut store, &scope, 40, "wm-other");
        executing.admit_next(1);
        drop(executing);
        connection(&fx.database())
            .execute_batch(&format!(
                "UPDATE native_operation_items SET effect = 'publish' WHERE operation_id = '{0}';
                 UPDATE native_operations SET generation = '{older}', phase = 'attention' WHERE operation_id = '{0}';",
                other.as_str()
            ))
            .unwrap();
        assert!(crate::recovery::keep(&mut store, &other).is_err(), "a pending publication awaits its scan");
        store.close().unwrap();
    }

    /// An engine for gated deletions with the session's write owner.
    fn engine_with_writer(fx: &Fixture) -> Arc<Engine> {
        let engine = gated_engine();
        engine.start_writer(&fx.database(), GENERATION).unwrap();
        engine
    }

    /// Submits the resumable deletion of category `category` of project 7
    /// and authorizes its specification at its gate.
    fn submit_resumable(fx: &Fixture, engine: &Engine, submission: u64, category: i64, slug: &str) -> u64 {
        let grant = grant(7, category);
        let work = Work::Continuation(Box::new(Deleting::new(Arc::clone(&fx.composition), grant.clone())));
        let id = engine.submit_gated(submission, &grant, work).unwrap().id;
        let token = waiting_token(engine, id);
        let spec = json!({
            "scope": { "project_id": 7, "directory": "7-p", "archived": false },
            "category": { "id": category, "slug": slug },
        });
        let bytes = spec.to_string().into_bytes();
        let declared = Declared { bytes: bytes.len(), paths: 1 };
        engine.proceed(id, &token, Some(declared), 0, &bytes, true).unwrap();
        id
    }

    /// The deletion on the permanent engine: the capture is admitted under
    /// the category's catalogue precondition, issued once, recorded by the
    /// session's write owner and the operation's execution completed, its
    /// round issued for registration with the directory captured and
    /// protected, exactly as the synchronous body leaves it before it asks
    /// for the registration. Nothing is left reserved or owned.
    #[test]
    fn a_resumable_deletion_captures_once_and_records_through_the_write_owner() {
        let fx = Fixture::new();
        fx.category(40, "wm", true);
        let engine = engine_with_writer(&fx);
        let id = submit_resumable(&fx, &engine, 1, 40, "wm");
        let done = terminal(&engine, id);
        let outcome = deletion(&done);
        assert_eq!(outcome["outcome"], "unregistered", "{outcome}");
        assert_eq!(outcome["directory"], "captured");
        assert_eq!(outcome["phase"], "registering");
        assert!(matches!(done.state, JobState::Failed(_)), "an unregistered deletion is incomplete");
        assert!(!fx.path("wm").exists(), "captured");
        assert!(fx.category_exists(40), "only the registration deletes the row");
        assert_eq!(fx.pending(), 1, "the captured directory's path stays protected");
        assert_eq!(operations(&fx.database()), [("registering".to_owned(), None)]);
        let store = Store::open_expecting(&fx.database(), GENERATION).unwrap();
        let operation_id = OperationId::parse(outcome["operation_id"].as_str().unwrap()).unwrap();
        let item = &store.items(&operation_id).unwrap()[0];
        assert_eq!(item.state, ItemState::Applied);
        assert!(item.retained_slot.is_some());
        assert_eq!(item.registered_round, Some(1));
        store.close().unwrap();
        let stats = engine.writer_stats().unwrap();
        assert_eq!(stats.committed, 6, "identify, prepare, begin, admit, record and finish");
        assert!(engine.join().settled());
        assert!(engine.owned_operations(GENERATION).is_empty());
        assert_eq!(engine.resources().in_use(Resource::Outcomes), crate::jobs::Need::default());
        assert_eq!(engine.resources().in_use(Resource::DatabaseRequests), crate::jobs::Need::default());
    }

    /// SET-01, assignment §13 H: the capture's known outcome whose recording
    /// meets a failure attempting again does not address (a real constraint
    /// failure, raised by a trigger added once the write owner's store is
    /// open) is handed back at once: the job ends with the directory
    /// reported captured and the deletion `unrecorded`, never `uncertain` or
    /// failed for the recording's sake, beside the capture's applied item
    /// outcome with its retention slot and the typed settlement. The records
    /// keep the capture pending and protected; its ownership, grant and
    /// reservations end with the job, and another deletion then runs to its
    /// boundary in the same session.
    #[test]
    fn a_capture_whose_recording_fails_is_handed_back_with_its_known_outcome() {
        let fx = Fixture::new();
        fx.category(41, "first", true);
        fx.category(40, "wm", true);
        fx.category(42, "later", true);
        let engine = engine_with_writer(&fx);
        let first = submit_resumable(&fx, &engine, 1, 41, "first");
        assert_eq!(deletion(&terminal(&engine, first))["outcome"], "unregistered");
        connection(&fx.database())
            .execute_batch(
                "CREATE TRIGGER refuse_record BEFORE UPDATE ON native_operation_items
                 WHEN NEW.state = 'applied'
                 BEGIN SELECT RAISE(ABORT, 'the record is refused'); END;",
            )
            .unwrap();
        let id = submit_resumable(&fx, &engine, 2, 40, "wm");
        let done = terminal(&engine, id);
        let outcome = deletion(&done);
        assert_eq!((outcome["outcome"].as_str(), outcome["directory"].as_str()), (Some("unrecorded"), Some("captured")), "{outcome}");
        let unrecorded = &outcome["unrecorded"];
        assert_eq!(unrecorded["items"][0]["state"], "applied", "{outcome}");
        assert!(unrecorded["items"][0]["retained_slot"].is_string(), "{outcome}");
        assert_eq!(unrecorded["recording"]["unresolved"], "request");
        assert_eq!(unrecorded["recording"]["failure"], "persistent");
        assert_eq!(unrecorded["recording"]["disposition"], "not_applied");
        assert_eq!(unrecorded["recording"]["uncertain"], false);
        assert!(matches!(done.state, JobState::Failed(ref failure) if failure.contains("handed back unrecorded")), "{done:?}");
        assert!(!fx.path("wm").exists(), "captured");
        // Read directly: a store refuses to open while the test's trigger
        // is on a native table.
        let item: (String, bool) = connection(&fx.database())
            .query_row(
                "SELECT state, pending FROM native_operation_items WHERE operation_id = ?1",
                [outcome["operation_id"].as_str().unwrap()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(item, ("planned".to_owned(), true), "admitted, unrecorded, protected");
        assert!(engine.owned_operations(GENERATION).is_empty());
        assert_eq!(engine.resources().in_use(Resource::Outcomes), crate::jobs::Need::default());

        connection(&fx.database()).execute_batch("DROP TRIGGER refuse_record").unwrap();
        let later = submit_resumable(&fx, &engine, 3, 42, "later");
        assert_eq!(deletion(&terminal(&engine, later))["outcome"], "unregistered");
        let retired = engine.join();
        assert!(retired.complete(), "{retired:?}");
    }

    /// WP2-R1 F6: once the capture was issued, a private directory that
    /// cannot be held again halts the operation but never turns the issued
    /// capture into one that was never issued. Its known outcome is kept and
    /// recorded through the write owner (the directory captured, its slot
    /// retained, its path protected), the completion is still recorded, and
    /// nothing further is issued.
    #[test]
    fn a_failed_hold_after_the_capture_keeps_and_records_its_outcome() {
        let fx = Fixture::new();
        fx.category(41, "holdfails", true);
        crate::durable::resumable::REFUSED_HOLDS
            .lock()
            .unwrap()
            .push("holdfails".to_owned());
        let engine = engine_with_writer(&fx);
        let id = submit_resumable(&fx, &engine, 1, 41, "holdfails");
        let done = terminal(&engine, id);
        let outcome = deletion(&done);
        assert_eq!(outcome["directory"], "captured", "{outcome}");
        assert_ne!(outcome["outcome"], "stopped", "{outcome}");
        assert!(!fx.path("holdfails").exists(), "the capture was issued once");
        let store = Store::open_expecting(&fx.database(), GENERATION).unwrap();
        let operation_id = OperationId::parse(outcome["operation_id"].as_str().unwrap()).unwrap();
        let item = &store.items(&operation_id).unwrap()[0];
        assert_eq!(item.state, ItemState::Applied, "recorded as issued and applied");
        assert!(item.retained_slot.is_some() && item.retained_kind.is_some());
        assert!(item.pending);
        store.close().unwrap();
        assert_eq!(engine.writer_stats().unwrap().committed, 6, "identify, prepare, begin, admit, record and finish");
        assert!(engine.join().settled());
        assert!(engine.owned_operations(GENERATION).is_empty());
    }

    /// The resumable deletion's refusals come from the admission's
    /// authoritative decision and move nothing.
    #[test]
    fn resumable_refusals_move_nothing_and_name_their_reason() {
        let fx = Fixture::new();
        fx.category(43, "used", true);
        connection(&fx.database())
            .execute(
                "INSERT INTO assets (id, project_id, relative_path, filename, category_id, is_present)
                 VALUES (900, 7, 'used/gone.png', 'gone.png', 43, 0)",
                [],
            )
            .unwrap();
        fx.category(40, "full", true);
        std::fs::write(fx.path("full/page.png"), b"page").unwrap();
        std::fs::create_dir(fx.path("orphan")).unwrap();
        let engine = engine_with_writer(&fx);
        for (submission, (category, slug, refusal)) in
            (1..).zip([(43, "used", "has_assets"), (40, "full", "not_empty"), (45, "orphan", "category_missing")])
        {
            let id = submit_resumable(&fx, &engine, submission, category, slug);
            let outcome = deletion(&terminal(&engine, id));
            assert_eq!(outcome["outcome"], "refused", "{slug}: {outcome}");
            assert_eq!(outcome["refusal"], refusal, "{slug}: {outcome}");
            assert!(fx.path(slug).is_dir());
        }
        assert_eq!(fx.pending(), 0);
        assert!(engine.join().settled());
    }

    /// WP1-R1 F4 / L1a-R1 F8: the admission's refusal is the decision of the
    /// attempt that committed, or the one its replay reads back from the
    /// records, never one an attempt that rolled back saw: a rolled-back
    /// `has_assets` followed by a committed conflict is `in_use`, and a
    /// committed `has_assets` whose confirmation was lost is replayed as
    /// `has_assets` without deciding again, though the catalogue changed.
    #[test]
    fn the_admission_refusal_is_the_committed_or_replayed_decision() {
        use crate::jobs::{Owners as _, Unsupervised};
        use crate::persistence::Attempted;
        use std::cell::Cell;

        let fx = Fixture::new();
        fx.category(43, "used", true);
        let asset = "INSERT INTO assets (id, project_id, relative_path, filename, category_id, is_present)
                     VALUES (900, 7, 'used/gone.png', 'gone.png', 43, 0)";
        connection(&fx.database()).execute(asset, []).unwrap();
        let scope = Arc::new(fx.scope());
        let mut store = Store::open_expecting(&fx.database(), GENERATION).unwrap();
        let deletion = Deletion::parse(
            json!({
                "scope": { "project_id": 7, "directory": "7-p", "archived": false },
                "category": { "id": 43, "slug": "used" },
            })
            .to_string()
            .as_bytes(),
            &grant(7, 43),
        )
        .unwrap();
        let operation = |store: &mut Store, n: u8| {
            let id = OperationId::parse(&format!("{n:032x}")).unwrap();
            let authority = Unsupervised.own(GENERATION, id.as_str()).unwrap().into_authority();
            let context = deletion.context();
            let mut operation = Operation::new(
                Arc::clone(&scope),
                GENERATION.to_owned(),
                OperationSpec { id, label: LABEL.to_owned(), registration_context: Some(context.clone()) },
                vec![ItemSpec {
                    effect: Effect::Capture,
                    path: "used".to_owned(),
                    source_path: None,
                    registration_context: Some(context),
                }],
                WORKSPACE_BYTES,
                authority,
            )
            .unwrap();
            store.write(|w| operation.write(Command::Prepare, None, w).map(|_| ())).unwrap();
            assert!(matches!(operation.prepared(), Prepared::Ready));
            store.write(|w| operation.write(Command::Begin, None, w).map(|_| ())).unwrap();
            operation.begun();
            operation
        };
        let decided = Cell::new(0);
        let classify = |attempted: Attempted<Decision>| -> Option<&'static str> {
            let Attempted::Committed(decision) = attempted else {
                panic!("not committed: {attempted:?}");
            };
            let Admission(refusal) = decision.take::<Admission>().unwrap();
            let mut outcome = DeletionOutcome::new(43, "refused");
            refused(&mut outcome, &FsError::new(FsErrorKind::NotAdmitted, refusal.unwrap()));
            outcome.refusal
        };
        let busy = || {
            PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                None,
            ))
        };

        // A rolled-back attempt decides `has_assets`; by the decisive attempt
        // the asset is gone and another operation holds the directory.
        let first = operation(&mut store, 1);
        let eligible = |w: &Write<'_>| {
            decided.set(decided.get() + 1);
            eligibility(w, 7, 43, "used", first.id())
        };
        let rolled_back = store.attempt(|w| {
            let decision = first.write(Command::Admit(1), Some(&eligible), w)?;
            assert_eq!(decision.take::<Admission>().unwrap().0.as_deref().map(Refusal::decided), Some(Some(Refusal::HasAssets)));
            Err::<Decision, _>(busy())
        });
        assert!(matches!(rolled_back, Attempted::NotCommitted(_)));
        connection(&fx.database()).execute("DELETE FROM assets WHERE id = 900", []).unwrap();
        let mut holder = operation(&mut store, 2);
        store.write(|w| holder.write(Command::Admit(1), None, w).map(|_| ())).unwrap();
        holder.admitted(1, Admission(None));
        let committed = store.attempt(|w| first.write(Command::Admit(1), Some(&eligible), w));
        assert_eq!(classify(committed), Some("in_use"));
        assert_eq!(decided.get(), 1, "the conflict decides before the precondition is consulted");

        // A committed `has_assets` whose confirmation is lost: the replay
        // reads it back, though the catalogue has changed since.
        let fx2 = Fixture::new();
        fx2.category(43, "used", true);
        connection(&fx2.database()).execute(asset, []).unwrap();
        drop((first, holder));
        store.close().unwrap();
        let scope = Arc::new(fx2.scope());
        let mut store = Store::open_expecting(&fx2.database(), GENERATION).unwrap();
        let id = OperationId::parse(&format!("{:032x}", 3)).unwrap();
        let authority = Unsupervised.own(GENERATION, id.as_str()).unwrap().into_authority();
        let context = deletion.context();
        let mut third = Operation::new(
            Arc::clone(&scope),
            GENERATION.to_owned(),
            OperationSpec { id, label: LABEL.to_owned(), registration_context: Some(context.clone()) },
            vec![ItemSpec {
                effect: Effect::Capture,
                path: "used".to_owned(),
                source_path: None,
                registration_context: Some(context),
            }],
            WORKSPACE_BYTES,
            authority,
        )
        .unwrap();
        store.write(|w| third.write(Command::Prepare, None, w).map(|_| ())).unwrap();
        assert!(matches!(third.prepared(), Prepared::Ready));
        store.write(|w| third.write(Command::Begin, None, w).map(|_| ())).unwrap();
        third.begun();
        let replays = Cell::new(0);
        let eligible = |w: &Write<'_>| {
            replays.set(replays.get() + 1);
            eligibility(w, 7, 43, "used", third.id())
        };
        store.lose_confirmations(&[true]);
        let lost = store.attempt(|w| third.write(Command::Admit(1), Some(&eligible), w));
        assert!(matches!(lost, Attempted::Uncertain(_)));
        connection(&fx2.database()).execute("DELETE FROM assets WHERE id = 900", []).unwrap();
        let replayed = store.attempt(|w| third.write(Command::Admit(1), Some(&eligible), w));
        assert_eq!(classify(replayed), Some("has_assets"));
        assert_eq!(replays.get(), 1, "the replay decided nothing again");
        store.close().unwrap();
    }
}
