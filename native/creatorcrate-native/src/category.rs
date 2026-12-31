//! Deletion of a project category's directory and its catalogue row (WP3-D5,
//! completed natively by L2): one durable operation of the project's scope
//! whose one item captures the category directory into the operation's own
//! retention slot, executed as continuation steps on the permanent engine
//! ([`Deleting`]) and registered by the native category transaction
//! (`persistence::category`, AR-03), with no Node.js business callback.
//!
//! **Authority.** The job runs under the category's own engine grant
//! ([`grant`]), so it neither waits behind the project's processing jobs nor
//! holds them up; what it may change is decided transactionally. Before any
//! physical step it binds the deletion (L2-D2): the project still exists, is
//! not archived and has the directory the specification names, its directory
//! ownership is bound and the directory's contained marker names the same
//! owner, and the category row still names the planned directory. That
//! original binding (project directory and ownership token) is recorded in
//! the operation's versioned context. The capture's admission, in the
//! existing generation-guarded `IMMEDIATE` transaction, establishes both
//! dimensions at once: physically, the directory is vacated, which is
//! incompatible with any other operation's pending effect on it or beneath
//! it, and from then on keeps every native creation beneath it out; in the
//! catalogue, the project and its ownership must still be the bound ones, the
//! category row must still be the planned one with no referenced asset, no
//! admitted, unregistered output of another operation may require the
//! category's identity, and no active recovery evidence of an outgoing
//! processing writer may name the directory or anything beneath it. A generated output is in turn refused at its own
//! admission while the deletion's capture is pending
//! (`generated::Authorization`). Either refusal is immediate and names what
//! holds the category; nothing waits.
//!
//! **Eligibility** (L2-D1, RC-02 Finding 2). Only an empty directory is
//! deleted, and nothing in it is ever removed: the capture's operation-time
//! check enumerates the directory immediately before the rename, while the
//! admission keeps every other native effect out of it. The captured
//! directory is then inspected again in its retention slot, while the
//! capture's retained capability is open, and that observation is handed to
//! the writer-owned eligibility transition (`Write::complete_category`): an
//! empty or absent directory has its round issued; a nonempty one has its
//! round issued and closed in the same transaction, never actionable, and
//! the directory is restored with what reached it. An interruption before
//! that transition is completed by recovery ([`Settling`]) from the retained
//! directory itself ([`inspect`]); the generic issue refuses such an
//! operation. A transition whose commit confirmation was lost is recognized
//! from exactly the state it committed.
//!
//! **Physical authority** (EA-14). Durable admission protects pending writes
//! against each other; it does not protect a live reader. The admitted
//! capture is therefore issued only under the live write claim of the
//! directory it vacates ([`Vacating`]), compared with every other footprint
//! of the scope's storage binding: a reader of the directory or beneath it
//! that holds its read excludes the capture until it releases it, and the
//! held claim excludes every later such reader. A restoration of the
//! directory is claimed by the shared cleanup the same way.
//!
//! **Settlement.** The issued round is registered and the operation cleaned
//! up by the category settlement ([`Settling`]), the same continuation every
//! recovered entry uses: the registration (`Write::register_category`, a
//! settlement-class write of the session's write owner, its outcome
//! classified and an uncertain commit reconciled as the shared registration
//! does) resets the matching preference, deletes the row and compacts the
//! order, atomically with the receipt; a definitive business refusal closes
//! the round in the same transaction (C1B-D1). The operation is then handed
//! to the shared resumable cleanup (`generated::cleanup::Cleanup`): from the
//! records alone and under exact issue permits, it disposes of the retained
//! directory empty-only once its round committed ([`disposition`]), restores
//! it to its path once its round was closed, never over another entry,
//! releases the protection, removes the private directory and settles the
//! operation, recording every outcome through the write owner and handing an
//! unrecorded one back typed (SET-01). A registration whose outcome is not
//! known keeps its round open for recovery; it is never taken for a refusal.
//!
//! **Absent directory** (decision C1B-D2). A capture whose own lookup finds
//! nothing moves nothing and is recorded `not_applied`, but it keeps the
//! admitted protection of the directory's path and the category's identity,
//! and it is the round's one member: the same registration deletes the row,
//! records only, and only the operation's settlement afterwards releases the
//! path. A closed round of an absent directory only releases its protection,
//! with the row kept.
//!
//! **Identification** (RC-02 Finding 3). The removal round, the recovered
//! settlement and the other category rules apply only to an operation
//! `persistence::category::identify` establishes, from its complete
//! membership, as a category deletion; generic standalone captures keep the
//! generic rules, and malformed category evidence is withheld unresolved by
//! every entry.
//!
//! **Original binding** (L2-D2, RC-02 Finding 3). A versioned deletion is
//! acted on after an interruption only in the project directory it recorded,
//! under the owner it recorded, both checked against the ownership row and
//! the directory's contained marker. A historical deletion recorded neither,
//! so nothing of it is registered or restored; what a committed receipt of
//! it authorizes is still carried out.
//!
//! The database-only management of an existing project's categories and
//! the keyed creation of a disabled category (L3-D2) are [`management`]'s;
//! the physical creation of a category's directory by an enabled Add or an
//! enablement (L3-D1) is [`creation`]'s.

pub mod creation;
pub mod management;
mod settlement;

use std::fmt;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use crate::durable::resumable::{self, Admitted, Admission, Command, Operation, Prepared};
use crate::durable::{self, ItemSpec, Names, OperationDir, OperationSpec};
use crate::filesystem::directory::require_empty;
use crate::filesystem::movement::{Capture, Checked, DisposalMode};
use crate::filesystem::read::EntryKind;
use crate::filesystem::workspace::{Flow, FsError, FsErrorKind, MAX_PATH_BYTES};
use crate::generated::cleanup::{Cleaned, Disposals, End, Report};
use crate::generated::registration::{Ineligible, Settlement};
use crate::jobs::{
    Binding as StorageBinding, Class, Completion, Continuation, Decision, Engaged, Execution, Footprint, Identity,
    IssueRefused, Need, Next, Reservation, Resource, Retained, Unrecorded, Wait, WriteClass, WriteOutcome, Written,
};
use crate::persistence::category::{CONTEXT, Completion as Completed, VERSION, plain_component};
use crate::persistence::records::{ItemRecord, OperationId, OperationRecord, Phase, Write};
use crate::persistence::registration::RegistrationRequest;
use crate::persistence::{PersistenceError, Store};
use crate::recovery::job::{Composition, Project};
use crate::specification::json::{self, Node};

pub use crate::persistence::category::{Binding, Eligibility, Identified, LABEL};
pub(crate) use settlement::Settling;

/// Captures stage no bytes; the operation's private directory holds only the
/// retention slot.
const WORKSPACE_BYTES: u64 = 0;
const MAX_DETAIL_BYTES: usize = 512;
/// A project directory ownership token: 64 lowercase hex digits.
const TOKEN_BYTES: usize = 64;

/// One allocation of `bytes` as the specification accounting model counts it
/// (`crate::specification::allocation`), usable in a constant.
const fn allocated(bytes: usize) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes as u64 + crate::specification::ALLOCATION_OVERHEAD
    }
}

/// The versioned context's text: the category directory and the project
/// directory, each at most [`MAX_PATH_BYTES`] and at most six bytes of JSON
/// per byte, beside its fixed members, the owner token and the identifiers.
const CONTEXT_BYTES: usize = 6 * (2 * MAX_PATH_BYTES) + 256;

/// What one deletion holds beside its durable operation (whose items
/// `resumable::needs` covers), reserved with it (`Resource::Structures`) and
/// held until its job ends: a structural bound from the types' sizes and the
/// texts' supported limits, not a measurement.
///
/// - the continuation itself, with its validated deletion, outcome and
///   pending state inline;
/// - the project directory and the category directory, each a path, and the
///   scope's copy of the project directory beside the shared scope;
/// - the capture's claim ([`Vacating`]) with its copy of the category
///   directory;
/// - the versioned context, made once and held by the operation's and the
///   item's specification, and the record the admission writes from it;
/// - the owner token, the operation identifier, and a round's generation and
///   permit;
/// - the outcome's texts, each cut to [`MAX_DETAIL_BYTES`] ([`bounded`]):
///   detail, failure, the closed round's reason and an error being formed,
///   each also while its successor replaces it;
/// - during the hand-over, the settlement continuation ([`Settling`]) beside
///   the deletion it is made from, and the shared registration and cleanup
///   successors' fixed storage (`generated::cleanup::SUCCESSOR_BYTES`, which
///   the shared cleanup holds whatever its operation).
///
/// The incoming specification and its decoding are the job's specification
/// claim ([`Continuation::specification_claim`]), released once decoded.
const STRUCTURE_BYTES: u64 = allocated(size_of::<Deleting>())
    + 3 * allocated(MAX_PATH_BYTES)
    + allocated(size_of::<durable::Scope>() + 2 * size_of::<usize>())
    + allocated(size_of::<Vacating>() + 2 * size_of::<usize>())
    + allocated(MAX_PATH_BYTES)
    + 3 * allocated(CONTEXT_BYTES)
    + 4 * allocated(TOKEN_BYTES)
    + 8 * allocated(MAX_DETAIL_BYTES)
    + allocated(size_of::<Settling>())
    + crate::generated::cleanup::SUCCESSOR_BYTES;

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
    /// component } }`, which must be exactly what `grant` names. Decoded
    /// from the spans of the accepted text (`specification::json`), with no
    /// tree of the whole document: only the scope's members a project is
    /// read from are built, as an Archive specification's are, so the
    /// decoding stays within the job's specification claim.
    pub fn parse(bytes: &[u8], grant: &str) -> Result<Deletion, String> {
        match json::validate(bytes, &|| false) {
            Ok(()) => {}
            Err(json::Invalid::Syntax(e)) => return Err(format!("the specification is not JSON: {e}")),
            Err(json::Invalid::TooLong) => return Err("the specification is too long to decode".to_owned()),
            Err(json::Invalid::Stopped) => return Err("the decoding was stopped".to_owned()),
        }
        let [scope, category] = Node::root(bytes).fields(["scope", "category"]);
        let scope = scope.map(|scope| scope.pruned(&Project::SHAPE));
        let project = Project::parse(scope.as_ref())?;
        let category = category.filter(Node::is_object).ok_or(
            "\"category\" must be { \"id\": a positive integer, \"slug\": one plain path component }",
        )?;
        let [id, slug] = category.fields(["id", "slug"]);
        // Only a leaf is built: a container is never an identifier.
        let id = id
            .filter(|id| !id.is_object() && !id.is_array())
            .map(|id| id.value())
            .as_ref()
            .and_then(Value::as_i64)
            .filter(|id| *id > 0)
            .ok_or("\"category.id\" must be a positive integer")?;
        let slug = slug
            .filter(Node::is_string)
            .and_then(|slug| slug.string())
            .ok_or("\"category.slug\" must be a string")?;
        let slug = slug.as_str();
        if !plain_component(slug) || slug.len() > MAX_PATH_BYTES {
            return Err(format!("the category directory {slug:?} is not one plain path component"));
        }
        if project.directory.len() > MAX_PATH_BYTES {
            return Err("the project directory is longer than a path".to_owned());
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

    /// The versioned context (L2-D1, L2-D2): the category's identity and the
    /// original binding `owner` the deletion was bound under.
    fn context(&self, owner: &str) -> String {
        json!({ CONTEXT: {
            "version": VERSION,
            "project_id": self.project.id,
            "category_id": self.category,
            "slug": self.slug,
            "project_directory": self.project.directory,
            "owner": owner,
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
    Changed,
}

impl Refusal {
    const ALL: [Refusal; 4] = [Refusal::CategoryMissing, Refusal::HasAssets, Refusal::InUse, Refusal::Changed];

    fn code(self) -> &'static str {
        match self {
            Refusal::CategoryMissing => "category_missing",
            Refusal::HasAssets => "has_assets",
            Refusal::InUse => "in_use",
            Refusal::Changed => "changed",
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

/// The project facts and ownership the deletion is bound under, as
/// transaction `w` reads them: `Ok(Err(refusal))` once any of them is no
/// longer the bound one.
fn project_bound(w: &Write<'_>, project: &Project, owner: Option<&str>) -> Result<Result<String, String>, PersistenceError> {
    let changed = |why: &str| Ok(Err(Refusal::Changed.reason(why)));
    match w.catalogue_project(project.id)? {
        None => return changed("the project no longer exists"),
        Some(current) if current.archived => return changed("the project is archived"),
        Some(current) if current.directory.as_deref() != Some(project.directory.as_str()) => {
            return changed("the project's directory is no longer the one the deletion names");
        }
        Some(_) => {}
    }
    match w.project_ownership(project.id)? {
        Some((token, true)) if owner.is_none_or(|owner| owner == token) => Ok(Ok(token)),
        Some((_, true)) => changed("the project's directory is bound to another owner"),
        _ => changed("the project's directory ownership is not bound"),
    }
}

/// The catalogue precondition of the deletion's admission, evaluated in the
/// admission transaction (`durable::Precondition`): the project and its
/// ownership must still be the bound ones, the category row the planned one
/// with no referenced asset, no admitted, unregistered output of another
/// operation may require the category, and no active recovery evidence of an
/// outgoing processing writer may name its directory. Its refusal is returned as its
/// decision, never kept anywhere else, so only the attempt that commits it
/// decides.
fn eligibility(
    w: &Write<'_>,
    deletion: &Deletion,
    owner: &str,
    operation: &OperationId,
) -> Result<Result<(), String>, PersistenceError> {
    if let Err(refusal) = project_bound(w, &deletion.project, Some(owner))? {
        return Ok(Err(refusal));
    }
    let (project, category) = (deletion.project.id, deletion.category);
    match w.catalogue_category(project, category)? {
        Some(row) if row.directory_slug == deletion.slug => {}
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
    if w.recovery_evidence_within(project, &deletion.slug)? {
        return Ok(Err(Refusal::InUse.reason("unsettled processing recovery evidence names the category directory")));
    }
    Ok(Ok(()))
}

/// What binding the deletion before anything physical decided.
#[derive(Debug)]
struct Bound(Result<String, String>);

fn bind(w: &Write<'_>, deletion: &Deletion) -> Result<Bound, PersistenceError> {
    let token = match project_bound(w, &deletion.project, None)? {
        Ok(token) => token,
        Err(refusal) => return Ok(Bound(Err(refusal))),
    };
    Ok(Bound(match w.catalogue_category(deletion.project.id, deletion.category)? {
        Some(row) if row.directory_slug == deletion.slug => Ok(token),
        _ => Err(Refusal::CategoryMissing.reason("the category no longer exists")),
    }))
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

    fn refused_with(&mut self, refusal: &'static str, detail: String) {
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

/// The category deletion kind, as the shared cleanup that settles its
/// operation (`crate::generated::cleanup`) and its results name it: one
/// round, issued by its eligibility transition before its cleanup.
pub(crate) const KIND: crate::generated::Kind = crate::generated::Kind {
    label: LABEL,
    operation: "category_delete",
    output: "directory",
    outputs: "directories",
    single_round: true,
};

/// The disposal authority of anything an operation labelled a category
/// deletion retains: empty-only, never recursive, whatever else its records
/// show (RC-02 Finding 3). Whether such an operation may be acted on at all
/// is decided before, from its complete membership
/// (`persistence::category::identify`): malformed evidence is withheld by
/// every entry that could reach this ([`settlement`], `recovered_authority`,
/// the shared cleanup and the synchronous pass), so one item alone is never
/// taken as proof of the operation's shape. Any other operation is not this
/// rule's.
pub fn disposition(record: &OperationRecord, _: &ItemRecord) -> Option<DisposalMode> {
    (record.label == LABEL).then_some(DisposalMode::EmptyDirectory)
}

/// Whether the explicit disposal of the retained directory of operation
/// `id` may act under `scope` (L2-D2): a positively identified category
/// deletion bound to the scope's project, a versioned one only while the
/// scope's project directory is the one it recorded and both the ownership
/// row and the directory's contained marker, read through the scope's
/// capability, name the recorded owner. A historical deletion's committed
/// disposal acts only in its operation's own directory of the native
/// workspace area, so it needs no original binding; what it may dispose of
/// is the shared cleanup's to decide from its committed round. `Ok(Err)`
/// names why nothing is acted on.
pub(crate) fn recovered_authority(
    store: &Store,
    scope: &durable::Scope,
    id: &OperationId,
) -> Result<Result<(), String>, PersistenceError> {
    let binding = match store.identified(id)? {
        Some(Identified::Category(binding)) => binding,
        Some(Identified::Malformed(why)) => return Ok(Err(why)),
        Some(Identified::Generic | Identified::Creation(_)) => {
            return Ok(Err(format!("{} is not a category deletion", id.as_str())));
        }
        None => return Ok(Err(format!("{} does not exist", id.as_str()))),
    };
    if let Err(why) = bound_scope(scope, &binding) {
        return Ok(Err(why));
    }
    let Some(original) = &binding.original else {
        return Ok(Ok(()));
    };
    match store.project_ownership(binding.project_id)? {
        Some((token, true)) if token == original.owner => {}
        _ => {
            return Ok(Err(
                "the project's directory ownership is no longer the one the deletion was admitted under".to_owned(),
            ));
        }
    }
    Ok(match crate::recovery::job::project_marker(scope.root()) {
        Ok(Ok(marker)) if marker == original.owner => Ok(()),
        Ok(_) => Err("the project directory's ownership marker does not name the deletion's owner".to_owned()),
        Err(error) => Err(format!("the project directory's ownership marker cannot be read: {error}")),
    })
}

/// Whether recovered physical action on `record`, a category deletion bound
/// as `binding`, is authorized under `scope` (L2-D2): a versioned deletion
/// acts only in the project directory it was admitted in, never a changed
/// current one. A historical deletion recorded no original binding; its
/// scope is the project's as recovery opened it.
pub(crate) fn bound_scope(scope: &durable::Scope, binding: &Binding) -> Result<(), String> {
    if scope.project_id() != Some(binding.project_id) {
        return Err("the deletion belongs to another project than the recovery's scope".to_owned());
    }
    match &binding.original {
        Some(original) if scope.directory() != Some(original.directory.as_str()) => Err(
            "the project's directory is not the one the deletion was admitted in, so nothing of it is acted on".to_owned(),
        ),
        _ => Ok(()),
    }
}

/// What the retained directory of `item`, an applied capture of operation
/// directory `dir`, shows: [`Eligibility::Empty`] or
/// [`Eligibility::NotEmpty`], inspected in its slot. Its absence or an
/// unanswered inspection is an error, never taken for either.
pub(crate) fn inspect(dir: &OperationDir<'_>, item: &ItemRecord) -> Result<Eligibility, durable::DurableError> {
    let retained = durable::reattach(dir, item)?;
    Ok(if retained.holds_nothing().map_err(durable::DurableError::Filesystem)? {
        Eligibility::Empty
    } else {
        Eligibility::NotEmpty
    })
}

/// A category deletion executed as continuation steps on the permanent
/// engine (AP-01, AP-07, AR-01), through the shared resumable durable
/// operation (`durable::resumable`): it waits for its specification, its
/// capacity, its claim and every database command without holding a worker,
/// its commands are attempted by the session's write owner, the known
/// outcome of its capture is kept until the owner records it, and its
/// eligibility is a writer-owned transition. Its capture is issued only under
/// the live write claim of the directory it vacates ([`Vacating`]). Its
/// registration and cleanup are the category settlement ([`Settling`]) that
/// recovery uses too, ending in the shared resumable cleanup.
pub struct Deleting {
    composition: Arc<Composition>,
    grant: String,
    deletion: Option<Deletion>,
    scope: Option<Arc<durable::Scope>>,
    /// The ownership token the deletion is bound under.
    owner: Option<String>,
    operation_id: Option<OperationId>,
    operation: Option<Operation>,
    /// The database request unit, held between two commands.
    request: Option<Reservation>,
    /// The operation's outcome and structure capacity, held from before its
    /// first command until the job ends.
    outcomes: Option<Reservation>,
    pending: Option<Pending>,
    outcome: Option<DeletionOutcome>,
    /// Why the preparation failed, while its record is settled.
    unprepared: Option<FsError>,
    /// The capture ran, so a failure to record it leaves it uncertain.
    attempted: bool,
    /// What the capture established about the directory (L2-D1).
    eligibility: Eligibility,
    /// The live write claim of the directory the capture vacates, once
    /// asked for; the engine holds it from its grant until the job ends.
    vacating: Option<Arc<Vacating>>,
    /// Waiting for that claim.
    claiming: bool,
    /// Why the round was closed: the directory was not empty
    /// (`<code>: <why>`).
    closed: Option<String>,
    /// The specification claim, held from the decoding until the
    /// structure capacity is: declared last, so a drop frees what it
    /// covers first.
    decoded: Option<Reservation>,
}

/// The database command a [`Deleting`] waits for.
#[derive(Clone, Copy, Debug)]
enum Pending {
    /// Decides the operation's identifier.
    Identify,
    /// Binds the deletion to the project, its ownership and the category.
    Bind,
    Operation(Command),
    /// The eligibility transition (`Write::complete_category`).
    Complete,
}

/// The one write a deletion's capture claims before it is issued (EA-14,
/// L2): the vacating of the category directory, in the storage binding of
/// the deletion's scope, so a live reader of the directory or of anything
/// beneath it excludes the capture, and the held claim excludes every later
/// such reader, in either order. It names no project: it is claimed beside
/// the category's own grant, which covers nothing physical (`jobs`
/// `try_claim`), and compared on the binding's root, directory and names
/// alone. It reads nothing. A restoration of the same entry by the same job
/// is covered by it.
struct Vacating {
    /// The deletion's scope, whose root label, project directory and names
    /// are the binding: shared, never copied.
    scope: Arc<durable::Scope>,
    /// The category directory, one plain component.
    path: String,
    held: AtomicBool,
}

impl Footprint for Vacating {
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
        self.held.load(Ordering::Acquire) && visit(&self.path, true)
    }

    fn planned(&self, index: usize) -> Option<(&str, bool)> {
        (index == 0).then_some((self.path.as_str(), true))
    }

    fn hold_write(&self, _: &Engaged, index: usize, held: bool) {
        if index == 0 {
            self.held.store(held, Ordering::Release);
        }
    }

    fn release_reads(&self, _: &Engaged) {}
}

/// Ends a deletion's job with `outcome`, retained as its result.
fn finish(execution: &Execution<'_>, outcome: DeletionOutcome) -> Result<(), String> {
    let settled = execution.settle_processing(
        &format!("category deletion {}", outcome.operation_id.as_deref().unwrap_or("-")),
        outcome.definite(),
        outcome.failure.as_deref(),
        || Some(format!("the category deletion ended {}", outcome.outcome)),
    );
    execution.retain(Arc::new(outcome));
    settled
}

/// Completes `outcome` from what the operation's settlement established
/// (`cleaned`) and why its round was closed, if it was (`closed`). The
/// capture's recorded physical outcome is never changed here: a
/// registration that did not decide is reported unregistered beside it, and
/// a refusal only once its directory is back and its records settled.
fn settled(outcome: &mut DeletionOutcome, cleaned: Cleaned, closed: Option<String>) {
    let Cleaned { registration, end, .. } = cleaned;
    let mut closed = closed;
    match registration {
        Settlement::Committed { .. } => outcome.outcome = "deleted",
        Settlement::Refused { reason, .. } => closed = Some(reason),
        Settlement::NotRequired | Settlement::Ineligible(_) => {}
        undecided => {
            if outcome.outcome != "uncertain" {
                outcome.outcome = "unregistered";
            }
            outcome.phase = Some(Phase::Registering);
            outcome.failure = Some(bounded(format!(
                "the registration did not establish a decision, so the operation's recovery registers it: {undecided:?}"
            )));
        }
    }
    let settled = matches!(end, End::Settled { .. } | End::AlreadySettled(_));
    if settled {
        outcome.phase = Some(Phase::Settled);
    } else if outcome.failure.is_none() {
        outcome.failure = Some(bounded(format!("the operation's cleanup is left to recovery: {end:?}")));
    }
    let Some(reason) = closed else {
        return;
    };
    if settled {
        // The deletion definitively did not commit, and nothing of it
        // remains: the row stands and the directory is back, or was never
        // there.
        let (code, why) = reason.split_once(": ").unwrap_or(("not_registered", reason.as_str()));
        let refusal = match code {
            "has_assets" => "has_assets",
            "in_use" => "in_use",
            "not_empty" => "not_empty",
            _ => "not_registered",
        };
        let detail = if refusal == "not_registered" {
            format!("the category's deletion was refused when it was registered; its directory was kept: {why}")
        } else {
            why.to_owned()
        };
        outcome.refused_with(refusal, detail);
    } else {
        outcome.outcome = "unregistered";
        outcome.detail = Some(bounded(format!(
            "the category's deletion did not commit; its directory awaits restoration by the operation's recovery: {reason}"
        )));
    }
}

impl Deleting {
    pub fn new(composition: Arc<Composition>, grant: String) -> Deleting {
        Deleting {
            composition,
            grant,
            deletion: None,
            scope: None,
            owner: None,
            operation_id: None,
            operation: None,
            request: None,
            outcomes: None,
            pending: None,
            outcome: None,
            unprepared: None,
            attempted: false,
            eligibility: Eligibility::Unobserved,
            vacating: None,
            claiming: false,
            closed: None,
            decoded: None,
        }
    }

    /// The first step, with the authorized specification, decoded within
    /// its claim ([`Continuation::specification_claim`]): validates it and
    /// waits for the settlement capacity of the operation, reserved at once.
    /// The claim is kept, the specification's text freed, until that
    /// capacity is held, so the decoded deletion is covered throughout.
    /// Nothing of the project is opened before that capacity is held.
    fn start(mut self: Box<Self>, execution: &Execution<'_>, specification: crate::jobs::Specification) -> Next {
        let deletion = match Deletion::parse(&specification.bytes, &self.grant) {
            Ok(deletion) => deletion,
            Err(error) => return Next::Done(Err(error)),
        };
        if specification.declared.paths < 1 {
            return Next::Done(Err("the specification declared no affected path".to_owned()));
        }
        let crate::jobs::Specification { reservation, bytes, .. } = specification;
        drop(bytes);
        self.decoded = reservation;
        if deletion.project.archived {
            let mut outcome = DeletionOutcome::new(deletion.category, "refused");
            outcome.refusal = Some("archived");
            outcome.detail = Some("mutations are withheld while the project is archived".to_owned());
            self.outcome = Some(outcome);
            return self.end(execution);
        }
        self.outcome = Some(DeletionOutcome::new(deletion.category, "refused"));
        self.deletion = Some(deletion);
        let mut needs = resumable::needs(1);
        needs.push((Resource::Structures, Need::new(0, STRUCTURE_BYTES)));
        Next::Await(
            self,
            Wait::Reserve {
                class: Class::Ordinary,
                needs,
            },
        )
    }

    /// The capacity is held: the project's scope is opened and the
    /// operation's identifier decided.
    fn reserved(mut self: Box<Self>, execution: &Execution<'_>, mut reservation: Reservation) -> Next {
        // The structure reserved with the capacity covers the decoded
        // deletion from here on.
        drop(self.decoded.take());
        let Some(deletion) = self.deletion.as_ref() else {
            return Next::Done(Err("the deletion was not validated".to_owned()));
        };
        match self.composition.project_scope(&deletion.project, WORKSPACE_BYTES) {
            Ok(scope) => self.scope = Some(Arc::new(scope)),
            Err(error) => return self.unbound(execution, None, error),
        }
        match reservation.split(Resource::DatabaseRequests, Need::count(1)) {
            Ok(request) => {
                self.request = Some(request);
                self.outcomes = Some(reservation);
                self.send(Pending::Identify)
            }
            Err(_) => Next::Done(Err("the reservation holds no database request unit".to_owned())),
        }
    }

    /// Ends the job `failed` because its project's storage could not be
    /// reached before anything was recorded or issued: a definite
    /// non-application.
    fn unbound(mut self: Box<Self>, execution: &Execution<'_>, reason: Option<FsErrorKind>, why: String) -> Next {
        let outcome = self.outcome();
        outcome.outcome = "failed";
        outcome.reason = reason;
        outcome.failure = Some(bounded(format!("the project's storage could not be reached; nothing was changed: {why}")));
        self.end(execution)
    }

    /// Hands `pending` to the session's write owner with the request unit.
    fn send(mut self: Box<Self>, pending: Pending) -> Next {
        let Some(reservation) = self.request.take() else {
            return Next::Done(Err("the deletion holds no database request unit".to_owned()));
        };
        let class = match pending {
            Pending::Identify | Pending::Bind => WriteClass::Ordinary,
            Pending::Operation(command) => command.class(),
            Pending::Complete => WriteClass::Settlement,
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
        Next::Done(finish(execution, outcome))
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
        outcome.failure = Some(bounded(format!(
            "the {command} could not be recorded, so the operation is left to recovery: {why}"
        )));
        self.end(execution)
    }

    /// The eligibility transition after the capture's recorded outcome did
    /// not commit (F9): the physical outcome is recorded and stays what it
    /// is; only the operation's eligibility, and so its registration, is
    /// unresolved, and recovery completes it from the records and the
    /// retained directory.
    fn incomplete(mut self: Box<Self>, execution: &Execution<'_>, why: String) -> Next {
        if let Some(operation) = self.operation.as_mut() {
            operation.halt();
        }
        let outcome = self.outcome();
        if outcome.directory.is_some() && !matches!(outcome.outcome, "uncertain" | "stopped" | "failed") {
            outcome.outcome = "unregistered";
        }
        outcome.phase = Some(Phase::Executing);
        outcome.failure = Some(bounded(format!(
            "the capture's outcome is recorded, but its eligibility transition was not, so the operation's recovery completes it: {why}"
        )));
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
        outcome.failure = Some(bounded(format!(
            "the capture's known outcome was handed back unrecorded ({settlement}), so the operation is left to recovery: {why}"
        )));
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
                        // pending without issuing it, and an uncertain
                        // eligibility transition may have committed:
                        // recovery reconciles either from the records.
                        format!("{} (its commit is uncertain)", fault.detail)
                    }
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => fault.detail,
                    WriteOutcome::NotAttempted(refusal) => format!("not attempted: {refusal:?}"),
                    WriteOutcome::Committed(_) => unreachable!("matched above"),
                };
                return match pending {
                    Pending::Identify => Next::Done(Err(bounded(format!(
                        "the operation's identifier could not be decided: {why}"
                    )))),
                    Pending::Bind => Next::Done(Err(bounded(format!("the deletion could not be bound: {why}")))),
                    Pending::Operation(Command::Prepare) => Next::Done(Err(bounded(format!(
                        "the operation could not be recorded: {why}"
                    )))),
                    Pending::Operation(Command::Unprepared) => self.failed_preparation(),
                    Pending::Operation(command) => self.unwritten(execution, command.name(), why),
                    Pending::Complete => self.incomplete(execution, why),
                };
            }
        };
        match pending {
            Pending::Identify => {
                let Some(id) = decision.take::<OperationId>() else {
                    return Next::Done(Err("the operation's identifier was not decided".to_owned()));
                };
                self.operation_id = Some(id);
                self.send(Pending::Bind)
            }
            Pending::Bind => match decision.take::<Bound>() {
                Some(Bound(Ok(token))) => self.bound(execution, token),
                Some(Bound(Err(refusal))) => {
                    refused(self.outcome(), &FsError::new(FsErrorKind::NotAdmitted, refusal));
                    self.end(execution)
                }
                None => Next::Done(Err("the binding decided nothing".to_owned())),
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
            Pending::Operation(Command::Admit(count)) => {
                let Some(admission) = decision.take::<Admission>() else {
                    return Next::Done(Err("the admission decided nothing".to_owned()));
                };
                self.admitted(count, admission)
            }
            Pending::Operation(Command::Record) => {
                if let Some(operation) = self.operation.as_mut() {
                    operation.recorded();
                }
                #[cfg(test)]
                if let Some(slug) = self.deletion.as_ref().map(|deletion| deletion.slug.clone()) {
                    tests::before_eligibility(&slug);
                }
                self.send(Pending::Complete)
            }
            Pending::Operation(Command::Finish) => {
                Next::Done(Err("a category deletion completes through its eligibility transition".to_owned()))
            }
            Pending::Complete => {
                let Some(completed) = decision.take::<Completed>() else {
                    return Next::Done(Err("the eligibility transition decided nothing".to_owned()));
                };
                match completed {
                    Completed::Registering(request) => {
                        self.outcome().phase = Some(Phase::Registering);
                        self.settle(Some(request), Settlement::NotRequired)
                    }
                    Completed::Closed => {
                        if self.closed.is_none() {
                            self.closed = Some(format!(
                                "not_empty: directory {} was no longer empty once captured, so it is restored",
                                self.deletion.as_ref().map_or("", |deletion| deletion.slug.as_str())
                            ));
                        }
                        self.settle(None, Settlement::Ineligible(Ineligible::Closed))
                    }
                    Completed::Unregistered(Phase::Cleanup) => {
                        self.outcome().phase = Some(Phase::Cleanup);
                        self.settle(None, Settlement::NotRequired)
                    }
                    Completed::Unregistered(phase) => {
                        let outcome = self.outcome();
                        outcome.phase = Some(phase);
                        if outcome.directory == Some("captured") && outcome.outcome != "uncertain" {
                            outcome.outcome = "unregistered";
                            outcome.detail = Some(
                                "the captured directory could not be inspected, so the operation's recovery decides its eligibility"
                                    .to_owned(),
                            );
                        }
                        self.end(execution)
                    }
                }
            }
        }
    }

    /// The deletion is bound: the project directory's contained marker must
    /// name the bound owner. The job then takes the operation's ownership
    /// before anything of it is recorded, and records its preparation with
    /// the versioned context.
    fn bound(mut self: Box<Self>, execution: &Execution<'_>, token: String) -> Next {
        let (Some(id), Some(deletion), Some(scope)) = (self.operation_id.clone(), self.deletion.as_ref(), self.scope.as_ref())
        else {
            return Next::Done(Err("the deletion is not identified".to_owned()));
        };
        match crate::recovery::job::project_marker(scope.root()) {
            Ok(Ok(marker)) if marker == token => {}
            Ok(Ok(_)) | Ok(Err(_)) => {
                let refusal = Refusal::Changed.reason("the project directory's ownership marker is not the bound owner's");
                refused(self.outcome(), &FsError::new(FsErrorKind::NotAdmitted, refusal));
                return self.end(execution);
            }
            Err(error) => {
                let error = crate::filesystem::workspace::classify("read the project directory's ownership marker", error);
                return self.unbound(execution, Some(error.kind), error.to_string());
            }
        }
        let generation = self.composition.generation().to_owned();
        // A fresh identifier is owned by nobody; a refusal means only that
        // the session is retiring.
        let authority = match execution.own(&generation, id.as_str()) {
            Ok(owned) => owned.into_authority(),
            Err(refused) => {
                return Next::Done(Err(format!("the operation could not be owned: {refused:?}")));
            }
        };
        let context = deletion.context(&token);
        let spec = OperationSpec {
            id: id.clone(),
            label: LABEL.to_owned(),
            registration_context: Some(context.clone()),
        };
        let items = vec![ItemSpec {
            effect: crate::persistence::records::Effect::Capture,
            path: deletion.slug.clone(),
            source_path: None,
            registration_context: Some(context),
        }];
        match Operation::new(Arc::clone(scope), generation, spec, items, WORKSPACE_BYTES, authority) {
            Ok(operation) => self.operation = Some(operation),
            Err(error) => return Next::Done(Err(error.to_string())),
        }
        self.owner = Some(token);
        self.outcome().operation_id = Some(id.as_str().to_owned());
        self.send(Pending::Operation(Command::Prepare))
    }

    /// The capture's admission committed: refused, nothing more is recorded
    /// but its eligibility; admitted, the capture waits for the live write
    /// claim of the directory it vacates ([`Vacating`]) before it is issued.
    /// The admission made the capture pending, so a reader granted after it
    /// finds the durable obligation and waits for its settlement; a reader
    /// granted before it holds its read until it releases it, and the capture
    /// waits for that, holding its operation's ownership and its reservation,
    /// neither of which a reader waits for, and no worker.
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
                let (Some(scope), Some(deletion)) = (self.scope.as_ref(), self.deletion.as_ref()) else {
                    return Next::Done(Err("the deletion has no scope".to_owned()));
                };
                let vacating = Arc::new(Vacating {
                    scope: Arc::clone(scope),
                    path: deletion.slug.clone(),
                    held: AtomicBool::new(false),
                });
                let footprint: Arc<dyn Footprint> = vacating.clone();
                self.vacating = Some(vacating);
                self.claiming = true;
                Next::Await(self, Wait::Claim { index: 0, footprint: Some(footprint) })
            }
        }
    }

    /// Issues the admitted capture once its claim is held (`claim`), in this
    /// step, or withholds it where the claim was not granted.
    fn capture(mut self: Box<Self>, execution: &Execution<'_>, claim: Result<(), IssueRefused>) -> Next {
        self.claiming = false;
        let (Some(operation), Some(deletion)) = (self.operation.as_mut(), self.deletion.as_ref()) else {
            return Next::Done(Err("no operation is executing".to_owned()));
        };
        let slug = deletion.slug.clone();
        let stop = || {
            if execution.stop_requested() {
                Flow::Stop
            } else {
                Flow::Continue
            }
        };
        let issued = match claim {
            Err(refused) => Some(Err(refused)),
            Ok(()) => operation.issue_scope().map(|scope| execution.issue(scope)),
        };
        // Refused (the claim was not granted, the session is retiring, or
        // the recording authority is permanently invalid): the admitted
        // capture is never issued, and its item is recorded as not applied
        // where the authority allows.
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
                self.eligibility = captured.eligibility;
                if captured.eligibility == Eligibility::NotEmpty {
                    self.closed = captured.detail.as_ref().map(|detail| format!("not_empty: {detail}"));
                }
                captured.apply(self.outcome());
                self.send(Pending::Operation(Command::Record))
            }
            // Admitted but never issued: it stays pending for recovery to
            // reconcile.
            Err(error) => {
                let outcome = self.outcome();
                outcome.outcome = "failed";
                outcome.failure = Some(bounded(error.to_string()));
                self.end(execution)
            }
        }
    }

    /// Hands the operation, still owned by the job, to the category
    /// settlement shared with recovery ([`Settling`]): `round` registered
    /// through the write owner where its eligibility issued one, then the
    /// shared resumable cleanup, whose result completes the deletion's
    /// outcome ([`settled`]).
    fn settle(mut self: Box<Self>, round: Option<RegistrationRequest>, settlement: Settlement) -> Next {
        let (Some(operation), Some(scope), Some(id), Some(request), Some(outcomes)) = (
            self.operation.take(),
            self.scope.clone(),
            self.operation_id.clone(),
            self.request.take(),
            self.outcomes.take(),
        ) else {
            return Next::Done(Err("the deletion holds no operation to settle".to_owned()));
        };
        let authority = operation.close();
        let outcome = self
            .outcome
            .take()
            .unwrap_or_else(|| DeletionOutcome::new(0, "failed"));
        let closed = self.closed.take();
        let report: Report = Box::new(move |execution, cleaned| {
            let mut outcome = outcome;
            settled(&mut outcome, cleaned, closed);
            finish(execution, outcome)
        });
        let dispositions: Disposals = Arc::new(disposition);
        Box::new(Settling::live(
            id,
            authority,
            scope,
            dispositions,
            (request, outcomes),
            (round, settlement),
            report,
        ))
        .begin()
    }

    /// The preparation's directory was not created: the job fails, with the
    /// record settled or left to recovery.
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
struct Captured {
    directory: Option<&'static str>,
    outcome: Option<&'static str>,
    reason: Option<FsErrorKind>,
    detail: Option<String>,
    refusal: Option<FsError>,
    eligibility: Eligibility,
}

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

/// Classifies the deletion's capture and inspects a captured directory in
/// its retention slot (L2-D1): a captured directory no longer empty is
/// never eligible.
fn captured(checked: &Checked<'_>, slug: &str) -> Captured {
    let mut captured = Captured {
        directory: None,
        outcome: None,
        reason: None,
        detail: None,
        refusal: None,
        eligibility: Eligibility::Unobserved,
    };
    match checked {
        Checked::Absent { error, .. } => {
            captured.directory = Some("absent");
            captured.detail = Some(bounded(error.to_string()));
            captured.eligibility = Eligibility::Absent;
        }
        Checked::Capture(Capture::Captured(retained)) => {
            captured.directory = Some("captured");
            #[cfg(test)]
            tests::once_captured(slug, &retained.location());
            match retained.holds_nothing() {
                Ok(true) => captured.eligibility = Eligibility::Empty,
                Ok(false) => {
                    captured.eligibility = Eligibility::NotEmpty;
                    captured.detail = Some(format!(
                        "directory {slug} was no longer empty once captured, so it is restored"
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
        KIND.operation
    }

    /// The incoming specification and everything its decoding and
    /// validation hold at once ([`Deletion::parse`]): decoded from the spans
    /// of its text with no tree of the whole document, the scope pruned to
    /// the members a project is read from, as an Archive specification's is
    /// (`specification::archive_claim`, whose per-byte and fixed bounds
    /// cover this narrower shape).
    fn specification_claim(&self, declared: crate::jobs::Declared) -> u64 {
        crate::specification::archive_claim(declared.bytes)
    }

    fn identity(&self) -> Identity {
        // The operation is named only once the job owns it: the write owner
        // attempts a write for an operation only under its owner.
        let owned = self.operation.is_some();
        let operation = self.operation_id.as_ref().filter(|_| owned);
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: operation.map(|operation| operation.as_str().into()),
            phase: match self.pending {
                Some(Pending::Identify) => "identify",
                Some(Pending::Bind) => "bind",
                Some(Pending::Operation(command)) => command.name(),
                Some(Pending::Complete) => "eligibility",
                None if self.claiming => "claim",
                None => "between",
            },
            item: self.operation.as_ref().map(|operation| operation.next() as u64),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Authorized(specification) => self.start(execution, specification),
            Completion::Started | Completion::Resumed | Completion::Joined => {
                Next::Done(Err("a category deletion is admitted only gated".to_owned()))
            }
            Completion::Reserved(reservation) => self.reserved(execution, reservation),
            Completion::Unreservable(exhausted) => Next::Done(Err(format!(
                "the deletion's settlement capacity can never be reserved: {exhausted}"
            ))),
            // The capture's claim: granted, it is issued; otherwise it is
            // withheld, its protection staying with its pending item.
            Completion::Claimed if self.claiming => self.capture(execution, Ok(())),
            Completion::Retired if self.claiming => self.capture(execution, Err(IssueRefused::Retiring)),
            Completion::Stopped | Completion::Unauthorized if self.claiming => {
                self.capture(execution, Err(IssueRefused::NotOwned))
            }
            Completion::Unauthorized | Completion::Claimed | Completion::Settled | Completion::Unowned | Completion::Authenticated(_) => {
                Next::Done(Err("a category deletion waits for no other claim or settlement".to_owned()))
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
            Pending::Bind => {
                let deletion = self.deletion.as_ref().ok_or_else(not_pending)?;
                bind(w, deletion).map(Decision::new)
            }
            Pending::Operation(command) => {
                let (Some(operation), Some(deletion), Some(owner)) =
                    (self.operation.as_ref(), self.deletion.as_ref(), self.owner.as_deref())
                else {
                    return Err(not_pending());
                };
                let eligible = |w: &Write<'_>| eligibility(w, deletion, owner, operation.id());
                let precondition: Option<durable::Precondition<'_>> =
                    matches!(command, Command::Admit(_)).then_some(&eligible);
                operation.write(command, precondition, w)
            }
            Pending::Complete => {
                let id = self.operation_id.as_ref().ok_or_else(not_pending)?;
                w.complete_category(id, self.eligibility).map(Decision::new)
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
        FsErrorKind::NotAdmitted => Refusal::decided(&error.to_string()).or_else(|| {
            let text = error.to_string();
            Refusal::ALL.into_iter().find(|refusal| text.contains(&format!("{}: ", refusal.code())))
        }),
        _ => None,
    };
    outcome.refusal = match (error.kind, refusal) {
        (FsErrorKind::NotAdmitted, Some(Refusal::CategoryMissing)) => Some("category_missing"),
        (FsErrorKind::NotAdmitted, Some(Refusal::HasAssets)) => Some("has_assets"),
        (FsErrorKind::NotAdmitted, Some(Refusal::Changed)) => Some("changed"),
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
    use crate::archive::tests::{gated_engine, waiting_token};
    use crate::filesystem::workspace::tests::Scratch;
    use crate::jobs::{Declared, Engine, JobState, Snapshot, Work};
    use crate::persistence::category::{Completion as Completed, identify};
    use crate::persistence::records::{Effect, ItemState, OperationId};
    use crate::persistence::registration::CLOSED_PERMIT;
    use crate::persistence::tests::{GENERATION, application_database};
    use crate::recovery::Condition;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const WAIT: Duration = Duration::from_secs(20);
    const EFFECTS_SQL: &str = include_str!("../schema/effects.sql");
    /// The ownership token project 7's directory is bound with.
    pub(crate) const OWNER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// Where the database goes when the scratch directory (TMPDIR) is on
    /// network storage, as for `recovery::tests`: SQLite stays local.
    const LOCAL_DIR: &str = "CREATORCRATE_TEST_LOCAL_DIR";

    type Hook = Box<dyn FnOnce() + Send>;

    /// What a live deletion of a directory runs once its capture is
    /// recorded and before its eligibility transition: a test's way to act
    /// at that boundary, keyed by the directory, which each test names
    /// uniquely.
    static HOOKS: Mutex<Vec<(String, Hook)>> = Mutex::new(Vec::new());

    pub(crate) fn before_eligibility(slug: &str) {
        let hook = {
            let mut hooks = HOOKS.lock().unwrap();
            hooks.iter().position(|(s, _)| s == slug).map(|index| hooks.remove(index).1)
        };
        if let Some(hook) = hook {
            hook();
        }
    }

    pub(crate) fn at_eligibility(slug: &str, hook: impl FnOnce() + Send + 'static) {
        HOOKS.lock().unwrap().push((slug.to_owned(), Box::new(hook)));
    }

    type Located = Box<dyn FnOnce(&Path) + Send>;

    /// What a live deletion of a directory runs once it is captured into its
    /// retention slot and before that is inspected, with the retained
    /// directory's location: a test's way to have something reach the
    /// directory after its lookup.
    static CAPTURED: Mutex<Vec<(String, Located)>> = Mutex::new(Vec::new());

    pub(crate) fn once_captured(slug: &str, location: &Path) {
        let hook = {
            let mut hooks = CAPTURED.lock().unwrap();
            hooks.iter().position(|(s, _)| s == slug).map(|index| hooks.remove(index).1)
        };
        if let Some(hook) = hook {
            hook(location);
        }
    }

    fn on_capture(slug: &str, hook: impl FnOnce(&Path) + Send + 'static) {
        CAPTURED.lock().unwrap().push((slug.to_owned(), Box::new(hook)));
    }

    /// Project 7 (`7-p`, bound to [`OWNER`] by its ownership row and its
    /// directory's marker) beneath a projects root, a separate native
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
            std::fs::write(projects.join("7-p/.creatorcrate-owner"), format!("creatorcrate-owner/1 {OWNER}\n")).unwrap();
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
            bind_project(&database);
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

        /// A category row of project 7 at position `id`, with its directory
        /// if `dir`.
        fn category(&self, id: i64, slug: &str, dir: bool) {
            connection(&self.database())
                .execute(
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

        fn asset(&self, id: i64, category: i64) {
            connection(&self.database())
                .execute(
                    "INSERT INTO assets (id, project_id, relative_path, filename, category_id, is_present)
                     VALUES (?1, 7, ?2, 'gone.png', ?3, 0)",
                    rusqlite::params![id, format!("gone-{id}.png"), category],
                )
                .unwrap();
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
            let pending = store.pending(Some(7), "projects").unwrap().len();
            store.close().unwrap();
            pending
        }

        fn scope(&self) -> durable::Scope {
            self.composition.project_scope(&project(), WORKSPACE_BYTES).unwrap()
        }

        fn pass(&self, store: &mut Store, scope: &durable::Scope) -> Vec<crate::recovery::Report> {
            crate::recovery::recover(store, scope, WORKSPACE_BYTES, &disposition, &mut || Flow::Continue, &crate::jobs::Unsupervised)
                .unwrap()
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

    /// Project 7's row with directory `7-p`, and its directory ownership
    /// bound to [`OWNER`], as the application records them.
    pub(crate) fn bind_project(database: &Path) {
        let conn = connection(database);
        conn.execute(
            "INSERT OR IGNORE INTO projects (id, title, slug, status, project_type, project_dir) VALUES (7, 'p', '7-p', 'tbd', 'images', '7-p')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO project_directory_ownership (project_id, token, state) VALUES (7, ?1, 'bound')",
            [OWNER],
        )
        .unwrap();
    }

    fn project() -> Project {
        Project {
            id: 7,
            directory: "7-p".to_owned(),
            archived: false,
        }
    }

    /// The application's connection, for the test's own catalogue rows.
    pub(crate) fn connection(database: &Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(database).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        conn
    }

    /// An engine for gated deletions with the session's write owner.
    pub(crate) fn engine_with_writer(database: &Path) -> Arc<Engine> {
        let engine = gated_engine();
        engine.start_writer(database, GENERATION).unwrap();
        engine
    }

    /// Submits the deletion of category `category` of project 7 (`7-p`)
    /// under its own grant and authorizes its specification at its gate.
    pub(crate) fn submit_deletion(
        composition: &Arc<Composition>,
        engine: &Engine,
        submission: u64,
        category: i64,
        slug: &str,
    ) -> u64 {
        let grant = grant(7, category);
        let work = Work::Continuation(Box::new(Deleting::new(Arc::clone(composition), grant.clone())));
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

    fn operation(store: &Store, id: &str) -> OperationRecord {
        store.operation(&OperationId::parse(id).unwrap()).unwrap().unwrap()
    }

    /// The order of project 7's categories: `(id, display_order)`.
    fn order(database: &Path) -> Vec<(i64, i64)> {
        let conn = connection(database);
        let mut statement = conn
            .prepare("SELECT id, display_order FROM project_asset_categories WHERE project_id = 7 ORDER BY display_order, id")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    }

    /// An empty category is deleted end to end natively: captured under its
    /// admission, inspected empty, registered by the write owner with its
    /// preference reset and its order compacted, its retained directory
    /// disposed of empty-only and the operation settled, with no Node.js
    /// registration. Nothing is left reserved, owned or pending.
    #[test]
    fn an_empty_category_is_deleted_natively_with_its_preference_and_order() {
        let fx = Fixture::new();
        fx.category(40, "wm-empty", true);
        fx.category(41, "kept-a", true);
        fx.category(42, "kept-b", true);
        fx.category(39, "kept-c", true);
        let conn = connection(&fx.database());
        conn.execute(
            "INSERT INTO project_asset_browser_preferences (project_id, default_category_mode, default_category_id) VALUES (7, 'category', 40)",
            [],
        )
        .unwrap();
        let engine = engine_with_writer(&fx.database());
        let id = submit_deletion(&fx.composition, &engine, 1, 40, "wm-empty");
        let done = terminal(&engine, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        let outcome = deletion(&done);
        assert_eq!(
            (outcome["outcome"].as_str(), outcome["directory"].as_str(), outcome["phase"].as_str()),
            (Some("deleted"), Some("captured"), Some("settled")),
            "{outcome}"
        );
        assert!(!fx.category_exists(40) && !fx.path("wm-empty").exists());
        let preference: (String, Option<i64>) = conn
            .query_row(
                "SELECT default_category_mode, default_category_id FROM project_asset_browser_preferences WHERE project_id = 7",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(preference, ("inherit".to_owned(), None));
        assert_eq!(order(&fx.database()), [(39, 0), (41, 1), (42, 2)]);
        let reply: String = conn
            .query_row("SELECT reply FROM native_registration_receipts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(reply, r#"{"deleted":1}"#);
        assert_eq!(operations(&fx.database()), [("settled".to_owned(), Some("resolved".to_owned()))]);
        assert_eq!(fx.pending(), 0);
        assert!(fx.native().is_empty(), "{:?}", fx.native());
        let stats = engine.writer_stats().unwrap();
        // The cleanup is writer-owned too: the planning and recording of the
        // empty-only disposal, then the protection, directory and settlement
        // steps of the shared cleanup, none on a connection of its own.
        assert_eq!(
            stats.committed, 12,
            "identify, bind, prepare, begin, admit, record, eligibility, register and the cleanup's four"
        );
        assert!(engine.join().settled());
        assert!(engine.owned_operations(GENERATION).is_empty());
        assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());
        assert_eq!(engine.resources().in_use(Resource::Structures), Need::default());
        assert_eq!(engine.resources().in_use(Resource::DatabaseRequests), Need::default());
    }

    /// F7: what a deletion reserves needs no allowance of its own. Its
    /// structure, the shared cleanup's successors included, stays within
    /// what the engine already sizes its structure capacity by for one
    /// generated execution of a single path; its specification claim is the
    /// Archive decoding claim of its size, which grows with it; and a
    /// specification decodes from its spans without a tree of the document.
    #[test]
    fn the_deletion_fits_the_existing_structure_and_specification_capacity() {
        let maximal = crate::generated::resumable::maximal_structure_bytes(1, 1 << 10);
        assert!(STRUCTURE_BYTES <= maximal, "{STRUCTURE_BYTES} > {maximal}");
        let fx = Fixture::new();
        let deleting = Deleting::new(Arc::clone(&fx.composition), grant(7, 40));
        let claim = |bytes| deleting.specification_claim(Declared { bytes, paths: 1 });
        assert!(claim(64) <= claim(65) && claim(1 << 16) > (1 << 16) * crate::specification::ARCHIVE_DECODING_PER_BYTE);
        let spec = json!({
            "scope": { "project_id": 7, "directory": "7-p", "archived": false, "ignored": [[1, 2], {"a": "b"}] },
            "category": { "id": 40, "slug": "wm" },
        })
        .to_string();
        let deletion = Deletion::parse(spec.as_bytes(), &grant(7, 40)).unwrap();
        assert_eq!((deletion.project.id, deletion.category, deletion.slug.as_str()), (7, 40, "wm"));
        for refused in [
            r#"{"scope":{"project_id":7,"directory":"7-p","archived":false},"category":{"id":[40],"slug":"wm"}}"#,
            r#"{"scope":{"project_id":7,"directory":"7-p","archived":false},"category":{"id":40,"slug":"a/b"}}"#,
            r#"{"scope":{"project_id":7,"directory":"7-p","archived":false},"category":{"id":41,"slug":"wm"}}"#,
            r#"{"scope":"#,
        ] {
            assert!(Deletion::parse(refused.as_bytes(), &grant(7, 40)).is_err(), "{refused}");
        }
    }

    /// F5a, F1 through the write owner: a live deletion whose eligibility
    /// transition, or whose registration, commits with its confirmation lost
    /// is attempted again by the write owner and recognized from exactly the
    /// state it committed, never refused or left uncertain, and the capture
    /// is issued once: the deletion completes.
    #[test]
    fn lost_confirmations_of_the_live_eligibility_and_registration_are_replayed() {
        let fx = Fixture::new();
        fx.category(40, "l-complete", true);
        fx.category(41, "l-register", true);
        // Identify, bind, prepare, begin, admit and record precede the
        // eligibility transition, which precedes the registration.
        for (submission, category, slug, before) in [(1, 40, "l-complete", 6), (2, 41, "l-register", 7)] {
            let engine = gated_engine();
            let mut store = Store::open_expecting(&fx.database(), GENERATION).unwrap();
            let mut pattern = vec![false; before];
            pattern.push(true);
            store.lose_confirmations(&pattern);
            engine.start_writer_with(store).unwrap();
            let id = submit_deletion(&fx.composition, &engine, submission, category, slug);
            let outcome = deletion(&terminal(&engine, id));
            assert_eq!(outcome["outcome"], "deleted", "{outcome}");
            assert!(engine.join().settled());
        }
        assert!(!fx.category_exists(40) && !fx.category_exists(41));
        assert_eq!(fx.pending(), 0);
        assert!(fx.native().is_empty(), "{:?}", fx.native());
    }

    /// The refusals move nothing and delete no row: a directory holding
    /// anything, a file or a link in the directory's place, a category
    /// still referenced by an asset, or one already deleted. Each settles
    /// with nothing pending or retained.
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
        fx.asset(900, 43);
        std::fs::create_dir(fx.path("orphan")).unwrap();
        let engine = engine_with_writer(&fx.database());
        let cases = [
            (40, "full", Some("not_empty")),
            (41, "file", Some("wrong_type")),
            (42, "linked", Some("link")),
            (43, "used", Some("has_assets")),
            (45, "orphan", Some("category_missing")),
        ];
        let cases = cases.into_iter().filter(|(_, slug, ..)| linked || *slug != "linked");
        for (submission, (category, slug, refusal)) in (1..).zip(cases) {
            let id = submit_deletion(&fx.composition, &engine, submission, category, slug);
            let done = terminal(&engine, id);
            assert_eq!(done.state, JobState::Succeeded, "{slug}: {done:?}");
            let outcome = deletion(&done);
            assert_eq!(outcome["outcome"], "refused", "{slug}: {outcome}");
            assert_eq!(outcome["refusal"].as_str(), refusal, "{slug}: {outcome}");
        }
        assert_eq!(std::fs::read(fx.path("full/page.png")).unwrap(), b"page");
        assert!(fx.path("file").is_file());
        assert!(!linked || std::fs::symlink_metadata(fx.path("linked")).unwrap().file_type().is_symlink());
        assert!(fx.path("used").is_dir() && fx.path("orphan").is_dir());
        for category in [40, 41, 42, 43] {
            assert!(fx.category_exists(category));
        }
        assert_eq!(fx.pending(), 0);
        assert!(fx.native().is_empty(), "{:?}", fx.native());
        assert!(engine.join().settled());
    }

    /// Records an outgoing processing writer's evidence of project
    /// `project` naming `paths` (artifact, source, destination).
    pub(crate) fn recovery_evidence(database: &Path, id: &str, project: i64, paths: (&str, Option<&str>, Option<&str>), lifecycle: &str) {
        let conn = connection(database);
        conn.execute(
            "INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, checkpoint, checkpoint_at, created_at, updated_at)
             VALUES (?1, ?2, 'convert', 'r', 'public-create', '2026', '2026', '2026')",
            rusqlite::params![id, project],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO processing_recovery_evidence (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason, artifact_path,
                 source_path, destination_path, lifecycle, created_at, updated_at) VALUES (?1, ?2, ?1, 'originals-copy', 'pending', ?3, ?4, ?5, ?6, '2026', '2026')",
            rusqlite::params![id, project, paths.0, paths.1, paths.2, lifecycle],
        )
        .unwrap();
    }

    /// The paths `watch` was told of.
    pub(crate) fn told(watch: &crate::persistence::holds::Watch) -> Vec<String> {
        let mut paths = Vec::new();
        assert!(watch.visit(|path| {
            paths.push(path.to_owned());
            true
        }));
        paths
    }

    /// Evidence of an outgoing processing writer that is not dispensable
    /// refuses the deletion of the directory it names, or anything beneath
    /// it, in any of its three paths and in any case (WP3-R1-F3 (1): an
    /// original on its way into `originals`), recording and moving nothing.
    /// A name beside it, another project's evidence and dispensable evidence
    /// refuse nothing.
    #[test]
    fn active_recovery_evidence_refuses_the_deletion_of_the_directory_it_names() {
        let fx = Fixture::new();
        fx.category(40, "originals", true);
        let engine = engine_with_writer(&fx.database());
        let conn = connection(&fx.database());
        for (submission, (paths, lifecycle)) in (1..).zip([
            (("originals/a.png", Some("a.png"), Some("originals/a.png")), "recovery-critical"),
            ((".private/1", Some("Originals/deep/a.png"), None), "recovery-critical"),
            ((".private/1", Some("a.png"), Some("ORIGINALS/A.PNG")), "intent"),
            (("OriginalS", None, None), "intent"),
        ]) {
            recovery_evidence(&fx.database(), "e", 7, paths, lifecycle);
            let watch = fx.composition.store().unwrap().watch_holds(7, "projects", 4096).unwrap();
            let outcome = deletion(&terminal(&engine, submit_deletion(&fx.composition, &engine, submission, 40, "originals")));
            assert_eq!((outcome["outcome"].as_str(), outcome["refusal"].as_str()), (Some("refused"), Some("in_use")), "{paths:?}: {outcome}");
            assert!(outcome["detail"].as_str().unwrap().contains("recovery evidence"), "{outcome}");
            assert!(fx.path("originals").is_dir() && fx.category_exists(40), "{paths:?}");
            assert_eq!((fx.pending(), told(&watch).len()), (0, 0), "{paths:?}: nothing was ever held");
            conn.execute_batch("DELETE FROM processing_recovery_evidence; DELETE FROM processing_recovery_mutation_groups").unwrap();
        }
        recovery_evidence(&fx.database(), "dispensable", 7, ("originals/a.png", Some("a.png"), Some("originals/a.png")), "dispensable");
        recovery_evidence(&fx.database(), "beside", 7, ("originals-2/a.png", Some("wip/originals/a.png"), Some("a.png")), "recovery-critical");
        recovery_evidence(&fx.database(), "elsewhere", 8, ("originals/a.png", None, None), "recovery-critical");
        let outcome = deletion(&terminal(&engine, submit_deletion(&fx.composition, &engine, 9, 40, "originals")));
        assert_eq!(outcome["outcome"], "deleted", "{outcome}");
        assert!(!fx.path("originals").exists() && !fx.category_exists(40));
        assert!(fx.native().is_empty(), "{:?}", fx.native());
        assert!(engine.join().settled());
    }

    /// A deletion refused at its registration holds its directory from the
    /// admission, of which a scan under way is told, until it is settled: a
    /// scan beginning in between reads the protection. Afterwards nothing is
    /// held, neither in the records nor for a scan that begins then. The same
    /// holds for a directory that was absent.
    #[test]
    fn a_refused_round_tells_a_scan_under_way_and_leaves_nothing_held() {
        for present in [true, false] {
            let fx = Fixture::new();
            let slug = if present { "held-back" } else { "held-absent" };
            fx.category(40, slug, present);
            let engine = engine_with_writer(&fx.database());
            let store = fx.composition.store().unwrap();
            let before = store.watch_holds(7, "projects", 4096).unwrap();
            let during = Arc::new(Mutex::new(None));
            let (database, seen) = (fx.database(), Arc::clone(&during));
            at_eligibility(slug, move || {
                let store = Store::open_expecting(&database, GENERATION).unwrap();
                *seen.lock().unwrap() = Some((store.watch_holds(7, "projects", 4096).unwrap(), store.pending(Some(7), "projects").unwrap().len()));
                connection(&database)
                    .execute("INSERT INTO assets (id, project_id, relative_path, filename, category_id) VALUES (902, 7, 'late.png', 'late.png', 40)", [])
                    .unwrap();
            });
            let outcome = deletion(&terminal(&engine, submit_deletion(&fx.composition, &engine, 1, 40, slug)));
            assert_eq!((outcome["outcome"].as_str(), outcome["refusal"].as_str()), (Some("refused"), Some("has_assets")), "{outcome}");
            assert!(told(&before).iter().all(|path| path == slug) && !told(&before).is_empty(), "the admission was told");
            let (watch, pending) = during.lock().unwrap().take().unwrap();
            assert_eq!(pending, 1, "a scan beginning at the round reads the protection");
            assert!(told(&watch).iter().all(|path| path == slug), "{:?}", told(&watch));
            let after = store.watch_holds(7, "projects", 4096).unwrap();
            assert_eq!((fx.pending(), told(&after).len(), fx.path(slug).is_dir()), (0, 0, present));
            assert!(engine.join().settled());
            assert!(told(&after).is_empty(), "nothing comes to be held afterwards");
            store.close().unwrap();
        }
    }

    /// The restoration of a refused round's directory renews a protection its
    /// records no longer hold, and a scan under way is told of it before the
    /// directory is back. Settled, nothing stays held.
    #[test]
    fn a_restoration_that_renews_a_released_protection_is_told_to_a_scan_under_way() {
        let fx = Fixture::new();
        fx.category(40, "renewed-wm", true);
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let id = interrupted_capture(&mut store, &scope, versioned(40, "renewed-wm"), "renewed-wm", true);
        assert_eq!(store.write(|w| w.complete_category(&id, Eligibility::NotEmpty)).unwrap(), Completed::Closed);
        connection(&fx.database()).execute("UPDATE native_operation_items SET pending = 0", []).unwrap();
        assert_eq!(fx.pending(), 0);
        let watch = store.watch_holds(7, "projects", 4096).unwrap();
        let engine = engine_with_writer(&fx.database());
        let delivered = settle_recovered(&engine, scope, &id, None, None);
        assert!(delivered.end.starts_with("Settled"), "{delivered:?}");
        assert!(!told(&watch).is_empty() && told(&watch).iter().all(|path| path == "renewed-wm"), "{:?}", told(&watch));
        let after = store.watch_holds(7, "projects", 4096).unwrap();
        assert!(fx.path("renewed-wm/late.png").is_file() && fx.category_exists(40));
        assert!(engine.join().settled());
        assert_eq!((fx.pending(), told(&after).len()), (0, 0));
        store.close().unwrap();
    }

    /// A deletion that cannot reach its project's directory, or read its
    /// marker, is a definite failure with nothing recorded.
    #[test]
    fn unreachable_project_storage_is_a_definite_failure() {
        let fx = Fixture::new();
        fx.category(40, "out-of-reach", true);
        let engine = engine_with_writer(&fx.database());
        let root = fx.scratch.path.join("projects");
        std::fs::rename(root.join("7-p"), root.join("away")).unwrap();
        let outcome = deletion(&terminal(&engine, submit_deletion(&fx.composition, &engine, 1, 40, "out-of-reach")));
        std::fs::rename(root.join("away"), root.join("7-p")).unwrap();
        assert_eq!((outcome["outcome"].as_str(), &outcome["operation_id"]), (Some("failed"), &Value::Null), "{outcome}");
        assert!(outcome["failure"].as_str().unwrap().contains("nothing was changed"), "{outcome}");
        assert!(fx.category_exists(40) && operations(&fx.database()).is_empty());
        assert!(engine.join().settled());
    }

    /// An absent directory is settled through the deletion's own round,
    /// records only: nothing is captured or created, the path and the
    /// category stay protected from the absence observation until the
    /// receipt commits (a creation beneath it is refused at its admission),
    /// and the row is then deleted with the protection released. A refused
    /// round of an absent directory keeps the row and creates nothing.
    #[test]
    fn an_absent_directory_is_deleted_under_continuous_protection() {
        let fx = Fixture::new();
        fx.category(44, "absent-one", false);
        fx.category(46, "absent-kept", false);
        let engine = engine_with_writer(&fx.database());
        let database = fx.database();
        let scope = Arc::new(fx.scope());
        let held = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&held);
        at_eligibility("absent-one", move || {
            let mut store = Store::open_expecting(&database, GENERATION).unwrap();
            let other = OperationId::parse(&"e".repeat(32)).unwrap();
            let conflict = store.write(|w| durable::restoration_conflict(w, &scope, &other, "absent-one/out.png")).unwrap();
            let protected = store.write(|w| w.pending_category_deletion(7, 44)).unwrap();
            *seen.lock().unwrap() = Some((conflict.is_some(), protected));
            store.close().unwrap();
        });
        let id = submit_deletion(&fx.composition, &engine, 1, 44, "absent-one");
        let outcome = deletion(&terminal(&engine, id));
        assert_eq!(*held.lock().unwrap(), Some((true, true)), "protected while unregistered");
        assert_eq!((outcome["outcome"].as_str(), outcome["directory"].as_str()), (Some("deleted"), Some("absent")));
        assert!(!fx.category_exists(44) && !fx.path("absent-one").exists());

        let database = fx.database();
        at_eligibility("absent-kept", move || {
            connection(&database)
                .execute(
                    "INSERT INTO assets (id, project_id, relative_path, filename, category_id, is_present)
                     VALUES (901, 7, 'late.png', 'late.png', 46, 0)",
                    [],
                )
                .unwrap();
        });
        let id = submit_deletion(&fx.composition, &engine, 2, 46, "absent-kept");
        let outcome = deletion(&terminal(&engine, id));
        assert_eq!((outcome["outcome"].as_str(), outcome["refusal"].as_str()), (Some("refused"), Some("has_assets")), "{outcome}");
        assert!(fx.category_exists(46) && !fx.path("absent-kept").exists(), "nothing is restored or created");
        assert_eq!(fx.pending(), 0);
        assert!(fx.native().is_empty(), "{:?}", fx.native());
        assert!(engine.join().settled());
    }

    /// A definitive business refusal (an asset came to reference the
    /// category after the admission) rolls the rows back and closes the
    /// round in the registration's own transaction, before the original
    /// directory is restored: the row stays, nothing stays protected or
    /// retained, no notice is left, and the closed round can never be
    /// requested, retried, settled or committed again.
    #[test]
    fn a_business_refusal_closes_the_round_and_restores_the_directory() {
        let fx = Fixture::new();
        fx.category(40, "refused-wm", true);
        let engine = engine_with_writer(&fx.database());
        let database = fx.database();
        at_eligibility("refused-wm", move || {
            connection(&database)
                .execute(
                    "INSERT INTO assets (id, project_id, relative_path, filename, category_id, is_present)
                     VALUES (902, 7, 'late.png', 'late.png', 40, 1)",
                    [],
                )
                .unwrap();
        });
        let id = submit_deletion(&fx.composition, &engine, 1, 40, "refused-wm");
        let outcome = deletion(&terminal(&engine, id));
        assert_eq!(
            (outcome["outcome"].as_str(), outcome["refusal"].as_str(), outcome["directory"].as_str()),
            (Some("refused"), Some("has_assets"), Some("captured")),
            "{outcome}"
        );
        assert!(fx.path("refused-wm").is_dir() && fx.category_exists(40), "the row and the directory stand");
        assert_eq!(fx.pending(), 0);
        assert!(fx.native().is_empty(), "{:?}", fx.native());
        let mut store = fx.composition.store().unwrap();
        let record = operation(&store, outcome["operation_id"].as_str().unwrap());
        assert_eq!((record.phase, record.outcome.as_deref()), (Phase::Settled, Some("resolved")));
        assert_eq!(record.permit_token.as_deref(), Some(CLOSED_PERMIT));
        let items = store.items(&record.id).unwrap();
        assert!(!crate::recovery::acknowledgeable(&record, &items), "no notice for a restored deletion");
        let op = record.id.clone();
        assert!(store.committed_rounds(&op).unwrap().is_empty(), "no receipt");
        assert!(store.write(|w| w.retry_registration(&op)).is_err());
        assert!(store.write(|w| w.issue_registration(&op)).is_err());
        assert!(store.settle_registration(&op, 1, Phase::Cleanup, false).is_err());
        assert!(store.write(|w| w.close_registration(&op, 1)).is_err());
        store.close().unwrap();
        assert!(engine.join().settled());
    }

    /// The category's identity, not its directory's path: an admitted,
    /// unregistered output of another operation that names the category
    /// refuses the deletion, while a merely planned one, one of another
    /// category or project, and one whose round committed do not. While the
    /// deletion's capture is pending, an output requiring the category is
    /// refused at its own admission.
    #[test]
    fn only_admitted_unregistered_outputs_hold_the_category_identity() {
        let fx = Fixture::new();
        fx.category(40, "ident-wm", true);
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

        let engine = engine_with_writer(&fx.database());
        let id = submit_deletion(&fx.composition, &engine, 1, 40, "ident-wm");
        let outcome = deletion(&terminal(&engine, id));
        assert_eq!((outcome["outcome"].as_str(), outcome["refusal"].as_str()), (Some("refused"), Some("in_use")));
        assert!(outcome["detail"].as_str().unwrap().contains("require the category"), "{outcome}");
        assert!(fx.path("ident-wm").is_dir() && fx.category_exists(40));

        // Its round committed: an ordinary registered reference from here.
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
        store.close().unwrap();

        // A pending deletion holds the identity for outputs requiring it.
        conn.execute_batch(
            "INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height)
                 VALUES (3, 'test', 'k', '0000000000000000000000000000000000000000000000000000000000000000', 1, 1);
             INSERT INTO assets (id, project_id, relative_path, filename) VALUES (5, 7, 'a.png', 'a.png');",
        )
        .unwrap();
        let database = fx.database();
        let checked = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&checked);
        at_eligibility("ident-wm", move || {
            let authorization = crate::generated::Authorization::parse(
                Some(&json!({ "watermark": {
                    "watermark": { "id": 3, "storage_key": "k" }, "mode": "custom", "variant": null,
                    "source": { "id": 5, "path": "a.png" }, "category": 40, "nested_path": "",
                    "destination": null,
                }})),
                "ident-wm/a_wm.png",
                None,
            )
            .unwrap();
            let mut store = Store::open_expecting(&database, GENERATION).unwrap();
            let pending = (
                store.write(|w| w.pending_category_deletion(7, 40)).unwrap(),
                store.write(|w| w.pending_category_deletion(7, 41)).unwrap(),
            );
            let check = store.write(|w| authorization.check(w, 7, "ident-wm/a_wm.png")).unwrap();
            *seen.lock().unwrap() = Some((pending, check));
            store.close().unwrap();
        });
        let id = submit_deletion(&fx.composition, &engine, 2, 40, "ident-wm");
        assert_eq!(deletion(&terminal(&engine, id))["outcome"], "deleted");
        assert_eq!(
            checked.lock().unwrap().take(),
            Some(((true, false), Err("its category is being deleted".to_owned())))
        );
        assert!(engine.join().settled());
    }

    /// The recorded intent of a deletion of `category`, its private directory
    /// created, with `context` (versioned or historical).
    fn begin<'s, 'a>(
        store: &'s mut Store,
        scope: &'a durable::Scope,
        context: String,
        slug: &str,
    ) -> (OperationId, durable::Executing<'s, 'a>, durable::OperationDir<'a>) {
        let id = store.write(|w| w.random_operation_id()).unwrap();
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

    fn versioned(category: i64, slug: &str) -> String {
        json!({ CONTEXT: {
            "version": VERSION, "project_id": 7, "category_id": category, "slug": slug,
            "project_directory": "7-p", "owner": OWNER,
        }})
        .to_string()
    }

    fn historical(category: i64, slug: &str) -> String {
        json!({ CONTEXT: { "project_id": 7, "category_id": category, "slug": slug } }).to_string()
    }

    /// Captures `slug` under `context`, writing `late` into the retained
    /// directory once captured if given, and interrupts before the
    /// execution completes: the capture recorded applied, the operation
    /// still `executing`.
    fn interrupted_capture(store: &mut Store, scope: &durable::Scope, context: String, slug: &str, late: bool) -> OperationId {
        let (id, mut executing, dir) = begin(store, scope, context, slug);
        let executed = executing
            .capture_if(&dir, EntryKind::Directory, None, |r, p, f| require_empty(r, p, f), || Flow::Continue)
            .unwrap();
        let durable::Executed { outcome, recorded } = executed;
        recorded.unwrap();
        match outcome {
            Checked::Capture(Capture::Captured(retained)) if late => {
                std::fs::write(retained.location().join("late.png"), b"late").unwrap();
            }
            Checked::Capture(Capture::Captured(_)) | Checked::Absent { .. } => {}
            _ => panic!("captured or absent"),
        }
        id
    }

    /// What a recovered category settlement delivered to its report.
    #[derive(Debug)]
    struct Delivered {
        end: String,
        registration: Settlement,
        conditions: Vec<Condition>,
    }

    impl Delivered {
        /// Whether it was withheld or refused for a reason naming `text`: the
        /// settlement's own condition, or the shared cleanup's withholding.
        fn refused(&self, text: &str) -> bool {
            self.end.contains(text)
                || self
                    .conditions
                    .iter()
                    .any(|condition| matches!(condition, Condition::Refused(why) if why.contains(text)))
        }
    }

    type Slot = Arc<Mutex<Option<Delivered>>>;

    /// Enters the recovered settlement of `id` ([`Settling::recovered`]), or
    /// with `target` the shared targeted disposal the recovery handover
    /// makes for a category deletion, as a job of its own: owned, its
    /// capacity reserved, then handed over, its writes attempted by the
    /// engine's write owner.
    struct Entering {
        id: OperationId,
        scope: Arc<durable::Scope>,
        target: Option<(u32, DisposalMode)>,
        authority: Option<crate::jobs::Authority>,
        inject: Option<settlement::Inject>,
        slot: Slot,
    }

    impl Continuation for Entering {
        fn kind(&self) -> &'static str {
            "recovery"
        }

        fn identity(&self) -> Identity {
            Identity {
                phase: "enter",
                ..Identity::default()
            }
        }

        fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
            match completion {
                Completion::Started | Completion::Resumed => {
                    // The ownership a recovery job takes before it hands over.
                    match execution.own(GENERATION, self.id.as_str()) {
                        Ok(owned) => self.authority = Some(owned.into_authority()),
                        Err(refused) => return Next::Done(Err(format!("not owned: {refused:?}"))),
                    }
                    let mut needs = resumable::needs(1);
                    needs.push((Resource::Structures, Need::new(0, crate::generated::cleanup::SUCCESSOR_BYTES)));
                    Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs })
                }
                Completion::Reserved(mut reservation) => {
                    let request = reservation.split(Resource::DatabaseRequests, Need::count(1)).unwrap();
                    let slot = Arc::clone(&self.slot);
                    let report: Report = Box::new(move |_, cleaned| {
                        let Cleaned { end, registration, conditions, .. } = cleaned;
                        *slot.lock().unwrap() = Some(Delivered { end: format!("{end:?}"), registration, conditions });
                        Ok(())
                    });
                    let authority = self.authority.take().expect("owned at submission");
                    let dispositions: Disposals = Arc::new(disposition);
                    let scope = Arc::clone(&self.scope);
                    let next: Box<dyn Continuation> = match self.target {
                        Some(target) => Box::new(crate::generated::cleanup::Cleanup::targeted(
                            &KIND,
                            self.id.clone(),
                            authority,
                            scope,
                            WORKSPACE_BYTES,
                            target,
                            (request, reservation),
                            dispositions,
                            report,
                        )),
                        None => {
                            let settling =
                                Settling::recovered(self.id.clone(), authority, scope, dispositions, (request, reservation), report);
                            Box::new(match self.inject.take() {
                                Some(inject) => settling.injecting(inject),
                                None => settling,
                            })
                        }
                    };
                    Next::Await(next, Wait::Yield)
                }
                other => Next::Done(Err(format!("the entry resumed with {other:?}"))),
            }
        }
    }

    static SUBMISSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);

    /// Runs the recovered settlement of `id` under `scope` in `engine` to its
    /// end and returns what it delivered.
    fn settle_recovered(
        engine: &Engine,
        scope: durable::Scope,
        id: &OperationId,
        target: Option<(u32, DisposalMode)>,
        inject: Option<settlement::Inject>,
    ) -> Delivered {
        let slot = Slot::default();
        let entering = Entering {
            id: id.clone(),
            scope: Arc::new(scope),
            target,
            authority: None,
            inject,
            slot: Arc::clone(&slot),
        };
        let submission = SUBMISSIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let job = engine.submit(submission, "7", Work::Continuation(Box::new(entering))).unwrap().id;
        terminal(engine, job);
        slot.lock().unwrap().take().expect("a delivered result")
    }

    /// Finding 2, versioned deletions (L2-D1), through the writer-owned
    /// recovered settlement: interrupted between the capture's recording and
    /// the eligibility transition, the generic issue refuses the operation,
    /// and the settlement decides its eligibility from the retained
    /// directory itself, then registers through the write owner and cleans
    /// up through the shared cleanup: an empty one is deleted and disposed
    /// of; a nonempty one has its round issued and closed together (never
    /// an actionable permit) and is restored with what reached it, its row
    /// kept; an absent one is registered from its records; one whose
    /// retained directory is missing is never registered and stays
    /// protected.
    #[test]
    fn interrupted_versioned_deletions_recover_their_eligibility() {
        let fx = Fixture::new();
        for (id, slug, dir) in [(40, "v-empty", true), (41, "v-full", true), (42, "v-absent", false), (43, "v-lost", true)] {
            fx.category(id, slug, dir);
        }
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let empty = interrupted_capture(&mut store, &scope, versioned(40, "v-empty"), "v-empty", false);
        let full = interrupted_capture(&mut store, &scope, versioned(41, "v-full"), "v-full", true);
        let absent = interrupted_capture(&mut store, &scope, versioned(42, "v-absent"), "v-absent", false);
        let lost = interrupted_capture(&mut store, &scope, versioned(43, "v-lost"), "v-lost", false);
        for id in [&empty, &full, &absent, &lost] {
            let refused = store.write(|w| w.issue_registration(id));
            assert!(matches!(refused, Err(PersistenceError::Conflict(ref why)) if why.contains("only by its own settlement")), "{refused:?}");
        }
        // The retained directory of `lost` is gone: nothing establishes
        // its emptiness.
        let record = store.operation(&lost).unwrap().unwrap();
        let slot = store.items(&lost).unwrap()[0].retained_slot.clone().unwrap();
        std::fs::remove_dir(fx.scratch.path.join("native").join(&record.private_dir).join(&slot).join("v-lost")).unwrap();
        drop(scope);

        let engine = engine_with_writer(&fx.database());
        for id in [&empty, &absent] {
            let delivered = settle_recovered(&engine, fx.scope(), id, None, None);
            assert!(matches!(delivered.registration, Settlement::Committed { replayed: false, .. }), "{delivered:?}");
            assert!(delivered.end.starts_with("Settled"), "{delivered:?}");
            assert_eq!(store.operation(id).unwrap().unwrap().phase, Phase::Settled);
        }
        let delivered = settle_recovered(&engine, fx.scope(), &full, None, None);
        assert!(matches!(delivered.registration, Settlement::Ineligible(Ineligible::Closed)), "{delivered:?}");
        let closed = store.operation(&full).unwrap().unwrap();
        assert!(closed.registration_closed(), "issued and closed together");
        assert_eq!(closed.phase, Phase::Settled, "restored and settled");
        assert_eq!(std::fs::read(fx.path("v-full/late.png")).unwrap(), b"late");

        let delivered = settle_recovered(&engine, fx.scope(), &lost, None, None);
        assert!(delivered.end.starts_with("Unresolved"), "{delivered:?}");
        let lost_record = store.operation(&lost).unwrap().unwrap();
        assert_eq!((lost_record.phase, lost_record.registration_round), (Phase::Attention, 0));
        assert!(store.write(|w| w.pending_category_deletion(7, 43)).unwrap(), "still protected");

        assert!(!fx.category_exists(40) && fx.category_exists(41) && !fx.category_exists(42) && fx.category_exists(43));
        assert!(!fx.path("v-empty").exists());
        assert!(engine.join().settled());
        store.close().unwrap();
    }

    /// F5a: the eligibility transition's replay. A completion whose commit
    /// confirmation was lost is recognized from exactly the state it left,
    /// given the same observation, changing nothing: an eligible round, a
    /// nonempty capture's closed round, and a refused capture's completion
    /// without a round. An observation that does not describe the committed
    /// state is a conflict.
    #[test]
    fn a_completed_eligibility_is_replayed_from_exactly_its_state() {
        let fx = Fixture::new();
        for (id, slug) in [(40, "e-empty"), (41, "e-full"), (42, "e-refused")] {
            fx.category(id, slug, true);
        }
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let empty = interrupted_capture(&mut store, &scope, versioned(40, "e-empty"), "e-empty", false);
        let full = interrupted_capture(&mut store, &scope, versioned(41, "e-full"), "e-full", true);
        let (refused, executing, dir) = begin(&mut store, &scope, versioned(42, "e-refused"), "e-refused");
        drop((executing, dir));
        // A capture refused at its admission: recorded not applied, never
        // pending.
        connection(&fx.database())
            .execute(
                "UPDATE native_operation_items SET state = 'not_applied', pending = 0 WHERE operation_id = ?1",
                [refused.as_str()],
            )
            .unwrap();

        let first = store.write(|w| w.complete_category(&empty, Eligibility::Empty)).unwrap();
        let replayed = store.write(|w| w.complete_category(&empty, Eligibility::Empty)).unwrap();
        assert!(matches!(first, Completed::Registering(_)) && first == replayed, "{first:?} {replayed:?}");
        let mismatched = store.write(|w| w.complete_category(&empty, Eligibility::Absent));
        assert!(matches!(mismatched, Err(PersistenceError::Conflict(_))), "{mismatched:?}");

        assert_eq!(store.write(|w| w.complete_category(&full, Eligibility::NotEmpty)).unwrap(), Completed::Closed);
        assert_eq!(store.write(|w| w.complete_category(&full, Eligibility::NotEmpty)).unwrap(), Completed::Closed);
        assert!(store.write(|w| w.complete_category(&full, Eligibility::Empty)).is_err(), "a closed round is never eligible");

        // N4: a capture neither absent nor captured is described only as
        // unobserved, on its first completion and on its replay alike.
        let contradictory = [Eligibility::Absent, Eligibility::Empty, Eligibility::NotEmpty];
        for observed in contradictory {
            let first = store.write(|w| w.complete_category(&refused, observed));
            assert!(matches!(first, Err(PersistenceError::Conflict(_))), "{observed:?}: {first:?}");
        }
        let unregistered = Completed::Unregistered(Phase::Cleanup);
        assert_eq!(store.write(|w| w.complete_category(&refused, Eligibility::Unobserved)).unwrap(), unregistered);
        assert_eq!(store.write(|w| w.complete_category(&refused, Eligibility::Unobserved)).unwrap(), unregistered);
        for observed in contradictory {
            let replayed = store.write(|w| w.complete_category(&refused, observed));
            assert!(matches!(replayed, Err(PersistenceError::Conflict(_))), "{observed:?}: {replayed:?}");
        }
        let record = store.operation(&refused).unwrap().unwrap();
        assert_eq!((record.phase, record.registration_round), (Phase::Cleanup, 0));
        store.close().unwrap();
    }

    /// Findings 2 and 3, historical deletions (L2-D2): an unversioned
    /// deletion recorded no original storage binding, so the current
    /// project directory proves nothing. Its interrupted capture is
    /// classified but never registered, its round issued generically before
    /// L2 is never registered either, and neither is restored: both stay
    /// unresolved, retained and protected. A receipt the application
    /// committed stays authoritative: it is settled from the records and its
    /// empty retained directory disposed of.
    #[test]
    fn historical_deletions_are_never_registered_or_restored_but_receipts_stand() {
        let fx = Fixture::new();
        for (id, slug) in [(40, "h-capture"), (41, "h-issued"), (42, "h-committed")] {
            fx.category(id, slug, true);
        }
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let capture = interrupted_capture(&mut store, &scope, historical(40, "h-capture"), "h-capture", false);
        let mut issued = Vec::new();
        for (category, slug) in [(41, "h-issued"), (42, "h-committed")] {
            let id = interrupted_capture(&mut store, &scope, historical(category, slug), slug, false);
            // The generic issue refuses every category deletion now, so the
            // round a pre-L2 generic issue left is written as it recorded it.
            let refused = store.write(|w| crate::recovery::classify_interrupted(w, &id));
            assert!(matches!(refused, Err(PersistenceError::Conflict(ref why)) if why.contains("only by its own settlement")), "{refused:?}");
            store.write(|w| crate::recovery::classify_items(w, &id)).unwrap();
            connection(&fx.database())
                .execute_batch(&format!(
                    "UPDATE native_operation_items SET registered_round = 1 WHERE operation_id = '{id}';
                     UPDATE native_operations SET phase = 'registering', registration_round = 1,
                         permit_token = lower(hex(randomblob(16))) WHERE operation_id = '{id}';",
                    id = id.as_str()
                ))
                .unwrap();
            let record = store.operation(&id).unwrap().unwrap();
            issued.push((id, record.registration_round, record.permit_token.unwrap()));
        }
        let (committed, round, permit) = &issued[1];
        connection(&fx.database())
            .execute_batch(&format!(
                "DELETE FROM project_asset_categories WHERE id = 42;
                 INSERT INTO native_registration_receipts (operation_id, registration_round, permit_token, reply, committed_at)
                     VALUES ('{}', {round}, '{permit}', '{{\"deleted\":1}}', 1);",
                committed.as_str()
            ))
            .unwrap();
        drop(scope);

        let engine = engine_with_writer(&fx.database());
        for id in [&capture, &issued[0].0] {
            let delivered = settle_recovered(&engine, fx.scope(), id, None, None);
            assert!(delivered.end.starts_with("Withheld") && delivered.refused("original storage binding"), "{delivered:?}");
            let item = &store.items(id).unwrap()[0];
            assert!(item.pending && item.retained_slot.is_some(), "{item:?}");
        }
        assert_eq!(store.operation(&capture).unwrap().unwrap().phase, Phase::Attention, "classified, never issued");
        assert_eq!(store.operation(&issued[0].0).unwrap().unwrap().phase, Phase::Registering, "never registered");
        assert!(fx.category_exists(40) && fx.category_exists(41));

        let delivered = settle_recovered(&engine, fx.scope(), committed, None, None);
        assert!(matches!(delivered.registration, Settlement::Committed { replayed: true, .. }), "{delivered:?}");
        assert!(delivered.end.starts_with("Settled"), "{delivered:?}");
        assert_eq!(store.operation(committed).unwrap().unwrap().phase, Phase::Settled);
        assert!(engine.join().settled());
        store.close().unwrap();
    }

    /// Finding 3 and F10a: a generic standalone capture keeps the generic
    /// policy (a refused round waits in `attention` for a retry, never
    /// closed and restored; no empty-only disposal authority). Malformed
    /// category evidence, in a single-member category deletion or beyond the
    /// first two members of a generic operation, is identified as such from
    /// the records, withheld by the recovered settlement and by the shared
    /// cleanup, offers no retry or disposal, refuses an explicit disposal and
    /// is left exactly as it is.
    #[test]
    fn generic_captures_keep_their_policy_and_malformed_evidence_stays_unresolved() {
        let fx = Fixture::new();
        fx.category(40, "g-cat", true);
        std::fs::create_dir(fx.path("g-generic")).unwrap();
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        // A generic standalone capture whose context looks like nothing.
        let id = store.write(|w| w.random_operation_id()).unwrap();
        let (prepared, dir) = durable::prepare_unsupervised(
            &mut store,
            &scope,
            OperationSpec { id: id.clone(), label: "Effects".to_owned(), registration_context: None },
            WORKSPACE_BYTES,
        )
        .unwrap();
        let mut executing = prepared
            .begin(vec![ItemSpec { effect: Effect::Capture, path: "g-generic".to_owned(), source_path: None, registration_context: None }])
            .unwrap();
        let executed = executing
            .capture_if(&dir, EntryKind::Directory, None, |r, p, f| require_empty(r, p, f), || Flow::Continue)
            .unwrap();
        drop(executed);
        let request = executing.finish().unwrap().registration.unwrap();
        drop(dir);
        let record = store.operation(&id).unwrap().unwrap();
        let items = store.items(&id).unwrap();
        assert_eq!(identify(&record, &items), Identified::Generic);
        assert_eq!(store.identified(&id).unwrap(), Some(Identified::Generic));
        assert!(disposition(&record, &items[0]).is_none(), "no empty-only authority of its own");
        assert!(!store.removal_round(&id, request.round).unwrap());
        store.settle_registration(&id, request.round, Phase::Attention, true).unwrap();
        let record = store.operation(&id).unwrap().unwrap();
        assert_eq!(record.phase, Phase::Attention);
        assert!(!record.registration_closed(), "a generic round is never closed");
        assert_eq!(store.write(|w| w.retry_registration(&id)).unwrap(), request, "it is retried instead");

        // A category deletion's label with a member context that is not the
        // operation's: malformed, never registered, restored or disposed of.
        let malformed = interrupted_capture(&mut store, &scope, historical(40, "g-cat"), "g-cat", false);
        connection(&fx.database())
            .execute(
                "UPDATE native_operation_items SET registration_context = ?2 WHERE operation_id = ?1",
                rusqlite::params![malformed.as_str(), historical(41, "g-cat")],
            )
            .unwrap();
        // A generic operation of three members whose third names a category
        // deletion: contradictory evidence beyond the first two members.
        let wide = store.write(|w| w.random_operation_id()).unwrap();
        let (prepared, dir) = durable::prepare_unsupervised(
            &mut store,
            &scope,
            OperationSpec { id: wide.clone(), label: "Effects".to_owned(), registration_context: None },
            WORKSPACE_BYTES,
        )
        .unwrap();
        let member = |path: &str, context: Option<String>| ItemSpec {
            effect: Effect::Capture,
            path: path.to_owned(),
            source_path: None,
            registration_context: context,
        };
        let executing = prepared
            .begin(vec![member("w-a", None), member("w-b", None), member("w-c", Some(versioned(40, "w-c")))])
            .unwrap();
        drop((executing, dir));
        for id in [&malformed, &wide] {
            assert!(matches!(store.identified(id).unwrap(), Some(Identified::Malformed(_))), "{id:?}");
        }
        drop(scope);

        let engine = engine_with_writer(&fx.database());
        let delivered = settle_recovered(&engine, fx.scope(), &malformed, None, None);
        assert!(delivered.end.starts_with("Withheld") && delivered.refused("malformed"), "{delivered:?}");
        let disposal = settle_recovered(&engine, fx.scope(), &malformed, Some((0, DisposalMode::Tree)), None);
        assert!(disposal.end.starts_with("Withheld") && disposal.refused("malformed"), "{disposal:?}");
        let authority = recovered_authority(&store, &fx.scope(), &wide).unwrap();
        assert!(matches!(authority, Err(ref why) if why.contains("malformed")), "{authority:?}");
        let record = store.operation(&malformed).unwrap().unwrap();
        assert_eq!((record.phase, record.registration_round), (Phase::Executing, 0), "left exactly as it is");
        assert!(!fx.path("g-cat").exists() && fx.category_exists(40));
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
        .unwrap()
        .to_json()
        .to_string();
        assert!(!view.contains("retry_registration") && !view.contains("\"dispose\""), "{view}");
        assert!(engine.join().settled());
        store.close().unwrap();
    }

    /// F3, L2-D2: a versioned deletion is acted on after an interruption
    /// only under its original storage binding. A scope of another project
    /// directory, an ownership row naming another owner, or a contained
    /// ownership marker naming another owner each withhold it, unchanged,
    /// its retained directory and protection kept. Bound again, it is
    /// registered and settled. A project whose recorded directory changed
    /// since admission has its registration refused, its round closed and
    /// its directory restored into the bound directory, the row kept.
    #[test]
    fn the_original_binding_authorizes_registration_and_recovery() {
        let fx = Fixture::new();
        fx.category(40, "b-bound", true);
        fx.category(41, "b-moved", true);
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let mut rounds = Vec::new();
        for (category, slug) in [(40, "b-bound"), (41, "b-moved")] {
            let id = interrupted_capture(&mut store, &scope, versioned(category, slug), slug, false);
            assert!(matches!(store.write(|w| w.complete_category(&id, Eligibility::Empty)).unwrap(), Completed::Registering(_)));
            rounds.push(id);
        }
        drop(scope);
        std::fs::create_dir(fx.scratch.path.join("projects/7-q")).unwrap();
        std::fs::write(fx.scratch.path.join("projects/7-q/.creatorcrate-owner"), format!("creatorcrate-owner/1 {OWNER}\n"))
            .unwrap();
        let other = || {
            fx.composition
                .project_scope(&Project { id: 7, directory: "7-q".to_owned(), archived: false }, WORKSPACE_BYTES)
                .unwrap()
        };
        let engine = engine_with_writer(&fx.database());
        let bound = &rounds[0];
        let withheld = |delivered: Delivered, why: &str| {
            assert!(delivered.end.starts_with("Withheld") && delivered.refused(why), "{delivered:?}");
            assert_eq!(store.operation(bound).unwrap().unwrap().phase, Phase::Registering);
        };
        withheld(settle_recovered(&engine, other(), bound, None, None), "not the one");
        let disposal = recovered_authority(&store, &other(), bound).unwrap();
        assert!(disposal.is_err(), "{disposal:?}");

        let conn = connection(&fx.database());
        let another = "f".repeat(64);
        conn.execute("UPDATE project_directory_ownership SET token = ?1 WHERE project_id = 7", [&another]).unwrap();
        withheld(settle_recovered(&engine, fx.scope(), bound, None, None), "ownership");
        conn.execute("UPDATE project_directory_ownership SET token = ?1 WHERE project_id = 7", [OWNER]).unwrap();

        let marker = fx.path(".creatorcrate-owner");
        std::fs::write(&marker, format!("creatorcrate-owner/1 {another}\n")).unwrap();
        withheld(settle_recovered(&engine, fx.scope(), bound, None, None), "marker");
        std::fs::write(&marker, format!("creatorcrate-owner/1 {OWNER}\n")).unwrap();
        assert!(fx.category_exists(40) && store.write(|w| w.pending_category_deletion(7, 40)).unwrap());

        let delivered = settle_recovered(&engine, fx.scope(), bound, None, None);
        assert!(matches!(delivered.registration, Settlement::Committed { .. }), "{delivered:?}");
        assert!(!fx.category_exists(40));

        conn.execute("UPDATE projects SET project_dir = '7-q' WHERE id = 7", []).unwrap();
        let delivered = settle_recovered(&engine, fx.scope(), &rounds[1], None, None);
        assert!(
            matches!(delivered.registration, Settlement::Refused { ref reason, .. } if reason.contains("directory is no longer")),
            "{delivered:?}"
        );
        assert!(delivered.end.starts_with("Settled"), "{delivered:?}");
        assert!(fx.category_exists(41) && fx.path("b-moved").is_dir(), "restored into the bound directory");
        assert!(engine.join().settled());
        store.close().unwrap();
    }

    /// F1, REG-01..04 through the write owner: the recovered registration's
    /// decisions are never inferred from a failure. A commit whose
    /// confirmation is lost is recognized from its receipt without
    /// registering again; an attempt whose commit may have applied and whose
    /// reconciliation then fails keeps its uncertainty with the
    /// reconciliation's own current failure (the records, read by the
    /// cleanup, still decide what it may do); a business refusal closes the
    /// round and restores the directory; contention is waited out, never a
    /// refusal. No database retry repeats a physical effect.
    #[test]
    fn registration_replays_and_failures_are_never_refusals() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let fx = Fixture::new();
        for (id, slug) in [(40, "r-lost"), (41, "r-uncertain"), (42, "r-refused"), (43, "r-busy")] {
            fx.category(id, slug, true);
        }
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let mut ids = Vec::new();
        for (category, slug) in [(40, "r-lost"), (41, "r-uncertain"), (42, "r-refused"), (43, "r-busy")] {
            let id = interrupted_capture(&mut store, &scope, versioned(category, slug), slug, false);
            assert!(matches!(store.write(|w| w.complete_category(&id, Eligibility::Empty)).unwrap(), Completed::Registering(_)));
            ids.push(id);
        }
        drop(scope);
        let writer = |pattern: &[bool]| {
            let engine = gated_engine();
            let mut store = Store::open_expecting(&fx.database(), GENERATION).unwrap();
            store.lose_confirmations(pattern);
            engine.start_writer_with(store).unwrap();
            engine
        };

        // The examination, then the registration, whose commit's
        // confirmation is lost: the write owner attempts it again, which
        // recognizes the receipt.
        let engine = writer(&[false, true]);
        let delivered = settle_recovered(&engine, fx.scope(), &ids[0], None, None);
        assert!(matches!(delivered.registration, Settlement::Committed { replayed: true, .. }), "{delivered:?}");
        assert!(!fx.category_exists(40));
        assert_eq!(store.committed_rounds(&ids[0]).unwrap().len(), 1);
        assert!(engine.join().settled());

        // Lost again, then the next attempt fails for a reason attempting
        // again does not address, and so does the reconciliation's reading.
        let engine = writer(&[false, true]);
        let attempts = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&attempts);
        let inject: settlement::Inject = Arc::new(move |step| match step {
            "category_register" if counted.fetch_add(1, Ordering::SeqCst) >= 1 => Some(injected(1)),
            "category_reconcile" => Some(injected(6)),
            _ => None,
        });
        let delivered = settle_recovered(&engine, fx.scope(), &ids[1], None, Some(inject));
        let Settlement::Uncertain { failure, detail, .. } = &delivered.registration else {
            panic!("{delivered:?}")
        };
        assert_eq!(*failure, Some(injected(6).class()), "the reconciliation's own current failure: {delivered:?}");
        assert_ne!(injected(6).class(), injected(1).class(), "the two failures are told apart");
        assert!(detail.contains("injected"), "the attempt's failure is kept: {detail}");
        // The first attempt did commit: the records, read again by the
        // cleanup, authorize the disposal and settlement.
        assert!(!fx.category_exists(41));
        assert_eq!(store.operation(&ids[1]).unwrap().unwrap().phase, Phase::Settled);
        assert!(engine.join().settled());

        let engine = engine_with_writer(&fx.database());
        fx.asset(903, 42);
        let delivered = settle_recovered(&engine, fx.scope(), &ids[2], None, None);
        assert!(matches!(delivered.registration, Settlement::Refused { ref reason, .. } if reason.starts_with("has_assets")), "{delivered:?}");
        assert!(store.operation(&ids[2]).unwrap().unwrap().registration_closed());
        assert!(fx.category_exists(42) && fx.path("r-refused").is_dir(), "the row kept, the directory restored");

        let blocker = connection(&fx.database());
        blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let released = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            blocker.execute_batch("ROLLBACK").unwrap();
        });
        let delivered = settle_recovered(&engine, fx.scope(), &ids[3], None, None);
        released.join().unwrap();
        assert!(matches!(delivered.registration, Settlement::Committed { .. }), "{delivered:?}");
        assert!(!fx.category_exists(43));
        assert!(engine.join().settled());
        store.close().unwrap();
    }

    fn injected(code: i32) -> PersistenceError {
        PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            Some("injected".to_owned()),
        ))
    }

    /// Independent deletions progress: while one deletion is held at its
    /// eligibility boundary, a deletion of another category of the same
    /// project runs to completion, and the held one then completes.
    #[test]
    fn independent_category_deletions_progress_while_one_is_held() {
        let fx = Fixture::new();
        fx.category(40, "p-held", true);
        fx.category(41, "p-free", true);
        let engine = engine_with_writer(&fx.database());
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let (entered, held) = std::sync::mpsc::channel::<()>();
        at_eligibility("p-held", move || {
            entered.send(()).unwrap();
            wait.recv_timeout(WAIT).unwrap();
        });
        let first = submit_deletion(&fx.composition, &engine, 1, 40, "p-held");
        held.recv_timeout(WAIT).unwrap();
        let second = submit_deletion(&fx.composition, &engine, 2, 41, "p-free");
        assert_eq!(deletion(&terminal(&engine, second))["outcome"], "deleted");
        assert!(engine.status(first).unwrap().state == JobState::Running);
        release.send(()).unwrap();
        assert_eq!(deletion(&terminal(&engine, first))["outcome"], "deleted");
        assert!(!fx.category_exists(40) && !fx.category_exists(41));
        assert!(engine.join().settled());
    }

    /// A closed round's restoration through the shared cleanup never
    /// replaces a different occupant, which is preserved: the directory stays
    /// retained and protected, with Keep, never a retry, offered. Once the
    /// occupant is gone the next settlement restores and settles it.
    #[test]
    fn an_interrupted_rollback_restores_only_into_a_free_name() {
        let fx = Fixture::new();
        fx.category(40, "rb-wm", true);
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let blocked = interrupted_capture(&mut store, &scope, versioned(40, "rb-wm"), "rb-wm", true);
        assert_eq!(store.write(|w| w.complete_category(&blocked, Eligibility::NotEmpty)).unwrap(), Completed::Closed);
        drop(scope);
        std::fs::write(fx.path("rb-wm"), b"another entry").unwrap();

        let engine = engine_with_writer(&fx.database());
        let delivered = settle_recovered(&engine, fx.scope(), &blocked, None, None);
        assert!(
            delivered.conditions.iter().any(|c| matches!(c, Condition::RestorationRefused { .. })),
            "{delivered:?}"
        );
        assert_eq!(std::fs::read(fx.path("rb-wm")).unwrap(), b"another entry", "the occupant is preserved");
        let item = &store.items(&blocked).unwrap()[0];
        assert!(item.pending && item.retained_kind.is_some(), "{item:?}");
        assert_ne!(store.operation(&blocked).unwrap().unwrap().phase, Phase::Settled);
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
        assert!(!actions.contains("retry_registration"), "{actions}");

        std::fs::remove_file(fx.path("rb-wm")).unwrap();
        let delivered = settle_recovered(&engine, fx.scope(), &blocked, None, None);
        assert!(delivered.end.starts_with("Settled"), "{delivered:?}");
        assert!(fx.path("rb-wm").is_dir() && fx.category_exists(40));
        assert_eq!(std::fs::read(fx.path("rb-wm/late.png")).unwrap(), b"late");
        assert_eq!(fx.pending(), 0);
        assert!(engine.join().settled());
        store.close().unwrap();
    }

    /// A committed deletion whose retained directory holds something is
    /// disposed of empty-only, never recursively, through the shared
    /// cleanup: the content stays, and an explicit disposal cannot widen the
    /// operation's authority to a tree, nor does an empty-only one remove
    /// anything.
    #[test]
    fn explicit_disposal_never_exceeds_the_empty_only_authority() {
        let fx = Fixture::new();
        fx.category(40, "d-wm", true);
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let id = interrupted_capture(&mut store, &scope, versioned(40, "d-wm"), "d-wm", false);
        let Completed::Registering(request) = store.write(|w| w.complete_category(&id, Eligibility::Empty)).unwrap() else {
            panic!("issued")
        };
        store.write(|w| w.register_category(&request, Phase::Cleanup)).unwrap();
        let record = store.operation(&id).unwrap().unwrap();
        let slot = store.items(&id).unwrap()[0].retained_slot.clone().unwrap();
        let held = fx.scratch.path.join("native").join(&record.private_dir).join(&slot).join("d-wm/unexpected.png");
        std::fs::write(&held, b"keep me").unwrap();
        drop(scope);

        let engine = engine_with_writer(&fx.database());
        settle_recovered(&engine, fx.scope(), &id, None, None);
        assert_eq!(std::fs::read(&held).unwrap(), b"keep me", "the empty-only disposal refused");
        let tree = settle_recovered(&engine, fx.scope(), &id, Some((0, DisposalMode::Tree)), None);
        assert!(tree.end.starts_with("Withheld") && tree.refused("EmptyDirectory"), "{tree:?}");
        settle_recovered(&engine, fx.scope(), &id, Some((0, DisposalMode::EmptyDirectory)), None);
        assert_eq!(std::fs::read(&held).unwrap(), b"keep me");
        assert!(!fx.category_exists(40));
        assert!(engine.join().settled());
        store.close().unwrap();
    }

    /// A category deletion recorded in another database generation (a
    /// restored snapshot) can never register or restore here, and no scan
    /// covers its vacated directory, so it is only observed and keeps its
    /// protection until Keep, which settles it and leaves whatever it
    /// retained in its slot; a historical record with any other pending
    /// item still awaits a covering scan.
    #[test]
    fn a_historical_category_deletion_is_resolved_by_keep() {
        let fx = Fixture::new();
        fx.category(40, "k-wm", true);
        let scope = fx.scope();
        let mut store = fx.composition.store().unwrap();
        let id = interrupted_capture(&mut store, &scope, historical(40, "k-wm"), "k-wm", false);
        let older = "1".repeat(32);
        connection(&fx.database())
            .execute("UPDATE native_operations SET generation = ?1", [&older])
            .unwrap();
        let reports = fx.pass(&mut store, &scope);
        assert!(reports[0].conditions.iter().any(|c| matches!(c, Condition::OtherGeneration(_))));
        assert!(store.write(|w| w.pending_category_deletion(7, 40)).unwrap(), "still protected");
        crate::recovery::keep(&mut store, &id).unwrap();
        assert!(!store.write(|w| w.pending_category_deletion(7, 40)).unwrap());
        assert_eq!(fx.pending(), 0);
        let item = &store.items(&id).unwrap()[0];
        assert!(item.retained_slot.is_some() && item.retained_kind.is_some(), "the retained directory is kept");
        assert_eq!(fx.native().len(), 1);

        let (other, mut executing, _dir) = begin(&mut store, &scope, historical(40, "k-other"), "k-other");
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

    /// SET-01: the capture's known outcome whose recording meets a failure
    /// attempting again does not address (a real constraint failure, raised
    /// by a trigger added once the write owner's store is open) is handed
    /// back at once: the job ends with the directory reported captured and
    /// the deletion `unrecorded`, beside the capture's applied item outcome
    /// with its retention slot and the typed settlement. The records keep
    /// the capture pending and protected; its ownership, grant and
    /// reservations end with the job, and another deletion then completes in
    /// the same session.
    #[test]
    fn a_capture_whose_recording_fails_is_handed_back_with_its_known_outcome() {
        let fx = Fixture::new();
        fx.category(41, "u-first", true);
        fx.category(40, "u-wm", true);
        fx.category(42, "u-later", true);
        let engine = engine_with_writer(&fx.database());
        let first = submit_deletion(&fx.composition, &engine, 1, 41, "u-first");
        assert_eq!(deletion(&terminal(&engine, first))["outcome"], "deleted");
        connection(&fx.database())
            .execute_batch(
                "CREATE TRIGGER refuse_record BEFORE UPDATE ON native_operation_items
                 WHEN NEW.state = 'applied'
                 BEGIN SELECT RAISE(ABORT, 'the record is refused'); END;",
            )
            .unwrap();
        let id = submit_deletion(&fx.composition, &engine, 2, 40, "u-wm");
        let done = terminal(&engine, id);
        let outcome = deletion(&done);
        assert_eq!((outcome["outcome"].as_str(), outcome["directory"].as_str()), (Some("unrecorded"), Some("captured")), "{outcome}");
        let unrecorded = &outcome["unrecorded"];
        assert_eq!(unrecorded["items"][0]["state"], "applied", "{outcome}");
        assert!(unrecorded["items"][0]["retained_slot"].is_string(), "{outcome}");
        assert_eq!(unrecorded["recording"]["unresolved"], "request");
        assert_eq!(unrecorded["recording"]["failure"], "persistent");
        assert!(matches!(done.state, JobState::Failed(ref failure) if failure.contains("handed back unrecorded")), "{done:?}");
        assert!(!fx.path("u-wm").exists(), "captured");
        let item: (String, bool) = connection(&fx.database())
            .query_row(
                "SELECT state, pending FROM native_operation_items WHERE operation_id = ?1",
                [outcome["operation_id"].as_str().unwrap()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(item, ("planned".to_owned(), true), "admitted, unrecorded, protected");
        assert!(engine.owned_operations(GENERATION).is_empty());
        assert_eq!(engine.resources().in_use(Resource::Outcomes), Need::default());

        connection(&fx.database()).execute_batch("DROP TRIGGER refuse_record").unwrap();
        let later = submit_deletion(&fx.composition, &engine, 3, 42, "u-later");
        assert_eq!(deletion(&terminal(&engine, later))["outcome"], "deleted");
        let retired = engine.join();
        assert!(retired.complete(), "{retired:?}");
    }

    /// WP2-R1 F6: once the capture was issued, a private directory that
    /// cannot be held again halts the operation but never turns the issued
    /// capture into one that was never issued: its known outcome is recorded
    /// through the write owner, and the deletion completes from the records.
    #[test]
    fn a_failed_hold_after_the_capture_keeps_and_records_its_outcome() {
        let fx = Fixture::new();
        fx.category(41, "holdfails", true);
        crate::durable::resumable::REFUSED_HOLDS
            .lock()
            .unwrap()
            .push("holdfails".to_owned());
        let engine = engine_with_writer(&fx.database());
        let id = submit_deletion(&fx.composition, &engine, 1, 41, "holdfails");
        let outcome = deletion(&terminal(&engine, id));
        assert_eq!(outcome["directory"], "captured", "{outcome}");
        assert_ne!(outcome["outcome"], "stopped", "{outcome}");
        assert!(!fx.path("holdfails").exists(), "the capture was issued once");
        let store = Store::open_expecting(&fx.database(), GENERATION).unwrap();
        let operation_id = OperationId::parse(outcome["operation_id"].as_str().unwrap()).unwrap();
        let item = &store.items(&operation_id).unwrap()[0];
        assert_eq!(item.state, ItemState::Applied, "recorded as issued and applied");
        store.close().unwrap();
        assert!(engine.join().settled());
        assert!(engine.owned_operations(GENERATION).is_empty());
    }

    /// WP1-R1 F4 / L1a-R1 F8: the admission's refusal is the decision of the
    /// attempt that committed, or the one its replay reads back from the
    /// records, never one an attempt that rolled back saw.
    #[test]
    fn the_admission_refusal_is_the_committed_or_replayed_decision() {
        use crate::jobs::{Owners as _, Unsupervised};
        use crate::persistence::Attempted;
        use std::cell::Cell;

        let fx = Fixture::new();
        fx.category(43, "used", true);
        fx.asset(900, 43);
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
        let operation = |store: &mut Store, scope: &Arc<durable::Scope>, n: u8| {
            let id = OperationId::parse(&format!("{n:032x}")).unwrap();
            let authority = Unsupervised.own(GENERATION, id.as_str()).unwrap().into_authority();
            let context = deletion.context(OWNER);
            let mut operation = Operation::new(
                Arc::clone(scope),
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
        let first = operation(&mut store, &scope, 1);
        let eligible = |w: &Write<'_>| {
            decided.set(decided.get() + 1);
            eligibility(w, &deletion, OWNER, first.id())
        };
        let rolled_back = store.attempt(|w| {
            let decision = first.write(Command::Admit(1), Some(&eligible), w)?;
            assert_eq!(decision.take::<Admission>().unwrap().0.as_deref().map(Refusal::decided), Some(Some(Refusal::HasAssets)));
            Err::<Decision, _>(busy())
        });
        assert!(matches!(rolled_back, Attempted::NotCommitted(_)));
        connection(&fx.database()).execute("DELETE FROM assets WHERE id = 900", []).unwrap();
        let mut holder = operation(&mut store, &scope, 2);
        store.write(|w| holder.write(Command::Admit(1), None, w).map(|_| ())).unwrap();
        holder.admitted(1, Admission(None));
        let committed = store.attempt(|w| first.write(Command::Admit(1), Some(&eligible), w));
        assert_eq!(classify(committed), Some("in_use"));
        assert_eq!(decided.get(), 1, "the conflict decides before the precondition is consulted");

        // A committed `has_assets` whose confirmation is lost: the replay
        // reads it back, though the catalogue has changed since.
        let fx2 = Fixture::new();
        fx2.category(43, "used", true);
        fx2.asset(900, 43);
        drop((first, holder));
        store.close().unwrap();
        let scope = Arc::new(fx2.scope());
        let mut store = Store::open_expecting(&fx2.database(), GENERATION).unwrap();
        let third = operation(&mut store, &scope, 3);
        let replays = Cell::new(0);
        let eligible = |w: &Write<'_>| {
            replays.set(replays.get() + 1);
            eligibility(w, &deletion, OWNER, third.id())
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

    mod recovered;
}
