//! Native business registration of category deletions (L2, AR-03): the
//! identification of a category deletion operation, the durable eligibility
//! of its registration round (L2-D1) and the category's catalogue mutation,
//! written in the same transaction as the round's receipt and settlement.
//!
//! **Identification** (RC-02 Finding 3). Category policy applies only to an
//! operation positively identified as a category deletion ([`identify`]):
//! its label, its recorded context naming the project, the category and its
//! directory, exactly one capture member of that directory carrying the same
//! context. A deletion still `preparing` has no member yet (its intent is
//! recorded, all at once, as it moves to `executing`), so it is identified
//! with none, and only with none. An operation that is not labelled a
//! category deletion and records no category context anywhere is generic,
//! and keeps the generic recovery rules whatever the shape of its items.
//! Anything in between is malformed category evidence, which is never
//! registered, restored or disposed of, on the category's authority or on
//! the generic one: it stays unresolved. Identifying a preparation authorizes
//! only what a preparation's records allow (its private directory's
//! removal), never a round.
//!
//! **Guards.** Every generic entry that would issue, request again or
//! register a round, or dispose of a retained entry, asks [`withheld`]
//! first, in its own transaction, before it changes anything: malformed
//! evidence is refused there, and so is a category deletion, whose round
//! only its own eligibility transition issues and only
//! [`Write::register_category`] registers, historical ones included. A
//! receipt already committed is still recognized and settled as it stands.
//!
//! **Eligibility** (L2-D1, RC-02 Finding 2). An operation whose context
//! carries `"version": 2` is governed by the eligibility contract: its round
//! becomes actionable only through [`Write::complete_category`], given what
//! the operation established about the directory: absent (its capture's own
//! lookup, recorded `not_applied` and kept pending under the admitted
//! protection) or captured and inspected empty in its retention slot. A
//! captured directory inspected nonempty has its round issued and closed in
//! the same transaction, so no actionable permit ever exists for it, and the
//! operation moves to `cleanup`, where recovery restores the directory. The
//! generic issue ([`Write::issue_registration`]) refuses every category
//! deletion (see "Guards"), and the reissue and reattempt entries refuse
//! every category round as a removal round. The
//! observation must describe the member's records exactly, on a first
//! completion and on its replay alike: a member neither absent nor captured
//! is completed only as [`Eligibility::Unobserved`]. The
//! version names the contract; only the issued round establishes that the
//! observation was made.
//!
//! An unversioned (historical) operation never inherits that guarantee: its
//! issued round proves nothing about emptiness, and its records name neither
//! the project directory nor the ownership it was executed under (L2-D2), so
//! matching the project's current identifier proves nothing about the
//! directory now present. [`Write::register_category`] therefore never
//! registers its uncommitted round; a committed receipt of it stays
//! authoritative, and everything else of it stays unresolved.
//!
//! Identification is bounded whatever the operation's size: the first two
//! members are read, and one `EXISTS` query tells whether any later member
//! names a category deletion ([`Write::identified`]).
//!
//! **Registration.** The business decisions and rows are kept the same as
//! the application's own non-native category deletion (`deleteCategoryRows`,
//! `src/services/project-asset-category-service.js`):
//! the category must still name the captured directory and have no
//! referencing asset, present or missing; the project's matching default
//! category preference is reset to `inherit`; the row is deleted and the
//! remaining categories' order compacted to `0..n` in `display_order, id`
//! order, updating only rows whose position changes. A category already gone
//! commits deleting nothing (`{"deleted":0}`); a missing project, a changed
//! original binding (L2-D2) or a malformed round is never that success. A
//! business refusal rolls the rows back and closes the round in the same
//! transaction (C1B-D1), so no delayed request can commit it; a database
//! failure is an error, never a refusal (REG-01).
//!
//! The database-only management of an existing project's categories and
//! the keyed creation of a disabled category (L3-D2) are [`management`] and
//! [`ledger`]; the creation of a category's directory, by an enabled Add or
//! an enablement (L3-D1), is [`creation`], identified here beside the
//! deletion so that every guard withholds both from the generic rules.

pub mod creation;
pub mod ledger;
pub mod management;

use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value};

use super::generated::Registered;
use super::records::{Effect, ItemRecord, ItemState, OperationId, OperationRecord, Phase, Write};
use super::registration::{CLOSED_PERMIT, RegistrationRequest};
use super::{PersistenceError, Store};

/// The operation label of a category deletion.
pub const LABEL: &str = "Category deletion";
/// The member of a recorded context that names a category deletion.
pub const CONTEXT: &str = "category_deletion";
/// The context version of the eligibility contract (L2-D1) and of the
/// original binding (L2-D2).
pub const VERSION: u64 = 2;
/// The length of a project directory ownership token.
const TOKEN_BYTES: usize = 64;

/// The original storage binding a versioned deletion recorded (L2-D2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Original {
    /// The project directory beneath the projects root it was admitted in.
    pub directory: String,
    /// The project directory ownership token it was admitted under.
    pub owner: String,
}

/// A positively identified category deletion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub project_id: i64,
    pub category_id: i64,
    pub slug: String,
    /// `None` for a historical operation, which recorded neither the
    /// eligibility contract nor its original binding.
    pub original: Option<Original>,
}

/// What an operation's records establish it is (see "Identification").
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Identified {
    Category(Binding),
    /// A category directory creation (`creation`, L3-D1): governed by its
    /// own completion, registration and compensation, never by the generic
    /// rules or the deletion's.
    Creation(creation::Creation),
    Generic,
    Malformed(String),
}

impl Identified {
    pub fn category(&self) -> Option<&Binding> {
        match self {
            Identified::Category(binding) => Some(binding),
            _ => None,
        }
    }

    /// Whether the operation is governed by the eligibility contract.
    pub fn versioned(&self) -> bool {
        self.category().is_some_and(|binding| binding.original.is_some())
    }
}

/// One plain path component, as a category directory and a project
/// directory are.
pub fn plain_component(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', '\0']) && name != "." && name != ".."
}

/// The category deletion a context names, if it names one validly.
fn binding(context: &Map<String, Value>) -> Result<Binding, String> {
    let positive = |key: &str| {
        context
            .get(key)
            .and_then(Value::as_i64)
            .filter(|id| *id > 0)
            .ok_or_else(|| format!("its {key} is not a positive integer"))
    };
    let project_id = positive("project_id")?;
    let category_id = positive("category_id")?;
    let slug = context
        .get("slug")
        .and_then(Value::as_str)
        .filter(|slug| plain_component(slug))
        .ok_or("its directory is not one plain path component")?;
    let original = match context.get("version") {
        None => None,
        Some(version) if version.as_u64() == Some(VERSION) => {
            let directory = context
                .get("project_directory")
                .and_then(Value::as_str)
                .filter(|directory| plain_component(directory))
                .ok_or("its original project directory is not one plain path component")?;
            let owner = context
                .get("owner")
                .and_then(Value::as_str)
                .filter(|owner| {
                    owner.len() == TOKEN_BYTES && owner.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
                .ok_or("its original ownership token is malformed")?;
            Some(Original {
                directory: directory.to_owned(),
                owner: owner.to_owned(),
            })
        }
        Some(_) => return Err("its context version is not one this worker knows".to_owned()),
    };
    Ok(Binding {
        project_id,
        category_id,
        slug: slug.to_owned(),
        original,
    })
}

/// The `category_deletion` object of a recorded context: `Ok(None)` where
/// the context names none (absent, or not a JSON object naming it, as other
/// producers' contexts are), `Err` where it names one that is not an object.
fn category_context(context: Option<&str>) -> Result<Option<Map<String, Value>>, ()> {
    let Some(value) = context.and_then(|text| serde_json::from_str::<Value>(text).ok()) else {
        return Ok(None);
    };
    match value.get(CONTEXT) {
        None => Ok(None),
        Some(Value::Object(object)) => Ok(Some(object.clone())),
        Some(_) => Err(()),
    }
}

/// One member as identification reads it.
pub struct Member<'a> {
    pub ordinal: u32,
    pub effect: Effect,
    pub path: &'a str,
    pub context: Option<&'a str>,
}

/// Whether a recorded context names a category deletion at all, validly or
/// not. The same reading as [`LATER_NAMED`] makes in SQL.
fn names_category(context: Option<&str>) -> bool {
    !matches!(category_context(context), Ok(None))
}

/// Whether any member after the first two of operation `?1` records a
/// context naming a category deletion: [`names_category`] in one bounded
/// query, so contradictory evidence anywhere in the operation is seen
/// without its items being read.
const LATER_NAMED: &str = "SELECT EXISTS (SELECT 1 FROM native_operation_items
     WHERE operation_id = ?1 AND ordinal >= 2
       AND json_valid(registration_context)
       AND json_type(registration_context, '$.category_deletion') IS NOT NULL)";

/// Identifies the operation `label` of `project_id` in `phase` with the
/// recorded context `context` and its items `members` (see
/// "Identification"). Only the first two members are read: a category
/// deletion has one, or none while `preparing`. `later` tells whether any
/// further member's context names a category deletion, which no generic
/// operation records.
pub fn identify_parts<'a>(
    label: &str,
    project_id: Option<i64>,
    phase: Phase,
    context: Option<&str>,
    members: impl IntoIterator<Item = Member<'a>>,
    later: bool,
) -> Identified {
    let malformed = |why: &str| Identified::Malformed(format!("malformed category deletion evidence: {why}"));
    let operation = category_context(context);
    let mut members = members.into_iter();
    let first = members.next();
    let second = members.next();
    let first_context = first.as_ref().map(|member| category_context(member.context));
    let second_names = second.as_ref().is_some_and(|member| names_category(member.context));
    if label == creation::LABEL {
        // A creation records no deletion context anywhere.
        let named = !matches!(operation, Ok(None))
            || first_context.as_ref().is_some_and(|context| !matches!(context, Ok(None)))
            || second_names;
        if named {
            return malformed("a category deletion context is recorded on a category creation");
        }
        return creation::identify_parts(project_id, phase, context, first.into_iter().chain(second), later);
    }
    if label != LABEL {
        let named = creation::names_creation(context)
            || !matches!(operation, Ok(None))
            || first_context.as_ref().is_some_and(|context| !matches!(context, Ok(None)))
            || second_names
            || later;
        return if named {
            malformed("a category context is recorded on an operation that is not a category deletion")
        } else {
            Identified::Generic
        };
    }
    let Ok(Some(operation)) = operation else {
        return malformed("the operation's context names no category deletion");
    };
    let bound = match binding(&operation) {
        Ok(bound) => bound,
        Err(why) => return malformed(&why),
    };
    if project_id != Some(bound.project_id) {
        return malformed("the context names another project than the operation");
    }
    if phase == Phase::Preparing {
        return match (first, later) {
            (None, false) => Identified::Category(bound),
            _ => malformed("a preparing operation records members"),
        };
    }
    let (Some(member), None) = (first, second) else {
        return malformed("the operation does not have exactly one member");
    };
    if member.ordinal != 0 || member.effect != Effect::Capture || member.path != bound.slug {
        return malformed("its member is not the capture of the category's directory");
    }
    match first_context {
        Some(Ok(Some(item))) if item == operation => Identified::Category(bound),
        _ => malformed("its member's context is not the operation's"),
    }
}

/// [`identify_parts`] of a record and all of its items: a caller holding
/// only some of them identifies through the records ([`Write::identified`]).
pub fn identify(record: &OperationRecord, items: &[ItemRecord]) -> Identified {
    let later = items
        .iter()
        .skip(2)
        .any(|item| names_category(item.registration_context.as_deref()));
    identify_parts(
        &record.label,
        record.project_id,
        record.phase,
        record.registration_context.as_deref(),
        items.iter().map(|item| Member {
            ordinal: item.ordinal,
            effect: item.effect,
            path: &item.path,
            context: item.registration_context.as_deref(),
        }),
        later,
    )
}

/// What an operation established about its category directory, for the
/// eligibility of its round (L2-D1), or a historical round's revalidation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Eligibility {
    /// The capture's own lookup found nothing: recorded `not_applied` and
    /// kept pending.
    Absent,
    /// The captured directory, inspected in its retention slot, is empty.
    Empty,
    /// The captured directory, inspected in its retention slot, holds
    /// something: never registered.
    NotEmpty,
    /// Nothing was established: no inspection answered, or the capture did
    /// not complete. No round is issued.
    Unobserved,
}

/// What [`Write::complete_category`] established.
#[derive(Debug, PartialEq, Eq)]
pub enum Completion {
    /// The round is issued and actionable.
    Registering(RegistrationRequest),
    /// The round was issued and closed in one transaction: the operation is
    /// in `cleanup`, where its directory is restored.
    Closed,
    /// No round was issued; the operation is in this phase.
    Unregistered(Phase),
}

/// What the records hold of a category round's registration
/// ([`Write::category_standing`]).
#[derive(Debug, PartialEq, Eq)]
pub enum RoundRecord {
    /// Its receipt, under the request's permit, with its reply.
    Committed(String),
    /// Closed without a receipt: refused, or never eligible.
    Closed,
    /// Still `registering` under the request's permit: nothing committed.
    Registering,
    /// The records contradict the request.
    Contradicted(String),
}

/// Reads the operation's identifying facts and first two members from the
/// connection `conn`.
fn identified(conn: &rusqlite::Connection, id: &OperationId) -> Result<Option<Identified>, PersistenceError> {
    let operation: Option<(String, Option<i64>, String, Option<String>)> = conn
        .query_row(
            "SELECT label, project_id, phase, registration_context FROM native_operations WHERE operation_id = ?1",
            [id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((label, project_id, phase, context)) = operation else {
        return Ok(None);
    };
    let Some(phase) = Phase::parse(&phase) else {
        return Ok(Some(Identified::Malformed(format!("the operation records an unknown phase {phase:?}"))));
    };
    let mut statement = conn.prepare(
        "SELECT ordinal, effect, path, registration_context FROM native_operation_items
         WHERE operation_id = ?1 ORDER BY ordinal LIMIT 2",
    )?;
    let rows = statement
        .query_map([id.as_str()], |row| {
            Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, Option<String>>(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut members = Vec::with_capacity(rows.len());
    for (ordinal, effect, path, context) in &rows {
        let Some(effect) = Effect::parse(effect) else {
            return Ok(Some(Identified::Malformed(format!("item {ordinal} records an unknown effect"))));
        };
        members.push(Member {
            ordinal: *ordinal,
            effect,
            path,
            context: context.as_deref(),
        });
    }
    let later: bool = conn.query_row(LATER_NAMED, [id.as_str()], |row| row.get(0))?;
    Ok(Some(identify_parts(&label, project_id, phase, context.as_deref(), members, later)))
}

/// Why a generic entry must not issue, request again or register a round of
/// `id`, or dispose of what it retains (see "Guards"): malformed category
/// evidence, or a category deletion, whose round only its own transitions
/// issue and register. `None` for a generic operation, or one that does not
/// exist (which each entry refuses on its own terms).
pub(super) fn withheld(conn: &rusqlite::Connection, id: &OperationId) -> Result<Option<String>, PersistenceError> {
    Ok(match identified(conn, id)? {
        None | Some(Identified::Generic) => None,
        Some(Identified::Malformed(why)) => Some(format!("{}: {why}", id.as_str())),
        Some(Identified::Category(_)) => Some(format!(
            "{}: a category deletion's round is issued and registered only by its own settlement",
            id.as_str()
        )),
        Some(Identified::Creation(_)) => Some(format!(
            "{}: a category creation's round is issued and registered only by its own settlement",
            id.as_str()
        )),
    })
}

/// Whether the current catalogue still holds the original storage binding
/// `original` of a deletion of project `project_id` (L2-D2): the project's
/// directory is the recorded one and its ownership row, bound, names the
/// recorded owner. What the records alone tell; the directory's contained
/// marker is read only where an action is executed.
fn bound_in_records(conn: &rusqlite::Connection, project_id: i64, original: &Original) -> Result<bool, PersistenceError> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM projects AS project
             JOIN project_directory_ownership AS ownership ON ownership.project_id = project.id
             WHERE project.id = ?1 AND project.project_dir = ?2 AND ownership.state = 'bound' AND ownership.token = ?3",
            params![project_id, original.directory, original.owner],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Whether `id` is a positively identified category deletion, read from
/// `conn`: the only operation whose standalone-capture round is a removal
/// round (`registration::removal_round`).
pub(super) fn is_category(conn: &rusqlite::Connection, id: &OperationId) -> Result<bool, PersistenceError> {
    Ok(identified(conn, id)?.is_some_and(|identified| identified.category().is_some()))
}

/// The reply a committed category round's receipt keeps, as the
/// application's registration replied.
pub fn committed_reply(deleted: usize) -> String {
    format!(r#"{{"deleted":{deleted}}}"#)
}

/// A business refusal's reason: `<code>: <why>`, where `code` is the
/// refusal the deletion reports.
fn refusal(code: &str, why: impl std::fmt::Display) -> String {
    format!("{code}: {why}")
}

impl Write<'_> {
    /// What the records establish operation `id` is, read with a bounded
    /// query whatever its size (see "Identification"); `None` where it does
    /// not exist.
    pub fn identified(&self, id: &OperationId) -> Result<Option<Identified>, PersistenceError> {
        identified(self.conn, id)
    }

    /// The record and the one member of `id` once it is identified as a
    /// category deletion: no other operation's items are read here.
    fn category_member(&self, id: &OperationId) -> Result<(Identified, Option<(OperationRecord, ItemRecord)>), PersistenceError> {
        let Some(identified) = identified(self.conn, id)? else {
            return Err(PersistenceError::Conflict(format!("{}: does not exist", id.as_str())));
        };
        if identified.category().is_none() {
            return Ok((identified, None));
        }
        let record = self
            .operation(id)?
            .ok_or_else(|| PersistenceError::Conflict(format!("{}: does not exist", id.as_str())))?;
        // Identification read at most one member in this transaction: none
        // only while it is preparing, when nothing of a round applies yet.
        let item = self.items(id)?.into_iter().next().ok_or_else(|| {
            PersistenceError::Conflict(format!("{}: it records no member yet, so no round applies", id.as_str()))
        })?;
        Ok((identified, Some((record, item))))
    }

    /// Whether `id` is governed by the eligibility contract (L2-D1) and has
    /// an unregistered member the generic issue would take: then only
    /// [`Write::complete_category`] issues its round.
    pub fn category_eligibility_pending(&self, id: &OperationId) -> Result<bool, PersistenceError> {
        if !identified(self.conn, id)?.is_some_and(|identified| identified.versioned()) {
            return Ok(false);
        }
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM native_operation_items
                 WHERE operation_id = ?1 AND registered_round IS NULL
                   AND (state = 'applied' OR (state = 'not_applied' AND pending = 1))",
                [id.as_str()],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// The eligibility transition of a versioned category deletion (L2-D1):
    /// completes its execution, or decides an operation recovery left in
    /// `attention` with its member unregistered, from what the caller
    /// established about the directory (`observed`), checked against the
    /// member's records: [`Eligibility::Absent`] only for a capture recorded
    /// `not_applied` and pending, `Empty` and `NotEmpty` only for an applied
    /// capture that holds its retained entry. Eligible, the round is issued;
    /// `NotEmpty`, it is issued and closed together (no permit leaves this
    /// transaction); otherwise no round is issued and the operation moves to
    /// `attention` while its member is pending, or `cleanup`.
    ///
    /// A completion already committed (its confirmation lost) is recognized
    /// from exactly the state it left, given the same observation, and
    /// returned again without changing anything: an eligible round
    /// `registering` under its permit with its member; a nonempty capture's
    /// round closed with its member, still in `cleanup`; or an unregistered
    /// member that is no longer pending (a refused, withheld or stopped
    /// capture) in `cleanup` with no round issued. Any other state, or an
    /// observation that does not describe it, is a conflict, never a
    /// completion.
    pub fn complete_category(&self, id: &OperationId, observed: Eligibility) -> Result<Completion, PersistenceError> {
        let conflict = |why: &str| PersistenceError::Conflict(format!("{}: {why}", id.as_str()));
        let state = self.operation_state(id)?;
        let (identified, member) = self.category_member(id)?;
        let Some((_, item)) = member.filter(|_| identified.versioned()) else {
            return Err(conflict("is not a category deletion governed by the eligibility contract"));
        };
        if item.state == ItemState::Planned {
            return Err(conflict("its capture's outcome is not recorded, so its execution cannot complete"));
        }
        let absent = item.state == ItemState::NotApplied && item.pending;
        let captured = item.state == ItemState::Applied && item.retained_slot.is_some() && item.retained_kind.is_some();
        let unmatched = || {
            conflict(&format!(
                "{observed:?} does not describe its completed eligibility (phase {}, capture recorded {})",
                state.phase,
                item.state.as_str()
            ))
        };
        let from = match state.phase.as_str() {
            "executing" => Phase::Executing,
            "attention" if item.registered_round.is_none() => Phase::Attention,
            "registering" if item.registered_round == Some(state.round) => {
                let eligible = (observed == Eligibility::Absent && absent) || (observed == Eligibility::Empty && captured);
                if !eligible {
                    return Err(unmatched());
                }
                return Ok(Completion::Registering(RegistrationRequest {
                    operation_id: id.clone(),
                    generation: state.generation,
                    round: state.round,
                    permit_token: state.permit_token.ok_or_else(|| conflict("registers without a permit"))?,
                }));
            }
            "cleanup" if state.permit_token.as_deref() == Some(CLOSED_PERMIT) && item.registered_round == Some(state.round) => {
                if observed != Eligibility::NotEmpty || !captured {
                    return Err(unmatched());
                }
                return Ok(Completion::Closed);
            }
            // Left only by an observation that issued nothing, which is
            // `Unobserved` whatever the capture recorded.
            "cleanup" if state.round == 0 && item.registered_round.is_none() && !item.pending => {
                if observed != Eligibility::Unobserved {
                    return Err(unmatched());
                }
                return Ok(Completion::Unregistered(Phase::Cleanup));
            }
            phase => return Err(conflict(&format!("cannot complete its eligibility from phase {phase}"))),
        };
        // A capture neither absent nor captured (refused, stopped, withheld
        // or uncertain) establishes nothing: only `Unobserved` describes it.
        let issue = match observed {
            Eligibility::Absent if absent => true,
            Eligibility::Empty | Eligibility::NotEmpty if captured => true,
            Eligibility::Unobserved => false,
            observed => {
                return Err(conflict(&format!(
                    "{observed:?} does not describe its capture, recorded {}",
                    item.state.as_str()
                )));
            }
        };
        if !issue {
            let after = if item.pending { Phase::Attention } else { Phase::Cleanup };
            if from != after {
                self.advance(id, from, after)?;
            }
            return Ok(Completion::Unregistered(after));
        }
        let request = self
            .issue_round(id, from)?
            .ok_or_else(|| conflict("its member is not eligible for a round"))?;
        if observed == Eligibility::NotEmpty {
            let state = self.operation_state(id)?;
            self.close_round(id, &state, Phase::Registering)?;
            return Ok(Completion::Closed);
        }
        Ok(Completion::Registering(request))
    }

    /// Registers the round `request` of a category deletion once, and
    /// settles it in the same transaction (see the module documentation):
    /// committed, the operation moves on to `next`; refused by the business
    /// registration, the round is closed and the operation moves to
    /// `cleanup`. A round already committed under the request's permit, or
    /// closed, is reported as the records establish it, registering nothing.
    /// A historical (unversioned) deletion recorded no original storage
    /// binding (L2-D2), so its uncommitted round is never registered: its
    /// committed receipt stays authoritative, and anything else of it stays
    /// unresolved. Anything the request or the records do not authorize is a
    /// conflict, never a refusal.
    pub fn register_category(&self, request: &RegistrationRequest, next: Phase) -> Result<Registered, PersistenceError> {
        let id = &request.operation_id;
        let conflict = |why: &str| PersistenceError::Conflict(format!("{}: round {} {why}", id.as_str(), request.round));
        if request.generation != self.generation {
            return Err(PersistenceError::GenerationMismatch);
        }
        let state = self.operation_state(id)?;
        let (identified, member) = self.category_member(id)?;
        let (binding, member) = match (identified, member) {
            (Identified::Category(binding), Some((_, member))) => (binding, member),
            (Identified::Malformed(why), _) => return Err(conflict(&why)),
            _ => return Err(conflict("is not a category deletion's")),
        };
        if let Some((permit, reply)) = self.receipt(id, request.round)? {
            if permit != request.permit_token {
                return Err(conflict("is committed under another permit"));
            }
            self.settle_round(id, request.round, next, false, &mut None)?;
            return Ok(Registered::Committed { reply, replayed: true });
        }
        if state.round == request.round && state.permit_token.as_deref() == Some(CLOSED_PERMIT) {
            return Ok(Registered::Refused(
                "not_registered: its round was closed without a receipt; the directory is restored".to_owned(),
            ));
        }
        if state.round != request.round || state.permit_token.as_deref() != Some(request.permit_token.as_str()) {
            return Err(conflict("is not its current round under this permit"));
        }
        if state.phase != Phase::Registering.as_str() {
            return Err(conflict(&format!("is not being registered: the operation is {}", state.phase)));
        }
        if member.registered_round != Some(request.round) {
            return Err(conflict("does not have the category's capture as its member"));
        }
        let absent = member.state == ItemState::NotApplied && member.pending && member.retained_slot.is_none();
        let captured = member.state == ItemState::Applied && member.retained_slot.is_some();
        if !absent && !captured {
            return Err(conflict(&format!("has a member recorded {}, which is never registered", member.state.as_str())));
        }
        if binding.original.is_none() {
            return Err(conflict(
                "is a historical category deletion's, which recorded no original storage binding, so it is not registered",
            ));
        }

        self.conn.execute_batch("SAVEPOINT category_registration")?;
        match self.delete_category(id, &binding) {
            Ok(Ok(deleted)) => {
                self.conn.execute_batch("RELEASE category_registration")?;
                let reply = committed_reply(deleted);
                self.conn.execute(
                    "INSERT INTO native_registration_receipts
                        (operation_id, registration_round, permit_token, reply, committed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id.as_str(), request.round, request.permit_token, reply, super::now_ms()],
                )?;
                self.settle_round(id, request.round, next, false, &mut None)?;
                Ok(Registered::Committed { reply, replayed: false })
            }
            Ok(Err(reason)) => {
                self.conn
                    .execute_batch("ROLLBACK TO category_registration; RELEASE category_registration")?;
                // Closed in the transaction that finds no receipt: no delayed
                // or repeated request can commit it afterwards (C1B-D1).
                self.close_round(id, &state, Phase::Registering)?;
                Ok(Registered::Refused(reason))
            }
            // The whole transaction rolls back with the error.
            Err(error) => Err(error),
        }
    }

    /// What the records establish about the registration of the category
    /// round `request`, read without changing anything: the reconciliation
    /// of an attempt whose commit may have applied. A receipt under the
    /// request's permit is the committed registration, the round closed in
    /// its place the refused one, and the round still `registering` under
    /// its permit without either never committed.
    pub fn category_standing(&self, request: &RegistrationRequest) -> Result<RoundRecord, PersistenceError> {
        let id = &request.operation_id;
        if request.generation != self.generation {
            return Err(PersistenceError::GenerationMismatch);
        }
        let contradicted = |why: &str| Ok(RoundRecord::Contradicted(format!("{}: round {} {why}", id.as_str(), request.round)));
        if let Some((permit, reply)) = self.receipt(id, request.round)? {
            return if permit == request.permit_token {
                Ok(RoundRecord::Committed(reply))
            } else {
                contradicted("is committed under another permit")
            };
        }
        let state = self.operation_state(id)?;
        if state.round != request.round {
            return contradicted("is not its current round");
        }
        match state.permit_token.as_deref() {
            Some(CLOSED_PERMIT) => Ok(RoundRecord::Closed),
            Some(permit) if permit == request.permit_token && state.phase == Phase::Registering.as_str() => {
                Ok(RoundRecord::Registering)
            }
            _ => contradicted(&format!("is neither registering under its permit nor closed ({})", state.phase)),
        }
    }

    /// The category's business rows (see "Registration" in the module
    /// documentation): the number of rows deleted, or a refusal.
    fn delete_category(&self, id: &OperationId, binding: &Binding) -> Result<Result<usize, String>, PersistenceError> {
        let (project, category) = (binding.project_id, binding.category_id);
        let Some(current) = self.catalogue_project(project)? else {
            return Ok(Err(refusal("not_registered", "the project no longer exists")));
        };
        if let Some(original) = &binding.original {
            if current.directory.as_deref() != Some(original.directory.as_str()) {
                return Ok(Err(refusal(
                    "not_registered",
                    "the project's directory is no longer the one the deletion was admitted in",
                )));
            }
            match self.project_ownership(project)? {
                Some((token, true)) if token == original.owner => {}
                _ => {
                    return Ok(Err(refusal(
                        "not_registered",
                        "the project's directory ownership is no longer the one the deletion was admitted under",
                    )));
                }
            }
        }
        let Some(row) = self.catalogue_category(project, category)? else {
            // Already deleted: nothing is left to delete.
            return Ok(Ok(0));
        };
        if row.directory_slug != binding.slug {
            return Ok(Err(refusal(
                "not_registered",
                format_args!("category {category} no longer names directory {:?}", binding.slug),
            )));
        }
        let assets = self.category_asset_count(project, category)?;
        if assets > 0 {
            return Ok(Err(refusal("has_assets", format_args!("the category still has {assets} referenced asset(s)"))));
        }
        let outputs = self.pending_category_references(project, category, id)?;
        if outputs > 0 {
            return Ok(Err(refusal(
                "in_use",
                format_args!("{outputs} admitted output(s) not yet registered require the category"),
            )));
        }
        self.conn.execute(
            "UPDATE project_asset_browser_preferences
             SET default_category_mode = 'inherit', default_category_id = NULL, updated_at = datetime('now')
             WHERE project_id = ?1 AND default_category_mode = 'category' AND default_category_id = ?2",
            params![project, category],
        )?;
        let deleted = self.conn.execute(
            "DELETE FROM project_asset_categories WHERE project_id = ?1 AND id = ?2",
            params![project, category],
        )?;
        if deleted != 1 {
            return Err(PersistenceError::Conflict(format!(
                "{}: category {category} of project {project} was read and then not deleted",
                id.as_str()
            )));
        }
        // One statement, so nothing of the remaining catalogue is held here:
        // positions `0..n` in the application's order, written only where
        // they change.
        self.conn.execute(
            "UPDATE project_asset_categories AS category
             SET display_order = ranked.position, updated_at = datetime('now')
             FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY display_order ASC, id ASC) - 1 AS position
                   FROM project_asset_categories WHERE project_id = ?1) AS ranked
             WHERE category.project_id = ?1 AND category.id = ranked.id
               AND category.display_order <> ranked.position",
            [project],
        )?;
        Ok(Ok(1))
    }
}

impl Store {
    /// [`Write::identified`], read on this connection without a write
    /// transaction.
    pub fn identified(&self, id: &OperationId) -> Result<Option<Identified>, PersistenceError> {
        identified(&self.conn, id)
    }

    /// Whether the catalogue still holds the original storage binding of the
    /// versioned deletion `binding` (L2-D2), from the records alone (the
    /// directory's contained marker is the executed action's to read);
    /// `None` for a historical deletion, which recorded none.
    pub fn original_bound(&self, binding: &Binding) -> Result<Option<bool>, PersistenceError> {
        binding
            .original
            .as_ref()
            .map(|original| bound_in_records(&self.conn, binding.project_id, original))
            .transpose()
    }

    /// `Write::project_ownership`, read on this connection without a write
    /// transaction.
    pub fn project_ownership(&self, project_id: i64) -> Result<Option<(String, bool)>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT token, state = 'bound' FROM project_directory_ownership WHERE project_id = ?1",
                [project_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(extra: &str) -> String {
        format!(r#"{{"{CONTEXT}":{{"project_id":7,"category_id":40,"slug":"wm"{extra}}}}}"#)
    }

    const VERSIONED: &str =
        r#","version":2,"project_directory":"7-p","owner":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef""#;

    fn member(context: Option<&str>) -> Member<'_> {
        Member {
            ordinal: 0,
            effect: Effect::Capture,
            path: "wm",
            context,
        }
    }

    fn executing<'a>(
        label: &str,
        project_id: Option<i64>,
        context: Option<&str>,
        members: impl IntoIterator<Item = Member<'a>>,
        later: bool,
    ) -> Identified {
        identify_parts(label, project_id, Phase::Executing, context, members, later)
    }

    /// A preparation records no member yet: identified with none, and only
    /// with none; every other phase needs its one member.
    #[test]
    fn identification_is_phase_aware() {
        let versioned = context(VERSIONED);
        let historical = context("");
        let preparing = |context: &str, members: Vec<Member<'_>>, later: bool| {
            identify_parts(LABEL, Some(7), Phase::Preparing, Some(context), members, later)
        };
        assert!(preparing(&versioned, vec![], false).versioned());
        assert!(matches!(preparing(&historical, vec![], false), Identified::Category(b) if b.original.is_none()));
        for malformed in [
            preparing(&versioned, vec![member(Some(&versioned))], false),
            preparing(&versioned, vec![member(None), member(None)], true),
            identify_parts(LABEL, Some(8), Phase::Preparing, Some(&versioned), [], false),
            identify_parts(LABEL, Some(7), Phase::Preparing, None, [], false),
        ] {
            assert!(matches!(malformed, Identified::Malformed(_)), "{malformed:?}");
        }
        for phase in [Phase::Executing, Phase::Registering, Phase::Attention, Phase::Cleanup, Phase::Settled] {
            let identified = identify_parts(LABEL, Some(7), phase, Some(&versioned), [], false);
            assert!(matches!(identified, Identified::Malformed(_)), "{phase:?}: {identified:?}");
        }
        // A generic preparation stays generic.
        assert_eq!(identify_parts("Archive", Some(7), Phase::Preparing, None, [], false), Identified::Generic);
    }

    /// Finding 3: category policy needs positive identification; a generic
    /// standalone capture is generic, and contradictory evidence is
    /// malformed, never either.
    #[test]
    fn identification_tells_category_generic_and_malformed_apart() {
        let historical = context("");
        let versioned = context(VERSIONED);
        let identified = executing(LABEL, Some(7), Some(&historical), [member(Some(&historical))], false);
        assert!(matches!(&identified, Identified::Category(b) if b.original.is_none()), "{identified:?}");
        let identified = executing(LABEL, Some(7), Some(&versioned), [member(Some(&versioned))], false);
        assert!(identified.versioned(), "{identified:?}");
        assert_eq!(executing("Archive", Some(7), None, [member(None)], false), Identified::Generic);
        assert_eq!(
            executing("Archive", Some(7), Some("not json"), [member(Some("[1]")), member(None)], false),
            Identified::Generic
        );
        for malformed in [
            executing("Archive", Some(7), None, [member(Some(&historical))], false),
            // Contradictory evidence beyond the first two members (F10a).
            executing("Archive", Some(7), None, [member(None), member(None)], true),
            executing(LABEL, Some(7), None, [member(Some(&historical))], false),
            executing(LABEL, Some(8), Some(&historical), [member(Some(&historical))], false),
            executing(LABEL, Some(7), Some(&historical), [member(Some(&versioned))], false),
            executing(
                LABEL,
                Some(7),
                Some(&historical),
                [member(Some(&historical)), member(Some(&historical))],
                false,
            ),
            executing(LABEL, Some(7), Some(&versioned), [member(Some(&versioned)), member(None)], true),
            executing(
                LABEL,
                Some(7),
                Some(&context(r#","version":3"#)),
                [member(Some(&context(r#","version":3"#)))],
                false,
            ),
            executing(
                LABEL,
                Some(7),
                Some(&historical),
                [Member { effect: Effect::Publish, ..member(Some(&historical)) }],
                false,
            ),
        ] {
            assert!(matches!(malformed, Identified::Malformed(_)), "{malformed:?}");
        }
    }
}
