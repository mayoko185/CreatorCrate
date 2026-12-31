//! Native database-only category management of an existing project and the
//! keyed creation of a disabled category (L3-D2, L3-R1 to L3-R4), as one
//! gated continuation job kind, [`KIND`], whose typed specification names
//! one business operation ([`Request`]). Its decisions are the authoritative
//! catalogue and ledger transactions of `persistence::category::management`
//! and `persistence::category::ledger`, each attempted by the session's
//! write owner in one short transaction.
//!
//! **No physical authority.** The job is phased ([`Continuation::phased`])
//! and never acquires a footprint, so it takes no project grant, holds up
//! no other job of its project or any other, and the engine refuses it
//! every physical call. It opens nothing of the project: a disabled
//! category is created, and every other operation decided, while the
//! project's storage is unavailable.
//!
//! **Lost confirmations.** Only a keyed creation's two transactions have an
//! authoritative record of their own effect, the ledger row's state and
//! receipt, so only they are attempted again by the write owner after a
//! commit whose confirmation was lost, and reconcile it from the records. A
//! rename, disablement, reorder, move or preference has no such record: its
//! transaction is attempted again only after a failure known to precede its
//! commit, and one whose commit may have applied is delivered at once as
//! `uncertain` and never repeated ([`Continuation::retries_uncertain`]), so
//! it can neither apply twice nor overwrite a later change, and no later
//! read is taken as evidence of what it did.
//!
//! **Delivery.** The job's retained result ([`ManagementOutcome`], reported
//! by [`summary`]) tells a committed decision, a definitive business refusal
//! with its field messages, an infrastructure failure known not to have
//! committed and an uncertain commit apart; a keyed creation reports its
//! ledger disposition, whether this delivery committed it first or replays
//! a receipt, and the stable original result's state and exact category id.
//! It is bounded whatever the catalogue holds: it reports one category at
//! most, once, with its exact identity, display name (bounded by the naming
//! contract), position and enabled state, and never a directory slug,
//! which no catalogue decision changes and which a disabled category may
//! have of any length. A created category's slug is the delivered intent's,
//! exactly as submitted (the fingerprint binds it); presentation data of an
//! original result beyond this is read by the receiver through the existing
//! identity-paired result reader (`findCreatedCategory`: the category id,
//! the project and the operation id together), never by substituting
//! another category and never as evidence of the commit.
//!
//! **Accounting.** The job's structure capacity covers what its request and
//! its transactions hold at their largest ([`FIXED_BYTES`],
//! `Request::held_bytes`), each separately allocated text at its capacity;
//! no row text the job does not report is read into it. Its retained result
//! is an ordinary terminal record, bounded by the existing terminal-record
//! bounds (`Limits::retained_terminal`, `terminal_retention`) outside the
//! resource ledger as every other ordinary retained result is, and holds at
//! most [`RETAINED_BYTES`].

use std::fmt;
use std::mem::size_of;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::jobs::{
    Bound, Class, SpecificationAuthority, Completion, Continuation, Decision, Declared, Disposition, Execution, Identity, Need, Next, Reservation,
    Resource, Retained, Wait, WriteClass, WriteOutcome, Written,
};
use crate::persistence::PersistenceError;
use crate::persistence::category::ledger::{
    self, Capability, Claims, CreationAdmission, CreationCompletion, CreationResult, Fingerprint, Intent, Receipt,
};
use crate::persistence::category::management::{
    CategoryRow, Changed, DISPLAY_NAME_MAX_BYTES, Decided, Direction, FieldError, MAX_SAFE_INTEGER, Moved,
    PreferenceValue, Refused, Reordered, StoredPreference,
};
use crate::persistence::records::Write;
use crate::recovery::job::Composition;
use crate::specification::json::{self, Node};

/// The job kind, and the key of its retained result's summary.
pub const KIND: &str = "category_catalogue";
const MAX_DETAIL_BYTES: usize = 512;
/// The most field messages one refusal carries (a display name and a slug),
/// in storage grown once: a vector's first growth makes room for four.
const FIELD_ERRORS: usize = 4;
/// A stored preference's mode: one of the schema's three.
const PREFERENCE_MODE_BYTES: usize = 8;
/// A ledger state a keyed outcome names: one of the schema's five.
const STATE_BYTES: usize = 9;
/// A formatted statement text: the longest is the admission's binding
/// update with its identity and generation guards, under 512 bytes.
const STATEMENT_BYTES: usize = 1024;
/// The receipt's canonical reference text, at most 98 bytes for a 16-digit
/// id and a 32-digit key.
const REFS_BYTES: usize = 128;
/// Each text the job's settlement formats: its subject and an incomplete
/// result's message, each under 96 bytes.
const SETTLEMENT_BYTES: usize = 128;

const fn allocated(bytes: usize) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes as u64 + crate::specification::ALLOCATION_OVERHEAD
    }
}

const fn max(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

/// The largest boxed decision a committed attempt hands the job.
const DECISION_BYTES: usize = max(
    max(
        max(size_of::<Decided<Changed>>(), size_of::<Decided<Reordered>>()),
        max(size_of::<Decided<Moved>>(), size_of::<Decided<StoredPreference>>()),
    ),
    max(size_of::<CreationAdmission>(), size_of::<CreationCompletion>()),
);

/// The texts of one ledger row, each in its own allocation.
const fn ledger_row_bytes() -> u64 {
    let mut total = 0;
    let mut index = 0;
    while index < ledger::ROW_TEXT_BYTES.len() {
        total += allocated(ledger::ROW_TEXT_BYTES[index]);
        index += 1;
    }
    total
}

/// What every catalogue job holds beside its request's own texts and
/// identifiers (`Request::held_bytes`), from its reservation until it ends,
/// each allocation at its largest:
/// - the boxed continuation, which holds its outcome inline, and the
///   outcome's shared allocation once retained;
/// - the outcome's failure text (exactly [`MAX_DETAIL_BYTES`]) and the write
///   owner's fault detail it is formed from;
/// - its field messages;
/// - the one category it reports: its display name, read only by the
///   statement that reports it and bounded by the naming contract
///   ([`DISPLAY_NAME_MAX_BYTES`]), and a stored preference's mode;
/// - a ledger row's texts (`ledger::ROW_TEXT_BYTES`, the schema's bounds),
///   of which a receipt keeps the state and outcome code, and the state a
///   first commit names;
/// - the boxed decision of the committed attempt;
/// - a statement text formatted with its columns, and its growth;
/// - the two texts its settlement formats, each with its growth.
///
/// No other row text is read into the job: never a directory slug.
pub const FIXED_BYTES: u64 = allocated(size_of::<Managing>())
    + allocated(size_of::<ManagementOutcome>() + 2 * size_of::<usize>())
    + allocated(MAX_DETAIL_BYTES)
    + allocated(crate::jobs::writer::FAULT_DETAIL_BYTES)
    + allocated(FIELD_ERRORS * size_of::<FieldError>())
    + allocated(DISPLAY_NAME_MAX_BYTES)
    + allocated(PREFERENCE_MODE_BYTES)
    + ledger_row_bytes()
    + allocated(STATE_BYTES)
    + allocated(DECISION_BYTES)
    + 2 * allocated(STATEMENT_BYTES)
    + 4 * allocated(SETTLEMENT_BYTES);

/// The most a retained outcome holds: its shared allocation, its failure
/// text, its field messages, the display name of the one category it
/// reports, a stored preference's mode, and a keyed creation's operation id,
/// state and outcome code (the ledger's bounds).
#[cfg_attr(not(test), expect(dead_code, reason = "the retained outcome's bound, which its tests verify"))]
pub const RETAINED_BYTES: u64 = allocated(size_of::<ManagementOutcome>() + 2 * size_of::<usize>())
    + allocated(MAX_DETAIL_BYTES)
    + allocated(FIELD_ERRORS * size_of::<FieldError>())
    + allocated(DISPLAY_NAME_MAX_BYTES)
    + allocated(PREFERENCE_MODE_BYTES)
    + allocated(32)
    + allocated(STATE_BYTES)
    + allocated(64);

/// The engine grant a catalogue job of `project` is submitted under. The
/// job is phased, so the grant names its project and excludes nothing.
pub fn grant(project: i64) -> String {
    format!("category-catalogue:{project}")
}

/// One catalogue operation, validated from its specification.
#[derive(Debug)]
pub enum Request {
    Rename { category: i64, display_name: String },
    Disable { category: i64 },
    Reorder { ordered: Vec<i64> },
    Move { category: i64, direction: Direction },
    /// The submitted value, parsed as the application parses it; a value it
    /// refuses is decided in the transaction, after the project's checks.
    Preference { value: Result<PreferenceValue, FieldError> },
    CreateDisabled { claims: Claims, fingerprint: Fingerprint, intent: Intent },
}

impl Request {
    fn name(&self) -> &'static str {
        match self {
            Request::Rename { .. } => "rename",
            Request::Disable { .. } => "disable",
            Request::Reorder { .. } => "reorder",
            Request::Move { .. } => "move",
            Request::Preference { .. } => "preference",
            Request::CreateDisabled { .. } => "create_disabled",
        }
    }

    /// The heap its validated values hold, each separately allocated text
    /// or vector at its capacity, and what its transactions copy of them at
    /// once: the trimmed copy of a display name, a slug's copy in the
    /// validated category, the sorted copy of a reorder's identifiers, and a
    /// receipt's reference text.
    fn held_bytes(&self) -> u64 {
        use crate::specification::{string, vec};
        match self {
            Request::Rename { display_name, .. } => string(display_name) + allocated(display_name.len()),
            Request::Disable { .. } | Request::Move { .. } | Request::Preference { .. } => 0,
            Request::Reorder { ordered } => vec(ordered) + allocated(ordered.len() * size_of::<i64>()),
            Request::CreateDisabled {
                claims,
                fingerprint,
                intent,
            } => {
                claims.capacities().into_iter().map(allocated).sum::<u64>()
                    + allocated(fingerprint.capacity())
                    + string(&intent.display_name)
                    + string(&intent.directory_slug)
                    + allocated(intent.display_name.len())
                    + allocated(intent.directory_slug.len())
                    + 2 * allocated(REFS_BYTES)
            }
        }
    }
}

/// A validated specification: the project and its operation.
#[derive(Debug)]
pub struct Specified {
    pub project: i64,
    pub request: Request,
}

fn positive_id(node: Option<Node<'_>>, name: &str) -> Result<i64, String> {
    node.filter(|node| !node.is_object() && !node.is_array())
        .map(|node| node.value())
        .as_ref()
        .and_then(Value::as_i64)
        .filter(|id| (1..=MAX_SAFE_INTEGER).contains(id))
        .ok_or_else(|| format!("\"{name}\" must be a positive safe integer"))
}

fn text(node: Option<Node<'_>>, name: &str) -> Result<String, String> {
    node.filter(Node::is_string)
        .and_then(|node| node.string())
        .ok_or_else(|| format!("\"{name}\" must be a string"))
}

impl Specified {
    /// `{ "project": n, "operation": <name>, ...its members }`, which must
    /// name exactly the project of the job's `grant`. Decoded from the spans
    /// of the accepted text with no tree of the whole document; a reorder's
    /// identifiers are counted first and read one element at a time into
    /// storage of exactly that many, so nothing grows while the incoming
    /// text is held.
    ///
    /// - `rename`: `"category"`, `"display_name"` (as submitted);
    /// - `disable`: `"category"`;
    /// - `reorder`: `"ordered_category_ids"`, an array;
    /// - `move`: `"category"`, `"direction"` (`up` or `down`);
    /// - `preference`: `"value"` (as submitted);
    /// - `create_disabled`: `"claims"` (`operation_id`, `generation`,
    ///   `owner_key`, `operation_type`, `target_scope`, `admission_deadline`,
    ///   `capability`: `deliver` or `verify`), `"fingerprint"` (`version`,
    ///   `digest`) and `"intent"` (`display_name`, `directory_slug`, exactly
    ///   as submitted); the scope must be the project's.
    #[cfg(test)]
    pub fn parse(bytes: &[u8], grant: &str) -> Result<Specified, String> {
        Specified::parse_admitted(bytes, grant, SpecificationAuthority::Unbound)
    }

    /// [`Specified::parse`] for a specification accepted as `admission`
    /// says (NAA-WP5-C). Under request-bound authority a keyed creation is
    /// accepted only if its claims, owner key, fingerprint and intent are
    /// exactly what the authority bound from the request's own evidence
    /// (the ticket it verified for the owner it derived, and the fingerprint
    /// it derived from the intent); its client's values are never taken on
    /// their form alone. Without an authentication owner (`Unbound`, the
    /// dormant compositions) nothing is bound.
    pub fn parse_admitted(bytes: &[u8], grant: &str, admission: SpecificationAuthority) -> Result<Specified, String> {
        match json::validate(bytes, &|| false) {
            Ok(()) => {}
            Err(json::Invalid::Syntax(e)) => return Err(format!("the specification is not JSON: {e}")),
            Err(json::Invalid::TooLong) => return Err("the specification is too long to decode".to_owned()),
            Err(json::Invalid::Stopped) => return Err("the decoding was stopped".to_owned()),
        }
        let root = Node::root(bytes);
        if !root.is_object() {
            return Err("the specification must be an object".to_owned());
        }
        let [project, operation] = root.fields(["project", "operation"]);
        let project = positive_id(project, "project")?;
        if self::grant(project) != grant {
            return Err("the specification names another project than the job's grant".to_owned());
        }
        let operation = text(operation, "operation")?;
        let request = match operation.as_str() {
            "rename" => {
                let [category, name] = root.fields(["category", "display_name"]);
                Request::Rename {
                    category: positive_id(category, "category")?,
                    display_name: text(name, "display_name")?,
                }
            }
            "disable" => Request::Disable {
                category: positive_id(root.fields(["category"])[0], "category")?,
            },
            "reorder" => {
                let [ids] = root.fields(["ordered_category_ids"]);
                let ids = ids
                    .filter(Node::is_array)
                    .ok_or("\"ordered_category_ids\" must be an array")?;
                let mut ordered = Vec::with_capacity(ids.elements().count());
                for id in ids.elements() {
                    ordered.push(positive_id(Some(id), "ordered_category_ids[]")?);
                }
                Request::Reorder { ordered }
            }
            "move" => {
                let [category, direction] = root.fields(["category", "direction"]);
                let direction = text(direction, "direction")?;
                Request::Move {
                    category: positive_id(category, "category")?,
                    direction: Direction::parse(&direction).ok_or("\"direction\" must be \"up\" or \"down\"")?,
                }
            }
            "preference" => Request::Preference {
                value: PreferenceValue::parse(&text(root.fields(["value"])[0], "value")?),
            },
            "create_disabled" => {
                let [claims, fingerprint, intent] = root.fields(["claims", "fingerprint", "intent"]);
                let claims = claims.filter(Node::is_object).ok_or("\"claims\" must be an object")?;
                let [operation_id, generation, owner_key, operation_type, target_scope, deadline, capability] =
                    claims.fields([
                        "operation_id",
                        "generation",
                        "owner_key",
                        "operation_type",
                        "target_scope",
                        "admission_deadline",
                        "capability",
                    ]);
                let capability = match text(capability, "claims.capability")?.as_str() {
                    "deliver" => Capability::Deliver,
                    "verify" => Capability::Verify,
                    _ => return Err("\"claims.capability\" must be \"deliver\" or \"verify\"".to_owned()),
                };
                let claims = Claims::new(
                    &text(operation_id, "claims.operation_id")?,
                    &text(generation, "claims.generation")?,
                    &text(owner_key, "claims.owner_key")?,
                    &text(operation_type, "claims.operation_type")?,
                    &text(target_scope, "claims.target_scope")?,
                    positive_id(deadline, "claims.admission_deadline")?,
                    capability,
                )?;
                if claims.project() != project {
                    return Err("the claims' scope names another project than the specification".to_owned());
                }
                let fingerprint = fingerprint.filter(Node::is_object).ok_or("\"fingerprint\" must be an object")?;
                let [version, digest] = fingerprint.fields(["version", "digest"]);
                let fingerprint = Fingerprint::new(
                    positive_id(version, "fingerprint.version")?,
                    &text(digest, "fingerprint.digest")?,
                )?;
                let intent = intent.filter(Node::is_object).ok_or("\"intent\" must be an object")?;
                let [display_name, directory_slug] = intent.fields(["display_name", "directory_slug"]);
                let intent = Intent {
                    display_name: text(display_name, "intent.display_name")?,
                    directory_slug: text(directory_slug, "intent.directory_slug")?,
                };
                #[cfg(target_os = "linux")]
                if let SpecificationAuthority::Authorized(bound) = admission {
                    let Bound::Creation(creation) = bound else {
                        return Err("a keyed creation is accepted only under its request's own creation authority".to_owned());
                    };
                    let parts = crate::authentication::admission::CreationParts {
                        owner_key: &text(owner_key, "claims.owner_key")?,
                        operation_id: claims.operation_id(),
                        generation: &text(generation, "claims.generation")?,
                        operation_type: &text(operation_type, "claims.operation_type")?,
                        target_scope: &text(target_scope, "claims.target_scope")?,
                        admission_deadline: positive_id(deadline, "claims.admission_deadline")?,
                        capability: match capability {
                            Capability::Deliver => "deliver",
                            Capability::Verify => "verify",
                        },
                        fingerprint_version: positive_id(version, "fingerprint.version")?,
                        fingerprint: &text(digest, "fingerprint.digest")?,
                        display_name: &intent.display_name,
                        directory_slug: &intent.directory_slug,
                    };
                    if !creation.binds(&parts) {
                        return Err("the keyed creation is not the one its request's authority verified".to_owned());
                    }
                }
                Request::CreateDisabled { claims, fingerprint, intent }
            }
            _ => {
                return Err(format!(
                    "unsupported category catalogue operation {:?}",
                    crate::specification::shown(&operation)
                ));
            }
        };
        if matches!(admission, SpecificationAuthority::Authorized(Bound::Creation(_))) && !matches!(request, Request::CreateDisabled { .. }) {
            return Err("a creation authority binds only a keyed creation".to_owned());
        }
        Ok(Specified { project, request })
    }
}

/// What a stable original result resolves to, as an outcome reports it:
/// the category itself is the outcome's one reported category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Resolved {
    Available(i64),
    Deleted,
    Unavailable,
}

/// A keyed creation's ledger disposition, as the web layer presents it.
#[derive(Debug)]
struct Keyed {
    operation_id: String,
    /// `committed`, `rejected`, `closed`, `historical`, `replaced-timeline`,
    /// `expired`, `missing`, `payload-mismatch`, `unverified`, `not-found`,
    /// or, for an infrastructure failure, `admission-failed`,
    /// `execution-failed` (known not to have committed; the accepted
    /// operation stays retryable) or `outcome-unknown`.
    disposition: &'static str,
    /// Whether the admission bound the payload now.
    newly_bound: bool,
    /// Whether the receipt was resolved before this delivery's completion:
    /// first-commit work belongs only to a delivery that is not a replay.
    replayed: bool,
    state: Option<String>,
    outcome_code: Option<String>,
    result: Option<Resolved>,
}

/// What a catalogue job established, retained as its result.
#[derive(Debug)]
pub struct ManagementOutcome {
    operation: &'static str,
    project: i64,
    /// `committed`, `refused`, `failed` (certainly not committed),
    /// `uncertain` (may have committed) or `stopped` (before any attempt).
    outcome: &'static str,
    refusal: Option<&'static str>,
    fields: Vec<FieldError>,
    /// The one category the outcome reports, with no directory slug.
    category: Option<CategoryRow>,
    changed: Option<bool>,
    count: Option<usize>,
    preference: Option<StoredPreference>,
    /// A keyed creation's transaction was attempted again after an attempt
    /// whose commit may have applied: the commit reported rests on the
    /// ledger records the next attempt read. Never set for an unkeyed
    /// decision, which is never attempted again after such a commit.
    recovered: bool,
    keyed: Option<Keyed>,
    failure: Option<String>,
}

impl ManagementOutcome {
    fn new(operation: &'static str, project: i64) -> ManagementOutcome {
        ManagementOutcome {
            operation,
            project,
            outcome: "failed",
            refusal: None,
            fields: Vec::new(),
            category: None,
            changed: None,
            count: None,
            preference: None,
            recovered: false,
            keyed: None,
            failure: None,
        }
    }

    fn definite(&self) -> bool {
        matches!(self.outcome, "committed" | "refused")
    }

    fn refused(&mut self, refused: Refused) {
        self.outcome = "refused";
        self.refusal = Some(refused.code());
        if let Refused::Invalid(fields) = refused {
            self.fields = fields;
        }
    }

    /// The heap it holds, each allocation at its capacity: what
    /// [`RETAINED_BYTES`] bounds once it is retained.
    #[cfg(test)]
    fn heap(&self) -> u64 {
        use crate::specification::{string, vec};
        let text = |value: &Option<String>| value.as_ref().map_or(0, string);
        allocated(size_of::<ManagementOutcome>() + 2 * size_of::<usize>())
            + vec(&self.fields)
            + self.category.as_ref().map_or(0, |row| string(&row.display_name))
            + self.preference.as_ref().map_or(0, |preference| string(&preference.mode))
            + text(&self.failure)
            + self
                .keyed
                .as_ref()
                .map_or(0, |keyed| string(&keyed.operation_id) + text(&keyed.state) + text(&keyed.outcome_code))
    }
}

/// `text` within [`MAX_DETAIL_BYTES`], written into storage of exactly that
/// capacity made once: text past it is cut at a character boundary and the
/// cut marked where the marker fits.
fn bounded(text: fmt::Arguments<'_>) -> String {
    let mut detail = String::with_capacity(MAX_DETAIL_BYTES);
    let _ = fmt::Write::write_fmt(&mut Within(&mut detail), text);
    detail
}

/// Writes into a string only within [`MAX_DETAIL_BYTES`], never growing it.
struct Within<'s>(&'s mut String);

impl fmt::Write for Within<'_> {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        const CUT: &str = "...";
        let room = MAX_DETAIL_BYTES - self.0.len();
        if part.len() <= room {
            self.0.push_str(part);
            return Ok(());
        }
        let mut end = room.saturating_sub(CUT.len());
        while !part.is_char_boundary(end) {
            end -= 1;
        }
        self.0.push_str(&part[..end]);
        if self.0.len() + CUT.len() <= MAX_DETAIL_BYTES {
            self.0.push_str(CUT);
        }
        Err(fmt::Error)
    }
}

fn row_json(row: &CategoryRow) -> Value {
    json!({
        "id": row.id,
        "project_id": row.project_id,
        "display_name": row.display_name,
        "display_order": row.display_order,
        "enabled": row.enabled,
    })
}

fn result_json(result: Resolved) -> Value {
    match result {
        Resolved::Available(id) => json!({ "state": "available", "category_id": id }),
        Resolved::Deleted => json!({ "state": "deleted" }),
        Resolved::Unavailable => json!({ "state": "unavailable" }),
    }
}

/// The job's retained result as the job reply reports it, under [`KIND`]
/// (see "Delivery" in the module documentation).
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<ManagementOutcome>()?;
    let fields: Map<String, Value> = outcome
        .fields
        .iter()
        .map(|error| (error.field.to_owned(), Value::from(error.message)))
        .collect();
    let mut summary = json!({
        "operation": outcome.operation,
        "project_id": outcome.project,
        "outcome": outcome.outcome,
        "refusal": outcome.refusal,
        "fields": if fields.is_empty() { Value::Null } else { Value::Object(fields) },
        "category": outcome.category.as_ref().map(row_json),
        "changed": outcome.changed,
        "count": outcome.count,
        "preference": outcome.preference.as_ref().map(|p| json!({ "mode": p.mode, "category_id": p.category_id })),
        "recovered": outcome.recovered,
        "failure": outcome.failure,
    });
    if let Some(keyed) = &outcome.keyed {
        summary["keyed"] = json!({
            "operation_id": keyed.operation_id,
            "disposition": keyed.disposition,
            "newly_bound": keyed.newly_bound,
            "replayed": keyed.replayed,
            "state": keyed.state,
            "outcome_code": keyed.outcome_code,
            "result": keyed.result.map(result_json),
        });
    }
    Some(json!({ KIND: summary }))
}

/// The database command a [`Managing`] waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    /// The request's one transaction: a rename, disablement, reorder, move
    /// or preference.
    Decide,
    /// A keyed creation's admission transaction.
    Admit,
    /// A keyed creation's completion transaction.
    Complete,
}

/// A catalogue job: decodes its specification, reserves its database
/// request unit and the structure its request holds, and waits for the
/// write owner's transactions.
pub struct Managing {
    composition: Arc<Composition>,
    grant: String,
    specified: Option<Specified>,
    /// The database request unit, held between two commands.
    request: Option<Reservation>,
    /// The structure capacity, held from the reservation until the job ends.
    held: Option<Reservation>,
    pending: Option<Pending>,
    outcome: Option<ManagementOutcome>,
    /// The specification claim, held from the decoding until the structure
    /// capacity is: declared last, so a drop frees what it covers first.
    decoded: Option<Reservation>,
}

impl Managing {
    pub fn new(composition: Arc<Composition>, grant: String) -> Managing {
        Managing {
            composition,
            grant,
            specified: None,
            request: None,
            held: None,
            pending: None,
            outcome: None,
            decoded: None,
        }
    }

    fn start(mut self: Box<Self>, specification: crate::jobs::Specification) -> Next {
        let specified = match Specified::parse_admitted(&specification.bytes, &self.grant, specification.admission) {
            Ok(specified) => specified,
            Err(error) => return Next::Done(Err(bounded(format_args!("{error}")))),
        };
        let crate::jobs::Specification { reservation, bytes, .. } = specification;
        drop(bytes);
        self.decoded = reservation;
        let structure = FIXED_BYTES + specified.request.held_bytes();
        let mut outcome = ManagementOutcome::new(specified.request.name(), specified.project);
        if let Request::CreateDisabled { claims, .. } = &specified.request {
            // A keyed creation reports its ledger disposition from here on.
            outcome.keyed = Some(Keyed {
                operation_id: claims.operation_id().to_owned(),
                disposition: "admission-failed",
                newly_bound: false,
                replayed: false,
                state: None,
                outcome_code: None,
                result: None,
            });
        }
        self.outcome = Some(outcome);
        self.specified = Some(specified);
        Next::Await(
            self,
            Wait::Reserve {
                class: Class::Ordinary,
                needs: vec![
                    (Resource::DatabaseRequests, Need::count(1)),
                    (Resource::Structures, Need::new(0, structure)),
                ],
            },
        )
    }

    fn reserved(mut self: Box<Self>, mut reservation: Reservation) -> Next {
        drop(self.decoded.take());
        let first = match self.specified.as_ref().map(|specified| &specified.request) {
            Some(Request::CreateDisabled { .. }) => Pending::Admit,
            Some(_) => Pending::Decide,
            None => return Next::Done(Err("the request was not validated".to_owned())),
        };
        match reservation.split(Resource::DatabaseRequests, Need::count(1)) {
            Ok(request) => {
                self.request = Some(request);
                self.held = Some(reservation);
                self.send(first)
            }
            Err(_) => Next::Done(Err("the reservation holds no database request unit".to_owned())),
        }
    }

    fn send(mut self: Box<Self>, pending: Pending) -> Next {
        let Some(reservation) = self.request.take() else {
            return Next::Done(Err("the job holds no database request unit".to_owned()));
        };
        self.pending = Some(pending);
        Next::Await(
            self,
            Wait::Write {
                class: WriteClass::Ordinary,
                reservation,
            },
        )
    }

    fn outcome(&mut self) -> &mut ManagementOutcome {
        self.outcome.get_or_insert_with(|| ManagementOutcome::new("unknown", 0))
    }

    fn end(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let outcome = self.outcome.take().unwrap_or_else(|| ManagementOutcome::new("unknown", 0));
        let settled = execution.settle_processing(
            &format!("category catalogue {} of project {}", outcome.operation, outcome.project),
            outcome.definite(),
            outcome.failure.as_deref(),
            || Some(format!("the category catalogue {} ended {}", outcome.operation, outcome.outcome)),
        );
        execution.retain(Arc::new(outcome));
        Next::Done(settled)
    }

    /// A transaction that did not commit: `failed` when it certainly did
    /// not, `uncertain` when it may have. Nothing is attempted again here,
    /// and an unkeyed decision's uncertainty is never resolved by a later
    /// read (see "Lost confirmations").
    fn unwritten(
        mut self: Box<Self>,
        execution: &Execution<'_>,
        pending: Pending,
        disposition: Disposition,
        not_committed: WriteOutcome,
    ) -> Next {
        let uncertain = disposition == Disposition::Uncertain;
        let outcome = self.outcome();
        let (operation, name) = (outcome.operation, disposition.name());
        outcome.outcome = if uncertain { "uncertain" } else { "failed" };
        outcome.failure = Some(match &not_committed {
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => bounded(format_args!(
                "the {operation} transaction did not commit ({name}): {}",
                fault.detail
            )),
            WriteOutcome::NotAttempted(refusal) => bounded(format_args!(
                "the {operation} transaction did not commit ({name}): not attempted: {refusal:?}"
            )),
            WriteOutcome::Committed(_) => bounded(format_args!("the {operation} transaction did not commit ({name})")),
        });
        drop(not_committed);
        if let Some(keyed) = outcome.keyed.as_mut() {
            keyed.disposition = match (pending, uncertain) {
                (_, true) => "outcome-unknown",
                (Pending::Admit, false) => "admission-failed",
                (_, false) => "execution-failed",
            };
        }
        self.end(execution)
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let Some(pending) = self.pending.take() else {
            return Next::Done(Err("a write completed that the job did not wait for".to_owned()));
        };
        let disposition = written.disposition();
        let recovered = written.uncertain;
        let Written { outcome, reservation, .. } = written;
        self.request = Some(reservation);
        let decision = match outcome {
            WriteOutcome::Committed(decision) => decision,
            not_committed => return self.unwritten(execution, pending, disposition, not_committed),
        };
        let missing = |what: &str| Next::Done(Err(format!("the {what} decided nothing")));
        match pending {
            Pending::Decide => {
                let operation = self.outcome().operation;
                let outcome = self.outcome();
                outcome.recovered = recovered;
                match operation {
                    "rename" | "disable" => match decision.take::<Decided<Changed>>() {
                        Some(Ok(changed)) => {
                            outcome.outcome = "committed";
                            outcome.changed = Some(changed.changed);
                            outcome.category = Some(changed.category);
                        }
                        Some(Err(refused)) => outcome.refused(refused),
                        None => return missing("decision"),
                    },
                    "reorder" => match decision.take::<Decided<Reordered>>() {
                        Some(Ok(reordered)) => {
                            outcome.outcome = "committed";
                            outcome.changed = Some(reordered.changed);
                            outcome.count = Some(reordered.count);
                        }
                        Some(Err(refused)) => outcome.refused(refused),
                        None => return missing("reorder"),
                    },
                    "move" => match decision.take::<Decided<Moved>>() {
                        Some(Ok(moved)) => {
                            outcome.outcome = "committed";
                            outcome.changed = Some(moved.changed);
                            outcome.count = Some(moved.count);
                        }
                        Some(Err(refused)) => outcome.refused(refused),
                        None => return missing("move"),
                    },
                    "preference" => match decision.take::<Decided<StoredPreference>>() {
                        Some(Ok(stored)) => {
                            outcome.outcome = "committed";
                            outcome.preference = Some(stored);
                        }
                        Some(Err(refused)) => outcome.refused(refused),
                        None => return missing("preference"),
                    },
                    _ => return missing("operation"),
                }
                self.end(execution)
            }
            Pending::Admit => match decision.take::<CreationAdmission>() {
                Some(CreationAdmission::Admitted { newly_bound }) => {
                    if let Some(keyed) = self.outcome().keyed.as_mut() {
                        keyed.newly_bound = newly_bound;
                    }
                    self.send(Pending::Complete)
                }
                Some(admission) => {
                    let disposition = admission.name();
                    let receipt = match admission {
                        CreationAdmission::Terminal(receipt) | CreationAdmission::Timeline(Some(receipt)) => Some(receipt),
                        _ => None,
                    };
                    self.keyed_receipt(disposition, receipt, recovered);
                    self.end(execution)
                }
                None => missing("admission"),
            },
            Pending::Complete => match decision.take::<CreationCompletion>() {
                Some(CreationCompletion::Committed(row)) => {
                    let outcome = self.outcome();
                    outcome.outcome = "committed";
                    if let Some(keyed) = outcome.keyed.as_mut() {
                        keyed.disposition = "committed";
                        keyed.replayed = false;
                        keyed.state = Some("committed".to_owned());
                        keyed.result = Some(Resolved::Available(row.id));
                    }
                    outcome.category = Some(row);
                    self.end(execution)
                }
                Some(CreationCompletion::Rejected { code, fields }) => {
                    let outcome = self.outcome();
                    outcome.outcome = "refused";
                    outcome.refusal = Some(code);
                    outcome.fields = fields;
                    if let Some(keyed) = outcome.keyed.as_mut() {
                        keyed.disposition = "rejected";
                        keyed.replayed = false;
                        keyed.state = Some("rejected".to_owned());
                        keyed.outcome_code = Some(code.to_owned());
                    }
                    self.end(execution)
                }
                Some(CreationCompletion::Timeline(receipt)) => {
                    let disposition = if receipt.is_some() { "historical" } else { "replaced-timeline" };
                    self.keyed_receipt(disposition, receipt, recovered);
                    self.end(execution)
                }
                Some(CreationCompletion::Missing) => {
                    self.keyed_receipt("missing", None, recovered);
                    self.end(execution)
                }
                Some(CreationCompletion::PayloadMismatch) => {
                    self.keyed_receipt("payload-mismatch", None, recovered);
                    self.end(execution)
                }
                Some(CreationCompletion::Terminal(receipt)) => {
                    self.keyed_receipt("terminal", Some(receipt), recovered);
                    self.end(execution)
                }
                None => missing("completion"),
            },
        }
    }

    /// Records a keyed creation that ended without this delivery's own
    /// commit or refusal: a replayed receipt, historical evidence or a
    /// disposition that executes nothing. A receipt resolved while an
    /// earlier attempt of this delivery was uncertain may be that attempt's
    /// own commit, which only the records establish: it is a replay.
    fn keyed_receipt(&mut self, disposition: &'static str, receipt: Option<Receipt>, recovered: bool) {
        let outcome = self.outcome();
        outcome.recovered = recovered;
        let Some(keyed) = outcome.keyed.as_mut() else {
            return;
        };
        keyed.replayed = true;
        keyed.disposition = disposition;
        let Some(receipt) = receipt else {
            outcome.outcome = "refused";
            outcome.refusal = Some(disposition);
            return;
        };
        if disposition == "terminal" {
            keyed.disposition = match receipt.state.as_str() {
                "committed" => "committed",
                "rejected" => "rejected",
                _ => "closed",
            };
        }
        outcome.outcome = match (disposition, receipt.state.as_str()) {
            ("terminal", "committed") => "committed",
            _ => "refused",
        };
        if outcome.outcome == "refused" {
            outcome.refusal = Some(keyed.disposition);
        }
        let (result, category) = match receipt.result {
            Some(CreationResult::Available(row)) => (Some(Resolved::Available(row.id)), Some(row)),
            Some(CreationResult::Deleted) => (Some(Resolved::Deleted), None),
            Some(CreationResult::Unavailable) => (Some(Resolved::Unavailable), None),
            None => (None, None),
        };
        keyed.result = result;
        keyed.state = Some(receipt.state);
        keyed.outcome_code = receipt.outcome_code;
        if category.is_some() {
            outcome.category = category;
        }
    }
}

impl Continuation for Managing {
    fn kind(&self) -> &'static str {
        KIND
    }

    /// The incoming specification and everything its decoding holds at
    /// once: decoded from its spans with no tree of the document, with at
    /// most its own texts copied and, for a reorder, one 8-byte identifier
    /// per at least two bytes of its array's text, in storage of exactly
    /// their number, within the Archive decoding claim of its size
    /// (`specification::archive_claim`, five bytes per byte).
    fn specification_claim(&self, declared: Declared) -> u64 {
        crate::specification::archive_claim(declared.bytes)
    }

    /// Database-only: no project grant and no footprint, so nothing of the
    /// project is excluded and no physical call is ever authorized.
    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: None,
            phase: match self.pending {
                Some(Pending::Decide) => "decide",
                Some(Pending::Admit) => "admit",
                Some(Pending::Complete) => "complete",
                None => "between",
            },
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Authorized(specification) => self.start(specification),
            Completion::Started | Completion::Resumed | Completion::Joined => {
                Next::Done(Err("a category catalogue job is admitted only gated".to_owned()))
            }
            Completion::Reserved(reservation) => self.reserved(reservation),
            Completion::Unreservable(exhausted) => Next::Done(Err(format!(
                "the catalogue job's capacity can never be reserved: {exhausted}"
            ))),
            Completion::Stopped | Completion::Retired => {
                self.outcome().outcome = "stopped";
                self.end(execution)
            }
            Completion::Written(written) => self.written(execution, written),
            Completion::Claimed | Completion::Settled | Completion::Unowned | Completion::Unauthorized | Completion::Authenticated(_) => {
                Next::Done(Err("a category catalogue job waits for no claim or settlement".to_owned()))
            }
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let not_pending = || PersistenceError::Conflict("the catalogue job has no pending command".to_owned());
        let specified = self.specified.as_ref().ok_or_else(not_pending)?;
        let project = specified.project;
        match (self.pending.ok_or_else(not_pending)?, &specified.request) {
            (Pending::Decide, Request::Rename { category, display_name }) => {
                w.rename_category(project, *category, display_name).map(Decision::new)
            }
            (Pending::Decide, Request::Disable { category }) => w.disable_category(project, *category).map(Decision::new),
            (Pending::Decide, Request::Reorder { ordered }) => w.reorder_categories(project, ordered).map(Decision::new),
            (Pending::Decide, Request::Move { category, direction }) => {
                w.move_category(project, *category, *direction).map(Decision::new)
            }
            (Pending::Decide, Request::Preference { value }) => {
                w.set_project_preference(project, value.clone()).map(Decision::new)
            }
            (Pending::Admit, Request::CreateDisabled { claims, fingerprint, .. }) => {
                w.admit_category_creation(claims, fingerprint).map(Decision::new)
            }
            (Pending::Complete, Request::CreateDisabled { claims, fingerprint, intent }) => {
                w.complete_category_creation(claims, fingerprint, intent).map(Decision::new)
            }
            _ => Err(not_pending()),
        }
    }

    /// Only a keyed creation's transactions recognize their own committed
    /// effect from the records (see "Lost confirmations").
    fn retries_uncertain(&self) -> bool {
        matches!(self.pending, Some(Pending::Admit | Pending::Complete))
    }
}

#[cfg(test)]
mod tests;
