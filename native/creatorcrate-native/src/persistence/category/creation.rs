//! Native business registration of a category's directory creation (L3-D1,
//! L3-R1 to L3-R3): the enabled Add of a new category and the enablement of
//! an existing category whose directory is missing, each one durable
//! operation of the project's scope whose one `create_directory` member
//! exclusively creates the category directory, and the enablement of an
//! existing category whose directory already exists, which is a catalogue
//! change alone.
//!
//! **Identification.** Creation policy applies only to an operation
//! positively identified as a category creation ([`identify_parts`]): its
//! label ([`LABEL`]), its versioned context ([`CONTEXT`], [`VERSION`])
//! naming the project, the original storage binding (project directory and
//! ownership token, as L2-D2 records a deletion's), the directory and the
//! business mode, and exactly one member: ordinal 0, `create_directory` of
//! that directory, carrying no context of its own. A creation still
//! `preparing` has no member. Anything else labelled a creation, or a
//! creation context on an operation with another label, is malformed and
//! never registered or compensated by anyone. Every generic entry that would
//! issue, request again or register a round asks `super::withheld` first,
//! which refuses a category creation: only its own completion
//! ([`Write::complete_creation`]) issues its round and only
//! [`Write::register_creation`] registers it.
//!
//! **Round.** The round is issued from the member's recorded physical
//! outcome alone: an applied member (a directory this operation's own
//! `mkdir` created) is its one member; a member recorded `not_applied`
//! (a collision, a refusal, a stop) issues none and the operation moves to
//! `cleanup`; an uncertain one issues none and moves to `attention`, still
//! protected. Directory existence is never taken as proof of creation.
//!
//! **Registration.** The business decisions are the accepted catalogue
//! rules (`super::management`): an Add appends the enabled category through
//! `Write::append_category`, its position calculated against the catalogue
//! the registering statement reads; an enablement sets the exact original
//! category's enabled state, its identity, slug, order and preferences
//! otherwise unchanged. Both require the project to exist, not be archived
//! and still hold the original storage binding. The business rows and the
//! round's receipt, whose reply names the exact category id, commit
//! together. A definitive business refusal rolls the rows back and closes
//! the round in the same transaction (the closed permit, as a category
//! deletion's refusal is recorded), so no delayed request can commit it and
//! the operation moves to `cleanup`, where the directory it created is
//! compensated empty-only by the shared cleanup. A database failure is an
//! error, never a refusal (REG-01).

use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value, json};

use super::management::{Refused, ValidCategory};
use super::super::generated::Registered;
use super::super::records::{Effect, ItemRecord, ItemState, OperationId, Phase, Write};
use super::super::registration::{CLOSED_PERMIT, RegistrationRequest};
use super::super::PersistenceError;
use super::{Member, Original, Identified, plain_component};

/// The operation label of a category directory creation.
pub const LABEL: &str = "Category creation";
/// The member of a recorded context that names a category creation.
pub const CONTEXT: &str = "category_creation";
/// The context version of the creation contract.
pub const VERSION: u64 = 1;
const TOKEN_BYTES: usize = 64;

/// What the creation's registration commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// A new enabled category with this display name, already validated by
    /// the naming contract when the operation was made.
    Add { display_name: String },
    /// The existing category with this exact identity, enabled.
    Enable { category_id: i64 },
}

/// A positively identified category creation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Creation {
    pub project_id: i64,
    pub slug: String,
    pub mode: Mode,
    pub original: Original,
}

impl Creation {
    /// The versioned context the operation records. Its text is written
    /// into storage sized once for JSON's longest escape (six bytes) of
    /// every byte of its texts beside its fixed members and the owner token,
    /// so writing it never reallocates (`category::creation::CONTEXT_BYTES`
    /// bounds it at the texts' supported limits).
    pub fn context(&self) -> String {
        let (mode, category_id, display_name) = match &self.mode {
            Mode::Add { display_name } => ("add", None, Some(display_name.as_str())),
            Mode::Enable { category_id } => ("enable", Some(*category_id), None),
        };
        let texts = self.slug.len() + self.original.directory.len() + display_name.map_or(0, str::len);
        let value = json!({ CONTEXT: {
            "version": VERSION,
            "mode": mode,
            "project_id": self.project_id,
            "category_id": category_id,
            "display_name": display_name,
            "slug": self.slug,
            "project_directory": self.original.directory,
            "owner": self.original.owner,
        }});
        let mut text = Vec::with_capacity(6 * texts + 512);
        serde_json::to_writer(&mut text, &value).expect("a JSON value is always written to memory");
        String::from_utf8(text).expect("JSON text is UTF-8")
    }

    /// The validated catalogue intent of an Add.
    fn valid(&self) -> Option<Result<ValidCategory, Refused>> {
        match &self.mode {
            Mode::Add { display_name } => {
                Some(ValidCategory::new(display_name, &self.slug).map_err(Refused::Invalid))
            }
            Mode::Enable { .. } => None,
        }
    }
}

/// The creation a context's object names, if it names one validly.
fn creation(context: &Map<String, Value>) -> Result<Creation, String> {
    if context.get("version").and_then(Value::as_u64) != Some(VERSION) {
        return Err("its context version is not one this worker knows".to_owned());
    }
    let positive = |key: &str| context.get(key).and_then(Value::as_i64).filter(|id| *id > 0);
    let project_id = positive("project_id").ok_or("its project_id is not a positive integer")?;
    let text = |key: &str| context.get(key).and_then(Value::as_str);
    let slug = text("slug").filter(|slug| plain_component(slug)).ok_or("its directory is not one plain path component")?;
    let directory = text("project_directory")
        .filter(|directory| plain_component(directory))
        .ok_or("its original project directory is not one plain path component")?;
    let owner = text("owner")
        .filter(|owner| owner.len() == TOKEN_BYTES && owner.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .ok_or("its original ownership token is malformed")?;
    let mode = match (text("mode"), positive("category_id"), text("display_name")) {
        (Some("add"), None, Some(display_name)) if context.get("category_id") == Some(&Value::Null) => Mode::Add {
            display_name: display_name.to_owned(),
        },
        (Some("enable"), Some(category_id), None) if context.get("display_name") == Some(&Value::Null) => {
            Mode::Enable { category_id }
        }
        _ => return Err("its business mode is malformed".to_owned()),
    };
    Ok(Creation {
        project_id,
        slug: slug.to_owned(),
        mode,
        original: Original {
            directory: directory.to_owned(),
            owner: owner.to_owned(),
        },
    })
}

/// The `category_creation` object of a recorded context, as
/// `super::category_context` reads the deletion's.
fn creation_context(context: Option<&str>) -> Result<Option<Map<String, Value>>, ()> {
    let Some(value) = context.and_then(|text| serde_json::from_str::<Value>(text).ok()) else {
        return Ok(None);
    };
    match value.get(CONTEXT) {
        None => Ok(None),
        Some(Value::Object(object)) => Ok(Some(object.clone())),
        Some(_) => Err(()),
    }
}

/// Whether a recorded context names a category creation, validly or not.
pub(super) fn names_creation(context: Option<&str>) -> bool {
    !matches!(creation_context(context), Ok(None))
}

/// Identifies an operation labelled a category creation (see
/// "Identification"); `later` tells whether any member past the first two
/// records a category context.
pub(super) fn identify_parts<'a>(
    project_id: Option<i64>,
    phase: Phase,
    context: Option<&str>,
    mut members: impl Iterator<Item = Member<'a>>,
    later: bool,
) -> Identified {
    let malformed = |why: &str| Identified::Malformed(format!("malformed category creation evidence: {why}"));
    let Ok(Some(operation)) = creation_context(context) else {
        return malformed("the operation's context names no category creation");
    };
    let bound = match creation(&operation) {
        Ok(bound) => bound,
        Err(why) => return malformed(&why),
    };
    if project_id != Some(bound.project_id) {
        return malformed("the context names another project than the operation");
    }
    let (first, second) = (members.next(), members.next());
    if phase == Phase::Preparing {
        return match (first, later) {
            (None, false) => Identified::Creation(bound),
            _ => malformed("a preparing operation records members"),
        };
    }
    let (Some(member), None, false) = (first, second, later) else {
        return malformed("the operation does not have exactly one member");
    };
    if member.ordinal != 0 || member.effect != Effect::CreateDirectory || member.path != bound.slug {
        return malformed("its member is not the creation of the category's directory");
    }
    if member.context.is_some() {
        return malformed("its member records a context of its own");
    }
    Identified::Creation(bound)
}

/// What [`Write::complete_creation`] established.
#[derive(Debug, PartialEq, Eq)]
pub enum CreationCompletion {
    /// The round is issued: its one member is the directory this operation
    /// created.
    Registering(RegistrationRequest),
    /// No round was issued; the operation is in this phase: `cleanup` for
    /// a creation that did not apply, `attention` for one whose outcome is
    /// uncertain.
    Unregistered(Phase),
}

/// The reply a committed creation round's receipt keeps: the exact
/// category id, and whether the round created it (an Add) or enabled it.
pub fn committed_reply(category_id: i64, created: bool) -> String {
    format!(r#"{{"category_id":{category_id},"created":{created}}}"#)
}

/// The category id a committed reply names.
pub fn reply_category(reply: &str) -> Option<i64> {
    serde_json::from_str::<Value>(reply).ok()?.get("category_id")?.as_i64().filter(|id| *id > 0)
}

fn refusal(code: &str, why: impl std::fmt::Display) -> String {
    format!("{code}: {why}")
}

/// A catalogue refusal's reason, by the code the creation reports.
fn refused(refused: &Refused) -> String {
    match refused {
        Refused::ProjectNotFound => refusal("project_missing", "the project no longer exists"),
        Refused::ProjectArchived => refusal("archived", "the project is archived"),
        Refused::CategoryNotFound => refusal("category_missing", "the category no longer exists"),
        Refused::SlugTaken => refusal("slug_taken", super::management::SLUG_TAKEN_MESSAGE),
        Refused::Invalid(errors) => refusal(
            "invalid",
            errors.iter().map(|error| error.message).collect::<Vec<_>>().join(" "),
        ),
    }
}

impl Write<'_> {
    /// The record's identification and one member of `id` once it is a
    /// category creation.
    fn creation_member(&self, id: &OperationId) -> Result<(Creation, ItemRecord), PersistenceError> {
        let conflict = |why: String| PersistenceError::Conflict(format!("{}: {why}", id.as_str()));
        let creation = match self.identified(id)? {
            Some(Identified::Creation(creation)) => creation,
            Some(Identified::Malformed(why)) => return Err(conflict(why)),
            Some(_) => return Err(conflict("is not a category creation".to_owned())),
            None => return Err(conflict("does not exist".to_owned())),
        };
        let item = self
            .items(id)?
            .into_iter()
            .next()
            .ok_or_else(|| conflict("it records no member yet, so no round applies".to_owned()))?;
        Ok((creation, item))
    }

    /// The bound ownership token of `project_id` a creation is bound under:
    /// `Ok(Ok(token))`, or the refusal where the project is missing or its
    /// ownership is not bound to a token of the protocol's shape. Only a
    /// token of [`TOKEN_BYTES`] is copied out of the database.
    pub fn creation_owner(&self, project_id: i64) -> Result<Result<String, String>, PersistenceError> {
        let bound: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT CASE WHEN state = 'bound' AND typeof(token) = 'text' AND length(CAST(token AS BLOB)) = ?2
                        THEN token END
                 FROM project_directory_ownership WHERE project_id = ?1",
                params![project_id, TOKEN_BYTES as i64],
                |row| row.get(0),
            )
            .optional()?;
        match bound.flatten() {
            Some(token) if token.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) => Ok(Ok(token)),
            _ if self.creation_project_exists(project_id)? => {
                Ok(Err(refusal("changed", "the project's directory ownership is not bound")))
            }
            _ => Ok(Err(refused(&Refused::ProjectNotFound))),
        }
    }

    fn creation_project_exists(&self, project_id: i64) -> Result<bool, PersistenceError> {
        Ok(self
            .conn
            .query_row("SELECT EXISTS (SELECT 1 FROM projects WHERE id = ?1)", [project_id], |row| row.get(0))?)
    }

    /// The project facts the creation is bound under (L2-D2, as a deletion
    /// is): the project exists, is not archived, its directory is the
    /// recorded one and its bound ownership names the recorded owner.
    /// `Ok(Err(reason))` names the first that no longer holds. The stored
    /// directory and token are compared exactly in the statement, never
    /// copied out, whatever their length.
    pub fn creation_bound(&self, creation: &Creation) -> Result<Result<(), String>, PersistenceError> {
        self.creation_bound_under(creation, &creation.original.owner)
    }

    /// [`Write::creation_bound`] with the ownership token `owner` in place
    /// of the creation's own, for a request not yet bound to one.
    fn creation_bound_under(&self, creation: &Creation, owner: &str) -> Result<Result<(), String>, PersistenceError> {
        let changed = |why: &str| Ok(Err(refusal("changed", why)));
        let project: Option<(bool, bool)> = self
            .conn
            .query_row(
                "SELECT archived_at IS NOT NULL OR status = 'archived', coalesce(project_dir = ?2 COLLATE BINARY, 0)
                 FROM projects WHERE id = ?1",
                params![creation.project_id, creation.original.directory],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match project {
            None => return Ok(Err(refused(&Refused::ProjectNotFound))),
            Some((true, _)) => return Ok(Err(refused(&Refused::ProjectArchived))),
            Some((false, false)) => {
                return changed("the project's directory is no longer the one the creation was bound to");
            }
            Some((false, true)) => {}
        }
        let owned: Option<bool> = self
            .conn
            .query_row(
                "SELECT coalesce(state = 'bound' AND token = ?2 COLLATE BINARY, 0)
                 FROM project_directory_ownership WHERE project_id = ?1",
                params![creation.project_id, owner],
                |row| row.get(0),
            )
            .optional()?;
        match owned {
            Some(true) => Ok(Ok(())),
            _ => changed("the project's directory ownership is no longer the one the creation was bound under"),
        }
    }

    /// The catalogue facts the creation's business mutation needs, read in
    /// this transaction: an Add's slug is free, an enablement's exact
    /// category still names the directory, compared exactly in the
    /// statement (an existing category's stored slug, of any length, is
    /// never copied out to be compared), and that no active recovery evidence
    /// of an outgoing processing writer names the directory or anything
    /// beneath it (`in_use`). The precondition of the directory's admission
    /// and of an enablement over an existing directory.
    pub fn creation_eligible(&self, creation: &Creation) -> Result<Result<(), String>, PersistenceError> {
        self.creation_eligible_under(creation, &creation.original.owner)
    }

    /// [`Write::creation_eligible`] under the ownership token `owner`: the
    /// binding of a request whose token is read in this same transaction.
    pub fn creation_eligible_under(&self, creation: &Creation, owner: &str) -> Result<Result<(), String>, PersistenceError> {
        if let Err(why) = self.creation_facts(creation, owner)? {
            return Ok(Err(why));
        }
        if self.recovery_evidence_within(creation.project_id, &creation.slug)? {
            return Ok(Err(refusal("in_use", "unsettled processing recovery evidence names the category directory")));
        }
        Ok(Ok(()))
    }

    /// The binding and catalogue facts alone, which the registration of a
    /// directory already created checks again. Recovery evidence is not asked
    /// for there: the directory has been protected since its admission, and
    /// refusing would remove a directory such evidence names.
    fn creation_facts(&self, creation: &Creation, owner: &str) -> Result<Result<(), String>, PersistenceError> {
        if let Err(why) = self.creation_bound_under(creation, owner)? {
            return Ok(Err(why));
        }
        match &creation.mode {
            Mode::Add { .. } => match creation.valid() {
                Some(Ok(valid)) if self.category_slug_available(creation.project_id, &valid)? => Ok(Ok(())),
                Some(Ok(_)) => Ok(Err(refused(&Refused::SlugTaken))),
                Some(Err(invalid)) => Ok(Err(refused(&invalid))),
                None => unreachable!("an Add validates its category"),
            },
            Mode::Enable { category_id } => {
                let names: Option<bool> = self
                    .conn
                    .query_row(
                        "SELECT coalesce(directory_slug = ?3 COLLATE BINARY, 0)
                         FROM project_asset_categories WHERE project_id = ?1 AND id = ?2",
                        params![creation.project_id, category_id, creation.slug],
                        |row| row.get(0),
                    )
                    .optional()?;
                match names {
                    Some(true) => Ok(Ok(())),
                    Some(false) => Ok(Err(refusal(
                        "changed",
                        format_args!("category {category_id} no longer names directory {:?}", creation.slug),
                    ))),
                    None => Ok(Err(refused(&Refused::CategoryNotFound))),
                }
            }
        }
    }

    /// Whether category `id` of `project_id` is enabled, read by exact
    /// identity.
    fn enabled_now(&self, project_id: i64, id: i64) -> Result<bool, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT enabled FROM project_asset_categories WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Completes the execution of category creation `id` from its member's
    /// recorded physical outcome (see "Round"), or recognizes the completion
    /// already committed (its confirmation lost) from exactly the state it
    /// left. Any other state is a conflict.
    pub fn complete_creation(&self, id: &OperationId) -> Result<CreationCompletion, PersistenceError> {
        let conflict = |why: &str| PersistenceError::Conflict(format!("{}: {why}", id.as_str()));
        let state = self.operation_state(id)?;
        let (_, item) = self.creation_member(id)?;
        if item.state == ItemState::Planned {
            return Err(conflict("its directory's outcome is not recorded, so its execution cannot complete"));
        }
        match state.phase.as_str() {
            "executing" => {}
            "registering" if item.registered_round == Some(state.round) && item.state == ItemState::Applied => {
                return Ok(CreationCompletion::Registering(RegistrationRequest {
                    operation_id: id.clone(),
                    generation: state.generation,
                    round: state.round,
                    permit_token: state.permit_token.ok_or_else(|| conflict("registers without a permit"))?,
                }));
            }
            "cleanup" if state.round == 0 && item.state == ItemState::NotApplied && !item.pending => {
                return Ok(CreationCompletion::Unregistered(Phase::Cleanup));
            }
            "attention" if state.round == 0 && item.state == ItemState::Uncertain => {
                return Ok(CreationCompletion::Unregistered(Phase::Attention));
            }
            phase => return Err(conflict(&format!("cannot complete its execution from phase {phase}"))),
        }
        match item.state {
            ItemState::Applied => {
                let request = self
                    .issue_round(id, Phase::Executing)?
                    .ok_or_else(|| conflict("its created directory is not eligible for a round"))?;
                Ok(CreationCompletion::Registering(request))
            }
            ItemState::NotApplied if !item.pending => {
                self.advance(id, Phase::Executing, Phase::Cleanup)?;
                Ok(CreationCompletion::Unregistered(Phase::Cleanup))
            }
            _ => {
                self.advance(id, Phase::Executing, Phase::Attention)?;
                Ok(CreationCompletion::Unregistered(Phase::Attention))
            }
        }
    }

    /// Registers the round `request` of a category creation once, settling
    /// it in the same transaction (see "Registration"): committed, the
    /// operation moves on to `next`; refused by the business registration,
    /// the round is closed and the operation moves to `cleanup`. A round
    /// already committed under the request's permit, or closed, is reported
    /// as the records establish it, registering nothing. Anything the
    /// request or the records do not authorize is a conflict, never a
    /// refusal.
    pub fn register_creation(&self, request: &RegistrationRequest, next: Phase) -> Result<CreationRegistered, PersistenceError> {
        let id = &request.operation_id;
        let conflict = |why: &str| PersistenceError::Conflict(format!("{}: round {} {why}", id.as_str(), request.round));
        if request.generation != self.generation {
            return Err(PersistenceError::GenerationMismatch);
        }
        let state = self.operation_state(id)?;
        let (creation, member) = self.creation_member(id)?;
        let unchanged = |registered| CreationRegistered { registered, changed: None };
        if let Some((permit, reply)) = self.receipt(id, request.round)? {
            if permit != request.permit_token {
                return Err(conflict("is committed under another permit"));
            }
            self.settle_round(id, request.round, next, false, &mut None)?;
            return Ok(unchanged(Registered::Committed { reply, replayed: true }));
        }
        if state.round == request.round && state.permit_token.as_deref() == Some(CLOSED_PERMIT) {
            return Ok(unchanged(Registered::Refused(
                "not_registered: its round was closed without a receipt; its created directory is compensated".to_owned(),
            )));
        }
        if state.round != request.round || state.permit_token.as_deref() != Some(request.permit_token.as_str()) {
            return Err(conflict("is not its current round under this permit"));
        }
        if state.phase != Phase::Registering.as_str() {
            return Err(conflict(&format!("is not being registered: the operation is {}", state.phase)));
        }
        if member.registered_round != Some(request.round) || member.state != ItemState::Applied {
            return Err(conflict("does not have the directory this operation created as its member"));
        }

        self.conn.execute_batch("SAVEPOINT creation_registration")?;
        match self.create_category(&creation) {
            Ok(Ok((category_id, created, changed))) => {
                self.conn.execute_batch("RELEASE creation_registration")?;
                let reply = committed_reply(category_id, created);
                self.conn.execute(
                    "INSERT INTO native_registration_receipts
                        (operation_id, registration_round, permit_token, reply, committed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id.as_str(), request.round, request.permit_token, reply, super::super::now_ms()],
                )?;
                self.settle_round(id, request.round, next, false, &mut None)?;
                Ok(CreationRegistered {
                    registered: Registered::Committed { reply, replayed: false },
                    changed,
                })
            }
            Ok(Err(reason)) => {
                self.conn
                    .execute_batch("ROLLBACK TO creation_registration; RELEASE creation_registration")?;
                // Closed in the transaction that finds no receipt: no delayed
                // or repeated request can commit it afterwards.
                self.close_round(id, &state, Phase::Registering)?;
                Ok(unchanged(Registered::Refused(reason)))
            }
            Err(error) => Err(error),
        }
    }

    /// The creation's business rows: `(category id, created, changed)`, or
    /// a refusal; `changed` is an enablement's own change of the category
    /// from disabled to enabled, read and written in this transaction.
    fn create_category(&self, creation: &Creation) -> Result<Result<(i64, bool, Option<bool>), String>, PersistenceError> {
        if let Err(why) = self.creation_bound(creation)? {
            return Ok(Err(why));
        }
        match &creation.mode {
            Mode::Add { .. } => {
                let valid = match creation.valid() {
                    Some(Ok(valid)) => valid,
                    Some(Err(invalid)) => return Ok(Err(refused(&invalid))),
                    None => unreachable!("an Add validates its category"),
                };
                Ok(match self.append_category(creation.project_id, &valid, true)? {
                    Ok(row) => Ok((row.id, true, None)),
                    Err(why) => Err(refused(&why)),
                })
            }
            Mode::Enable { category_id } => {
                if let Err(why) = self.creation_facts(creation, &creation.original.owner)? {
                    return Ok(Err(why));
                }
                let was = self.enabled_now(creation.project_id, *category_id)?;
                self.set_category_enabled(creation.project_id, *category_id)?;
                Ok(Ok((*category_id, false, Some(!was))))
            }
        }
    }

    /// Enables category `id` of `project_id`, read and written by exact
    /// identity; nothing else of it changes.
    fn set_category_enabled(&self, project_id: i64, id: i64) -> Result<(), PersistenceError> {
        let changed = self.conn.execute(
            "UPDATE project_asset_categories SET enabled = 1, updated_at = datetime('now')
             WHERE project_id = ?1 AND id = ?2",
            params![project_id, id],
        )?;
        if changed != 1 {
            return Err(PersistenceError::Conflict(format!(
                "category {id} of project {project_id} was read and then not enabled"
            )));
        }
        Ok(())
    }

    /// The enablement `creation` of an existing category whose directory
    /// exists already, a catalogue change alone (no durable operation, no
    /// round): in this one transaction the project must still hold the
    /// binding the directory was observed under, category `category_id`
    /// must still exist naming the slug, and `held` (the caller's check of
    /// the pending effects that could take the observed directory away)
    /// must refuse nothing. `Ok(Ok(changed))` tells whether this commit
    /// changed the category from disabled to enabled; `Ok(Err)` is the
    /// refusal, by the code the enablement reports. Nothing records this
    /// decision's own effect, so its caller never repeats it after an
    /// uncertain commit.
    pub fn enable_existing(
        &self,
        creation: &Creation,
        held: &dyn Fn(&Write<'_>) -> Result<Result<(), String>, PersistenceError>,
    ) -> Result<Result<bool, String>, PersistenceError> {
        let Mode::Enable { category_id } = creation.mode else {
            return Err(PersistenceError::Conflict("only an enablement enables an existing directory".to_owned()));
        };
        if let Err(why) = self.creation_eligible(creation)? {
            return Ok(Err(why));
        }
        if let Err(why) = held(self)? {
            return Ok(Err(why));
        }
        let was = self.enabled_now(creation.project_id, category_id)?;
        self.set_category_enabled(creation.project_id, category_id)?;
        Ok(Ok(!was))
    }
}

/// What [`Write::register_creation`] established: the round's registration,
/// and, for an enablement whose round this very transaction committed,
/// whether it changed the category from disabled to enabled. `None` where
/// this transaction committed no enablement: an Add, a refusal, or a receipt
/// an earlier attempt committed (the receipt keeps no such fact).
#[derive(Debug, PartialEq, Eq)]
pub struct CreationRegistered {
    pub registered: Registered,
    pub changed: Option<bool>,
}
