//! Native physical management of a project category's directory (L3-D1,
//! L3-R1 to L3-R4): the enabled Add of a new category, which exclusively
//! creates its directory, and the enablement of an existing category, which
//! either finds its valid directory (a catalogue change alone) or creates
//! the missing one. One gated continuation job kind, [`KIND`], under the
//! grant of exactly its target ([`grant`]), so it neither waits behind its
//! project's processing jobs nor holds them up.
//!
//! **Chain.** The request is validated (the accepted naming contract,
//! `persistence::category::management`) and bound in one short transaction
//! to the project, its directory and its bound ownership, and to the
//! catalogue facts the business mutation needs; the directory's contained
//! ownership marker must then name the bound owner, read outside every
//! transaction. A creation is then one durable operation of the project's
//! scope ([`LABEL`], `persistence::category::creation`) recording the
//! original binding and the business intent in its versioned context, whose
//! one `create_directory` member is admitted in the generation-guarded
//! admission transaction together with the catalogue precondition
//! (`Write::creation_eligible`), then issued under the live write claim of
//! its path ([`Creating`]) and its job's issue permit, outside every
//! transaction: the shared exclusive creation (`directory::create_exclusive`)
//! tells a directory this `mkdir` created from a collision, a definite
//! refusal and an outcome it cannot know. The recorded outcome alone decides
//! the round (`Write::complete_creation`); the round is registered by the
//! creation's own registration transaction (`Write::register_creation`), the
//! accepted catalogue append or exact enablement atomically with its receipt,
//! through the session's write owner; and the operation is cleaned up by the
//! shared resumable cleanup, which compensates a created directory
//! empty-only once its round was closed by a definitive refusal.
//!
//! **No writer occupation (RC-02 Finding 1).** No write transaction spans
//! any filesystem work: binding, preparation, intent, admission, outcome
//! recording, completion, registration and every cleanup recording are
//! separate short transactions of the write owner, and the marker read, the
//! directory observation, the private directory's creation, the `mkdir` and
//! the compensation run between them, holding only the job's own claim,
//! ownership and reservations. Database-only waits hold no worker.
//!
//! **Existing directory.** An enablement whose directory is observed
//! present (a directory reached without following a link) commits the
//! enablement in one transaction that revalidates the binding the directory
//! was observed under and the category's exact identity and slug
//! (`Write::enable_existing`): nothing physical is recorded, created or ever
//! compensated, and its contents are untouched. Nothing records that
//! decision's own effect, so an uncertain commit is delivered `uncertain`
//! and never repeated ([`Continuation::retries_uncertain`]). A link or any
//! other entry is refused as the application refuses it.
//!
//! The observation is protected live, not by a durable effect of its own.
//! Once bound, the enablement waits, holding no worker, for a live read of
//! its directory in the scope's storage binding ([`Observing`], granted as
//! the engine grants a footprint's reads); it observes the directory only
//! under that read and keeps it until its enablement's transaction is
//! decided and the job ends. A capture of the directory (a category
//! deletion's vacating write, claimed once admitted and before it is
//! issued) waits while the read is held, and a held capture keeps the read
//! waiting, so no removal of the directory is issued between the
//! observation and the commit, whatever that removal's operation is later
//! settled as (a deletion kept by recovery leaves its category and releases
//! its protection without restoring the directory). A capture admitted in
//! that interval is still pending when the enablement's transaction reads
//! the records, which then refuse it. Reads exclude no read and no other entry's
//! write, so nothing else waits for it. The shared durable admission's
//! records are checked as well (`durable::observed_conflict`): the binding
//! transaction, before the read is requested, and the enablement's
//! transaction both refuse it `in_use` while another operation's pending
//! effect could take the directory away (an Add's pending exclusive
//! creation, whose directory a refused registration compensates, or a
//! pending capture). A directory observed absent establishes nothing the
//! exclusive creation does not decide again, so the read is given up then,
//! before the creation's own write is claimed. No write transaction spans
//! the observation or a wait for the read.
//!
//! **Lost outcomes.** The known outcome of the `mkdir` is kept, with its
//! protection and ownership, until its recording commits; a database retry
//! never issues it again; a recording handed back unrecorded ends the job
//! `unrecorded` with that outcome (SET-01), and recovery reconciles it from
//! the records, which keep the member admitted and protected. An uncertain
//! registration commit is reconciled from the round's records
//! (`Write::category_standing`), never from the catalogue, which another
//! operation could have changed.
//!
//! **Recovery.** Every recovered entry, and the live job once its round is
//! decided, is the same settlement ([`CreationSettling`]): a recovered
//! operation is examined in one write-owner transaction (identified, of
//! this generation, its original binding still held in the records), its
//! marker read before anything is changed, an interruption in `executing`
//! classified as the synchronous pass classifies one (an admitted member
//! never recorded becomes `uncertain`, protected) and completed, its round
//! registered, and then the shared cleanup.

use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::durable::resumable::{self, Admitted, Admission, Command, Made, Operation, Prepared};
use crate::durable::{self, ItemSpec, Names, OperationSpec, Scope};
use crate::filesystem::directory::{Child, inspect_child};
use crate::filesystem::workspace::{Flow, FsError, FsErrorKind, MAX_PATH_BYTES};
use crate::generated::cleanup::{Cleaned, Cleanup, Compensation, Disposals, End, Report, Rounds};
use crate::generated::registration::{
    self, Decided, Establishment, RECOVERED_AFTER_REGISTRATION, Reattempted, Reconciling, Recovered, Round, Settled,
    Settlement,
};
use crate::jobs::authority;
use crate::jobs::{
    Authority, Binding as StorageBinding, Class, Completion, Continuation, Decision, Disposition, Engaged, Execution, Footprint,
    Identity, IssueRefused, Need, Next, Reservation, Resource, Retained, Unrecorded, Wait, WriteClass, WriteOutcome,
    Written,
};
use crate::persistence::PersistenceError;
use crate::persistence::category::creation::{Creation, CreationCompletion, Mode, reply_category};
use crate::persistence::category::management::{FieldError, MAX_SAFE_INTEGER, ValidCategory};
use crate::persistence::category::{Identified, Original, RoundRecord, plain_component};
use crate::persistence::generated::Standing;
use crate::persistence::records::{Effect, OperationId, Origin, Phase, Write};
use crate::persistence::registration::RegistrationRequest;
use crate::recovery::Condition;
use crate::recovery::job::{Composition, Project};
use crate::specification::json::{self, Node};

pub use crate::persistence::category::creation::LABEL;

/// The creation stages nothing; its private directory holds only its
/// marker.
const WORKSPACE_BYTES: u64 = 0;
const MAX_DETAIL_BYTES: usize = 512;
const TOKEN_BYTES: usize = 64;
/// The most field messages one refusal carries (a display name and a slug).
const FIELD_ERRORS: usize = 4;

const fn allocated(bytes: usize) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes as u64 + crate::specification::ALLOCATION_OVERHEAD
    }
}

const fn larger(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

/// The versioned context's text: the category directory and the project
/// directory, each at most [`MAX_PATH_BYTES`] and at most six bytes of JSON
/// per byte, the display name likewise, beside its fixed members.
const CONTEXT_BYTES: usize =
    6 * (2 * MAX_PATH_BYTES + crate::persistence::category::management::DISPLAY_NAME_MAX_BYTES) + 512;

/// The path-like texts one creation holds at once, each at most
/// [`MAX_PATH_BYTES`]: the category directory (the request's, moved into the
/// creation and then into its claim, never copied), the project directory
/// (likewise, until the claim is taken), the scope's own copy of the project
/// directory and the location of its native workspace area, the operation's
/// item path, and the location of the operation's held private directory;
/// while the versioned context is made, before the operation exists, its
/// tree's copies of the two directories instead of the last two; while an
/// enablement observes its directory, before any operation exists, its
/// read's copy of the category directory ([`Observing`]) instead of the
/// operation's item path, given up before an operation is identified. The job's
/// grant, at most [`crate::jobs::MAX_PROJECT_BYTES`], is released once the
/// specification is decoded against it, before this capacity is reserved;
/// the request is moved into the creation as the scope is granted. An
/// existing catalogue value is compared in its statement and never copied
/// out (`Write::creation_eligible`).
const PATHS: u64 = 6;

/// The keys and nodes of the versioned context's tree while it is made
/// (`Creation::context`): nine member names and two maps' nodes, well
/// within this.
const CONTEXT_TREE_BYTES: u64 = 4 * allocated(1024);

/// The identifier-like texts it holds at once, each at most
/// [`TOKEN_BYTES`]: the bound owner token (until the claim is taken), the
/// operation identifier (the job's, the operation specification's and the
/// outcome's), the operation's generation, the ownership's generation and
/// identifier, an issue permit's generation and identifier (the context
/// tree's copy of the owner token instead, while it is made); at the
/// hand-over, the job's identifier beside the settlement's and its
/// generation, the ownership's two and the round's identifier, generation
/// and permit beside the outcome's identifier; and the scope's root label,
/// a fixed label of the composition.
const TOKENS: u64 = 10;

/// What one creation holds beside its operation's outcome capacity
/// (`resumable::needs`), reserved with it (`Resource::Structures`) and held
/// until its job ends: a structural bound from the types' sizes and the
/// texts' supported limits, not a measurement, counting each text where it
/// is held at once with the others ([`PATHS`], [`TOKENS`]).
///
/// - the continuation itself, with its creation, operation, outcome and
///   pending state inline;
/// - the path-like texts and the display name (the request's trimmed one,
///   moved into the creation, and the context tree's copy while it is made;
///   the untrimmed one is released while the specification is decoded);
/// - the shared scope and the claim of the path ([`Claiming`]) or, before
///   it, an enablement's read of it ([`Observing`]), never both, each with
///   its reference counts;
/// - the operation's item and item state;
/// - the versioned context (at most six bytes of JSON per byte of each
///   text, [`CONTEXT_BYTES`]), made once and held by the operation's
///   specification, and the record the preparation writes from it, and its
///   tree while it is made ([`CONTEXT_TREE_BYTES`]);
/// - the identifier-like texts;
/// - the outcome's texts, each cut to [`MAX_DETAIL_BYTES`] ([`bounded`]),
///   with an admission's or the in-use refusal's reason and the unrecorded
///   summary's detail, and its field messages;
/// - during the hand-over, the settlement continuation ([`CreationSettling`])
///   beside the creation it is made from, the report that owns the outcome,
///   and the shared registration and cleanup successors' fixed storage
///   (`generated::cleanup::SUCCESSOR_BYTES`).
///
/// The incoming specification and its decoding are the job's specification
/// claim ([`Continuation::specification_claim`]), released once decoded.
const STRUCTURE_BYTES: u64 = allocated(size_of::<Creating>())
    + PATHS * allocated(MAX_PATH_BYTES)
    + 2 * allocated(crate::persistence::category::management::DISPLAY_NAME_MAX_BYTES)
    + CONTEXT_TREE_BYTES
    + allocated(size_of::<Scope>() + 2 * size_of::<usize>())
    + allocated(larger(size_of::<Claiming>(), size_of::<Observing>()) + 2 * size_of::<usize>())
    + allocated(size_of::<ItemSpec>())
    + allocated(size_of::<crate::persistence::records::ItemState>())
    + 2 * allocated(CONTEXT_BYTES)
    + TOKENS * allocated(TOKEN_BYTES)
    + 6 * allocated(MAX_DETAIL_BYTES)
    + allocated(FIELD_ERRORS * size_of::<FieldError>())
    + allocated(size_of::<CreationSettling>())
    + allocated(size_of::<CreationOutcome>() + size_of::<usize>())
    + crate::generated::cleanup::SUCCESSOR_BYTES;

/// The category creation kind, as the shared cleanup that settles its
/// operation and its results name it: one round, issued by its completion.
pub(crate) const KIND: crate::generated::Kind = crate::generated::Kind {
    label: LABEL,
    operation: "category_create",
    output: "directory",
    outputs: "directories",
    single_round: true,
};

/// What the request targets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A new enabled category: its display name as submitted and its slug.
    Add { display_name: String, slug: String },
    /// The existing category with this exact identity and slug.
    Enable { category: i64, slug: String },
}

impl Target {
    fn mode(&self) -> &'static str {
        match self {
            Target::Add { .. } => "add",
            Target::Enable { .. } => "enable",
        }
    }
}

/// The engine grant of a creation of `project`'s `target`: an Add under its
/// slug's identity, an enablement under its category, so two requests for
/// the same target run in order and every other request beside them.
///
/// An Add's slug is named by the lowercase hexadecimal SHA-256 of its exact
/// UTF-8 bytes (`category-create:<project>:<64 hex digits>`), never by the
/// slug itself, so the grant stays within the engine's project bound
/// ([`crate::jobs::MAX_PROJECT_BYTES`]) for a slug of any length: at most
/// 16 + 16 + 1 + 64 bytes. Equal slugs share the grant and different slugs
/// do not; the application constructs the same text
/// (`src/native/processing-client.js`). The grant is a coordination key
/// only: the request carries the exact slug, which its validation, durable
/// admission, storage comparison and records use, and [`Request::parse`]
/// refuses a request whose slug the grant does not name. What it may change
/// is decided by its durable admission and its transactions, never by the
/// grant, which covers nothing physical.
pub fn grant(project: i64, target: &Target) -> String {
    match target {
        Target::Add { slug, .. } => add_grant(project, slug),
        Target::Enable { category, .. } => format!("category-enable:{project}:{category}"),
    }
}

fn add_grant(project: i64, slug: &str) -> String {
    format!("category-create:{project}:{}", crate::generated::hex(&Sha256::digest(slug.as_bytes())))
}

/// A validated request: the project as the application read it and its
/// target, an Add's display name trimmed and both fields validated by the
/// accepted naming contract.
pub struct Request {
    project: Project,
    target: Target,
}

/// What a well-formed request under its own grant names but no creation can
/// attempt: refused before anything is issued.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The naming contract refuses an Add's fields: its field messages, as
    /// the application reports them.
    Invalid(Vec<FieldError>),
    /// The category directory is longer than any path the storage authority
    /// takes ([`MAX_PATH_BYTES`]), so no physical operation can create it.
    /// The naming contract itself sets no length; a shorter directory the
    /// storage cannot take is refused by its own `mkdir`.
    Unsupported,
}

impl Request {
    /// `{ "scope": <project>, "creation": { "mode": "add", "display_name",
    /// "slug" } }` or `{ ..., "creation": { "mode": "enable", "category_id",
    /// "slug" } }`, which must be exactly what `grant` names. Decoded from
    /// the spans of the accepted text, with no tree of the whole document.
    /// A request this creation cannot accept (not this shape, or another
    /// target than its grant) is `Err`; a well-formed one that is refused
    /// before anything is attempted is `Ok(Err)`.
    ///
    /// An Add's display name is trimmed before it is measured, as the
    /// application trims it, so surrounding whitespace never refuses an
    /// otherwise valid name; the untrimmed text belongs to the specification
    /// claim and is released here, and only a valid trimmed name (at most
    /// `DISPLAY_NAME_MAX_BYTES`) is kept.
    pub fn parse(bytes: &[u8], grant: &str) -> Result<Result<Request, Refused>, String> {
        match json::validate(bytes, &|| false) {
            Ok(()) => {}
            Err(json::Invalid::Syntax(e)) => return Err(format!("the specification is not JSON: {e}")),
            Err(json::Invalid::TooLong) => return Err("the specification is too long to decode".to_owned()),
            Err(json::Invalid::Stopped) => return Err("the decoding was stopped".to_owned()),
        }
        let [scope, creation] = Node::root(bytes).fields(["scope", "creation"]);
        let scope = scope.map(|scope| scope.pruned(&Project::SHAPE));
        let project = Project::parse(scope.as_ref())?;
        let creation = creation
            .filter(Node::is_object)
            .ok_or("\"creation\" must be an object naming its mode")?;
        let [mode, display_name, category, slug] = creation.fields(["mode", "display_name", "category_id", "slug"]);
        let text = |node: Option<Node<'_>>, name: &str| {
            node.filter(Node::is_string)
                .and_then(|node| node.string())
                .ok_or_else(|| format!("\"creation.{name}\" must be a string"))
        };
        let slug = text(slug, "slug")?;
        if project.directory.len() > MAX_PATH_BYTES {
            return Err("the project directory is longer than a path".to_owned());
        }
        let mismatch = || "the specification names another target than the job's grant".to_owned();
        let target = match text(mode, "mode")?.as_str() {
            "add" => {
                let display_name = text(display_name, "display_name")?;
                if add_grant(project.id, &slug) != grant {
                    return Err(mismatch());
                }
                if slug.len() > MAX_PATH_BYTES {
                    // Validated without copying the slug: any field message
                    // first, as for a slug of any length.
                    let errors = field_errors(&display_name, &slug);
                    return Ok(Err(if errors.is_empty() { Refused::Unsupported } else { Refused::Invalid(errors) }));
                }
                let valid = match ValidCategory::new(&display_name, &slug) {
                    Ok(valid) => valid,
                    Err(errors) => return Ok(Err(Refused::Invalid(errors))),
                };
                drop((display_name, slug));
                Target::Add {
                    display_name: valid.display_name().to_owned(),
                    slug: valid.directory_slug().to_owned(),
                }
            }
            "enable" => {
                let category = category
                    .filter(|id| !id.is_object() && !id.is_array())
                    .map(|id| id.value())
                    .as_ref()
                    .and_then(Value::as_i64)
                    .filter(|id| (1..=MAX_SAFE_INTEGER).contains(id))
                    .ok_or("\"creation.category_id\" must be a positive safe integer")?;
                if !plain_component(&slug) {
                    return Err("the category directory is not one plain path component".to_owned());
                }
                let target = Target::Enable { category, slug };
                if self::grant(project.id, &target) != grant {
                    return Err(mismatch());
                }
                // A disabled category's slug is bounded by nothing but the
                // request that created it (database-only); enabling it needs
                // a directory the storage can take.
                if matches!(&target, Target::Enable { slug, .. } if slug.len() > MAX_PATH_BYTES) {
                    return Ok(Err(Refused::Unsupported));
                }
                target
            }
            _ => return Err("\"creation.mode\" must be \"add\" or \"enable\"".to_owned()),
        };
        Ok(Ok(Request { project, target }))
    }

    /// The mode a job's grant names, for an outcome retained before its
    /// request is decoded.
    fn mode_of(grant: &str) -> &'static str {
        if grant.starts_with("category-enable:") { "enable" } else { "add" }
    }

    /// The durable creation this request records, its texts moved, not
    /// copied; its ownership token is set once the binding read it.
    fn into_creation(self) -> Creation {
        let Request { project, target } = self;
        let (slug, mode) = match target {
            Target::Add { display_name, slug } => (slug, Mode::Add { display_name }),
            Target::Enable { category, slug } => (slug, Mode::Enable { category_id: category }),
        };
        Creation {
            project_id: project.id,
            slug,
            mode,
            original: Original {
                directory: project.directory,
                owner: String::new(),
            },
        }
    }
}

/// The field messages [`ValidCategory::new`] reports for these fields, in
/// its order, copying neither text: for a slug too long to be held as a
/// request's.
fn field_errors(display_name: &str, slug: &str) -> Vec<FieldError> {
    use crate::persistence::category::management::{validate_directory_slug, validate_display_name};
    let mut errors = Vec::new();
    if let Err(message) = validate_display_name(display_name) {
        errors.push(FieldError {
            field: "displayName",
            message,
        });
    }
    if let Some(message) = validate_directory_slug(slug) {
        errors.push(FieldError {
            field: "directorySlug",
            message,
        });
    }
    errors
}

/// What the creation established, retained as the job's result. Bounded:
/// at most one category identity, the business refusal's code, cut texts
/// and the field messages of a refused Add.
#[derive(Debug)]
pub struct CreationOutcome {
    mode: &'static str,
    category_id: Option<i64>,
    operation_id: Option<String>,
    /// `created` (an Add committed), `enabled` (an enablement committed),
    /// `refused`, `unregistered` (the directory exists and is protected; its
    /// registration is left to recovery), `uncertain`, `unrecorded`,
    /// `stopped` or `failed`.
    outcome: &'static str,
    /// What the creation established about the directory itself, apart
    /// from the operation's overall settlement (`phase`): `created` (this
    /// operation's `mkdir` made it), `existing` (an enablement found it and
    /// changed nothing of it), `compensated` (created, then removed, or
    /// found gone, by its empty-only compensation after its registration
    /// was refused; whether that is recorded is `compensation`), `kept`
    /// (created and still protected after its refusal: not compensated, for
    /// an explicit decision or recovery), `uncertain` (the `mkdir`'s or the
    /// compensation's outcome is not known, or not established by this
    /// settlement).
    directory: Option<&'static str>,
    /// For a refused round's compensation: `recorded` (its result
    /// committed), `unrecorded` (its known result did not commit, so the
    /// records keep the path protected), `not_applied` (the entry was kept
    /// as it is) or `unanswered` (storage did not answer); `None` where none
    /// was issued.
    compensation: Option<&'static str>,
    /// For an enablement: whether its own committed transaction changed the
    /// category from disabled to enabled (`false`: it was already enabled);
    /// `None` where no commit of this job establishes it (an uncertain
    /// commit, a registration recognized from an earlier attempt's receipt,
    /// an Add, or nothing committed).
    changed: Option<bool>,
    /// For a refusal: `invalid`, `archived`, `project_missing`, `changed`,
    /// `slug_taken`, `category_missing`, `exists` (an entry already has the
    /// name), `link`, `wrong_type`, `in_use` (another operation's pending
    /// effect holds the path), `not_registered`, `malformed` (the
    /// specification is not a request this job accepts, or names another
    /// target than its grant) or `unsupported` (the directory is longer than
    /// any path the storage authority takes); `null` for another filesystem
    /// refusal, which `reason` classifies. `malformed` and `unsupported` are
    /// decided before anything is issued.
    refusal: Option<&'static str>,
    fields: Vec<FieldError>,
    reason: Option<FsErrorKind>,
    detail: Option<String>,
    /// The operation's phase as the last write the job saw commit left it;
    /// `None` where none established one.
    phase: Option<Phase>,
    /// A later write that may have moved `phase` and was not recorded:
    /// `uncertain` (it may have committed) or `unrecorded` (it did not).
    transition: Option<&'static str>,
    failure: Option<String>,
    unrecorded: Option<resumable::UnrecordedOutcome>,
}

impl CreationOutcome {
    fn new(mode: &'static str, category_id: Option<i64>, outcome: &'static str) -> CreationOutcome {
        CreationOutcome {
            mode,
            category_id,
            operation_id: None,
            outcome,
            directory: None,
            compensation: None,
            changed: None,
            refusal: None,
            fields: Vec::new(),
            reason: None,
            detail: None,
            phase: None,
            transition: None,
            failure: None,
            unrecorded: None,
        }
    }

    fn definite(&self) -> bool {
        matches!(self.outcome, "created" | "enabled" | "refused")
    }

    fn refuse(&mut self, refusal: &'static str, detail: String) {
        self.outcome = "refused";
        self.refusal = Some(refusal);
        self.detail = Some(bounded(detail));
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

/// The refusal code a business reason (`<code>: <why>`) names.
fn business_refusal(reason: &str) -> &'static str {
    match reason.split_once(": ").map_or(reason, |(code, _)| code) {
        "invalid" => "invalid",
        "archived" => "archived",
        "project_missing" => "project_missing",
        "changed" => "changed",
        "slug_taken" => "slug_taken",
        "category_missing" => "category_missing",
        "in_use" => "in_use",
        _ => "not_registered",
    }
}

/// The job's retained result as the job reply reports it.
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<CreationOutcome>()?;
    let mut summary = json!({
        "mode": outcome.mode,
        "category_id": outcome.category_id,
        "operation_id": outcome.operation_id,
        "outcome": outcome.outcome,
        "directory": outcome.directory,
        "compensation": outcome.compensation,
        "changed": outcome.changed,
        "refusal": outcome.refusal,
        "fields": outcome.fields.iter().map(|error| json!({ "field": error.field, "message": error.message })).collect::<Vec<_>>(),
        "reason": outcome.reason.map(FsErrorKind::name),
        "detail": outcome.detail,
        "phase": outcome.phase.map(Phase::as_str),
        "transition": outcome.transition,
        "failure": outcome.failure,
    });
    if let Some(unrecorded) = &outcome.unrecorded {
        summary["unrecorded"] = unrecorded.summary();
    }
    Some(json!({ KIND.operation: summary }))
}

/// Ends a creation's job with `outcome`, retained as its result.
fn finish(execution: &Execution<'_>, outcome: CreationOutcome) -> Result<(), String> {
    let settled = execution.settle_processing(
        &format!("category creation {}", outcome.operation_id.as_deref().unwrap_or("-")),
        outcome.definite(),
        outcome.failure.as_deref(),
        || Some(format!("the category creation ended {}", outcome.outcome)),
    );
    execution.retain(Arc::new(outcome));
    settled
}

/// Classifies a creation refused with nothing created: an admission's
/// refusal from its authoritative decision, the error's text.
fn refused(outcome: &mut CreationOutcome, error: &FsError) {
    outcome.outcome = "refused";
    outcome.reason = Some(error.kind);
    outcome.detail = Some(bounded(error.to_string()));
    let text = error.to_string();
    outcome.refusal = match error.kind {
        FsErrorKind::NotAdmitted => match text.strip_prefix(durable::NOT_AUTHORIZED) {
            Some(reason) => Some(business_refusal(reason)),
            None if text.contains(durable::NOT_AUTHORIZED) => Some(business_refusal(
                text.split(durable::NOT_AUTHORIZED).nth(1).unwrap_or_default(),
            )),
            // Another operation's pending effect on the path or its ancestor.
            None => Some("in_use"),
        },
        FsErrorKind::Occupied => Some("exists"),
        FsErrorKind::Link => Some("link"),
        FsErrorKind::WrongType => Some("wrong_type"),
        _ => None,
    };
}

/// What became of the directory this operation created once its round was
/// refused, and the standing of the compensation's recording, from what the
/// shared cleanup's compensation itself established ([`Compensation`]):
/// never from its permit, a condition missing because a later planning did
/// not commit, or the overall settlement. Settled with no compensation of
/// this job's, nothing here establishes what became of the directory.
fn disposition(compensation: Compensation, end: &End) -> (&'static str, Option<&'static str>) {
    let recording = |recorded| Some(if recorded { "recorded" } else { "unrecorded" });
    match compensation {
        Compensation::Removed { recorded } => ("compensated", recording(recorded)),
        Compensation::Uncertain { recorded } => ("uncertain", recording(recorded)),
        Compensation::NotApplied => ("kept", Some("not_applied")),
        Compensation::Unanswered => ("uncertain", Some("unanswered")),
        Compensation::NotIssued if matches!(end, End::Settled { .. } | End::AlreadySettled(_)) => ("uncertain", None),
        Compensation::NotIssued => ("kept", None),
    }
}

/// The operation's phase as the last write this job saw commit left it: the
/// cleanup's own (a planning write, the settlement), else a decided
/// registration's, whose transaction (a receipt, or the round's closure)
/// moved it to `cleanup` before the cleanup read it, else `before`, what the
/// job established earlier. Never inferred from the directory's disposition.
fn established(cleaned: Option<Phase>, registration: &Settlement, before: Option<Phase>) -> Option<Phase> {
    cleaned.or(match registration {
        Settlement::Committed { .. } | Settlement::Refused { .. } => Some(Phase::Cleanup),
        _ => before,
    })
}

/// Whether a write after the reported phase's may have moved it: `uncertain`
/// where its commit is not known, `unrecorded` where it certainly did not
/// commit, `None` where every write the settlement made committed.
fn transition(end: &End, registration: &Settlement) -> Option<&'static str> {
    let recording = match end {
        End::PlanUnrecorded(recording) | End::Unrecorded { recording, .. } | End::NotIssued { recording: Some(recording), .. } => {
            Some(recording)
        }
        _ => None,
    };
    match recording {
        Some(recording) if matches!(recording.disposition, Disposition::Uncertain) => Some("uncertain"),
        Some(_) => Some("unrecorded"),
        None if matches!(registration, Settlement::Uncertain { .. }) => Some("uncertain"),
        None => None,
    }
}

/// Completes `outcome` from what the operation's settlement established,
/// with `changed` an enablement's registration's own change of the
/// category's enabled state. The recorded physical outcome is never changed
/// here: a registration that did not decide is reported unregistered beside
/// it, and the directory's own disposition, the compensation's recording,
/// the established phase and an unconfirmed transition apart from each
/// other.
fn settled(outcome: &mut CreationOutcome, cleaned: Cleaned, changed: Option<bool>) {
    let Cleaned { registration, end, compensation, phase, .. } = cleaned;
    let settled = matches!(end, End::Settled { .. } | End::AlreadySettled(_));
    outcome.phase = established(phase, &registration, outcome.phase);
    outcome.transition = transition(&end, &registration);
    match registration {
        Settlement::Committed { reply, .. } => {
            outcome.outcome = if outcome.mode == "add" { "created" } else { "enabled" };
            outcome.category_id = reply_category(&reply).or(outcome.category_id);
            if outcome.mode == "enable" {
                outcome.changed = changed;
            }
        }
        Settlement::Refused { reason, .. } => {
            let refusal = business_refusal(&reason);
            let (directory, recording) = disposition(compensation, &end);
            outcome.directory = Some(directory);
            outcome.compensation = recording;
            let rest = if settled { "" } else { "; the operation's cleanup is left to recovery" };
            let what = match (directory, recording) {
                ("compensated", Some("recorded")) => "the directory this operation created was removed",
                ("compensated", _) => {
                    "the directory this operation created was removed, but that is not recorded, so its path stays protected"
                }
                ("uncertain", Some("unanswered")) => {
                    "storage did not answer the removal of its created directory, so whether it was removed is not known and it stays protected"
                }
                ("uncertain", None) => "what became of its created directory is not established by this settlement",
                ("uncertain", _) => "whether its created directory was removed is not known, so it stays protected",
                _ => "its created directory is kept, still protected",
            };
            outcome.refuse(refusal, format!("the category was not registered; {what}{rest}: {reason}"));
        }
        Settlement::NotRequired | Settlement::Ineligible(_) => {}
        undecided => {
            if outcome.outcome != "uncertain" {
                outcome.outcome = "unregistered";
            }
            outcome.failure = Some(bounded(format!(
                "the registration did not establish a decision, so the operation's recovery registers it: {undecided:?}"
            )));
        }
    }
    if !settled && outcome.failure.is_none() && outcome.outcome != "refused" {
        outcome.failure = Some(bounded(format!("the operation's cleanup is left to recovery: {end:?}")));
    }
}

/// The one write a creation's `mkdir` claims before it is issued (EA-14),
/// in the storage binding of the creation's scope: a live reader of the
/// path excludes it, and the held claim excludes every later such reader.
/// It names no project and reads nothing; a compensation of the same entry
/// by the same job is covered by it.
struct Claiming {
    scope: Arc<Scope>,
    path: String,
    held: AtomicBool,
}

impl Footprint for Claiming {
    fn binding(&self) -> StorageBinding<'_> {
        StorageBinding {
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

/// The live read an enablement holds of its category directory (EA-11),
/// in the storage binding of the creation's scope, from before it observes
/// the directory until the decision relying on that observation is over:
/// held with its grant ([`Wait::Authorize`]), never while it waits, so a
/// held capture of the directory (a category deletion's [`Footprint`] of
/// its vacating) keeps it waiting, holding no worker, and while it is held
/// such a capture waits for it ([`Wait::Claim`]). A read is compatible with
/// every other read and with writes elsewhere, so it holds up nothing else.
/// It names no project, as the claims beside a category's own grant do, and
/// plans no write.
struct Observing {
    scope: Arc<Scope>,
    path: String,
    released: AtomicBool,
}

impl Footprint for Observing {
    fn binding(&self) -> StorageBinding<'_> {
        StorageBinding {
            project: "",
            root: self.scope.root_label(),
            directory: self.scope.directory().unwrap_or_default(),
            names: self.scope.names(),
        }
    }

    fn reads(&self, path: &str, beneath: bool, names: Names) -> bool {
        !self.released.load(Ordering::Acquire)
            && authority::holds(std::slice::from_ref(&self.path), String::as_str, path, beneath, names)
    }

    fn writes(&self, _: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        false
    }

    fn planned(&self, _: usize) -> Option<(&str, bool)> {
        None
    }

    fn hold_write(&self, _: &Engaged, _: usize, _: bool) {}

    fn release_reads(&self, _: &Engaged) {
        self.released.store(true, Ordering::Release);
    }

    fn grant_reads(&self, _: &Engaged) {
        self.released.store(false, Ordering::Release);
    }
}

/// The database command a [`Creating`] waits for.
#[derive(Clone, Copy, Debug)]
enum Pending {
    /// Binds the request to the project, its ownership and the catalogue.
    Bind,
    /// Commits the enablement of an existing directory.
    EnableExisting,
    /// Decides the operation's identifier.
    Identify,
    Operation(Command),
    /// The completion (`Write::complete_creation`).
    Complete,
}

/// What binding the request decided: the bound owner, or the refusal.
#[derive(Debug)]
struct Bound(Result<String, String>);

/// The binding (see the module documentation) of `creation`, not yet bound
/// to an owner: the project's facts and ownership, the catalogue facts the
/// target needs and, for an enablement, before its directory is observed,
/// no pending effect that could take that directory away.
fn bind(w: &Write<'_>, scope: &Scope, creation: &Creation) -> Result<Bound, PersistenceError> {
    let token = match w.creation_owner(creation.project_id)? {
        Ok(token) => token,
        Err(why) => return Ok(Bound(Err(why))),
    };
    if let Err(why) = w.creation_eligible_under(creation, &token)? {
        return Ok(Bound(Err(why)));
    }
    if matches!(creation.mode, Mode::Enable { .. })
        && let Err(why) = observed(w, scope, &creation.slug)?
    {
        return Ok(Bound(Err(why)));
    }
    Ok(Bound(Ok(token)))
}

/// The refusal, `in_use`, of a decision relying on the existing directory
/// `slug` as observed while another operation's pending effect could take
/// it away (`durable::observed_conflict`), read in the caller's transaction.
fn observed(w: &Write<'_>, scope: &Scope, slug: &str) -> Result<Result<(), String>, PersistenceError> {
    Ok(match durable::observed_conflict(w, scope, slug)? {
        None => Ok(()),
        Some(held) => Err(format!(
            "in_use: the category directory is held by the unsettled effect of operation {} item {}",
            held.operation_id.as_str(),
            held.ordinal
        )),
    })
}

/// A category creation executed as continuation steps on the permanent
/// engine (AP-01, AP-07, AR-01), through the shared resumable durable
/// operation: it waits for its specification, its capacity, its claim and
/// every database command without holding a worker, and its settlement is
/// [`CreationSettling`], which recovery uses too.
pub struct Creating {
    composition: Arc<Composition>,
    /// The job's grant, until the specification is decoded against it.
    grant: String,
    /// Until the scope is granted from its project; then moved into
    /// `creation`.
    request: Option<Request>,
    scope: Option<Arc<Scope>>,
    /// The bound creation, its owner set once bound, until its directory's
    /// claim takes its path (a creation needs it no further) or the job
    /// ends.
    creation: Option<Creation>,
    /// The creation is an Add, whose collision on storage that compares
    /// names folded is a definite refusal.
    adding: bool,
    operation_id: Option<OperationId>,
    operation: Option<Operation>,
    request_unit: Option<Reservation>,
    outcomes: Option<Reservation>,
    pending: Option<Pending>,
    outcome: Option<CreationOutcome>,
    unprepared: Option<FsError>,
    /// The `mkdir` was issued, so a failure to record it leaves it uncertain.
    attempted: bool,
    /// An enablement's read of its directory, from its request until its
    /// observation is no longer relied on: given up once the directory is
    /// found absent, otherwise held until the job ends.
    observing: Option<Arc<Observing>>,
    claim: Option<Arc<Claiming>>,
    claiming: bool,
    /// The specification claim, held from the decoding until the structure
    /// capacity is: declared last, so a drop frees what it covers first.
    decoded: Option<Reservation>,
}

impl Creating {
    pub fn new(composition: Arc<Composition>, grant: String) -> Creating {
        Creating {
            composition,
            grant,
            request: None,
            scope: None,
            creation: None,
            adding: false,
            operation_id: None,
            operation: None,
            request_unit: None,
            outcomes: None,
            pending: None,
            outcome: None,
            unprepared: None,
            attempted: false,
            observing: None,
            claim: None,
            claiming: false,
            decoded: None,
        }
    }

    fn outcome(&mut self) -> &mut CreationOutcome {
        self.outcome.get_or_insert_with(|| CreationOutcome::new("add", None, "failed"))
    }

    fn end(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let outcome = self.outcome.take().unwrap_or_else(|| CreationOutcome::new("add", None, "failed"));
        Next::Done(finish(execution, outcome))
    }

    /// Decodes the specification. Every refusal here is decided before
    /// anything is issued, so it is retained as a definite outcome
    /// ([`CreationOutcome`]) with no operation, never left for the
    /// application to present as unknown.
    fn start(mut self: Box<Self>, execution: &Execution<'_>, specification: crate::jobs::Specification) -> Next {
        let mode = Request::mode_of(&self.grant);
        let parsed = Request::parse(&specification.bytes, &self.grant);
        // An Add's grant names only its slug's digest; nothing of it is kept.
        drop(std::mem::take(&mut self.grant));
        let declared = specification.declared.paths;
        let crate::jobs::Specification { reservation, bytes, .. } = specification;
        drop(bytes);
        self.decoded = reservation;
        let parsed = match parsed {
            Ok(_) if declared < 1 => Err("the specification declared no affected path".to_owned()),
            parsed => parsed,
        };
        let request = match parsed {
            Ok(Ok(request)) => request,
            Ok(Err(Refused::Invalid(fields))) => {
                let mut outcome = CreationOutcome::new("add", None, "refused");
                outcome.refusal = Some("invalid");
                outcome.fields = fields;
                self.outcome = Some(outcome);
                return self.end(execution);
            }
            Ok(Err(Refused::Unsupported)) => {
                let mut outcome = CreationOutcome::new(mode, None, "refused");
                outcome.refuse("unsupported", "the category directory is longer than any supported path".to_owned());
                outcome.reason = Some(FsErrorKind::InvalidPath);
                self.outcome = Some(outcome);
                return self.end(execution);
            }
            Err(error) => {
                let mut outcome = CreationOutcome::new(mode, None, "refused");
                outcome.refuse("malformed", error);
                self.outcome = Some(outcome);
                return self.end(execution);
            }
        };
        let category = match &request.target {
            Target::Enable { category, .. } => Some(*category),
            Target::Add { .. } => None,
        };
        let mut outcome = CreationOutcome::new(request.target.mode(), category, "refused");
        if request.project.archived {
            outcome.refuse("archived", "mutations are withheld while the project is archived".to_owned());
            self.outcome = Some(outcome);
            return self.end(execution);
        }
        self.outcome = Some(outcome);
        self.request = Some(request);
        let mut needs = resumable::needs(1);
        needs.push((Resource::Structures, Need::new(0, STRUCTURE_BYTES)));
        Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs })
    }

    fn reserved(mut self: Box<Self>, execution: &Execution<'_>, mut reservation: Reservation) -> Next {
        drop(self.decoded.take());
        let Some(request) = self.request.take() else {
            return Next::Done(Err("the creation was not validated".to_owned()));
        };
        match self.composition.project_scope(&request.project, WORKSPACE_BYTES) {
            Ok(scope) => self.scope = Some(Arc::new(scope)),
            // The project directory cannot be opened (missing, or its storage
            // unavailable): nothing is bound, recorded or issued.
            Err(error) => return self.unbound(execution, None, error),
        }
        self.adding = matches!(request.target, Target::Add { .. });
        self.creation = Some(request.into_creation());
        match reservation.split(Resource::DatabaseRequests, Need::count(1)) {
            Ok(unit) => {
                self.request_unit = Some(unit);
                self.outcomes = Some(reservation);
                self.send(Pending::Bind)
            }
            Err(_) => Next::Done(Err("the reservation holds no database request unit".to_owned())),
        }
    }

    /// Ends the job `failed` because its project's storage could not be
    /// reached before anything was identified, recorded or issued: a
    /// definite non-application with its reason, and no operation.
    fn unbound(mut self: Box<Self>, execution: &Execution<'_>, reason: Option<FsErrorKind>, why: String) -> Next {
        let outcome = self.outcome();
        outcome.outcome = "failed";
        outcome.reason = reason;
        outcome.detail = None;
        outcome.failure = Some(bounded(format!("the project's storage could not be reached; nothing was changed: {why}")));
        self.end(execution)
    }

    fn send(mut self: Box<Self>, pending: Pending) -> Next {
        let Some(reservation) = self.request_unit.take() else {
            return Next::Done(Err("the creation holds no database request unit".to_owned()));
        };
        let class = match pending {
            Pending::Bind | Pending::EnableExisting | Pending::Identify => WriteClass::Ordinary,
            Pending::Operation(command) => command.class(),
            Pending::Complete => WriteClass::Settlement,
        };
        self.pending = Some(pending);
        Next::Await(self, Wait::Write { class, reservation })
    }

    /// The request is bound under `token`: the project directory's marker
    /// must name it. An enablement then waits for the live read of its
    /// directory ([`Observing`]) and observes it under that read
    /// ([`Creating::observe`]): present, it is enabled as it is; absent, it
    /// is created; anything else is refused.
    fn bound(mut self: Box<Self>, execution: &Execution<'_>, token: String) -> Next {
        let Some(marker) = self.scope.as_ref().map(|scope| crate::recovery::job::project_marker(scope.root())) else {
            return Next::Done(Err("the creation has no scope".to_owned()));
        };
        match marker {
            Ok(Ok(marker)) if marker == token => {}
            Ok(_) => {
                self.outcome()
                    .refuse("changed", "the project directory's ownership marker is not the bound owner's".to_owned());
                return self.end(execution);
            }
            Err(error) => {
                let error = crate::filesystem::workspace::classify("read the project directory's ownership marker", error);
                return self.unbound(execution, Some(error.kind), error.to_string());
            }
        }
        let (Some(creation), Some(scope)) = (self.creation.as_mut(), self.scope.as_ref()) else {
            return Next::Done(Err("the creation is not validated".to_owned()));
        };
        creation.original.owner = token;
        if !matches!(creation.mode, Mode::Enable { .. }) {
            return self.send(Pending::Identify);
        }
        // Its own copy of the path, within `PATHS`: the observation holds no
        // operation, item path or private directory.
        let observing = Arc::new(Observing {
            scope: Arc::clone(scope),
            path: creation.slug.clone(),
            released: AtomicBool::new(false),
        });
        #[cfg(test)]
        tests::before_read(&creation.slug);
        let footprint: Arc<dyn Footprint> = observing.clone();
        self.observing = Some(observing);
        Next::Await(self, Wait::Authorize { needs: Vec::new(), footprint })
    }

    /// The enablement holds the read of its directory: it observes it.
    /// Present, the read is kept until its enablement's transaction is
    /// decided, so no capture can take the directory away in between;
    /// absent, the observation establishes nothing the exclusive creation
    /// does not decide again, so the read is given up before the creation's
    /// own write is claimed, which it would otherwise never wait behind.
    fn observe(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let (Some(creation), Some(scope)) = (self.creation.as_ref(), self.scope.as_ref()) else {
            return Next::Done(Err("the creation is not validated".to_owned()));
        };
        let observed = inspect_child(scope.root(), &creation.slug);
        #[cfg(test)]
        tests::after_observation(&creation.slug);
        match observed {
            Ok(Child::Absent) => {
                execution.release_footprint();
                drop(self.observing.take());
                self.send(Pending::Identify)
            }
            Ok(Child::Directory) => {
                self.outcome().directory = Some("existing");
                self.send(Pending::EnableExisting)
            }
            Err(error) if matches!(error.kind, FsErrorKind::Link | FsErrorKind::WrongType) => {
                refused(self.outcome(), &error);
                self.end(execution)
            }
            Err(error) => {
                let outcome = self.outcome();
                outcome.outcome = "failed";
                outcome.reason = Some(error.kind);
                outcome.failure = Some(bounded(format!("the category directory could not be observed: {error}")));
                self.end(execution)
            }
        }
    }

    /// The operation's identifier is decided: the job takes the operation's
    /// ownership before anything of it is recorded, and records its
    /// preparation with the versioned context.
    fn identified(mut self: Box<Self>, execution: &Execution<'_>, id: OperationId) -> Next {
        let (Some(creation), Some(scope)) = (self.creation.as_ref(), self.scope.as_ref()) else {
            return Next::Done(Err("the creation is not bound".to_owned()));
        };
        let generation = self.composition.generation().to_owned();
        let authority = match execution.own(&generation, id.as_str()) {
            Ok(owned) => owned.into_authority(),
            Err(refused) => return Next::Done(Err(format!("the operation could not be owned: {refused:?}"))),
        };
        let spec = OperationSpec {
            id: id.clone(),
            label: LABEL.to_owned(),
            registration_context: Some(creation.context()),
        };
        let items = vec![ItemSpec {
            effect: Effect::CreateDirectory,
            path: creation.slug.clone(),
            source_path: None,
            registration_context: None,
        }];
        match Operation::new(Arc::clone(scope), generation, spec, items, WORKSPACE_BYTES, authority) {
            Ok(operation) => self.operation = Some(operation),
            Err(error) => return Next::Done(Err(error.to_string())),
        }
        self.operation_id = Some(id.clone());
        self.outcome().operation_id = Some(id.as_str().to_owned());
        self.send(Pending::Operation(Command::Prepare))
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let disposition = written.disposition();
        let uncertain = written.uncertain;
        self.request_unit = Some(written.reservation);
        let Some(pending) = self.pending.take() else {
            return Next::Done(Err("a write completed that the creation did not wait for".to_owned()));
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
                let (why, uncertain) = match not_committed {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => (fault.detail, fault.uncertain),
                    WriteOutcome::NotAttempted(refusal) => (format!("not attempted: {refusal:?}"), false),
                    WriteOutcome::Committed(_) => unreachable!("matched above"),
                };
                return self.unwritten(execution, pending, why, uncertain);
            }
        };
        match pending {
            Pending::Bind => match decision.take::<Bound>() {
                Some(Bound(Ok(token))) => self.bound(execution, token),
                Some(Bound(Err(reason))) => {
                    let refusal = business_refusal(&reason);
                    self.outcome().refuse(refusal, reason);
                    self.end(execution)
                }
                None => Next::Done(Err("the binding decided nothing".to_owned())),
            },
            Pending::EnableExisting => match decision.take::<Result<bool, String>>() {
                Some(Ok(changed)) => {
                    let outcome = self.outcome();
                    outcome.outcome = "enabled";
                    // An earlier attempt whose commit is uncertain could
                    // have been the one that changed it.
                    outcome.changed = (!uncertain).then_some(changed);
                    outcome.detail = None;
                    self.end(execution)
                }
                Some(Err(reason)) => {
                    let refusal = business_refusal(&reason);
                    self.outcome().refuse(refusal, reason);
                    self.end(execution)
                }
                None => Next::Done(Err("the enablement decided nothing".to_owned())),
            },
            Pending::Identify => match decision.take::<OperationId>() {
                Some(id) => self.identified(execution, id),
                None => Next::Done(Err("the operation's identifier was not decided".to_owned())),
            },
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
            Pending::Operation(Command::Admit(count)) => match decision.take::<Admission>() {
                Some(admission) => self.admitted(count, admission),
                None => Next::Done(Err("the admission decided nothing".to_owned())),
            },
            Pending::Operation(Command::Record) => {
                if let Some(operation) = self.operation.as_mut() {
                    operation.recorded();
                }
                self.send(Pending::Complete)
            }
            Pending::Operation(Command::Finish) => {
                Next::Done(Err("a category creation completes through its own completion".to_owned()))
            }
            Pending::Complete => match decision.take::<CreationCompletion>() {
                Some(CreationCompletion::Registering(request)) => {
                    self.outcome().phase = Some(Phase::Registering);
                    self.settle(Some(request))
                }
                Some(CreationCompletion::Unregistered(Phase::Cleanup)) => self.settle(None),
                Some(CreationCompletion::Unregistered(phase)) => {
                    let outcome = self.outcome();
                    outcome.phase = Some(phase);
                    if outcome.outcome != "uncertain" && outcome.outcome != "stopped" {
                        outcome.outcome = "uncertain";
                    }
                    self.end(execution)
                }
                None => Next::Done(Err("the completion decided nothing".to_owned())),
            },
        }
    }

    /// Ends the job after `pending` could not be committed. Before anything
    /// was issued that is no outcome of the creation's own; an admission or
    /// a completion that may have committed is reconciled by recovery from
    /// the records, which keep its member protected. An enablement of an
    /// existing directory whose commit may have applied is `uncertain` and
    /// never repeated.
    fn unwritten(mut self: Box<Self>, execution: &Execution<'_>, pending: Pending, why: String, uncertain: bool) -> Next {
        let attempted = self.attempted;
        if let Some(operation) = self.operation.as_mut() {
            operation.halt();
        }
        let shown = if uncertain { format!("{why} (its commit is uncertain)") } else { why };
        match pending {
            Pending::Identify | Pending::Bind | Pending::Operation(Command::Prepare) => {
                let outcome = self.outcome();
                outcome.outcome = "failed";
                outcome.failure = Some(bounded(format!("the creation could not be recorded: {shown}")));
            }
            Pending::Operation(Command::Unprepared) => return self.failed_preparation(),
            Pending::EnableExisting => {
                let outcome = self.outcome();
                outcome.outcome = if uncertain { "uncertain" } else { "failed" };
                outcome.failure = Some(bounded(format!("the enablement did not commit: {shown}")));
            }
            Pending::Complete => {
                let outcome = self.outcome();
                if outcome.directory == Some("created") && !matches!(outcome.outcome, "uncertain" | "stopped") {
                    outcome.outcome = "unregistered";
                }
                outcome.phase = Some(Phase::Executing);
                outcome.failure = Some(bounded(format!(
                    "the directory's outcome is recorded, but its completion was not, so the operation's recovery completes it: {shown}"
                )));
            }
            Pending::Operation(command) => {
                let outcome = self.outcome();
                outcome.outcome = if attempted { "uncertain" } else { "failed" };
                outcome.failure = Some(bounded(format!(
                    "the {} could not be recorded, so the operation is left to recovery: {shown}",
                    command.name()
                )));
            }
        }
        self.end(execution)
    }

    /// The recording of the admitted member's known outcome (or of its
    /// withholding) was handed back without a commit (SET-01): the job ends
    /// `unrecorded`, whatever that outcome was, since the member stays
    /// admitted and protected in the records until recovery records it;
    /// the known physical result (`directory`, `refusal`, `reason`,
    /// `detail`) is kept as it is beside it.
    fn unrecorded(mut self: Box<Self>, execution: &Execution<'_>, why: String, recording: Option<Unrecorded>) -> Next {
        let unrecorded = match (self.operation.as_mut(), recording) {
            (Some(operation), Some(recording)) => operation.unrecorded(recording),
            (Some(operation), None) => {
                operation.halt();
                None
            }
            (None, _) => None,
        };
        let outcome = self.outcome();
        outcome.outcome = "unrecorded";
        let settlement = unrecorded.as_ref().map_or_else(
            || "unknown".to_owned(),
            |unrecorded| format!("{}, {}", unrecorded.recording.unresolved.name(), unrecorded.recording.disposition.name()),
        );
        outcome.failure = Some(bounded(format!(
            "the directory's known outcome was handed back unrecorded ({settlement}), so the operation is left to recovery: {why}"
        )));
        outcome.unrecorded = unrecorded;
        self.end(execution)
    }

    /// The member's admission committed: refused, nothing more is recorded
    /// but its completion; admitted, the `mkdir` waits for the live write
    /// claim of its path.
    fn admitted(mut self: Box<Self>, count: usize, admission: Admission) -> Next {
        let Some(operation) = self.operation.as_mut() else {
            return Next::Done(Err("no operation is executing".to_owned()));
        };
        match operation.admitted(count, admission) {
            Admitted::Refused(error) => {
                refused(self.outcome(), &error);
                self.send(Pending::Complete)
            }
            Admitted::Issue => {
                // Its admission was the creation's last use: the claim takes
                // its path rather than a copy of it.
                let (Some(scope), Some(creation)) = (self.scope.as_ref(), self.creation.take()) else {
                    return Next::Done(Err("the creation has no scope".to_owned()));
                };
                let claim = Arc::new(Claiming {
                    scope: Arc::clone(scope),
                    path: creation.slug,
                    held: AtomicBool::new(false),
                });
                let footprint: Arc<dyn Footprint> = claim.clone();
                self.claim = Some(claim);
                self.claiming = true;
                Next::Await(self, Wait::Claim { index: 0, footprint: Some(footprint) })
            }
        }
    }

    /// Issues the admitted `mkdir` once its claim is held, in this step,
    /// outside every transaction, or withholds it where the claim was not
    /// granted.
    fn create(mut self: Box<Self>, execution: &Execution<'_>, claim: Result<(), IssueRefused>) -> Next {
        self.claiming = false;
        let folded = self.adding;
        let Some(operation) = self.operation.as_mut() else {
            return Next::Done(Err("no operation is executing".to_owned()));
        };
        let issued = match claim {
            Err(refused) => Some(Err(refused)),
            Ok(()) => operation.issue_scope().map(|scope| execution.issue(scope)),
        };
        let issue = match issued {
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
                outcome.detail = Some(format!("the directory's creation was not issued: {reason}"));
                return self.send(Pending::Operation(Command::Record));
            }
        };
        #[cfg(test)]
        if let Some(claim) = self.claim.as_ref() {
            tests::before_mkdir(&claim.path);
        }
        let Some(operation) = self.operation.as_mut() else {
            return Next::Done(Err("no operation is executing".to_owned()));
        };
        let stop = || if execution.stop_requested() { Flow::Stop } else { Flow::Continue };
        let created = operation.create_directory(issue, folded, stop);
        #[cfg(test)]
        if let Some(claim) = self.claim.as_ref() {
            tests::after_mkdir(&claim.path);
        }
        let Some(operation) = self.operation.as_mut() else {
            return Next::Done(Err("no operation is executing".to_owned()));
        };
        match created {
            Ok(made) => {
                self.attempted = true;
                let detail = operation.issued().and_then(|issued| issued.first()).and_then(|o| o.detail.clone());
                let outcome = self.outcome();
                match made {
                    Made::Created => {
                        outcome.directory = Some("created");
                        outcome.outcome = "unregistered";
                    }
                    Made::Occupied(kind) | Made::Refused(kind) => {
                        refused(outcome, &FsError::new(kind, detail.unwrap_or_default()));
                    }
                    Made::Stopped => outcome.outcome = "stopped",
                    Made::Uncertain(kind) => {
                        outcome.directory = Some("uncertain");
                        outcome.outcome = "uncertain";
                        outcome.reason = Some(kind);
                        outcome.detail = detail.map(bounded);
                    }
                }
                self.send(Pending::Operation(Command::Record))
            }
            // Admitted but never issued: it stays pending for recovery.
            Err(error) => {
                let outcome = self.outcome();
                outcome.outcome = "failed";
                outcome.failure = Some(bounded(error.to_string()));
                self.end(execution)
            }
        }
    }

    /// Hands the operation, still owned by the job, to the settlement
    /// shared with recovery: `round` registered where the completion issued
    /// one, then the shared cleanup.
    fn settle(mut self: Box<Self>, round: Option<RegistrationRequest>) -> Next {
        let (Some(operation), Some(scope), Some(id), Some(unit), Some(outcomes)) = (
            self.operation.take(),
            self.scope.clone(),
            self.operation_id.clone(),
            self.request_unit.take(),
            self.outcomes.take(),
        ) else {
            return Next::Done(Err("the creation holds no operation to settle".to_owned()));
        };
        let authority = operation.close();
        let outcome = self.outcome.take().unwrap_or_else(|| CreationOutcome::new("add", None, "failed"));
        let report: Reporting = Box::new(move |execution, cleaned, changed| {
            let mut outcome = outcome;
            settled(&mut outcome, cleaned, changed);
            finish(execution, outcome)
        });
        Box::new(CreationSettling::live(id, authority, scope, (unit, outcomes), round, report)).begin()
    }

    fn failed_preparation(mut self: Box<Self>) -> Next {
        let error = self
            .unprepared
            .take()
            .map_or_else(|| "the private directory was not created".to_owned(), |error| error.to_string());
        Next::Done(Err(error))
    }
}

impl Continuation for Creating {
    fn kind(&self) -> &'static str {
        KIND.operation
    }

    /// The incoming specification and its decoding, from the spans of its
    /// text with the scope pruned to the members a project is read from, as
    /// an Archive specification's (`specification::archive_claim`, whose
    /// per-byte and fixed bounds cover this narrower shape).
    fn specification_claim(&self, declared: crate::jobs::Declared) -> u64 {
        crate::specification::archive_claim(declared.bytes)
    }

    fn identity(&self) -> Identity {
        let owned = self.operation.is_some();
        let operation = self.operation_id.as_ref().filter(|_| owned);
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: operation.map(|operation| operation.as_str().into()),
            phase: match self.pending {
                Some(Pending::Bind) => "bind",
                Some(Pending::EnableExisting) => "enable",
                Some(Pending::Identify) => "identify",
                Some(Pending::Operation(command)) => command.name(),
                Some(Pending::Complete) => "complete",
                None if self.claiming => "claim",
                None if self.observing.is_some() => "observe",
                None => "between",
            },
            item: self.operation.as_ref().map(|operation| operation.next() as u64),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Authorized(specification) => self.start(execution, specification),
            Completion::Started | Completion::Resumed | Completion::Joined => {
                Next::Done(Err("a category creation is admitted only gated".to_owned()))
            }
            // The read holds nothing reserved.
            Completion::Reserved(reservation) if self.observing.is_some() => {
                drop(reservation);
                self.observe(execution)
            }
            Completion::Reserved(reservation) => self.reserved(execution, reservation),
            Completion::Unreservable(exhausted) => {
                Next::Done(Err(format!("the creation's settlement capacity can never be reserved: {exhausted}")))
            }
            Completion::Unauthorized if self.observing.is_some() => {
                Next::Done(Err("the read of the category directory can never be granted as asked".to_owned()))
            }
            Completion::Claimed if self.claiming => self.create(execution, Ok(())),
            Completion::Retired if self.claiming => self.create(execution, Err(IssueRefused::Retiring)),
            Completion::Stopped | Completion::Unauthorized if self.claiming => {
                self.create(execution, Err(IssueRefused::NotOwned))
            }
            Completion::Unauthorized | Completion::Claimed | Completion::Settled | Completion::Unowned | Completion::Authenticated(_) => {
                Next::Done(Err("a category creation waits for no other claim or settlement".to_owned()))
            }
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

    /// Only the enablement of an existing directory has no authoritative
    /// record of its own effect; every other write recognizes its own
    /// committed effect from the records.
    fn retries_uncertain(&self) -> bool {
        !matches!(self.pending, Some(Pending::EnableExisting))
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let not_pending = || PersistenceError::Conflict("the creation has no pending command".to_owned());
        match self.pending.ok_or_else(not_pending)? {
            Pending::Bind => {
                let (Some(scope), Some(creation)) = (self.scope.as_ref(), self.creation.as_ref()) else {
                    return Err(not_pending());
                };
                bind(w, scope, creation).map(Decision::new)
            }
            Pending::EnableExisting => {
                let (Some(scope), Some(creation)) = (self.scope.as_ref(), self.creation.as_ref()) else {
                    return Err(not_pending());
                };
                w.enable_existing(creation, &|w| observed(w, scope, &creation.slug)).map(Decision::new)
            }
            Pending::Identify => resumable::identify(w),
            Pending::Operation(command) => {
                let operation = self.operation.as_ref().ok_or_else(not_pending)?;
                // Only the admission reads the creation, which is kept
                // until its decision is delivered.
                let eligible = |w: &Write<'_>| match self.creation.as_ref() {
                    Some(creation) => w.creation_eligible(creation),
                    None => Err(not_pending()),
                };
                let precondition: Option<durable::Precondition<'_>> =
                    matches!(command, Command::Admit(_)).then_some(&eligible);
                operation.write(command, precondition, w)
            }
            Pending::Complete => {
                let id = self.operation_id.as_ref().ok_or_else(not_pending)?;
                w.complete_creation(id).map(Decision::new)
            }
        }
    }
}

/// What examining a recovered creation's records decided; `owner` is the
/// ownership token the marker must name before anything is changed.
enum Examined {
    Withheld(String),
    /// Interrupted in `executing`: classified and completed once the marker
    /// names `owner`.
    Complete { owner: String },
    /// Its issued round is registered.
    Register { request: RegistrationRequest, owner: String },
    /// Handed to the shared cleanup as its records stand.
    Clean { owner: Option<String> },
}

/// Receives a creation settlement's result: the shared cleanup's, and what
/// an enablement's registration committed by the settlement established
/// about the category's enabled state ([`CreationSettling::reporting`]).
type Reporting = Box<dyn FnOnce(&Execution<'_>, Cleaned, Option<bool>) -> Result<(), String> + Send>;

/// The write a [`CreationSettling`] waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Examine,
    Complete,
    Register,
    Reconcile,
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Step::Examine => "creation_examine",
            Step::Complete => "creation_complete",
            Step::Register => "creation_register",
            Step::Reconcile => "creation_reconcile",
        }
    }
}

/// The settlement of a category creation's operation, shared by its live
/// execution ([`CreationSettling::live`]) and every recovered entry
/// ([`CreationSettling::recovered`]): what the records leave due is
/// completed through the session's write owner, then the operation is
/// handed to the shared resumable cleanup, whose compensation, protection
/// release, directory removal and settlement follow the records alone.
pub struct CreationSettling {
    operation: OperationId,
    generation: Arc<str>,
    authority: Option<Authority>,
    scope: Arc<Scope>,
    request: Option<Reservation>,
    retained: Option<Reservation>,
    step: Option<Step>,
    started: bool,
    /// The project directory's marker was read and named the owner.
    marked: bool,
    round: Option<RegistrationRequest>,
    settlement: Option<Settlement>,
    attempted: bool,
    reconciling: Option<Reconciling>,
    /// What an enablement's registration committed by this settlement
    /// established about the category's enabled state
    /// (`persistence::category::creation::CreationRegistered`).
    changed: Option<bool>,
    report: Option<Reporting>,
    /// A failure a test makes a write end with, by its step's name.
    #[cfg(test)]
    inject: Option<crate::category::settlement::Inject>,
}

impl CreationSettling {
    #[cfg(test)]
    pub(crate) fn injecting(mut self, inject: crate::category::settlement::Inject) -> CreationSettling {
        self.inject = Some(inject);
        self
    }

    fn new(
        operation: OperationId,
        authority: Authority,
        scope: Arc<Scope>,
        (request, retained): (Reservation, Reservation),
        report: Reporting,
    ) -> CreationSettling {
        CreationSettling {
            generation: Arc::from(authority.generation()),
            operation,
            authority: Some(authority),
            scope,
            request: Some(request),
            retained: Some(retained),
            step: None,
            started: false,
            marked: false,
            round: None,
            settlement: None,
            attempted: false,
            reconciling: None,
            changed: None,
            report: Some(report),
            #[cfg(test)]
            inject: None,
        }
    }

    /// The live entry: the round the completion issued, or none.
    fn live(
        operation: OperationId,
        authority: Authority,
        scope: Arc<Scope>,
        reservations: (Reservation, Reservation),
        round: Option<RegistrationRequest>,
        report: Reporting,
    ) -> CreationSettling {
        let mut settling = CreationSettling::new(operation, authority, scope, reservations, report);
        settling.started = true;
        settling.round = round;
        settling.settlement = Some(Settlement::NotRequired);
        settling
    }

    /// A recovered entry: only the job's ownership; the operation is
    /// examined from its records first.
    pub(crate) fn recovered(
        operation: OperationId,
        authority: Authority,
        scope: Arc<Scope>,
        reservations: (Reservation, Reservation),
        report: Report,
    ) -> CreationSettling {
        let report: Reporting = Box::new(move |execution, cleaned, _| report(execution, cleaned));
        CreationSettling::new(operation, authority, scope, reservations, report)
    }

    /// The report the shared cleanup and [`Delivering`] hand the result to,
    /// with what this settlement established about the category's enabled
    /// state.
    fn reporting(&mut self) -> Option<Report> {
        let report = self.report.take()?;
        let changed = self.changed;
        Some(Box::new(move |execution, cleaned| report(execution, cleaned, changed)))
    }

    fn begin(self: Box<Self>) -> Next {
        if self.round.is_some() {
            return self.send(Step::Register);
        }
        self.clean()
    }

    fn send(mut self: Box<Self>, step: Step) -> Next {
        let Some(reservation) = self.request.take() else {
            return self.unacted(End::Withheld("the settlement holds no database request unit".to_owned()), None);
        };
        self.step = Some(step);
        Next::Await(self, Wait::Write { class: WriteClass::Settlement, reservation })
    }

    fn withheld(self: Box<Self>, why: String) -> Next {
        self.unacted(End::Withheld(why.clone()), Some(Condition::Refused(why)))
    }

    fn unresolved(self: Box<Self>, why: String) -> Next {
        self.unacted(End::Unresolved, Some(Condition::Refused(why)))
    }

    /// Ends with what is established so far and nothing further authorized:
    /// the operation stays as its records hold it, protected.
    fn unacted(mut self: Box<Self>, end: End, condition: Option<Condition>) -> Next {
        let Some(report) = self.reporting() else {
            return Next::Done(Err("the creation settlement's result was already delivered".to_owned()));
        };
        let settlement = self.settlement.take().unwrap_or(Settlement::NotRequired);
        let rounds = if self.attempted {
            Rounds {
                delivered: 1,
                committed: usize::from(matches!(settlement, Settlement::Committed { .. })),
            }
        } else {
            Rounds::default()
        };
        drop(self.authority.take());
        let structure = self.retained.take().and_then(|mut retained| {
            let held = retained.holds(Resource::Structures);
            (!held.is_zero()).then(|| retained.split(Resource::Structures, held).ok()).flatten()
        });
        let cleaned = Cleaned {
            kind: &KIND,
            operation: self.operation.clone(),
            registration: settlement,
            outputs: None,
            end,
            issued: 0,
            replayed: 0,
            conditions: condition.into_iter().collect(),
            more: 0,
            observed: false,
            submitted: self.attempted,
            rounds,
            compensation: Compensation::NotIssued,
            phase: None,
            structure,
        };
        Next::Await(
            Box::new(Delivering {
                report: Some(report),
                cleaned: Some(cleaned),
            }),
            Wait::Yield,
        )
    }

    /// Hands the operation to the shared cleanup with what the registration
    /// established.
    fn clean(mut self: Box<Self>) -> Next {
        let (Some(authority), Some(request), Some(retained), Some(report)) =
            (self.authority.take(), self.request.take(), self.retained.take(), self.reporting())
        else {
            return Next::Done(Err("the creation settlement holds no ownership or capacity".to_owned()));
        };
        let dispositions: Disposals = Arc::new(|_, _| None);
        let settlement = self.settlement.take().unwrap_or(Settlement::NotRequired);
        let recovered = Recovered {
            kind: &KIND,
            operation: self.operation.clone(),
            authority,
            round: self.round.take().map(|request| Round {
                request,
                reattempted: Reattempted::No,
            }),
            after_registration: RECOVERED_AFTER_REGISTRATION,
            settlement,
            establishment: Establishment::Committed,
            standings: None,
            attempted: self.attempted,
            request,
            retained,
            structure: None,
        };
        let cleanup = Cleanup::recovered(recovered, Arc::clone(&self.scope), WORKSPACE_BYTES, dispositions, report);
        Next::Await(Box::new(cleanup), Wait::Yield)
    }

    /// The project directory's contained ownership marker must name
    /// `owner`, read through the scope's directory capability outside every
    /// transaction, once, before the first change it authorizes.
    fn marked(&mut self, owner: &str) -> Result<(), String> {
        if self.marked {
            return Ok(());
        }
        match crate::recovery::job::project_marker(self.scope.root()) {
            Ok(Ok(marker)) if marker == owner => {
                self.marked = true;
                Ok(())
            }
            Ok(Ok(_)) => Err("the project directory's ownership marker names another owner than the creation's".to_owned()),
            Ok(Err(why)) => Err(format!("the project directory's ownership marker {why}")),
            Err(error) => Err(format!("the project directory's ownership marker cannot be read: {error}")),
        }
    }

    fn examined(mut self: Box<Self>, examined: Examined) -> Next {
        match examined {
            Examined::Withheld(why) => self.withheld(why),
            Examined::Clean { owner } => {
                if let Some(Err(why)) = owner.as_deref().map(|owner| self.marked(owner)) {
                    return self.withheld(why);
                }
                self.clean()
            }
            Examined::Complete { owner } => {
                if let Err(why) = self.marked(&owner) {
                    return self.withheld(why);
                }
                self.send(Step::Complete)
            }
            Examined::Register { request, owner } => {
                if let Err(why) = self.marked(&owner) {
                    return self.withheld(why);
                }
                self.round = Some(request);
                self.send(Step::Register)
            }
        }
    }

    fn written(mut self: Box<Self>, written: Written) -> Next {
        let disposition = written.disposition();
        self.request = Some(written.reservation);
        let Some(step) = self.step.take() else {
            return Next::Done(Err("a write completed that the creation settlement did not wait for".to_owned()));
        };
        match step {
            Step::Examine => match written.outcome {
                WriteOutcome::Committed(decision) => match decision.take::<Examined>() {
                    Some(examined) => self.examined(examined),
                    None => self.withheld("the examination decided nothing".to_owned()),
                },
                other => self.unresolved(format!("the operation's records could not be examined: {other:?}")),
            },
            Step::Complete => match written.outcome {
                WriteOutcome::Committed(decision) => match decision.take::<CreationCompletion>() {
                    Some(CreationCompletion::Registering(request)) => {
                        self.round = Some(request);
                        self.send(Step::Register)
                    }
                    Some(CreationCompletion::Unregistered(_)) => self.clean(),
                    None => self.withheld("the completion decided nothing".to_owned()),
                },
                other => self.unresolved(format!("its completion was not recorded: {other:?}")),
            },
            Step::Register => {
                self.attempted = true;
                // The changed state rides beside the shared decision; only a
                // registration this very attempt committed establishes it.
                let (outcome, changed) = match written.outcome {
                    WriteOutcome::Committed(decision) => match decision.take::<(Decided, Option<bool>)>() {
                        Some((decided, changed)) => (WriteOutcome::Committed(Decision::new(decided)), changed),
                        None => (WriteOutcome::Committed(Decision::none()), None),
                    },
                    other => (other, None),
                };
                match registration::settle(outcome, disposition) {
                    Settled::Settled(settlement) => {
                        // A receipt an earlier attempt committed is
                        // `replayed`, so a fresh one is this attempt's own.
                        if matches!(settlement, Settlement::Committed { replayed: false, .. }) {
                            self.changed = changed;
                        }
                        self.settlement = Some(settlement);
                        self.clean()
                    }
                    Settled::Uncertain(reconciling) => {
                        self.reconciling = Some(reconciling);
                        self.send(Step::Reconcile)
                    }
                }
            }
            Step::Reconcile => {
                let Some(reconciling) = self.reconciling.take() else {
                    return Next::Done(Err("no registration was being reconciled".to_owned()));
                };
                self.settlement = Some(registration::reconcile(written.outcome, disposition, reconciling));
                self.clean()
            }
        }
    }

    /// The examination, in the write owner's transaction under the job's
    /// ownership: nothing is changed before the marker names the owner.
    fn examine(&self, w: &Write<'_>) -> Result<Examined, PersistenceError> {
        let id = &self.operation;
        let withheld = |why: String| Ok(Examined::Withheld(format!("{}: {why}", id.as_str())));
        let creation = match w.identified(id)? {
            Some(Identified::Creation(creation)) => creation,
            Some(Identified::Malformed(why)) => return withheld(why),
            Some(_) => return withheld("not a category creation".to_owned()),
            None => return withheld("no such operation".to_owned()),
        };
        let Some(record) = w.operation(id)? else {
            return withheld("no such operation".to_owned());
        };
        if record.origin != Origin::Native || *record.generation != *self.generation {
            return withheld("not a native operation of this database generation".to_owned());
        }
        if record.phase == Phase::Settled {
            return Ok(Examined::Clean { owner: None });
        }
        if self.scope.project_id() != Some(creation.project_id)
            || self.scope.directory() != Some(creation.original.directory.as_str())
        {
            return withheld(
                "the project's directory is not the one the creation was bound to, so nothing of it is acted on".to_owned(),
            );
        }
        match w.project_ownership(creation.project_id)? {
            Some((token, true)) if token == creation.original.owner => {}
            _ => {
                return withheld(
                    "the project's directory ownership is no longer the one the creation was bound under, so nothing of it is acted on"
                        .to_owned(),
                );
            }
        }
        let owner = creation.original.owner;
        Ok(match record.phase {
            Phase::Executing => Examined::Complete { owner },
            Phase::Registering => Examined::Register {
                request: RegistrationRequest {
                    operation_id: id.clone(),
                    generation: self.generation.to_string(),
                    round: record.registration_round,
                    permit_token: record.permit_token.unwrap_or_default(),
                },
                owner,
            },
            _ => Examined::Clean { owner: Some(owner) },
        })
    }
}

/// Delivers an unacted settlement's result in a step of its own, with the
/// execution its report needs.
struct Delivering {
    report: Option<Report>,
    cleaned: Option<Cleaned>,
}

impl Continuation for Delivering {
    fn kind(&self) -> &'static str {
        KIND.operation
    }

    fn identity(&self) -> Identity {
        Identity {
            phase: "creation_settled",
            ..Identity::default()
        }
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, _: Completion) -> Next {
        let (report, cleaned) = {
            let this = self;
            let Delivering { report, cleaned } = *this;
            (report, cleaned)
        };
        match (report, cleaned) {
            (Some(report), Some(cleaned)) => Next::Done(report(execution, cleaned)),
            _ => Next::Done(Err("the creation settlement's result was already delivered".to_owned())),
        }
    }
}

impl Continuation for CreationSettling {
    fn kind(&self) -> &'static str {
        KIND.operation
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(Arc::clone(&self.generation)),
            operation: Some(self.operation.as_str().into()),
            phase: self.step.map_or("creation_settle", Step::name),
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, _: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started | Completion::Resumed if !self.started => {
                self.started = true;
                self.send(Step::Examine)
            }
            Completion::Started | Completion::Resumed => self.begin(),
            Completion::Written(written) => self.written(written),
            other => Next::Done(Err(format!("the creation settlement resumed with {other:?}"))),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let not_pending = || PersistenceError::Conflict("the creation settlement has no pending write".to_owned());
        #[cfg(test)]
        if let (Some(inject), Some(step)) = (&self.inject, self.step)
            && let Some(error) = inject(step.name())
        {
            return Err(error);
        }
        match self.step.ok_or_else(not_pending)? {
            Step::Examine => self.examine(w).map(Decision::new),
            Step::Complete => {
                // As the synchronous pass classifies an interrupted
                // operation, never issuing: a member admitted and never
                // recorded becomes uncertain and stays protected.
                if w.operation(&self.operation)?.is_some_and(|record| record.phase == Phase::Executing) {
                    crate::recovery::classify_items(w, &self.operation)?;
                }
                w.complete_creation(&self.operation).map(Decision::new)
            }
            Step::Register => {
                let request = self.round.as_ref().ok_or_else(not_pending)?;
                let registered = w.register_creation(request, Phase::Cleanup)?;
                Ok(Decision::new((Decided::Registered(registered.registered), registered.changed)))
            }
            Step::Reconcile => {
                let request = self.round.as_ref().ok_or_else(not_pending)?;
                let standing = match w.category_standing(request)? {
                    RoundRecord::Committed(reply) => Standing::Committed(reply),
                    RoundRecord::Registering => Standing::Registering,
                    RoundRecord::Closed => Standing::Refused(
                        "not_registered: its round was closed without a receipt; its created directory is compensated"
                            .to_owned(),
                    ),
                    RoundRecord::Contradicted(why) => Standing::Contradicted(why),
                };
                Ok(Decision::new(Decided::Standing(standing)))
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
