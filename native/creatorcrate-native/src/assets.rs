//! Changes of where the file of an asset is: its renaming, with or without its
//! extension, and its movement into a category's directory or the project's own.
//! One gated continuation job kind, [`KIND`], whose specification names one
//! operation. The decisions are `persistence::assets`'; what is done in the
//! project's directory is [`storage`]'s; what an interruption left is
//! [`recovery`]'s. What is done with the files of several assets at once is an
//! operation of the same kind, which [`batch`] carries out; an Auto Rename is
//! one that [`numbering`] reviews first.
//!
//! **Order.** The change is decided from the records, the project's directory
//! is proven its own and both names are looked at. Then the movement is
//! recorded, made, and registered with everything the application may see of
//! it, or the file goes back. No transaction is open while storage is asked for
//! anything, and no worker is held while a transaction is waited for.
//!
//! **What it holds up.** Nothing but what concerns the same names. The job
//! takes no project's grant. It claims the writes of its two names
//! ([`Both`]), at once or not at all ([`BUSY`]): only work on the whole
//! directory, such as its renaming, or a live reader of either name excludes
//! it, and a job under the grant of the whole project, which begins only once
//! no such claim is held. Whether another change concerns a name is decided by the one transaction
//! that admits it ([`crate::persistence::assets::PATH_PENDING`]), so changes of
//! other files of the project go on beside it. A scan leaves both names alone
//! from the admission on.
//!
//! **Interruption.** The operation is recorded before storage is touched and is
//! owned by its job while that runs, so one without an owner was interrupted.
//! The automatic recovery of the session (`crate::recovery::automatic`), or
//! "Check again", resolves it.
//!
//! **What it tells.** The retained result ([`summary`]) says what was
//! established and nothing more: `done`; `refused`, with nothing changed;
//! `failed`, with nothing changed or the file put back; `recovery_required`,
//! with the file where the records do not say; `unknown`.

pub(crate) mod batch;
mod numbering;
pub(crate) mod recovery;
pub(crate) mod storage;

use std::sync::Arc;

use serde_json::{Value, json};

use crate::authentication::{fill_random, lower_hex};
use crate::durable::Names;
use crate::jobs::authority::{Binding, Engaged, Footprint};
use crate::jobs::{
    Authority, Bound, Class, Completion, Continuation, Decision, Declared, Disposition, Execution, Identity, IssueAction, IssueScope, Need,
    Next, Reservation, Resource, Retained, SpecificationAuthority, Wait, WriteClass, WriteOutcome, Written,
};
use crate::persistence::assets::{
    Asked, BUSY, CONFLICT, Change, DIRECTORY_UNSAFE, Ending, Facts, Moving, NAME_BYTES, PATH_BYTES, Place, Planned, SOURCE_UNSAFE, Standing,
};
use crate::persistence::category::management::MAX_SAFE_INTEGER;
use crate::persistence::creation::Decided;
use crate::persistence::records::{OperationId, Write};
use crate::persistence::{PersistenceError, Store};
use crate::recovery::job::Composition;
use crate::scan::root::Root;
use crate::specification::ALLOCATION_OVERHEAD;
use crate::specification::json::{self as text, Node};
use storage::{Found, Moved, Returned};

/// The job kind, and the key of its retained result's summary.
pub const KIND: &str = "asset_change";
/// The one engine label its jobs are submitted under: they take no grant, so
/// two of them hold up neither each other nor anything else.
pub const GRANT: &str = "asset-change";

const UNBOUND: &str = "UNBOUND";
/// The project records no directory.
const WITHOUT_DIRECTORY: &str = "PROJECT_DIRECTORY_UNSAFE";
const SOURCE_MISSING: &str = "SOURCE_MISSING";
const SOURCE_SYMLINK: &str = "SOURCE_SYMLINK";
const SOURCE_NOT_REGULAR: &str = "SOURCE_NOT_REGULAR";
const DIRECTORY_MISSING: &str = "DESTINATION_DIRECTORY_MISSING";

const fn allocated(bytes: usize) -> usize {
    bytes + ALLOCATION_OVERHEAD as usize
}

/// The texts of one decided change: its two paths, the project's directory
/// and token, and a category's directory.
const MOVING_BYTES: usize = size_of::<(Moving, Facts)>() + 2 * allocated(PATH_BYTES + NAME_BYTES) + 3 * allocated(NAME_BYTES);
/// What a job holds beside its request: the change as it is decided, kept and
/// claimed, and once more as a transaction decides it again; its record's
/// context and the asset's row, each as text and as the tree it is made from,
/// in storage that may have grown to twice it; and statements.
const FIXED_BYTES: usize = size_of::<Changing>() + 4 * MOVING_BYTES + 8 * allocated(6 * 2 * (PATH_BYTES + NAME_BYTES)) + 64 * 1024;
const _: () = assert!(FIXED_BYTES < 1024 * 1024);

/// What a specification asks for.
#[derive(Debug)]
enum Request {
    One(&'static str, Asked),
    Several(batch::Request),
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
    let [operation, project, asset, name, category, reviewed] = root.fields(["operation", "project", "asset", "name", "category", "reviewed"]);
    let id = |node: Option<Node<'_>>, name: &str| {
        node.filter(|node| !node.is_object() && !node.is_array())
            .and_then(|node| node.value().as_i64())
            .filter(|id| (1..=MAX_SAFE_INTEGER).contains(id))
            .ok_or_else(|| format!("\"{name}\" must be a positive safe integer"))
    };
    let string = |node: Node<'_>, name: &str| node.is_string().then(|| node.string()).flatten().ok_or_else(|| format!("\"{name}\" must be a string"));
    let name = || string(name.ok_or("\"name\" is missing")?, "name");
    let operation = operation.and_then(|operation| operation.string());
    if let Some(several) = operation.as_deref().and_then(|operation| batch::parse(root, operation)) {
        return several.map(Request::Several);
    }
    let (operation, change) = match operation.as_deref() {
        Some("rename") => ("rename", Change::Name(name()?)),
        Some("rename_basename") => ("rename_basename", Change::Basename(name()?)),
        Some("move") => {
            let category = category.ok_or("\"category\" is missing")?;
            ("move", Change::Into(if category.value().is_null() { None } else { Some(id(Some(category), "category")?) }))
        }
        _ => return Err("\"operation\" must be \"rename\", \"rename_basename\", \"move\" or one of several assets".to_owned()),
    };
    let reviewed = reviewed.map(|reviewed| string(reviewed, "reviewed")).transpose()?;
    Ok(Request::One(operation, Asked { project: id(project, "project")?, asset: id(asset, "asset")?, change, reviewed }))
}

/// Each text as submitted, as decoded and as the name made from it.
fn asked_bytes(asked: &Asked) -> u64 {
    let texts = [
        match &asked.change {
            Change::Name(name) | Change::Basename(name) => name.len(),
            Change::Into(_) => 0,
        },
        asked.reviewed.as_ref().map_or(0, String::len),
    ];
    texts.into_iter().map(|bytes| 3 * (bytes + NAME_BYTES) as u64 + 3 * ALLOCATION_OVERHEAD).sum()
}

/// The claim of the two names a change concerns: the one it vacates and the
/// one it takes.
pub(crate) struct Both {
    project: String,
    root: String,
    directory: String,
    names: Names,
    from: String,
    to: String,
}

impl Both {
    /// Claims the names of `moving` for the job of `execution`, or not at all;
    /// whether it did.
    pub(crate) fn engage(execution: &Execution<'_>, root_label: &str, names: Names, moving: &Moving) -> bool {
        let both = Both {
            project: moving.project.to_string(),
            root: root_label.to_owned(),
            directory: moving.directory.clone(),
            names,
            from: moving.from.clone(),
            to: moving.to.clone(),
        };
        execution.engage(Arc::new(both), &crate::ownership::recovery::grant(moving.project))
    }
}

impl Footprint for Both {
    fn binding(&self) -> Binding<'_> {
        Binding { project: &self.project, root: &self.root, directory: &self.directory, names: self.names }
    }

    fn reads(&self, _: &str, _: bool, _: Names) -> bool {
        false
    }

    fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        visit(&self.from, true) || visit(&self.to, false)
    }

    /// Both are held from the claim until it is given up.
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
    /// The asset as it is recorded now.
    asset: Option<Value>,
    id: Option<i64>,
    generation: String,
    /// For the log of the worker alone.
    detail: Option<String>,
}

/// The job's retained result as the job reply reports it.
pub fn summary(retained: &Retained) -> Option<Value> {
    let Some(told) = retained.0.downcast_ref::<Outcome>() else { return batch::summary(retained) };
    Some(json!({ KIND: {
        "operation": told.operation, "outcome": told.outcome, "code": told.code, "id": told.id, "asset": told.asset,
        "generation": told.generation,
    } }))
}

/// The transaction the job waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    /// Records that the file moves.
    Admit,
    /// Registers that it has.
    Register,
    /// Records how it ended otherwise.
    End(Ending),
}

/// An operation, as a job.
pub struct Changing {
    composition: Arc<Composition>,
    generation: Arc<str>,
    asked: Option<Asked>,
    outcome: Outcome,
    pending: Option<Pending>,
    /// What it holds, for its release alone.
    held: Option<Reservation>,
    /// The unit each transaction takes in turn.
    unit: Option<Reservation>,
    id: Option<OperationId>,
    /// Ends with the job: an operation nobody owns was interrupted.
    authority: Option<Authority>,
    /// The project's directory, once it is proven.
    root: Option<Root>,
    /// The one change, with its file as it was seen last.
    changes: Vec<(Moving, Facts)>,
}

pub(crate) fn detail(text: &str) -> String {
    let mut end = text.len().min(512);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

pub(crate) fn read<T>(composition: &Composition, generation: &str, body: impl FnOnce(&Store) -> Result<T, PersistenceError>) -> Result<T, PersistenceError> {
    let store = composition.reader().map_err(PersistenceError::Conflict)?;
    if store.generation() != generation {
        return Err(PersistenceError::GenerationMismatch);
    }
    let read = store.read(body)?;
    store.close()?;
    read
}

/// Looks at everything a change depends on in the project's directory, in the
/// order it is told: the file to move as it is now, or why it is not moved.
fn inspect(root: &Root, planned: Planned) -> Result<(Moving, Facts), &'static str> {
    let (moving, code, taken) = match planned {
        Planned::Moving { moving, code, taken } => (moving, code, taken),
        Planned::Refused { code, .. } => return Err(code),
        Planned::Unowned { .. } => return Err(UNBOUND),
    };
    let look = |path: &str| storage::look(&root.directory, path);
    if let Place::Into(Some(into)) = &moving.place {
        match look(&into.slug) {
            Found::Directory => {}
            Found::Absent => return Err(DIRECTORY_MISSING),
            _ => return Err(DIRECTORY_UNSAFE),
        }
    }
    if let Some(code) = code {
        return Err(code);
    }
    let file = match look(&moving.from) {
        Found::File(file) => file,
        Found::Absent => return Err(SOURCE_MISSING),
        Found::Link => return Err(SOURCE_SYMLINK),
        Found::Directory | Found::Other => return Err(SOURCE_NOT_REGULAR),
        Found::Unsafe | Found::Unknown => return Err(SOURCE_UNSAFE),
    };
    match look(&moving.to) {
        Found::Unsafe => Err(DIRECTORY_UNSAFE),
        _ if taken => Err(CONFLICT),
        Found::Absent => Ok((moving, file)),
        Found::Unknown => Err(DIRECTORY_UNSAFE),
        _ => Err(CONFLICT),
    }
}

impl Changing {
    pub fn new(composition: Arc<Composition>) -> Changing {
        let generation = composition.generation();
        Changing {
            outcome: Outcome { operation: "unknown", outcome: "failed", code: None, asset: None, id: None, generation: generation.clone(), detail: None },
            composition,
            generation: generation.into(),
            asked: None,
            pending: None,
            held: None,
            unit: None,
            id: None,
            authority: None,
            root: None,
            changes: Vec::new(),
        }
    }

    fn start(mut self: Box<Self>, execution: &Execution<'_>, specification: crate::jobs::Specification) -> Next {
        let crate::jobs::Specification { reservation, bytes, admission, .. } = specification;
        let (operation, asked) = match parse(&bytes, &admission) {
            Ok(Request::One(operation, asked)) => (operation, asked),
            Ok(Request::Several(request)) => {
                drop(bytes);
                return batch::Batching::begin(self.composition, self.generation, request, reservation, execution);
            }
            Err(error) => return Next::Done(Err(detail(&error))),
        };
        drop(bytes);
        self.outcome.operation = operation;
        self.outcome.id = Some(asked.asset);
        let need = FIXED_BYTES as u64 + asked_bytes(&asked);
        self.asked = Some(asked);
        let mut id = [0u8; 16];
        let Some(id) = fill_random(&mut id).ok().and_then(|()| OperationId::parse(&lower_hex(&id))) else {
            return self.fail(execution, "no random bytes could be had");
        };
        // Owned before it is recorded, so that its record is never taken for an
        // interrupted one.
        match execution.own(&self.generation, id.as_str()) {
            Ok(owned) => self.authority = Some(owned.into_authority()),
            Err(refused) => return self.fail(execution, &format!("the operation could not be owned: {refused:?}")),
        }
        self.id = Some(id);
        drop(reservation);
        // The memory is held for as long as the job is.
        Next::Await(
            self,
            Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::DatabaseRequests, Need::count(1)), (Resource::Structures, Need::new(0, need))] },
        )
    }

    fn send(mut self: Box<Self>, execution: &Execution<'_>, pending: Pending) -> Next {
        let Some(reservation) = self.unit.take() else { return self.fail(execution, "the job holds no database request unit") };
        self.pending = Some(pending);
        let class = if pending == Pending::Admit { WriteClass::Ordinary } else { WriteClass::Settlement };
        Next::Await(self, Wait::Write { class, reservation })
    }

    /// Ends as its outcome says.
    fn end(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        // The names are anyone's again before the answer is told.
        execution.release_footprint();
        self.authority = None;
        let Changing { outcome, held, unit, .. } = *self;
        drop((held, unit));
        let settled = execution.settle_processing(
            &format!("asset {}", outcome.operation),
            matches!(outcome.outcome, "done" | "refused"),
            outcome.detail.as_deref().filter(|_| outcome.outcome != "refused"),
            || Some(format!("the asset's {} ended {}", outcome.operation, outcome.outcome)),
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

    fn unknown(mut self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        self.outcome.outcome = "unknown";
        self.outcome.detail = Some(detail(why));
        self.end(execution)
    }

    fn refused(&mut self, code: &'static str) {
        self.outcome.outcome = "refused";
        self.outcome.code = Some(code);
    }

    fn refuse(mut self: Box<Self>, execution: &Execution<'_>, code: &'static str) -> Next {
        self.refused(code);
        self.end(execution)
    }

    fn done(mut self: Box<Self>, execution: &Execution<'_>, asset: Option<Value>) -> Next {
        self.outcome.outcome = "done";
        self.outcome.asset = asset;
        self.end(execution)
    }

    /// Decides the change, claims its names and looks at storage, before
    /// anything is recorded.
    fn prepare(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let Some(asked) = self.asked.take() else { return self.fail(execution, "the job has no request") };
        let decide = |this: &Self| read(&this.composition, &this.generation, |store| store.plan_asset_change(&asked));
        let planned = match decide(&self) {
            Ok(Ok(planned)) => planned,
            Ok(Err(refusal)) => return self.refuse(execution, refusal.code),
            Err(error) => return self.fail(execution, &error.to_string()),
        };
        let (directory, owner) = match &planned {
            Planned::Unowned { directory: false } => return self.refuse(execution, WITHOUT_DIRECTORY),
            Planned::Unowned { directory: true } => return self.refuse(execution, UNBOUND),
            Planned::Refused { directory, owner, .. } => (directory, owner),
            Planned::Moving { moving, .. } => {
                if !Both::engage(execution, self.composition.root_label(), self.composition.names(), moving) {
                    return self.refuse(execution, BUSY);
                }
                (&moving.directory, &moving.owner)
            }
        };
        let projects = self.composition.projects();
        let root = match Root::open(projects, asked.project, directory, owner) {
            Ok(root) => root,
            // A project whose directory was renamed since the decision has it
            // under the name its record gives it now.
            Err(code) => {
                let elsewhere = !matches!(decide(&self), Ok(Ok(now)) if now == planned);
                return self.refuse(execution, if elsewhere { BUSY } else { code });
            }
        };
        match inspect(&root, planned) {
            Ok(change) => {
                self.changes = vec![change];
                self.root = Some(root);
                self.send(execution, Pending::Admit)
            }
            Err(code) => self.refuse(execution, code),
        }
    }

    /// Whether the one physical call of the operation's record may be made now.
    fn issued<T>(&self, execution: &Execution<'_>, call: impl FnOnce(&Root, &Moving, &Facts) -> T) -> Option<T> {
        let scope = IssueScope {
            generation: self.generation.to_string(),
            operation: self.id.as_ref()?.as_str().to_owned(),
            first: 0,
            count: 1,
            action: IssueAction::Effect,
        };
        let (root, (moving, file)) = (self.root.as_ref()?, self.changes.first()?);
        let _issue = execution.issue(scope).ok()?;
        Some(call(root, moving, file))
    }

    /// Moves the file, whose movement is recorded.
    fn relocate(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let moved = self.issued(execution, |root, moving, file| {
            // Its directory may be another one since it was proven.
            root.still(self.composition.projects()).map(|()| storage::relocate(&root.directory, &moving.from, &moving.to, file))
        });
        match moved {
            Some(Ok(Moved::There(now))) => {
                self.changes[0].1 = now;
                self.send(execution, Pending::Register)
            }
            Some(Ok(Moved::Here { taken: true })) => {
                self.refused(CONFLICT);
                self.send(execution, Pending::End(Ending::Undone))
            }
            Some(Ok(Moved::Here { taken: false })) => self.undone(execution, "the file could not be moved"),
            Some(Ok(Moved::Gone)) => {
                self.refused(SOURCE_MISSING);
                self.send(execution, Pending::End(Ending::Lost))
            }
            Some(Ok(Moved::Twice | Moved::Unclear)) => self.undo(execution, "whether the file moved could not be told"),
            Some(Err(code)) => {
                self.refused(code);
                self.send(execution, Pending::End(Ending::Undone))
            }
            None => self.undone(execution, "the session is ending"),
        }
    }

    /// Nothing moved, for no reason of the request's.
    fn undone(mut self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        self.outcome.outcome = "failed";
        self.outcome.detail = Some(detail(why));
        self.send(execution, Pending::End(Ending::Undone))
    }

    /// Has the file be where it was. What the operation is told to have come to
    /// stays, unless that fails.
    fn undo(mut self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        self.outcome.detail.get_or_insert_with(|| detail(why));
        let (Some(root), Some((moving, file))) = (&self.root, self.changes.first()) else {
            return self.fail(execution, "the job has no change");
        };
        let ending = match storage::put_back(&root.directory, &moving.from, &moving.to, file) {
            Returned::Back => Ending::Undone,
            Returned::Gone => {
                self.outcome.outcome = "unknown";
                Ending::Lost
            }
            Returned::Astray => {
                self.outcome.outcome = "recovery_required";
                Ending::Astray
            }
        };
        self.send(execution, Pending::End(ending))
    }

    /// Goes on from what the write owner answered.
    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let Some(pending) = self.pending.take() else { return self.fail(execution, "a write completed that nobody waited for") };
        let disposition = written.disposition();
        let Written { outcome, reservation, .. } = written;
        self.unit = Some(reservation);
        let decision = match outcome {
            WriteOutcome::Committed(decision) => decision,
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => {
                let why = fault.detail.to_string();
                return self.unwritten(execution, pending, disposition, &why);
            }
            WriteOutcome::NotAttempted(refusal) => return self.unwritten(execution, pending, disposition, &format!("not attempted: {refusal:?}")),
        };
        match pending {
            Pending::Admit => match decision.take::<Decided<()>>() {
                Some(Ok(())) => self.relocate(execution),
                Some(Err(refusal)) => self.refuse(execution, refusal.code),
                None => self.fail(execution, "nothing was decided"),
            },
            Pending::Register => match decision.take::<Decided<Vec<Value>>>() {
                Some(Ok(mut assets)) => self.done(execution, assets.pop()),
                Some(Err(refusal)) => {
                    self.refused(refusal.code);
                    self.undo(execution, "what the change was decided from holds no more")
                }
                None => self.undo(execution, "nothing was decided"),
            },
            Pending::End(_) => self.end(execution),
        }
    }

    /// A transaction that did not commit, or may have.
    fn unwritten(mut self: Box<Self>, execution: &Execution<'_>, pending: Pending, disposition: Disposition, why: &str) -> Next {
        let uncertain = disposition == Disposition::Uncertain;
        match pending {
            Pending::Admit if uncertain => self.undone(execution, why),
            Pending::Admit => self.fail(execution, why),
            Pending::Register => {
                let standing = match (uncertain, &self.id, self.outcome.id) {
                    (false, ..) => Ok(Standing::Unregistered),
                    (true, Some(id), Some(asset)) => {
                        read(&self.composition, &self.generation, |store| store.asset_change_standing(id, asset))
                    }
                    _ => Err(PersistenceError::Conflict("the operation has no id".to_owned())),
                };
                match standing {
                    Ok(Standing::Registered(asset)) => self.done(execution, Some(asset)),
                    Ok(Standing::Unregistered) => {
                        self.outcome.outcome = "failed";
                        self.undo(execution, why)
                    }
                    // Nothing is known. The file is left where it is: recovery
                    // reads what was recorded once it can be read.
                    Err(_) => self.unknown(execution, why),
                }
            }
            // Its record stays, which recovery settles.
            Pending::End(_) => {
                self.outcome.detail.get_or_insert_with(|| detail(why));
                self.end(execution)
            }
        }
    }
}

impl Continuation for Changing {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn specification_claim(&self, declared: Declared) -> u64 {
        crate::specification::archive_claim(declared.bytes)
    }

    /// It takes no project's grant: what it needs of a project it claims itself
    /// ([`Both`]).
    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(Arc::clone(&self.generation)),
            operation: self.id.as_ref().map(|id| id.as_str().into()),
            phase: match self.pending {
                Some(Pending::Admit) => "admit",
                Some(Pending::Register) => "register",
                Some(Pending::End(_)) => "end",
                None => "between",
            },
            item: self.outcome.id.and_then(|id| id.try_into().ok()),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Authorized(specification) => self.start(execution, specification),
            Completion::Reserved(mut reservation) => {
                let Ok(unit) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
                    return self.fail(execution, "the reservation holds no database request unit");
                };
                self.held = Some(reservation);
                self.unit = Some(unit);
                self.prepare(execution)
            }
            Completion::Written(written) => self.written(execution, written),
            // The file has moved and nothing can be recorded any more. Its
            // record tells recovery everything it needs.
            _ if self.pending == Some(Pending::Register) => self.unknown(execution, "the session is ending"),
            _ if matches!(self.pending, Some(Pending::End(_))) => self.end(execution),
            _ => self.fail(execution, "it was stopped before it began"),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let nothing = || PersistenceError::Conflict("the job has nothing to write".to_owned());
        let id = self.id.as_ref().ok_or_else(nothing)?;
        Ok(match self.pending.ok_or_else(nothing)? {
            Pending::Admit => Decision::new(w.admit_asset_changes(id, self.composition.root_label(), &self.changes)?),
            Pending::Register => Decision::new(w.register_asset_changes(id, &self.changes)?),
            Pending::End(ending) => {
                w.end_asset_changes(id, ending, self.outcome.detail.as_deref())?;
                Decision::new(())
            }
        })
    }
}

#[cfg(test)]
pub(crate) mod tests;
