//! The recovery of a project directory's ownership an operator asks for
//! (PM-1C2): that the directory a project records is the one that belongs to
//! it. The operator's word takes the place of the proof adoption needs
//! ([`super::adoption`]); no manifest is read. Nothing else ever starts one.
//!
//! **Looking** ([`inspection`]) is a read under the request's own authority. It
//! reads the records in short snapshots and the marker between them, holding no
//! connection meanwhile, on the one read thread that may wait for storage, so
//! storage that does not answer holds up no other read. It tells no path and no
//! token. Where it finds ownership sound but a note of adoption still says
//! otherwise, the note is retired by a background job of the session
//! ([`Retiring`]), since a read writes nothing.
//!
//! **Recovering** ([`Recovering`]) is a job of the request that confirmed what
//! it was shown: the confirmation names it by an opaque version of exactly
//! those facts ([`Observed::version`]), and anything that changed since refuses
//! it. Only the directory that is recorded is considered; its record is never
//! changed.
//!
//! **Token.** The one the project is bound to or has pending, or that of a
//! valid marker nobody has, or a new one. A marker whose token is another
//! project's is never touched.
//!
//! **Order.** As everywhere here, the token is pending before the marker holds
//! it and bound only after ([`Plan`]). A marker in the way is moved aside
//! within the directory, proven to be the one that was seen, and removed only
//! once the binding committed. Until the new marker is exposed a failure takes
//! back what the attempt did; from then on it is left to be completed, and the
//! old marker stays aside as evidence.

use std::sync::Arc;

use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::entry::{Uncreated, Unmoved};
use super::marker::{self, Aside, Marker};
use super::{Directory, Finding, Standing, reason};
use crate::jobs::{
    Class, Completion, Continuation, Decision, Execution, Identity, Need, Next, Reservation, Resource, Retained, Wait, WriteClass,
    WriteOutcome, Written,
};
use crate::persistence::ownership::{Pending, RETRYABLE, Subject};
use crate::persistence::records::Write;
use crate::persistence::{PersistenceError, Store};
use crate::reads::BackupRead;
use crate::recovery::job::{Composition, MAX_PROJECT_ID};

/// The job kind, and the key of its retained result's summary.
pub(crate) const KIND: &str = "project_ownership_recovery";
/// The catalogue read that looks at one project ([`inspection`]).
pub(crate) const READ: &str = "ownership_recovery";
/// What the grant key of a project's recoveries begins with. No other work
/// takes it, so one holds up nothing but another of the same project.
const LANE: &str = "project-ownership:";
/// What a recovery holds: itself, its result, and the texts of both.
const HELD_BYTES: u64 = 64 * 1024;
const VERSION_BYTES: usize = 16;

/// The engine's grant key of the recoveries of `project`.
pub(crate) fn grant(project: i64) -> String {
    format!("{LANE}{project}")
}

/// How ownership is recovered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    /// Nothing is there: a new token, its marker, the binding.
    CreateMarker,
    /// A valid marker nobody has: its token becomes the project's.
    AdoptMarker,
    /// Interrupted after the marker: only the binding is left.
    CompletePending,
    /// Interrupted before it.
    PublishPending,
    /// The bound project's marker is gone: it is created again.
    RestoreMarker,
    /// Another or a malformed marker makes way.
    ReplaceMarker,
}

impl Plan {
    fn name(self) -> &'static str {
        match self {
            Plan::CreateMarker => "create-marker",
            Plan::AdoptMarker => "adopt-marker",
            Plan::CompletePending => "complete-pending",
            Plan::PublishPending => "publish-pending",
            Plan::RestoreMarker => "restore-marker",
            Plan::ReplaceMarker => "replace-marker",
        }
    }
}

/// What can be done about a project, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    /// Nothing has to be.
    None(&'static str),
    /// It is the application's to do, or cannot be looked at now.
    Later(String),
    /// Something has to be resolved in the storage first.
    Blocked(&'static str),
    Recover(Plan, String),
}

impl Action {
    fn told(&self) -> (&'static str, &str) {
        match self {
            Action::None(reason) => ("none", reason),
            Action::Later(reason) => ("retry-later", reason),
            Action::Blocked(reason) => ("blocked", reason),
            Action::Recover(_, reason) => ("recover", reason),
        }
    }

    fn plan(&self) -> Option<Plan> {
        if let Action::Recover(plan, _) = self { Some(*plan) } else { None }
    }
}

/// A project as it was looked at.
struct Observed {
    subject: Subject,
    action: Action,
    directory: Option<Directory>,
    marker: Option<Marker>,
    /// The other project that has the marker's token.
    taken: bool,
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

/// Looks at project `project`, none if there is no such project. Writes
/// nothing.
fn observe(composition: &Composition, generation: &str, project: i64) -> Result<Option<Observed>, PersistenceError> {
    let Some(subject) = read(composition, generation, |store| store.ownership_subject(project))? else { return Ok(None) };
    let mut seen = Observed { subject, action: Action::None("not-required"), directory: None, marker: None, taken: false };
    seen.action = decide(composition, generation, &mut seen)?;
    Ok(Some(seen))
}

fn decide(composition: &Composition, generation: &str, seen: &mut Observed) -> Result<Action, PersistenceError> {
    let subject = &seen.subject;
    let Some(name) = &subject.directory else {
        return Ok(if subject.row.is_some() { Action::Blocked(reason::WITHOUT_DIRECTORY) } else { Action::None("not-required") });
    };
    let directory = match Directory::open(composition.projects(), subject.project, name) {
        Ok(directory) => directory,
        Err(Finding::Later(reason)) => return Ok(Action::Later(reason.to_owned())),
        Err(Finding::Decide(reason)) => return Ok(Action::Blocked(reason)),
    };
    let marker = seen.marker.insert(marker::read(&directory));
    seen.directory = Some(directory);
    let found = match marker {
        Marker::Unavailable => return Ok(Action::Later(reason::MARKER_UNAVAILABLE.to_owned())),
        Marker::Detached => return Ok(Action::Later(reason::DIRECTORY_MISSING.to_owned())),
        Marker::Unsafe => return Ok(Action::Blocked("marker-unsafe")),
        Marker::Missing => None,
        Marker::Malformed(_) => Some(None),
        Marker::Valid(token, _) => {
            seen.taken = read(composition, generation, |store| store.ownership_holder(token))?.is_some_and(|holder| holder != subject.project);
            if seen.taken {
                return Ok(Action::Blocked(reason::TOKEN_IN_USE));
            }
            Some(Some(token.as_str()))
        }
    };
    let plan = match (&subject.row, found) {
        (Some(row), Some(Some(token))) if token == row.token => {
            if row.bound {
                return Ok(Action::None("bound"));
            }
            Plan::CompletePending
        }
        (Some(row), None) => if row.bound { Plan::RestoreMarker } else { Plan::PublishPending },
        (None, None) => Plan::CreateMarker,
        (None, Some(Some(_))) => Plan::AdoptMarker,
        (_, Some(_)) => Plan::ReplaceMarker,
    };
    let bound = subject.row.as_ref().is_some_and(|row| row.bound);
    Ok(match &subject.unresolved {
        // What adoption still tries, or has not come to, is not offered. It
        // never repairs what is bound, so that waits for nothing.
        Some(unresolved) if unresolved.status == RETRYABLE => Action::Later(unresolved.reason().to_owned()),
        None if !bound && (subject.row.is_some() || subject.awaiting) => Action::Later("automatic-adoption-pending".to_owned()),
        Some(unresolved) => Action::Recover(plan, unresolved.reason().to_owned()),
        None => Action::Recover(plan, plan.name().to_owned()),
    })
}

impl Observed {
    fn marker_told(&self) -> Option<&'static str> {
        Some(match self.marker.as_ref()? {
            Marker::Missing => "missing",
            Marker::Malformed(_) => "malformed",
            Marker::Unsafe => "unsafe",
            Marker::Unavailable | Marker::Detached => "unavailable",
            Marker::Valid(token, _) => match &self.subject.row {
                Some(row) if row.token == *token => "matching",
                _ if self.taken => "owned-by-another-project",
                Some(_) => "different",
                None => "unclaimed",
            },
        })
    }

    /// An opaque name for exactly the facts a confirmation is about. A token
    /// only enters it digested. File IDs do not: a share that was connected
    /// again reports others for the same files.
    fn version(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"creatorcrate.ownership-recovery.v2\0");
        let mut fact = |fact: Option<&[u8]>| {
            digest.update([u8::from(fact.is_some())]);
            digest.update((fact.map_or(0, <[u8]>::len) as u64).to_be_bytes());
            digest.update(fact.unwrap_or_default());
        };
        let Subject { project, directory, row, .. } = &self.subject;
        fact(Some(&project.to_be_bytes()));
        fact(directory.as_deref().map(str::as_bytes));
        fact(row.as_ref().map(|row| row.token.as_bytes()));
        fact(row.as_ref().map(|row| if row.bound { &b"bound"[..] } else { b"pending" }));
        fact(self.marker_told().map(str::as_bytes));
        if let Some(Marker::Valid(_, evidence) | Marker::Malformed(evidence)) = &self.marker {
            let (size, content) = evidence.content();
            fact(Some(&size.to_be_bytes()));
            fact(Some(&content));
        }
        let (action, reason) = self.action.told();
        fact(Some(action.as_bytes()));
        fact(Some(reason.as_bytes()));
        fact(self.action.plan().map(|plan| plan.name().as_bytes()));
        crate::authentication::lower_hex(&digest.finalize()[..VERSION_BYTES]).to_string()
    }

    /// What a browser may be told of it.
    fn told(&self) -> Value {
        let (action, reason) = self.action.told();
        json!({
            "project_id": self.subject.project,
            "action": action,
            "reason": reason,
            "plan": self.action.plan().map(Plan::name),
            "binding": self.subject.row.as_ref().map(|row| if row.bound { "bound" } else { "pending" }),
            "marker": self.marker_told(),
            "classification": self.subject.unresolved.as_ref().map(|unresolved| json!({ "status": unresolved.status, "reason": unresolved.reason() })),
            "status_version": self.version(),
        })
    }
}

/// The note of adoption that ownership found sound contradicts.
struct Retiring {
    generation: Arc<str>,
    project: i64,
    /// The note exactly as it was stored, and the token that was found.
    revision: String,
    token: String,
    context: Value,
}

impl Continuation for Retiring {
    fn kind(&self) -> &'static str {
        "project_ownership"
    }

    fn identity(&self) -> Identity {
        Identity { generation: Some(Arc::clone(&self.generation)), operation: None, phase: "retire", item: self.project.try_into().ok() }
    }

    fn resume(self: Box<Self>, _: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => {
                Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::DatabaseRequests, Need::count(1))] })
            }
            Completion::Reserved(reservation) => Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation }),
            // Only bookkeeping: whatever became of it, the next look tells.
            _ => Next::Done(Ok(())),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let retired = w.retire_adoption(self.project, &self.revision, &self.token)?;
        if retired {
            w.log_ownership(
                "info",
                "projects.ownership.classification_retired",
                "A stale ownership classification was retired after ownership was verified healthy.",
                Some(self.project),
                &self.context,
            )?;
        }
        Ok(Decision::new(retired))
    }
}

/// Has the note adoption left retired where `seen` positively shows ownership
/// sound; whether a job was entered for it. None is while another job has the
/// project, and the note then stays until it is looked at again.
fn retire(composition: &Composition, generation: &str, seen: &Observed) -> bool {
    let Subject { project, row: Some(row), unresolved: Some(unresolved), revision: Some(revision), .. } = &seen.subject else { return false };
    // Only a session that serves the application has one to enter it in.
    let Some(restoration) = composition.restoration().filter(|_| seen.action == Action::None("bound")) else { return false };
    let Some(engine) = restoration.engine() else { return false };
    let retiring = Box::new(Retiring {
        generation: generation.into(),
        project: *project,
        revision: revision.clone(),
        token: row.token.clone(),
        context: json!({ "status": unresolved.status, "reason": unresolved.reason() }),
    });
    let enter = || engine.enter_background(&project.to_string(), retiring).is_ok();
    restoration.while_idle(enter).unwrap_or(false)
}

/// The read of how the ownership of `project` stands.
pub(crate) fn inspection(composition: Arc<Composition>, project: i64) -> BackupRead {
    Box::new(move |_| {
        let generation = composition.generation();
        let seen = observe(&composition, &generation, project).map_err(|error| (crate::catalogue::READ_FAILED, error.to_string()))?;
        Ok(json!({ "type": READ, "recovery": seen.map(|seen| {
            let mut told = seen.told();
            if retire(&composition, &generation, &seen) {
                told["classification"] = Value::Null;
            }
            told
        }) }))
    })
}

/// A recovery as it was asked for.
#[derive(Debug)]
pub(crate) struct Asked {
    pub(crate) project: i64,
    version: String,
}

/// Parses the fields of a `job_submit` `job` object: `{ "kind":
/// "project_ownership_recovery", "project": "<project id>", "status_version":
/// "<32 hexadecimal digits>" }`.
pub(crate) fn parse(job: &Map<String, Value>) -> Result<Asked, (&'static str, String)> {
    let malformed = |message: &str| ("malformed_message", message.to_owned());
    let text = |name: &str| job.get(name).and_then(Value::as_str);
    let project = text("project")
        .and_then(|text| text.parse::<i64>().ok().filter(|id| (1..=MAX_PROJECT_ID).contains(id) && id.to_string() == text))
        .ok_or_else(|| malformed("an ownership recovery's \"project\" must be a project id"))?;
    let version = text("status_version")
        .filter(|version| version.len() == 2 * VERSION_BYTES && version.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or_else(|| malformed("an ownership recovery's \"status_version\" must be the version of the status it confirms"))?;
    Ok(Asked { project, version: version.to_owned() })
}

/// Why a recovery did not take place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Refused(&'static str, &'static str);

const NOT_FOUND: &str = "PROJECT_NOT_FOUND";
const CHANGED: &str = "RECOVERY_STATE_CHANGED";
const NOT_REQUIRED: &str = "RECOVERY_NOT_REQUIRED";
const BLOCKED: &str = "RECOVERY_BLOCKED";
const UNAVAILABLE: &str = "RECOVERY_UNAVAILABLE";
const FAILED: Refused = Refused(UNAVAILABLE, "recovery-failed");

/// How a recovery ended.
#[derive(Debug)]
pub(crate) struct Outcome {
    project: i64,
    /// `recovered`, `already-bound` or `refused`.
    outcome: &'static str,
    code: Option<&'static str>,
    reason: Option<String>,
    plan: Option<&'static str>,
    /// Of a marker moved aside: `none`, `removed` or `retained`.
    cleanup: &'static str,
    /// The project as it is now.
    recovery: Option<Value>,
}

/// The job's retained result as the job reply reports it.
pub(crate) fn summary(retained: &Retained) -> Option<Value> {
    let Outcome { project, outcome, code, reason, plan, cleanup, recovery } = retained.0.downcast_ref()?;
    Some(json!({ KIND: {
        "project": project, "outcome": outcome, "code": code, "reason": reason, "plan": plan, "cleanup": cleanup, "recovery": recovery,
    } }))
}

/// What a recovery has the write owner do.
enum Command {
    /// The token pending; with the reason to record where another project has
    /// it.
    Keep(Option<&'static str>),
    /// The binding, unless it is bound already, and nothing left to tell of it.
    Bind(bool),
    /// What is left to record, before it ends as `outcome` says.
    Close(Closing),
}

/// The end of a recovery as it is recorded.
#[derive(Default)]
struct Closing {
    /// The pending token this attempt recorded, taken back.
    undo: bool,
    blocked: Option<&'static str>,
    /// Clears what adoption noted.
    sound: bool,
    /// How a marker moved aside was left there, if it was.
    aside: Option<&'static str>,
    logged: Option<(&'static str, &'static str, &'static str, Value)>,
}

/// One recovery, as a job.
pub(crate) struct Recovering {
    composition: Arc<Composition>,
    generation: Arc<str>,
    asked: Asked,
    seen: Option<Observed>,
    token: String,
    /// The pending token is this attempt's own, and no marker holds it.
    kept: bool,
    aside: Option<Aside>,
    command: Option<Command>,
    outcome: Outcome,
    /// Held for its release alone.
    held: Option<Reservation>,
}

/// What a recovery does next.
enum Onward {
    Write(Command),
    End,
}

impl Recovering {
    pub(crate) fn new(composition: Arc<Composition>, asked: Asked) -> Recovering {
        Recovering {
            generation: composition.generation().into(),
            composition,
            outcome: Outcome { project: asked.project, outcome: "refused", code: None, reason: None, plan: None, cleanup: "none", recovery: None },
            asked,
            seen: None,
            token: String::new(),
            kept: false,
            aside: None,
            command: None,
            held: None,
        }
    }

    fn refuse(&mut self, code: &'static str, reason: &str) {
        (self.outcome.code, self.outcome.reason) = (Some(code), Some(reason.to_owned()));
    }

    /// Looks at the project and, if it is as it was confirmed, begins.
    fn begin(&mut self) -> Onward {
        let seen = match observe(&self.composition, &self.generation, self.asked.project) {
            Ok(Some(seen)) => seen,
            Ok(None) => {
                self.outcome.code = Some(NOT_FOUND);
                return Onward::End;
            }
            Err(_) => {
                self.refuse(FAILED.0, FAILED.1);
                return Onward::End;
            }
        };
        self.outcome.recovery = Some(seen.told());
        if seen.version() != self.asked.version {
            self.outcome.code = Some(CHANGED);
            return Onward::End;
        }
        let action = seen.action.clone();
        let noted = seen.subject.unresolved.is_some();
        self.seen = Some(seen);
        match action {
            Action::Later(reason) => self.refuse(UNAVAILABLE, &reason),
            Action::None("bound") if noted => {
                // Only the note is left to clear.
                self.outcome.outcome = "already-bound";
                return Onward::Write(Command::Close(Closing { sound: true, ..Closing::default() }));
            }
            Action::None(reason) => self.refuse(NOT_REQUIRED, reason),
            Action::Blocked(reason) => {
                self.refuse(BLOCKED, reason);
                return Onward::Write(Command::Close(Closing { blocked: Some(reason), ..Closing::default() }));
            }
            Action::Recover(plan, _) => {
                self.outcome.plan = Some(plan.name());
                return self.start(plan);
            }
        }
        Onward::End
    }

    fn start(&mut self, plan: Plan) -> Onward {
        let seen = self.seen.as_ref();
        let own = seen.and_then(|seen| Some(seen.subject.row.as_ref()?.token.clone()));
        let found = seen.and_then(|seen| if let Some(Marker::Valid(token, _)) = &seen.marker { Some(token.clone()) } else { None });
        let token = own.clone().or(if plan == Plan::AdoptMarker { found } else { marker::new_token() });
        let Some(token) = token else { return self.fail(FAILED) };
        self.token = token;
        if own.is_none() {
            return Onward::Write(Command::Keep((plan == Plan::AdoptMarker).then_some(reason::TOKEN_IN_USE)));
        }
        self.publish(plan)
    }

    /// Has the marker hold the token, which is recorded.
    fn publish(&mut self, plan: Plan) -> Onward {
        match self.published(plan) {
            Ok(()) => Onward::Write(Command::Bind(plan != Plan::RestoreMarker && !self.bound())),
            Err(refused) => self.fail(refused),
        }
    }

    fn bound(&self) -> bool {
        self.seen.as_ref().and_then(|seen| seen.subject.row.as_ref()).is_some_and(|row| row.bound)
    }

    fn published(&mut self, plan: Plan) -> Result<(), Refused> {
        const MARKER_CHANGED: Refused = Refused(CHANGED, "marker-changed");
        let Some(Observed { directory: Some(directory), marker: Some(marker), .. }) = &self.seen else { return Err(FAILED) };
        let there = || match directory.standing(self.composition.projects()) {
            Standing::Same => Ok(()),
            Standing::Changed => Err(Refused(CHANGED, "project-directory-changed")),
            Standing::Unavailable => Err(Refused(UNAVAILABLE, reason::DIRECTORY_UNAVAILABLE)),
        };
        there()?;
        if matches!(plan, Plan::AdoptMarker | Plan::CompletePending | Plan::ReplaceMarker) {
            // Exactly the marker the confirmation was about.
            let now = marker::read(directory);
            match (&now, marker) {
                (Marker::Valid(now, _), Marker::Valid(then, _)) if now == then => {}
                (Marker::Malformed(now), Marker::Malformed(then)) if now.content() == then.content() => {}
                (Marker::Unavailable, _) => return Err(Refused(UNAVAILABLE, reason::MARKER_UNAVAILABLE)),
                _ => return Err(MARKER_CHANGED),
            }
            if plan != Plan::ReplaceMarker {
                // The marker holds the pending token: it can be completed.
                self.kept = false;
                return Ok(());
            }
            if let Marker::Valid(token, _) = &now {
                match read(&self.composition, &self.generation, |store| store.ownership_holder(token)) {
                    Ok(None) => {}
                    Ok(Some(_)) => return Err(MARKER_CHANGED),
                    Err(_) => return Err(FAILED),
                }
            }
            let (Marker::Valid(_, evidence) | Marker::Malformed(evidence)) = &now else { return Err(MARKER_CHANGED) };
            match marker::set_aside(directory, evidence) {
                Ok(aside) => self.aside = Some(aside),
                Err(unmoved) => {
                    let (Unmoved::Changed { kept } | Unmoved::Unavailable { kept }) = unmoved else { return Err(MARKER_CHANGED) };
                    if kept {
                        self.outcome.cleanup = "retained";
                    }
                    let unavailable = matches!(unmoved, Unmoved::Unavailable { .. });
                    return Err(if unavailable { Refused(UNAVAILABLE, "marker-quarantine-failed") } else { MARKER_CHANGED });
                }
            }
        }
        there()?;
        marker::create(directory, &self.token).map_err(|why| match why {
            Uncreated::Remnant => Refused(UNAVAILABLE, reason::MARKER_REMNANT),
            Uncreated::Refused => Refused(UNAVAILABLE, reason::MARKER_WRITE_FAILED),
            // Something took the name: it is never replaced.
            Uncreated::Occupied => MARKER_CHANGED,
        })?;
        // The token that is recorded and the marker agree, so whatever fails
        // from here on can be completed: nothing is taken back.
        self.kept = false;
        let confirmed = there().and_then(|()| match marker::read(directory) {
            Marker::Valid(token, _) if token == self.token => Ok(()),
            Marker::Unavailable => Err(Refused(UNAVAILABLE, reason::MARKER_UNAVAILABLE)),
            _ => Err(MARKER_CHANGED),
        });
        if confirmed.is_err() && self.aside.take().is_some() {
            self.outcome.cleanup = "retained";
        }
        confirmed
    }

    /// Ends the attempt as `refused`, once what it did before its marker was
    /// exposed is taken back.
    fn fail(&mut self, refused: Refused) -> Onward {
        let Refused(code, reason) = refused;
        self.refuse(code, reason);
        // An exposed marker that is not confirmed may be somebody else's: it
        // stays, and so does the one that made way for it.
        let remnant = reason == reason::MARKER_REMNANT;
        let mut left = (self.outcome.cleanup == "retained").then_some("kept");
        if let (Some(aside), Some(directory)) = (self.aside.take(), self.seen.as_ref().and_then(|seen| seen.directory.as_ref())) {
            let returned = (!remnant).then(|| marker::put_back(directory, &aside));
            if returned.is_none_or(super::entry::Returned::kept) {
                self.outcome.cleanup = "retained";
                left = Some(returned.map_or("kept", super::entry::Returned::name));
            }
        }
        Onward::Write(Command::Close(Closing {
            undo: std::mem::take(&mut self.kept),
            blocked: match (remnant, code) {
                (true, _) => Some(reason::MARKER_REMNANT),
                (false, BLOCKED) => Some(reason),
                _ => None,
            },
            sound: false,
            aside: left,
            logged: Some((
                if code == UNAVAILABLE { "warn" } else { "error" },
                "projects.ownership.recovery_failed",
                "Explicit project ownership recovery did not complete.",
                json!({ "code": code, "reason": reason, "plan": self.outcome.plan }),
            )),
        }))
    }

    /// Goes on from what the write owner answered.
    fn written(&mut self, command: Command, answer: Option<Decision>) -> Onward {
        let plan = self.seen.as_ref().and_then(|seen| seen.action.plan());
        match (command, plan) {
            (Command::Keep(taken), Some(plan)) => match (answer.and_then(Decision::take::<Pending>), taken) {
                (Some(Pending::Kept), _) => {
                    self.kept = true;
                    self.publish(plan)
                }
                (Some(Pending::Taken), Some(reason)) => self.fail(Refused(BLOCKED, reason)),
                (Some(Pending::Taken), None) => self.fail(Refused(CHANGED, "token-conflict")),
                (Some(Pending::Changed), _) => self.fail(Refused(CHANGED, "binding-changed")),
                (None, _) => {
                    // It may have been recorded all the same.
                    self.kept = true;
                    self.fail(FAILED)
                }
            },
            (Command::Bind(_), Some(plan)) => {
                let bound = answer.and_then(Decision::take::<bool>);
                if bound != Some(true) {
                    // The old marker stays aside: what is there now can still
                    // be completed.
                    if self.aside.take().is_some() {
                        self.outcome.cleanup = "retained";
                    }
                    return self.fail(if bound.is_none() { Refused(UNAVAILABLE, "binding-failed") } else { Refused(CHANGED, "binding-changed") });
                }
                self.outcome.outcome = "recovered";
                if let (Some(aside), Some(directory)) = (self.aside.take(), self.seen.as_ref().and_then(|seen| seen.directory.as_ref())) {
                    self.outcome.cleanup = if marker::discard(directory, &aside) { "removed" } else { "retained" };
                }
                Onward::Write(Command::Close(Closing {
                    aside: (self.outcome.cleanup == "retained").then_some("kept"),
                    logged: Some((
                        "info",
                        "projects.ownership.recovered",
                        "Project directory ownership recovered by operator.",
                        json!({ "plan": plan.name(), "cleanup": self.outcome.cleanup }),
                    )),
                    ..Closing::default()
                }))
            }
            // Recorded or not, what was established stands; the note that had
            // to be cleared, or the project's status, is looked at once more.
            (Command::Close(closing), _) => {
                if closing.sound && answer.is_none() {
                    self.outcome.outcome = "refused";
                    self.refuse(FAILED.0, FAILED.1);
                }
                if let Ok(seen) = observe(&self.composition, &self.generation, self.asked.project) {
                    self.outcome.recovery = seen.map(|seen| seen.told());
                }
                Onward::End
            }
            _ => self.fail(FAILED),
        }
    }

    fn go(mut self: Box<Self>, execution: &Execution<'_>, onward: Onward) -> Next {
        if let Onward::Write(command) = onward {
            self.command = Some(command);
            return Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::DatabaseRequests, Need::count(1))] });
        }
        let told = self.outcome.code.map(|code| format!("{code} ({})", self.outcome.reason.as_deref().unwrap_or_default()));
        let settled = execution.settle_processing("the recovery of a project directory's ownership", true, None, || told);
        let Recovering { outcome, .. } = *self;
        execution.retain_held(Arc::new(outcome));
        Next::Done(settled)
    }
}

impl Continuation for Recovering {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn identity(&self) -> Identity {
        Identity { generation: Some(Arc::clone(&self.generation)), operation: None, phase: "recover", item: self.asked.project.try_into().ok() }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started | Completion::Authorized(_) => {
                match execution.reserve(Class::Ordinary, &[(Resource::Structures, Need::new(0, HELD_BYTES))]) {
                    Ok(held) => self.held = Some(held),
                    Err(_) => {
                        self.refuse(FAILED.0, FAILED.1);
                        return self.go(execution, Onward::End);
                    }
                }
                let onward = self.begin();
                self.go(execution, onward)
            }
            Completion::Reserved(reservation) => Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation }),
            Completion::Written(Written { outcome, reservation, .. }) => {
                drop(reservation);
                let answer = if let WriteOutcome::Committed(decision) = outcome { Some(decision) } else { None };
                let Some(command) = self.command.take() else { return self.go(execution, Onward::End) };
                let onward = self.written(command, answer);
                self.go(execution, onward)
            }
            _ => {
                self.refuse(FAILED.0, FAILED.1);
                self.go(execution, Onward::End)
            }
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let project = self.asked.project;
        match &self.command {
            Some(Command::Keep(taken)) => {
                let kept = w.keep_pending(project, &self.token)?;
                if let (Pending::Taken, Some(reason)) = (kept, taken) {
                    w.set_adoption(project, Some(reason))?;
                }
                Ok(Decision::new(kept))
            }
            Some(Command::Bind(pending)) => {
                let bound = if *pending { w.bind_pending(project, &self.token)? } else { w.is_bound(project, &self.token)? };
                if bound {
                    w.set_adoption(project, None)?;
                }
                Ok(Decision::new(bound))
            }
            Some(Command::Close(Closing { undo, blocked, sound, aside, logged })) => {
                if *undo {
                    w.drop_pending(project, &self.token)?;
                }
                if blocked.is_some() || *sound {
                    w.set_adoption(project, *blocked)?;
                }
                if let Some(how) = aside {
                    w.log_ownership(
                        "warn",
                        "projects.ownership.recovery_quarantine_retained",
                        "The previous ownership marker was left in quarantine inside the project directory.",
                        Some(project),
                        &json!({ "restore": how }),
                    )?;
                }
                if let Some((level, event, message, context)) = logged {
                    w.log_ownership(level, event, message, Some(project), context)?;
                }
                Ok(Decision::new(()))
            }
            None => Err(PersistenceError::Conflict("the recovery has nothing to record".to_owned())),
        }
    }

    /// Its token and its binding are recognized; what is logged is not.
    fn retries_uncertain(&self) -> bool {
        matches!(self.command, Some(Command::Keep(_) | Command::Bind(_)))
    }
}

#[cfg(test)]
mod tests;
