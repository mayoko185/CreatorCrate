//! The index of generated images, as the application that makes them keeps it
//! (`crate::persistence::publications`).
//!
//! **A class of its own.** Images are made for a page that is being shown, for
//! a rebuild and for a recovery alike, and the address of a thumbnail is asked
//! for without any evidence of a state change. So this work has no request, no
//! authorization, no principal and no purpose, whatever it runs beside. It is
//! asked for with two request types that are no
//! [`Action`](crate::authentication::admission::Action): [`READ`] and
//! [`CHANGE`]. A request of any other type never becomes one of these for want
//! of an authority, and one of these that carries an authority is refused.
//! Nothing a browser or the Helper sends reaches it: no route passes one on.
//!
//! **A closed set of operations.** Of the index, a read tells the
//! `publication` or `intent` of one asset, the unresolved `intents` page by
//! page, or whether the source of one asset is `protected`; of the work on it,
//! the `lifecycle`, a page of what is still to be imported (`import_page`), the
//! `rebuild` and a page of what it visits (`rebuild_page`). A change is one of
//! [`CHANGES`], each one transaction. None names a statement, a table or a
//! setting, and a member an operation does not name is refused. Nothing is
//! written but the index and the two records of the work on it, and of these
//! only what the named step makes of them: a caller gives no record.
//!
//! **Nobody's wish.** That a user wants every image made again, or another
//! image policy, is not said here: both are actions of their own, which a
//! request is authorized for (`crate::changes`). What is asked for here only
//! carries out what was recorded, or repairs the index.
//!
//! **Generation.** Each names the database generation its caller serves. It is
//! refused in another ([`GENERATION_CHANGED`]) where it arrives, in the
//! snapshot that is read and in the transaction that would write.
//!
//! **Once.** A change whose commit is not known is told as `uncertain` and
//! never made again: what it did is read from the index.

use std::fmt;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::jobs::{
    Class, Completion, Continuation, Decision, Disposition, Execution, Identity, Ledger, Need, Next, Reservation, Resource, Retained, Wait,
    WriteClass, WriteOutcome, Written,
};
use crate::persistence::category::management::MAX_SAFE_INTEGER;
use crate::persistence::creation::{Decided, Refusal, operation_id};
use crate::persistence::publications::lifecycle::{IMPORTED, outcome as import_outcome};
use crate::persistence::publications::{Candidate, INVALID, Publication};
use crate::persistence::records::Write;
use crate::persistence::settings::rebuild::{FAILURES, Failure, Progress, RECORD_BYTES, natural as natural_number, short};
use crate::persistence::{PersistenceError, Store};
use crate::reads::{Answer, Read};
use crate::recovery::job::Composition;
use crate::scan::scheduled::GENERATION_CHANGED;
use crate::specification::json::Node;

/// Reads something of the index.
pub const READ: &str = "publication_read";
/// Changes the index.
pub const CHANGE: &str = "publication_change";
pub const REQUESTS: [&str; 2] = [READ, CHANGE];
/// The job kind, and the key of its retained result's summary.
pub const KIND: &str = "publication";
/// The engine label its jobs are submitted under: a phased job takes no
/// grant, so it excludes nothing.
pub const GRANT: &str = "publication";

/// The most bytes of a request: a path of the longest kind, every byte of it
/// escaped, leaves room for everything else.
const REQUEST_BYTES: usize = 32 * 1024;
const DETAIL_BYTES: usize = 400;
/// What a job holds: itself, its request taken apart and once more as it is
/// bound, its outcome twice and its statements; and of a record, as it was
/// stored and as it is to be.
const JOB_BYTES: u64 =
    (size_of::<Publishing>() + 2 * size_of::<Outcome>() + 2 * DETAIL_BYTES + 2 * REQUEST_BYTES) as u64 + 2 * RECORD_BYTES as u64 + 8 * 1024;
const _: () = assert!(JOB_BYTES <= 131_072);

/// A record of the work on the index is none, until the application's next
/// start replaces it.
pub const RECORD_INVALID: &str = "publication_record_invalid";

/// Why a request was not accepted: a code and what it says.
pub type Refused = (&'static str, String);

fn malformed(message: impl Into<String>) -> Refused {
    ("malformed_message", message.into())
}

/// One asset of a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Subject {
    project: i64,
    asset: i64,
}

/// What both requests have in common, checked: its root, the operation it
/// names and its generation. It names no member beside those of `operations`.
fn opened<'a>(
    kind: &str,
    payload: &'a [u8],
    operations: &[(&'static str, &'static [&'static str])],
) -> Result<(Node<'a>, &'static str, String), Refused> {
    if payload.len() > REQUEST_BYTES {
        return Err(malformed(format!("\"{kind}\" is at most {REQUEST_BYTES} bytes")));
    }
    let root = Node::root(payload);
    let [operation, generation] = root.fields(["operation", "generation"]);
    let named = operation.and_then(|node| node.string()).ok_or_else(|| malformed(format!("\"{kind}\" requires a string \"operation\"")))?;
    let (operation, members) = operations
        .iter()
        .find(|(operation, _)| *operation == named)
        .ok_or_else(|| malformed(format!("\"{kind}\" has no operation {:?}", crate::specification::shown(&named))))?;
    for name in root.members().map(|member| member.key.text().unwrap_or_default()) {
        if !["type", "id", "operation", "generation"].contains(&name.as_ref()) && !members.contains(&name.as_ref()) {
            return Err(malformed(format!("{operation:?} of \"{kind}\" takes no {:?}", crate::specification::shown(&name))));
        }
    }
    let generation = generation
        .and_then(|node| node.string())
        .filter(|generation| operation_id(generation))
        .ok_or_else(|| malformed("\"generation\" must be 32 lowercase hexadecimal digits"))?;
    Ok((root, operation, generation))
}

fn identifier(name: &str, node: Option<Node<'_>>) -> Result<i64, Refused> {
    node.and_then(|node| node.value().as_i64())
        .filter(|id| (1..=MAX_SAFE_INTEGER).contains(id))
        .ok_or_else(|| malformed(format!("\"{name}\" must be a positive integer")))
}

fn natural(name: &str, node: Option<Node<'_>>) -> Result<i64, Refused> {
    natural_number(node).ok_or_else(|| malformed(format!("\"{name}\" must be an integer that is not negative")))
}

fn subject(root: Node<'_>) -> Result<Subject, Refused> {
    let [project, asset] = root.fields(["project_id", "asset_id"]);
    Ok(Subject { project: identifier("project_id", project)?, asset: identifier("asset_id", asset)? })
}

fn text(name: &str, node: Option<Node<'_>>) -> Result<String, Refused> {
    node.and_then(|node| node.string())
        .filter(|text| !text.is_empty())
        .ok_or_else(|| malformed(format!("\"{name}\" must be a string that is not empty")))
}

fn changed() -> Refused {
    (GENERATION_CHANGED, "the application database is not the one the request is about".to_owned())
}

/// Refuses a request about another database than the session serves.
fn of_generation(composition: &Composition, generation: &str) -> Result<(), Refused> {
    if composition.generation() == generation { Ok(()) } else { Err(changed()) }
}

#[derive(Debug, PartialEq, Eq)]
enum Asked {
    Publication(Subject),
    Intent(Subject),
    Intents(Option<(String, i64)>),
    Protected(Subject),
    Lifecycle,
    /// After the first and up to the second.
    ImportPage(i64, i64),
    Rebuild,
    RebuildPage(i64, i64),
}

const SUBJECT: &[&str] = &["project_id", "asset_id"];
const BETWEEN: &[&str] = &["cursor", "upper_bound"];
const READS: [(&str, &[&str]); 8] = [
    ("publication", SUBJECT),
    ("intent", SUBJECT),
    ("intents", &["after_created_at", "after_asset_id"]),
    ("protected", SUBJECT),
    ("lifecycle", &[]),
    ("import_page", BETWEEN),
    ("rebuild", &[]),
    ("rebuild_page", BETWEEN),
];

impl Asked {
    fn parse(payload: &[u8]) -> Result<(String, Asked), Refused> {
        let (root, operation, generation) = opened(READ, payload, &READS)?;
        let [cursor, upper] = root.fields(["cursor", "upper_bound"]);
        let between = || Ok::<_, Refused>((natural("cursor", cursor)?, natural("upper_bound", upper)?));
        let asked = match operation {
            "publication" => Asked::Publication(subject(root)?),
            "intent" => Asked::Intent(subject(root)?),
            "protected" => Asked::Protected(subject(root)?),
            "lifecycle" => Asked::Lifecycle,
            "import_page" => between().map(|(cursor, upper)| Asked::ImportPage(cursor, upper))?,
            "rebuild" => Asked::Rebuild,
            "rebuild_page" => between().map(|(cursor, upper)| Asked::RebuildPage(cursor, upper))?,
            _ => Asked::Intents(match root.fields(["after_created_at", "after_asset_id"]) {
                [None, None] => None,
                [created, asset] => Some((text("after_created_at", created)?, identifier("after_asset_id", asset)?)),
            }),
        };
        Ok((generation, asked))
    }

    fn answer(self, store: &Store, root_label: &str) -> Answer {
        let failed = |error: PersistenceError| ("publication_unavailable", error.to_string());
        let no_record = |()| (RECORD_INVALID, "what is stored is no record of the work on the generated images".to_owned());
        let told = match self {
            Asked::Publication(Subject { project, asset }) => {
                let stored = store.generated_publication(project, asset).map_err(failed)?.map_err(|why| (INVALID, why))?;
                json!({ "publication": stored.map(|publication| publication.told()) })
            }
            Asked::Intent(Subject { project, asset }) => json!({ "intent": store.publication_intent(project, asset).map_err(failed)? }),
            Asked::Intents(after) => {
                let after = after.as_ref().map(|(created, asset)| (created.as_str(), *asset));
                let (intents, more) = store.publication_intents(after).map_err(failed)?;
                json!({ "intents": intents, "more": more })
            }
            Asked::Protected(Subject { project, asset }) => {
                json!({ "protected": store.publication_source_protected(project, asset, root_label).map_err(failed)? })
            }
            Asked::Lifecycle => json!({ "lifecycle": store.publication_lifecycle().map_err(failed)?.map_err(no_record)? }),
            Asked::ImportPage(cursor, upper) => json!({ "images": store.import_page(cursor, upper).map_err(failed)? }),
            Asked::Rebuild => {
                let (rebuild, current) = store.rebuild_standing().map_err(failed)?.map_err(no_record)?.unzip();
                json!({ "rebuild": rebuild, "policy_current": current.unwrap_or(false) })
            }
            Asked::RebuildPage(cursor, upper) => json!({ "images": store.rebuild_page(cursor, upper).map_err(failed)? }),
        };
        let Value::Object(mut told) = told else { return Ok(told) };
        told.insert("type".to_owned(), READ.into());
        Ok(Value::Object(told))
    }
}

/// The read the accepted JSON `payload` asks for.
pub fn read(payload: &[u8], composition: &Composition) -> Result<Read, Refused> {
    let (generation, asked) = Asked::parse(payload)?;
    of_generation(composition, &generation)?;
    let root_label = composition.root_label().to_owned();
    Ok(Box::new(move |store| if store.generation() == generation { asked.answer(store, &root_label) } else { Err(changed()) }))
}

#[derive(Debug, PartialEq, Eq)]
enum Operation {
    /// Under the identity the intent is to have.
    Acquire(Candidate, String),
    Clear { of: Subject, intent: String },
    /// Keeps the intent while `source` is protected.
    Abandon { of: Subject, intent: String, source: Option<String> },
    Finalize { intent: String, publication: Box<Publication> },
    InitializeLifecycle,
    /// One image, with the publication found for it or what there was instead.
    Import { asset: i64, found: Result<Box<Publication>, &'static str> },
    CompleteImport,
    RequireRepair,
    AdmitRepair,
    RecoverRebuild { restart_automatic: bool },
    /// The run it names, here and below.
    ClaimRebuild(String),
    CheckpointRebuild { run: String, progress: Progress },
    FinishRebuild(String),
    FailRebuild { run: String, error: String },
}

/// Every operation of a change, with the members it takes.
const CHANGES: [(&str, &[&str]); 13] = [
    ("acquire_intent", &["submission", "intent"]),
    ("clear_intent", &["submission", "project_id", "asset_id", "intent_id"]),
    ("abandon_intent", &["submission", "project_id", "asset_id", "intent_id", "unless_protected"]),
    ("finalize", &["submission", "intent_id", "publication"]),
    ("initialize_lifecycle", &["submission"]),
    ("import", &["submission", "asset_id", "outcome", "publication"]),
    ("complete_import", &["submission"]),
    ("require_repair", &["submission"]),
    ("admit_repair", &["submission"]),
    ("recover_rebuild", &["submission", "restart_automatic"]),
    ("claim_rebuild", &["submission", "run_id"]),
    (
        "checkpoint_rebuild",
        &["submission", "run_id", "cursor", "attempted", "succeeded", "failed", "skipped", "failures"],
    ),
    ("end_rebuild", &["submission", "run_id", "error"]),
];

/// Where the worker says its run stands.
fn progress(root: Node<'_>) -> Result<Progress, Refused> {
    let [cursor, attempted, succeeded, failed, skipped, failures] =
        root.fields(["cursor", "attempted", "succeeded", "failed", "skipped", "failures"]);
    let failures = failures.filter(Node::is_array).ok_or_else(|| malformed("\"failures\" must be an array"))?;
    let failures: Vec<Failure> = failures
        .elements()
        .take(FAILURES + 1)
        .map(|failure| Failure::parse(failure, "asset_id"))
        .collect::<Option<_>>()
        .filter(|failures: &Vec<Failure>| failures.len() <= FAILURES)
        .ok_or_else(|| malformed(format!("\"failures\" holds at most {FAILURES} assets, each with a short message")))?;
    Ok(Progress {
        cursor: natural("cursor", cursor)?,
        attempted: natural("attempted", attempted)?,
        succeeded: natural("succeeded", succeeded)?,
        failed: natural("failed", failed)?,
        skipped: natural("skipped", skipped)?,
        failures,
    })
}

impl Operation {
    fn parse(operation: &str, root: Node<'_>) -> Result<Operation, Refused> {
        let invalid = |why| (INVALID, why);
        let [intent, intent_id, given, source] = root.fields(["intent", "intent_id", "publication", "unless_protected"]);
        let [asset, outcome, run, restart, error] = root.fields(["asset_id", "outcome", "run_id", "restart_automatic", "error"]);
        let run = || text("run_id", run);
        let publication = || {
            let node = given.ok_or_else(|| malformed(format!("{operation:?} requires a \"publication\"")))?;
            Publication::parse(node).map(Box::new).map_err(invalid)
        };
        Ok(match operation {
            "acquire_intent" => {
                let node = intent.ok_or_else(|| malformed("\"acquire_intent\" requires an \"intent\""))?;
                let id = crate::covers::storage::uuid().map_err(|error| ("publication_unavailable", error.to_string()))?;
                Operation::Acquire(Candidate::parse(node).map_err(invalid)?, id)
            }
            "clear_intent" => Operation::Clear { of: subject(root)?, intent: text("intent_id", intent_id)? },
            "abandon_intent" => Operation::Abandon {
                of: subject(root)?,
                intent: text("intent_id", intent_id)?,
                source: source.map(|node| text("unless_protected", Some(node))).transpose()?,
            },
            "finalize" => Operation::Finalize { intent: text("intent_id", intent_id)?, publication: publication()? },
            "initialize_lifecycle" => Operation::InitializeLifecycle,
            "import" => {
                let asset = identifier("asset_id", asset)?;
                let outcome = outcome.and_then(|node| node.string()).as_deref().and_then(import_outcome);
                let found = match outcome.ok_or_else(|| malformed("\"outcome\" must be one of the import"))? {
                    IMPORTED => Ok(publication()?),
                    outcome if given.is_none() => Err(outcome),
                    _ => return Err(malformed("only what is imported has a \"publication\"")),
                };
                if found.as_ref().is_ok_and(|publication| publication.asset != asset) {
                    return Err(malformed("the \"publication\" is another asset's"));
                }
                Operation::Import { asset, found }
            }
            "complete_import" => Operation::CompleteImport,
            "require_repair" => Operation::RequireRepair,
            "admit_repair" => Operation::AdmitRepair,
            "recover_rebuild" => Operation::RecoverRebuild {
                restart_automatic: restart
                    .and_then(|node| node.value().as_bool())
                    .ok_or_else(|| malformed("\"restart_automatic\" must be a boolean"))?,
            },
            "claim_rebuild" => Operation::ClaimRebuild(run()?),
            "checkpoint_rebuild" => Operation::CheckpointRebuild { run: run()?, progress: progress(root)? },
            _ => match error {
                None => Operation::FinishRebuild(run()?),
                Some(error) => Operation::FailRebuild {
                    run: run()?,
                    error: error.string().filter(|error| short(error)).ok_or_else(|| malformed("\"error\" must be a short string"))?,
                },
            },
        })
    }

    fn name(&self) -> &'static str {
        match self {
            Operation::Acquire(..) => "acquire_intent",
            Operation::Clear { .. } => "clear_intent",
            Operation::Abandon { .. } => "abandon_intent",
            Operation::Finalize { .. } => "finalize",
            Operation::InitializeLifecycle => "initialize_lifecycle",
            Operation::Import { .. } => "import",
            Operation::CompleteImport => "complete_import",
            Operation::RequireRepair => "require_repair",
            Operation::AdmitRepair => "admit_repair",
            Operation::RecoverRebuild { .. } => "recover_rebuild",
            Operation::ClaimRebuild(_) => "claim_rebuild",
            Operation::CheckpointRebuild { .. } => "checkpoint_rebuild",
            Operation::FinishRebuild(_) | Operation::FailRebuild { .. } => "end_rebuild",
        }
    }

    fn apply(&self, w: &Write<'_>, root_label: &str) -> Result<Decided<Value>, PersistenceError> {
        Ok(match self {
            Operation::Acquire(candidate, id) => {
                w.acquire_publication_intent(candidate, id, root_label)?.map(|acquired| json!({ "intent": acquired }))
            }
            Operation::Clear { of: Subject { project, asset }, intent } => Ok(json!({ "cleared": w.remove_intent(*project, *asset, intent)? })),
            Operation::Abandon { of: Subject { project, asset }, intent, source } => w
                .abandon_publication_intent((*project, *asset, intent), source.as_deref(), root_label)?
                .map(|abandoned| json!({ "abandoned": abandoned })),
            Operation::Finalize { intent, publication } => {
                w.finalize_publication(intent, publication, root_label)?.map(|finalized| json!({ "finalized": finalized }))
            }
            Operation::InitializeLifecycle => Ok(json!({ "lifecycle": w.initialize_lifecycle()? })),
            Operation::Import { asset, found } => {
                let (lifecycle, decided) = w.import_step(*asset, found.as_deref().map_err(|outcome| *outcome), root_label)?.unzip();
                Ok(json!({ "lifecycle": lifecycle, "decided": decided }))
            }
            Operation::CompleteImport => Ok(json!({ "lifecycle": w.complete_import()? })),
            Operation::RequireRepair => Ok(json!({ "recorded": w.require_publication_repair()? })),
            Operation::AdmitRepair => Ok(json!({ "admission": w.admit_publication_repair()?.map(|admission| admission.name()) })),
            Operation::RecoverRebuild { restart_automatic } => Ok(json!({ "written": w.recover_rebuild(*restart_automatic)? })),
            Operation::ClaimRebuild(run) => Ok(json!({ "written": w.claim_rebuild(run)? })),
            Operation::CheckpointRebuild { run, progress } => Ok(json!({ "written": w.checkpoint_rebuild(run, progress.clone())? })),
            Operation::FinishRebuild(run) => Ok(json!({ "written": w.finish_rebuild(run)? })),
            Operation::FailRebuild { run, error } => Ok(json!({ "written": w.fail_rebuild(run, error)? })),
        })
    }
}

/// What a change established.
#[derive(Debug)]
pub struct Outcome {
    operation: &'static str,
    /// `committed`, `refused`, `failed` (certainly nothing) or `uncertain`.
    outcome: &'static str,
    applied: Option<Value>,
    refusal: Option<Refusal>,
    failure: Option<String>,
}

/// The job's retained result as the job reply reports it, under [`KIND`].
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<Outcome>()?;
    Some(json!({ KIND: {
        "operation": outcome.operation,
        "outcome": outcome.outcome,
        "applied": outcome.applied,
        "refusal": outcome.refusal.as_ref().map(|refusal| refusal.code),
        "message": outcome.refusal.as_ref().and_then(|refusal| refusal.fields.first()).map(|field| field.message.as_str()),
        "failure": outcome.failure,
    }}))
}

/// One change's job.
pub struct Publishing {
    composition: Arc<Composition>,
    generation: String,
    operation: Operation,
    unit: Option<Reservation>,
    /// Held for its release alone.
    _held: Reservation,
}

impl fmt::Debug for Publishing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Publishing").field("operation", &self.operation.name()).finish_non_exhaustive()
    }
}

impl Publishing {
    /// The job the accepted JSON `payload` asks for, all it needs reserved
    /// from `ledger` first.
    pub fn accept(payload: &[u8], composition: &Arc<Composition>, ledger: &Arc<Ledger>) -> Result<Publishing, Refused> {
        let full = || ("capacity_reached", "what a publication's change holds is not available now".to_owned());
        let needs = [(Resource::DatabaseRequests, Need::count(1)), (Resource::Structures, Need::new(0, JOB_BYTES))];
        let mut reserved = ledger.reserve(Class::Ordinary, &needs).map_err(|_| full())?;
        let (root, operation, generation) = opened(CHANGE, payload, &CHANGES)?;
        of_generation(composition, &generation)?;
        let operation = Operation::parse(operation, root)?;
        let unit = reserved.split(Resource::DatabaseRequests, Need::count(1)).map_err(|_| full())?;
        Ok(Publishing { composition: Arc::clone(composition), generation, operation, unit: Some(unit), _held: reserved })
    }

    fn end(self: Box<Self>, execution: &Execution<'_>, outcome: &'static str, decided: Option<Decided<Value>>, failure: Option<&str>) -> Next {
        let operation = self.operation.name();
        let failure: Option<String> = failure.map(|failure| failure.chars().take(DETAIL_BYTES).collect());
        let settled = execution.settle_processing(
            &format!("the generated images' {operation}"),
            matches!(outcome, "committed" | "refused"),
            failure.as_deref(),
            || Some(format!("the generated images' {operation} ended {outcome}")),
        );
        let (applied, refusal) = match decided {
            Some(Ok(applied)) => (Some(applied), None),
            Some(Err(refusal)) => (None, Some(refusal)),
            None => (None, None),
        };
        execution.retain_held(Arc::new(Outcome { operation, outcome, applied, refusal, failure }));
        Next::Done(settled)
    }

    fn written(self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let disposition = written.disposition();
        match written.outcome {
            WriteOutcome::Committed(decision) => match decision.take::<Decided<Value>>() {
                Some(decided) => self.end(execution, if decided.is_ok() { "committed" } else { "refused" }, Some(decided), None),
                None => self.end(execution, "failed", None, Some("the operation decided nothing")),
            },
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => {
                let outcome = if disposition == Disposition::Uncertain { "uncertain" } else { "failed" };
                self.end(execution, outcome, None, Some(&format!("the transaction did not commit ({}): {}", disposition.name(), fault.detail)))
            }
            WriteOutcome::NotAttempted(_) => self.end(execution, "failed", None, Some("not attempted")),
        }
    }
}

impl Continuation for Publishing {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity { generation: Some(self.composition.generation().into()), operation: None, phase: self.operation.name(), item: None }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => match self.unit.take() {
                Some(reservation) => Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation }),
                None => self.end(execution, "failed", None, Some("the job holds no database request unit")),
            },
            Completion::Written(written) => self.written(execution, written),
            Completion::Stopped | Completion::Retired => self.end(execution, "failed", None, Some("stopped before any effect")),
            _ => self.end(execution, "failed", None, Some("a publication's change waits for no specification, capacity, claim or settlement")),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let decided: Decided<Value> = if w.generation() == self.generation {
            self.operation.apply(w, self.composition.root_label())?
        } else {
            Err(Refusal::code(GENERATION_CHANGED))
        };
        Ok(Decision::new(decided))
    }

    /// An intent acquired twice would be taken for another's, and a
    /// finalization repeated finds its intent gone.
    fn retries_uncertain(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests;
