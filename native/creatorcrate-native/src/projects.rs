//! The physical lifecycle of a project: its creation with the directory it
//! has, the change of its record, for which its directory may have to be
//! renamed, and its deletion with that directory. One gated continuation job
//! kind, [`KIND`], whose specification names one operation ([`Request`]). The
//! decisions are `persistence::projects`'; what is done in the projects root is
//! [`storage`]'s; what an interruption left is [`recovery`]'s.
//!
//! **Order.** Storage and the records cannot change at once, so each operation
//! records what it is about to do, does it, and records in one transaction that
//! it is done, together with everything the application may see of it:
//!
//! - *Creation.* An id is reserved without a project ever appearing under it.
//!   The directory is made whole under a private name and moved to the
//!   project's; only then does the project appear, whole.
//! - *Change.* One that keeps the directory's name is a single transaction,
//!   takes no authority over the project's files and waits for none. Otherwise
//!   the directory is moved first and the record follows with everything
//!   submitted, or the directory moves back.
//! - *Deletion.* The directory is moved to a private name, the project is
//!   deleted, and what was moved is removed. Until the project is deleted the
//!   directory moves back if anything fails.
//!
//! No transaction is open while storage is asked for anything, and no worker is
//! held while a transaction is waited for.
//!
//! **Authority.** The directory is moved only under a claim of the project's
//! whole storage ([`Whole`], [`Execution::engage`]), which is given at once or
//! refused ([`BUSY`]), never waited for, and only while nothing recorded still
//! protects a file in it. Scans claim nothing: one that overlaps a move waits
//! for its record alone and goes on under the new name (`crate::scan`).
//!
//! **What stays the same.** A moved directory keeps its marker, and the project
//! its id and token. What native work protects in it is recorded relative to
//! the project's directory, so neither the records nor who watches them
//! (`persistence::holds`) are concerned with its name.
//!
//! **Interruption.** The operation is recorded before storage is touched and is
//! owned by its job while that runs, so one without an owner was interrupted.
//! The next session of the application resolves it before anything else is done
//! with the projects' directories. One that could not put the directory back
//! waits for that session too: within its own nothing is tried again.
//!
//! **What it tells.** The retained result ([`summary`]) says what was
//! established and nothing more: `done`; `refused`, with nothing changed;
//! `failed`, with nothing changed or everything put back; `recovery_required`,
//! with the directory left where the records do not say; `unknown`. A deletion
//! is confirmed from the records of the generation it ran in ([`Standing`]).

pub(crate) mod recovery;
pub(crate) mod storage;

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::authentication::{fill_random, lower_hex};
use crate::durable::Names;
use crate::filesystem::workspace::Flow;
use crate::jobs::authority::{Binding, Engaged, Footprint};
use crate::jobs::{
    Authority, Bound, Class, Completion, Continuation, Decision, Declared, Disposition, Execution, Identity, IssueAction, IssueScope, Need,
    Next, Reservation, Resource, Retained, SpecificationAuthority, Wait, WriteClass, WriteOutcome, Written,
};
use crate::ownership::marker::new_token;
use crate::persistence::category::management::MAX_SAFE_INTEGER;
use crate::persistence::creation::{Decided, FieldMessage, Refusal};
use crate::persistence::projects::{
    self as records, CATEGORIES, CATEGORY_BYTES, CLEANUP_INCOMPLETE, COMPENSATED, COMPLETED, Deleting, Fields, KEPT, Project, Recorded, Reserved,
    Standing, Told, Updating,
};
use crate::persistence::records::{ItemState, OperationId, Write};
use crate::persistence::scan::PROJECT_DIRECTORY_INVALID;
use crate::persistence::{PersistenceError, Store};
use crate::recovery::job::Composition;
use crate::scan::root::Root;
use crate::specification::ALLOCATION_OVERHEAD;
use crate::specification::json::{self as text, Node};
use storage::{Cleared, Moved, Removed};

/// The job kind, and the key of its retained result's summary.
pub const KIND: &str = "project_lifecycle";
/// The one engine label its jobs are submitted under: they take no grant, so
/// two of them hold up neither each other nor anything else.
pub const GRANT: &str = "project-lifecycle";

/// Other work has the project's files.
pub const BUSY: &str = "PROJECT_BUSY";
/// The project's directory would have to be renamed, which was not asked for.
pub const RELOCATES: &str = "PROJECT_RELOCATES";
const UNBOUND: &str = "UNBOUND";
const WITHOUT_DIRECTORY: &str = "PROJECT_WITHOUT_DIRECTORY";
/// What the project records as its directory is a link or no directory.
const UNSAFE: &str = "PROJECT_DIRECTORY_UNSAFE";
/// What the names of a directory that is being made, and of one that is being
/// deleted, begin with.
const MAKING: &str = ".cc-creating-";
const ASIDE: &str = ".cc-quarantine-";
/// How long a directory's removal goes on before it gives other work a turn.
const SLICE: Duration = Duration::from_millis(100);

/// What a job holds beside its request: the categories it copies three times
/// (read, kept, and as the names made from them), statements, and the texts of
/// its outcome.
const FIXED_BYTES: u64 = (3 * CATEGORY_BYTES + CATEGORIES * 2 * size_of::<(String, String)>() + 256 * 1024) as u64;

const _: () = assert!(size_of::<Living>() + size_of::<Outcome>() <= 64 * 1024);

#[derive(Debug, PartialEq, Eq)]
enum Request {
    Create(Fields),
    /// `moves`: its directory may be renamed with it. Without, a change that
    /// needs that is refused ([`RELOCATES`]), so that who asks takes what it
    /// has to take for a move only where there is one.
    Update { project: i64, fields: Fields, moves: bool },
    Delete { project: i64 },
}

impl Request {
    fn name(&self) -> &'static str {
        match self {
            Request::Create(_) => "create",
            Request::Update { .. } => "update",
            Request::Delete { .. } => "delete",
        }
    }

    fn project(&self) -> Option<i64> {
        match self {
            Request::Create(_) => None,
            Request::Update { project, .. } | Request::Delete { project } => Some(*project),
        }
    }

    fn fields(&self) -> Option<&Fields> {
        match self {
            Request::Create(fields) | Request::Update { fields, .. } => Some(fields),
            Request::Delete { .. } => None,
        }
    }

    /// Each text as submitted, as bound, in its row and as told; each id and
    /// the lists of those there are.
    fn held_bytes(&self) -> u64 {
        let Some(fields) = self.fields() else { return 0 };
        let texts = [Some(&fields.title), Some(&fields.description), Some(&fields.notes), fields.status.as_ref(), fields.project_type.as_ref(), fields.link.as_ref()];
        let ids = fields.tags.as_ref().map_or(0, |tags| 8 * tags.len() as u64);
        texts.into_iter().flatten().map(|text| 4 * (text.len() as u64 + ALLOCATION_OVERHEAD)).sum::<u64>() + 4 * (ids + ALLOCATION_OVERHEAD)
    }

    fn parse(bytes: &[u8], admission: &SpecificationAuthority) -> Result<Request, String> {
        match text::validate(bytes, &|| false) {
            Ok(()) => {}
            Err(text::Invalid::Syntax(error)) => return Err(format!("the specification is not JSON: {error}")),
            Err(text::Invalid::TooLong) => return Err("the specification is too long to decode".to_owned()),
            Err(text::Invalid::Stopped) => return Err("the decoding was stopped".to_owned()),
        }
        if matches!(admission, SpecificationAuthority::Authorized(Bound::Creation(_))) {
            return Err("a creation authority binds only a keyed creation".to_owned());
        }
        let root = Node::root(bytes);
        if !root.is_object() {
            return Err("the specification must be an object".to_owned());
        }
        let [operation, project, fields, moves] = root.fields(["operation", "project", "fields", "moves"]);
        let project = || id(project, "project");
        let fields = || fields_of(fields);
        match operation.and_then(|operation| operation.string()).as_deref() {
            Some("create") => Ok(Request::Create(fields()?)),
            Some("update") => {
                let moves = moves.and_then(|moves| moves.value().as_bool()).ok_or_else(|| "\"moves\" must be true or false".to_owned())?;
                Ok(Request::Update { project: project()?, fields: fields()?, moves })
            }
            Some("delete") => Ok(Request::Delete { project: project()? }),
            _ => Err("\"operation\" must be \"create\", \"update\" or \"delete\"".to_owned()),
        }
    }
}

fn id(node: Option<Node<'_>>, name: &str) -> Result<i64, String> {
    node.filter(|node| !node.is_object() && !node.is_array())
        .and_then(|node| node.value().as_i64())
        .filter(|id| (1..=MAX_SAFE_INTEGER).contains(id))
        .ok_or_else(|| format!("\"{name}\" must be a positive safe integer"))
}

fn fields_of(node: Option<Node<'_>>) -> Result<Fields, String> {
    let Some(node) = node.filter(Node::is_object) else { return Err("\"fields\" must be an object".to_owned()) };
    let [title, description, notes, status, project_type, link, tags] =
        node.fields(["title", "description", "notes", "status", "project_type", "link", "tags"]);
    let optional = |node: Option<Node<'_>>, name: &str| match node {
        None => Ok(None),
        Some(node) => node.is_string().then(|| node.string()).flatten().map(Some).ok_or_else(|| format!("\"{name}\" must be a string")),
    };
    let tags = tags
        .map(|list| {
            if !list.is_array() {
                return Err("\"tags\" must be a list".to_owned());
            }
            let mut tags = Vec::with_capacity(list.elements().count());
            for tag in list.elements() {
                tags.push(id(Some(tag), "tags[]")?);
            }
            let mut once = tags.clone();
            once.sort_unstable();
            if once.windows(2).any(|pair| pair[0] == pair[1]) { Err("\"tags\" names a tag twice".to_owned()) } else { Ok(tags) }
        })
        .transpose()?;
    Ok(Fields {
        title: optional(title, "title")?.unwrap_or_default(),
        description: optional(description, "description")?.unwrap_or_default(),
        notes: optional(notes, "notes")?.unwrap_or_default(),
        status: optional(status, "status")?,
        project_type: optional(project_type, "project_type")?,
        link: optional(link, "link")?,
        tags,
    })
}

/// The claim of everything in a project's directory, and of the directory
/// itself.
pub(crate) struct Whole {
    project: String,
    root: String,
    directory: String,
    names: Names,
}

impl Whole {
    pub(crate) fn of(composition: &Composition, project: i64, directory: &str) -> Arc<Whole> {
        Arc::new(Whole {
            project: project.to_string(),
            root: composition.root_label().to_owned(),
            directory: directory.to_owned(),
            names: composition.names(),
        })
    }

    /// Claims it for the job of `execution`, or not at all; whether it did.
    /// The recovery of the directory's ownership claims nothing the engine
    /// knows, so its grant is looked for too.
    pub(crate) fn engage(execution: &Execution<'_>, composition: &Composition, project: i64, directory: &str) -> bool {
        execution.engage(Whole::of(composition, project, directory), &crate::ownership::recovery::grant(project))
    }
}

impl Footprint for Whole {
    fn binding(&self) -> Binding<'_> {
        Binding { project: &self.project, root: &self.root, directory: &self.directory, names: self.names }
    }

    fn whole(&self) -> bool {
        true
    }

    fn reads(&self, _: &str, _: bool, _: Names) -> bool {
        true
    }

    fn writes(&self, _: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        false
    }

    fn planned(&self, _: usize) -> Option<(&str, bool)> {
        None
    }

    fn hold_write(&self, _: &Engaged, _: usize, _: bool) {}

    fn release_reads(&self, _: &Engaged) {}
}

/// What an operation established.
#[derive(Debug)]
pub struct Outcome {
    operation: &'static str,
    /// `done`, `refused`, `failed`, `recovery_required` or `unknown`.
    outcome: &'static str,
    code: Option<&'static str>,
    fields: Vec<FieldMessage>,
    project: Option<Project>,
    id: Option<i64>,
    title: Option<String>,
    /// Of a deletion: `complete` or `incomplete`.
    cleanup: Option<&'static str>,
    generation: String,
    /// For the log of the worker alone.
    detail: Option<String>,
}

/// The job's retained result as the job reply reports it.
pub fn summary(retained: &Retained) -> Option<Value> {
    let told = retained.0.downcast_ref::<Outcome>()?;
    let messages: serde_json::Map<String, Value> = told.fields.iter().map(|field| (field.field.to_owned(), field.message.as_str().into())).collect();
    Some(json!({ KIND: {
        "operation": told.operation, "outcome": told.outcome, "code": told.code,
        "fields": if messages.is_empty() { Value::Null } else { Value::Object(messages) },
        "project": told.project.as_ref().map(Project::json), "id": told.id, "title": told.title, "cleanup": told.cleanup,
        "generation": told.generation,
    } }))
}

/// The transaction the job waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    /// Decides the operation: all of it, where storage is not concerned.
    Decide,
    /// Records that the directory moves.
    Intend,
    /// Records that it is done.
    Commit,
    /// Records how it ended otherwise.
    Settle(Settling),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Settling {
    /// Everything is as it was before.
    Undone,
    /// Something of a creation could not be taken away.
    Kept,
    /// The directory is not where the records say.
    Astray,
    /// The deleted project's directory is gone, or is not.
    Removed { whole: bool },
}

/// An operation, as a job.
pub struct Living {
    composition: Arc<Composition>,
    generation: Arc<str>,
    request: Option<Request>,
    outcome: Outcome,
    pending: Option<Pending>,
    /// What it holds, for its release alone.
    held: Option<Reservation>,
    id: Option<OperationId>,
    /// Ends with the job: an operation nobody owns was interrupted.
    authority: Option<Authority>,
    token: String,
    reserved: Option<Reserved>,
    from: Option<Recorded>,
    /// The name the directory is made or moved under, and the one it moves to.
    private: String,
    to: String,
    /// The step under way, as a diagnostic names it.
    phase: &'static str,
    moved: bool,
    /// The project is deleted, and its directory is being removed.
    removing: bool,
}

fn detail(text: &str) -> String {
    let mut end = text.len().min(512);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn read<T>(composition: &Composition, generation: &str, body: impl FnOnce(&Store) -> Result<T, PersistenceError>) -> Result<T, PersistenceError> {
    let store = composition.reader().map_err(PersistenceError::Conflict)?;
    if store.generation() != generation {
        return Err(PersistenceError::GenerationMismatch);
    }
    let read = store.read(body)?;
    store.close()?;
    read
}

impl Living {
    pub fn new(composition: Arc<Composition>) -> Living {
        let generation = composition.generation();
        Living {
            outcome: Outcome {
                operation: "unknown",
                outcome: "failed",
                code: None,
                fields: Vec::new(),
                project: None,
                id: None,
                title: None,
                cleanup: None,
                generation: generation.clone(),
                detail: None,
            },
            composition,
            generation: generation.into(),
            request: None,
            pending: None,
            held: None,
            id: None,
            authority: None,
            token: String::new(),
            reserved: None,
            from: None,
            private: String::new(),
            to: String::new(),
            phase: "decide",
            moved: false,
            removing: false,
        }
    }

    fn start(mut self: Box<Self>, execution: &Execution<'_>, specification: crate::jobs::Specification) -> Next {
        let crate::jobs::Specification { reservation, bytes, admission, .. } = specification;
        let request = match Request::parse(&bytes, &admission) {
            Ok(request) => request,
            Err(error) => return Next::Done(Err(detail(&error))),
        };
        drop(bytes);
        self.outcome.operation = request.name();
        self.outcome.id = request.project();
        let need = FIXED_BYTES + request.held_bytes();
        let random = (|| {
            let mut id = [0u8; 16];
            let mut name = [0u8; 16];
            fill_random(&mut id).and_then(|()| fill_random(&mut name)).ok()?;
            Some((OperationId::parse(&lower_hex(&id))?, lower_hex(&name).to_string(), new_token()?))
        })();
        let Some((id, name, token)) = random else { return self.fail(execution, "no random bytes could be had") };
        self.private = format!("{}{name}", if matches!(request, Request::Create(_)) { MAKING } else { ASIDE });
        self.token = token;
        // Owned before it is recorded, so that its record is never taken for an
        // interrupted one.
        match execution.own(&self.generation, id.as_str()) {
            Ok(owned) => self.authority = Some(owned.into_authority()),
            Err(refused) => return self.fail(execution, &format!("the operation could not be owned: {refused:?}")),
        }
        self.id = Some(id);
        self.request = Some(request);
        drop(reservation);
        self.pending = Some(Pending::Decide);
        // The memory is held for as long as the job is, beside what each
        // transaction takes.
        Next::Await(
            self,
            Wait::Reserve {
                class: Class::Ordinary,
                needs: vec![(Resource::DatabaseRequests, Need::count(1)), (Resource::Structures, Need::new(0, need))],
            },
        )
    }

    fn send(mut self: Box<Self>, pending: Pending) -> Next {
        self.pending = Some(pending);
        Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::DatabaseRequests, Need::count(1))] })
    }

    /// Ends as its outcome says.
    fn end(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        // The project's files are anyone's again before the answer is told.
        execution.release_footprint();
        self.authority = None;
        let Living { outcome, held, .. } = *self;
        drop(held);
        let settled = execution.settle_processing(
            &format!("project {}", outcome.operation),
            matches!(outcome.outcome, "done" | "refused"),
            outcome.detail.as_deref().filter(|_| outcome.outcome != "refused"),
            || Some(format!("the project's {} ended {}", outcome.operation, outcome.outcome)),
        );
        execution.retain_held(Arc::new(outcome));
        Next::Done(settled)
    }

    /// Nothing was changed, for no reason of the request's.
    fn fail(mut self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        self.outcome.outcome = "failed";
        self.outcome.detail = Some(detail(why));
        self.end(execution)
    }

    /// Ends an operation that was not begun. That of a change is told to the
    /// application's log, as nobody but the requester would know of it.
    fn unbegun(self: Box<Self>, execution: &Execution<'_>) -> Next {
        if matches!(self.request, Some(Request::Update { .. })) { self.send(Pending::Settle(Settling::Undone)) } else { self.end(execution) }
    }

    fn unowned(mut self: Box<Self>, execution: &Execution<'_>, code: &'static str) -> Next {
        self.refused(Refusal::code(code));
        self.unbegun(execution)
    }

    fn unmade(mut self: Box<Self>, execution: &Execution<'_>, code: Option<&'static str>, why: &str) -> Next {
        self.outcome.outcome = "failed";
        self.outcome.code = code;
        self.outcome.detail = Some(detail(why));
        self.unbegun(execution)
    }

    fn refuse(mut self: Box<Self>, execution: &Execution<'_>, refusal: Refusal) -> Next {
        self.refused(refusal);
        self.end(execution)
    }

    fn refused(&mut self, refusal: Refusal) {
        self.outcome.outcome = "refused";
        self.outcome.code = Some(refusal.code);
        self.outcome.fields = refusal.fields;
    }

    /// The name the directory has before it moves, and the one after.
    fn names(&self) -> (&str, &str) {
        match (&self.request, &self.from) {
            (Some(Request::Delete { .. }), Some(from)) => (from.directory.as_deref().unwrap_or_default(), &self.private),
            (_, Some(from)) => (from.directory.as_deref().unwrap_or_default(), &self.to),
            (_, None) => (&self.private, &self.to),
        }
    }

    /// Whether the one physical call of the operation's record may be made now.
    fn issued<T>(&self, execution: &Execution<'_>, call: impl FnOnce() -> T) -> Option<T> {
        let scope = IssueScope {
            generation: self.generation.to_string(),
            operation: self.id.as_ref()?.as_str().to_owned(),
            first: 0,
            count: 1,
            action: IssueAction::Effect,
        };
        let _issue = execution.issue(scope).ok()?;
        Some(call())
    }

    /// Makes the directory of a creation whose id is reserved, and has it take
    /// the project's name.
    fn create(mut self: Box<Self>, execution: &Execution<'_>, reserved: Reserved) -> Next {
        self.outcome.id = Some(reserved.project);
        self.to.clone_from(&reserved.directory);
        self.phase = "directory.create";
        let engaged = Whole::engage(execution, &self.composition, reserved.project, &reserved.directory);
        self.reserved = Some(reserved);
        if !engaged {
            return self.undo(execution, "the new project's directory is claimed");
        }
        let made = self.issued(execution, || {
            let projects = self.composition.projects();
            projects.check_present().map_err(|error| error.to_string())?;
            let slugs = self.reserved.iter().flat_map(|reserved| &reserved.categories).map(|(_, slug)| slug.as_str());
            storage::make(projects, &self.private, slugs, &self.token)?;
            match storage::relocate(projects, &self.private, &self.to, &self.token) {
                Moved::There => Ok(()),
                Moved::Here { taken } => Err(format!("the directory could not take its name (taken: {taken})")),
                Moved::Unclear => Err("whether the directory took its name could not be told".to_owned()),
            }
        });
        match made {
            Some(Ok(())) => {
                self.phase = "database.commit";
                self.send(Pending::Commit)
            }
            Some(Err(why)) => self.undo(execution, &why),
            None => self.undo(execution, "the session is ending"),
        }
    }

    /// Proves the directory the project's own and claims it, before anything is
    /// recorded of what is to become of it.
    fn prove(mut self: Box<Self>, execution: &Execution<'_>, from: Recorded) -> Next {
        self.phase = "preflight.verify_source";
        let (project, own) = (from.project, from.owner.as_ref().filter(|(_, bound)| *bound));
        let Some((token, _)) = own else { return self.unowned(execution, UNBOUND) };
        let Some(directory) = from.directory.clone() else { return self.unowned(execution, WITHOUT_DIRECTORY) };
        self.token.clone_from(token);
        if !Whole::engage(execution, &self.composition, project, &directory) {
            return self.refuse(execution, Refusal::code(BUSY));
        }
        let projects = self.composition.projects();
        // Closed again at once: a share may refuse to move what is open.
        if let Err(code) = Root::open(projects, project, &directory, &self.token).and_then(|root| root.still(projects)) {
            let no_directory = code == PROJECT_DIRECTORY_INVALID && storage::look(projects, &directory, &self.token) == storage::Found::Other;
            self.from = Some(from);
            return self.unowned(execution, if no_directory { UNSAFE } else { code });
        }
        self.from = Some(from);
        if self.to.is_empty() {
            return self.send(Pending::Intend);
        }
        self.phase = "preflight.destination_check";
        match storage::look(projects, &self.to, &self.token) {
            storage::Found::Absent => self.send(Pending::Intend),
            storage::Found::Unknown => self.unmade(execution, None, "the new name could not be looked at"),
            _ => self.unmade(execution, Some(records::DESTINATION_EXISTS), "something has the directory's new name"),
        }
    }

    /// Moves the directory, which is recorded.
    fn relocate(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        self.phase = "directory.rename";
        let moved = self.issued(execution, || {
            let (from, to) = self.names();
            storage::relocate(self.composition.projects(), from, to, &self.token)
        });
        match moved {
            Some(Moved::There) => {
                self.moved = true;
                self.phase = "database.commit";
                self.send(Pending::Commit)
            }
            Some(Moved::Here { taken }) => {
                self.outcome.code = taken.then_some(records::DESTINATION_EXISTS);
                self.undo(execution, "the directory could not be moved")
            }
            Some(Moved::Unclear) => {
                self.moved = true;
                self.undo(execution, "whether the directory moved could not be told")
            }
            None => self.undo(execution, "the session is ending"),
        }
    }

    /// Puts storage back as it was before, whatever of it was changed. What the
    /// operation is told to have come to stays, unless that fails.
    fn undo(mut self: Box<Self>, _: &Execution<'_>, why: &str) -> Next {
        self.outcome.detail.get_or_insert_with(|| detail(why));
        let projects = self.composition.projects();
        let settling = if self.reserved.is_some() {
            match storage::unmake(projects, &self.private, &self.to, &self.token) {
                Cleared::Gone => Settling::Undone,
                Cleared::Kept => Settling::Kept,
                // Taken up again by the next session: nothing shows a project.
                Cleared::Later => Settling::Astray,
            }
        } else if !self.moved {
            Settling::Undone
        } else {
            let (from, to) = self.names();
            match storage::settled(projects, from, to, &self.token) {
                Moved::Here { .. } => Settling::Undone,
                Moved::There => match storage::relocate(projects, to, from, &self.token) {
                    Moved::There => Settling::Undone,
                    _ => Settling::Astray,
                },
                Moved::Unclear => Settling::Astray,
            }
        };
        if settling == Settling::Astray && self.reserved.is_none() {
            self.outcome.outcome = "recovery_required";
        }
        self.send(Pending::Settle(settling))
    }

    /// Removes what a deletion moved aside, a slice at a time.
    fn remove(mut self: Box<Self>, execution: &Execution<'_>, whole: bool) -> Next {
        let until = Instant::now() + SLICE;
        let mut stopped = false;
        let decide = || {
            stopped = execution.stop_requested();
            if stopped || Instant::now() >= until { Flow::Stop } else { Flow::Continue }
        };
        match storage::remove(self.composition.projects(), &self.private, &self.token, whole, decide) {
            // The next session removes the rest. The project is gone, and what
            // is told is what is so now.
            Removed::Stopped if stopped => {
                self.outcome.cleanup = Some("incomplete");
                self.end(execution)
            }
            Removed::Stopped => Next::Await(self, Wait::Yield),
            removed => {
                let whole = removed == Removed::Whole;
                self.outcome.cleanup = Some(if whole { "complete" } else { "incomplete" });
                self.send(Pending::Settle(Settling::Removed { whole }))
            }
        }
    }

    /// Goes on from what the write owner answered.
    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let Some(pending) = self.pending.take() else { return self.fail(execution, "a write completed that nobody waited for") };
        let disposition = written.disposition();
        let Written { outcome, reservation, .. } = written;
        drop(reservation);
        let decision = match outcome {
            WriteOutcome::Committed(decision) => decision,
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => {
                let why = fault.detail.to_string();
                return self.unwritten(execution, pending, disposition, &why);
            }
            WriteOutcome::NotAttempted(refusal) => return self.unwritten(execution, pending, disposition, &format!("not attempted: {refusal:?}")),
        };
        match (pending, &self.request) {
            (Pending::Decide, Some(Request::Create(_))) => match decision.take::<Decided<Reserved>>() {
                Some(Ok(reserved)) => self.create(execution, reserved),
                Some(Err(refusal)) => self.refuse(execution, refusal),
                None => self.fail(execution, "nothing was decided"),
            },
            (Pending::Decide, Some(Request::Update { moves, .. })) => match decision.take::<Decided<Updating>>() {
                Some(Ok(Updating::Updated(project))) => self.done(execution, Some(project)),
                Some(Ok(Updating::Relocates { .. })) if !moves => self.refuse(execution, Refusal::code(RELOCATES)),
                Some(Ok(Updating::Relocates { from, to })) => {
                    self.to = to;
                    self.prove(execution, from)
                }
                Some(Err(refusal)) => self.refuse(execution, refusal),
                None => self.fail(execution, "nothing was decided"),
            },
            (Pending::Decide, Some(Request::Delete { .. })) => match decision.take::<Decided<Deleting>>() {
                Some(Ok(Deleting::Deleted { title })) => {
                    self.outcome.title = Some(title);
                    self.outcome.cleanup = Some("complete");
                    self.done(execution, None)
                }
                Some(Ok(Deleting::Directory { title, from })) => {
                    self.outcome.title = Some(title);
                    self.prove(execution, from)
                }
                Some(Err(refusal)) => self.refuse(execution, refusal),
                None => self.fail(execution, "nothing was decided"),
            },
            (Pending::Intend, _) => match decision.take::<Decided<()>>() {
                Some(Ok(())) => self.relocate(execution),
                Some(Err(refusal)) if refusal.code == records::RECOVERY_PENDING => self.refuse(execution, refusal),
                Some(Err(refusal)) => {
                    self.unmade(execution, Some(refusal.code), "the project changed meanwhile, or its directory's name is taken")
                }
                None => self.fail(execution, "nothing was decided"),
            },
            (Pending::Commit, Some(Request::Delete { .. })) => match decision.take::<Decided<()>>() {
                Some(Ok(())) => {
                    self.removing = true;
                    self.outcome.outcome = "done";
                    self.remove(execution, true)
                }
                Some(Err(refusal)) => self.uncommitted(execution, refusal),
                None => self.undo(execution, "nothing was decided"),
            },
            (Pending::Commit, _) => match decision.take::<Decided<Project>>() {
                Some(Ok(project)) => self.done(execution, Some(project)),
                Some(Err(refusal)) => self.uncommitted(execution, refusal),
                None => self.undo(execution, "nothing was decided"),
            },
            (Pending::Settle(_), _) => self.settled(execution),
            _ => self.fail(execution, "the job has no request"),
        }
    }

    fn done(mut self: Box<Self>, execution: &Execution<'_>, project: Option<Project>) -> Next {
        self.outcome.outcome = "done";
        self.outcome.id = project.as_ref().map(|project| project.id).or(self.outcome.id);
        self.outcome.project = project;
        self.end(execution)
    }

    /// What was decided holds no more: storage is put back, and the request is
    /// told why.
    fn uncommitted(mut self: Box<Self>, execution: &Execution<'_>, refusal: Refusal) -> Next {
        if refusal.code == records::CHANGED {
            self.outcome.code = Some(refusal.code);
        } else {
            self.refused(refusal);
        }
        self.undo(execution, "the project changed meanwhile")
    }

    /// How the records stand after a transaction that may have committed: `None`
    /// where they cannot be read.
    fn committed(&self) -> Option<bool> {
        let id = self.id.as_ref()?;
        let project = self.outcome.id?;
        let standing = read(&self.composition, &self.generation, |store| store.deletion_standing(project, id)).ok()?;
        match (&self.request, standing) {
            (Some(Request::Delete { .. }), Standing { present, deleted }) => {
                let deleted = deleted?;
                // A project that is there and deleted contradicts itself.
                (present != deleted).then_some(deleted)
            }
            (_, Standing { deleted, .. }) => deleted,
        }
    }

    /// A transaction that did not commit, or may have.
    fn unwritten(mut self: Box<Self>, execution: &Execution<'_>, pending: Pending, disposition: Disposition, why: &str) -> Next {
        self.outcome.detail = Some(detail(&format!("{}: {why}", self.phase)));
        let uncertain = disposition == Disposition::Uncertain;
        match pending {
            // Of a creation, or of a directory that is to move, nothing but the
            // record of it can have been written.
            Pending::Decide if uncertain && !matches!(self.request, Some(Request::Create(_))) => {
                self.outcome.outcome = "unknown";
                self.end(execution)
            }
            Pending::Decide | Pending::Intend => {
                self.outcome.outcome = "failed";
                if uncertain { self.send(Pending::Settle(Settling::Undone)) } else { self.end(execution) }
            }
            Pending::Commit => match if uncertain { self.committed() } else { Some(false) } {
                Some(false) => self.undo(execution, why),
                Some(true) if matches!(self.request, Some(Request::Delete { .. })) => {
                    self.removing = true;
                    self.outcome.outcome = "done";
                    self.remove(execution, true)
                }
                // It is done, and what it came to is not known here any more;
                // or nothing is known. Storage is left as it is: the next
                // session resolves an operation that is not settled.
                Some(true) | None => {
                    self.outcome.outcome = "unknown";
                    self.end(execution)
                }
            },
            // Its record stays, which the next session settles.
            Pending::Settle(_) => self.settled(execution),
        }
    }

    /// The end of an operation that is not done, or of a deletion.
    fn settled(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        if self.removing && self.committed() != Some(true) {
            self.outcome.outcome = "unknown";
        }
        self.end(execution)
    }

    /// The diagnostic of a change that failed, as it is logged.
    fn diagnosis(&self, settling: Settling) -> Option<(&'static str, &'static str, &'static str, Value)> {
        let context = |attempted: bool, outcome: Option<&str>| {
            json!({
                "phase": self.phase, "slugChanged": true,
                "projectDir": self.from.as_ref().and_then(|from| from.directory.as_deref()),
                "targetProjectDir": self.to, "errorCode": self.outcome.code,
                "compensation": if attempted { json!({ "attempted": true, "outcome": outcome }) } else { json!({ "attempted": false }) },
            })
        };
        match (&self.request, settling) {
            (Some(Request::Update { .. }), Settling::Undone) => {
                let level = if self.outcome.outcome == "refused" && !self.moved { "warn" } else { "error" };
                Some((level, "project.update.failed", "Project update failed.", context(self.moved, self.moved.then_some("restored"))))
            }
            (Some(Request::Update { .. }), _) => {
                Some(("error", "project.update.rollback_failed", "Project directory rename could not be compensated.", context(true, Some("failed"))))
            }
            (Some(Request::Delete { .. }), Settling::Astray | Settling::Removed { whole: false }) => Some((
                "error",
                "project.delete.recovery_required",
                "A deleted project's directory was left in the projects folder, or could not be put back.",
                json!({ "directory": self.private, "deleted": self.removing }),
            )),
            (Some(Request::Create(_)), Settling::Kept | Settling::Astray) => Some((
                "error",
                "project.create.directory_left",
                "The directory of a project that was not created could not be removed.",
                json!({ "directory": self.to }),
            )),
            _ => None,
        }
    }

    fn settle(&self, w: &Write<'_>, settling: Settling) -> Result<(), PersistenceError> {
        let id = self.id.as_ref().ok_or_else(|| PersistenceError::Conflict("the operation has no id".to_owned()))?;
        let why = self.outcome.detail.as_deref();
        match settling {
            Settling::Undone => w.settle_project(id, ItemState::NotApplied, COMPENSATED, why)?,
            Settling::Kept => w.settle_project(id, ItemState::Uncertain, KEPT, why)?,
            Settling::Astray => w.suspend_project(id, why.unwrap_or("the directory is not where the records say"))?,
            Settling::Removed { whole } => w.settle_project(id, ItemState::Applied, if whole { COMPLETED } else { CLEANUP_INCOMPLETE }, None)?,
        }
        if let (Settling::Removed { whole: true }, Some(project)) = (settling, self.outcome.id) {
            w.log_deleted(project);
        }
        if let (Some((level, event, message, context)), Some(project)) = (self.diagnosis(settling), self.outcome.id) {
            w.log_project(&Told { level, kind: "diagnostic", event, message, project, context: &context });
        }
        Ok(())
    }
}

impl Continuation for Living {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn specification_claim(&self, declared: Declared) -> u64 {
        crate::specification::archive_claim(declared.bytes)
    }

    /// It takes no project's grant: what it needs of a project it claims itself
    /// ([`Whole`]).
    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(Arc::clone(&self.generation)),
            operation: None,
            phase: match self.pending {
                Some(Pending::Decide) => "decide",
                Some(Pending::Intend) => "intend",
                Some(Pending::Commit) => "commit",
                Some(Pending::Settle(_)) => "settle",
                None => "between",
            },
            item: self.outcome.id.and_then(|id| id.try_into().ok()),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Authorized(specification) => self.start(execution, specification),
            Completion::Reserved(mut reservation) => {
                if self.held.is_none() {
                    let Ok(unit) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
                        return self.fail(execution, "the reservation holds no database request unit");
                    };
                    self.held = Some(std::mem::replace(&mut reservation, unit));
                }
                let class = match self.pending {
                    Some(Pending::Commit | Pending::Settle(_)) => WriteClass::Settlement,
                    _ => WriteClass::Ordinary,
                };
                Next::Await(self, Wait::Write { class, reservation })
            }
            Completion::Written(written) => self.written(execution, written),
            Completion::Resumed if self.removing => self.remove(execution, false),
            // Stopped while it waited to write. What it did in storage before a
            // commit goes back while that is still possible; what it can record
            // no more the next session takes up.
            Completion::Stopped | Completion::Retired if self.pending == Some(Pending::Commit) => {
                self.pending = None;
                self.undo_unrecorded();
                self.fail(execution, "the session is ending")
            }
            // Its record stays, which the next session settles.
            _ if self.removing || matches!(self.pending, Some(Pending::Settle(_))) => self.settled(execution),
            _ => self.fail(execution, "it was stopped before it began"),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let nothing = || PersistenceError::Conflict("the job has nothing to write".to_owned());
        let request = self.request.as_ref().ok_or_else(nothing)?;
        let id = self.id.as_ref().ok_or_else(nothing)?;
        let label = self.composition.root_label();
        Ok(match (self.pending.ok_or_else(nothing)?, request) {
            (Pending::Decide, Request::Create(fields)) => Decision::new(w.begin_project(id, &self.private, &self.token, fields)?),
            (Pending::Decide, Request::Update { project, fields, .. }) => Decision::new(w.update_project(*project, fields)?),
            (Pending::Decide, Request::Delete { project }) => Decision::new(w.delete_project(*project, label)?),
            (Pending::Commit, Request::Create(fields)) => {
                Decision::new(w.finish_project(id, self.reserved.as_ref().ok_or_else(nothing)?, &self.token, fields)?)
            }
            (Pending::Intend, Request::Create(_)) => return Err(nothing()),
            (Pending::Intend, Request::Update { .. }) => {
                Decision::new(w.begin_relocation(id, self.from.as_ref().ok_or_else(nothing)?, &self.to, label)?)
            }
            (Pending::Intend, Request::Delete { .. }) => {
                Decision::new(w.begin_deletion(id, self.from.as_ref().ok_or_else(nothing)?, &self.private, label)?)
            }
            (Pending::Commit, Request::Update { fields, .. }) => {
                Decision::new(w.finish_relocation(id, self.from.as_ref().ok_or_else(nothing)?, &self.to, fields)?)
            }
            (Pending::Commit, Request::Delete { .. }) => Decision::new(w.finish_deletion(id, self.from.as_ref().ok_or_else(nothing)?)?),
            (Pending::Settle(settling), _) => {
                self.settle(w, settling)?;
                Decision::new(())
            }
        })
    }

    /// A change of the record alone, or the deletion of a project without a
    /// directory, leaves nothing it could be recognized by. Everything else
    /// finds its own operation.
    fn retries_uncertain(&self) -> bool {
        !matches!((self.pending, &self.request), (Some(Pending::Decide), Some(Request::Update { .. } | Request::Delete { .. })))
    }
}

impl Living {
    /// Puts the directory back where nothing can be recorded any more, which
    /// leaves less for the next session. Its record tells whichever it finds.
    fn undo_unrecorded(&self) {
        let projects = self.composition.projects();
        if self.reserved.is_some() {
            storage::unmake(projects, &self.private, &self.to, &self.token);
        } else if self.moved {
            let (from, to) = self.names();
            storage::relocate(projects, to, from, &self.token);
        }
    }
}

#[cfg(test)]
mod tests;
