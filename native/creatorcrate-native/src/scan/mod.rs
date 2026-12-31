//! The native project scan: a project's files are observed and its catalogue
//! made what was observed.
//!
//! A scan is a continuation job (`crate::jobs`). It first reads what it needs
//! of the records in one short snapshot, proves the directory the project's
//! own ([`root`]), and traverses it holding no database connection ([`walk`]).
//! It then compares what it found with the catalogue, looks again at each
//! recorded file whose change matters, and at each new one if the catalogue
//! changed meanwhile ([`verify`]), confirms that the directory is still the
//! project's, and has the session's write owner reconcile everything in one
//! transaction (`Write::reconcile_scan`, `persistence::scan`). Rows that
//! changed since they were compared send it back to compare them again, without
//! another traversal and at most [`REEXAMINATIONS`] times. A scan that does not
//! see everything through to that transaction changes nothing.
//!
//! **A move.** The project can be renamed while it is scanned, and its
//! directory with it. The scan has the directory itself open, so it is not
//! disturbed: where the directory is no longer at the name the scan has, it
//! goes on with the name the project's record gives it now, and while the move
//! is not recorded yet it waits for that alone ([`Wait::Settle`]), holding
//! nothing the move could wait for.
//!
//! **Lane.** A project's scans run in the order they were submitted, under a
//! grant of their own ([`grant`]) that no other work takes, so a scan neither
//! waits for a project's other work nor holds it up: what is still acting on
//! its files is protected from the scan path by path instead. A scan waiting
//! for its turn holds nothing. Fewer scans run at once than the engine has
//! workers (`jobs::concurrent_scans`), so storage that does not answer, which
//! nothing can interrupt, never holds them all.
//!
//! **Memory.** Everything that grows with the project is held in chunks
//! reserved before they are allocated ([`set`]), at most
//! [`set::MAX_CHUNKS`] of them. A project that needs more, or a session that
//! has no more to give, ends the scan with [`SCAN_CAPACITY_EXCEEDED`].
//!
//! **Stopping.** A stop, which a retirement requests too, is observed before
//! every entry, every read of a file, and between the rows of the
//! transaction.
//!
//! **The application's own scans** are asked for in a class of requests apart
//! ([`scheduled`]) and are otherwise scans like any other.

pub(crate) mod animation;
pub(crate) mod root;
pub(crate) mod scheduled;
pub(crate) mod set;
pub(crate) mod verify;
pub(crate) mod walk;

use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Map, Value, json};

use crate::durable::Names;
use crate::jobs::resources::{Class, Need, Reservation, Resource};
use crate::jobs::writer::{Decision, WriteClass, WriteOutcome, Written};
use crate::jobs::{Completion, Continuation, Disposition, Engine, Execution, Identity, Next, Retained, SCAN_LANE, Wait};
use crate::persistence::holds::Watch;
use crate::persistence::records::Write;
use crate::persistence::scan::{AssetsStamp, Compared, Decided, IDENTITY_CHANGED, Marks, Reconciled, Reconciling, Unopened, Whereabouts};
use crate::persistence::{PersistenceError, Store};
use crate::recovery::job::{self, Composition};
use crate::recovery::legacy::{ProjectCoverage, ReconciliationRequest};
use root::Root;
use set::{Budget, CHUNK_BYTES, CONFIRMED, Full, Mark, Outgrown, Paths, Set, UNRECORDED, VANISHED};
use verify::{FOUND, Looking, Unverified, Verify};
use walk::{Abort, Slice, Walk};

/// The job kind, and the key of its retained result's summary.
pub(crate) const KIND: &str = "project_scan";

/// The files need more memory than a scan, or the session now, has.
pub(crate) const SCAN_CAPACITY_EXCEEDED: &str = "SCAN_CAPACITY_EXCEEDED";
/// Something of the project could not be observed.
pub(crate) const SCAN_UNREADABLE: &str = "SCAN_UNREADABLE";
/// The database could not be read, or the reconciliation did not commit.
pub(crate) const SCAN_DATABASE_FAILED: &str = "SCAN_DATABASE_FAILED";
/// The reconciliation may have committed.
pub(crate) const SCAN_OUTCOME_UNKNOWN: &str = "SCAN_OUTCOME_UNKNOWN";

/// The storage of each set of protected paths, at first and at most. Four of
/// them make up the first chunks of a scan.
const SHARE_BYTES: usize = CHUNK_BYTES / 4;
const MOST_SHARE_BYTES: usize = 4 * CHUNK_BYTES;

/// How often a scan compares its files again because the project's rows
/// changed. After that it records what it could confirm and leaves the rest,
/// so that a project under steady change does not keep it from ever ending.
const REEXAMINATIONS: u8 = 2;

/// The engine's grant key of the scans of `project`.
pub(crate) fn grant(project: i64) -> String {
    format!("{SCAN_LANE}{project}")
}

/// A scan as it was asked for.
#[derive(Clone, Debug)]
pub(crate) struct Asked {
    pub(crate) project: i64,
    /// The kind its log record has: the user's own activity, or a diagnostic
    /// of the application's.
    pub(crate) log: &'static str,
    /// The job that retained the reconciliation this scan is to carry out,
    /// and that reconciliation.
    pub(crate) request: Option<(u64, Arc<ReconciliationRequest>)>,
    /// For one of the application's own scans ([`scheduled`]), the database
    /// generation it was asked for: it scans in no other.
    pub(crate) scheduled: Option<String>,
}

/// Parses the fields of a `job_submit` `job` object: `{ "kind":
/// "project_scan", "project": "<project id>", "log": "activity" |
/// "diagnostic", "request_job"? }`.
pub(crate) fn parse(job: &Map<String, Value>, engine: &Engine) -> Result<Asked, (&'static str, String)> {
    let malformed = |message: &str| ("malformed_message", message.to_owned());
    let project = job
        .get("project")
        .and_then(Value::as_str)
        .and_then(|text| text.parse::<i64>().ok().filter(|id| (1..=job::MAX_PROJECT_ID).contains(id) && id.to_string() == text))
        .ok_or_else(|| malformed("a project scan's \"project\" must be a project id"))?;
    let log = match job.get("log").and_then(Value::as_str) {
        Some("activity") => "activity",
        Some("diagnostic") => "diagnostic",
        _ => return Err(malformed("a project scan's \"log\" must be \"activity\" or \"diagnostic\"")),
    };
    let request = match job.get("request_job") {
        None => None,
        Some(asked) => {
            let id = asked.as_u64().ok_or_else(|| malformed("\"request_job\" must be a job id"))?;
            match job::retained_request(engine, id)? {
                (owner, request) if owner == project => Some((id, request)),
                _ => return Err(malformed("the reconciliation request belongs to another project")),
            }
        }
    };
    Ok(Asked { project, log, request, scheduled: None })
}

/// How a scan ended.
#[derive(Debug)]
pub(crate) struct Outcome {
    project: i64,
    ended: Result<Reconciled, (&'static str, Option<String>)>,
    request: Option<(u64, Arc<ReconciliationRequest>)>,
}

/// The job's retained result as the job reply reports it.
pub(crate) fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<Outcome>()?;
    let mut told = json!({ "project": outcome.project });
    match &outcome.ended {
        Ok(done) => {
            told["outcome"] = "completed".into();
            for (name, value) in [("added", done.added), ("updated", done.updated), ("removed", done.removed), ("held", done.held), ("unconfirmed", done.unconfirmed)] {
                told[name] = value.into();
            }
            told["total"] = done.total.into();
            if let (Some((job, request)), Some((coverage, project))) = (&outcome.request, &done.coverage) {
                told["reconciliation"] = json!({
                    "request_job": job,
                    "operation_id": request.operation_id.as_str(),
                    "acceptance": request.acceptance,
                    "coverage": coverage,
                    "project_coverage": match project {
                        ProjectCoverage::Complete => "complete",
                        ProjectCoverage::Incomplete => "incomplete",
                    },
                });
            }
        }
        Err((code, detail)) => {
            told["outcome"] = "failed".into();
            told["code"] = (*code).into();
            if let Some(detail) = detail {
                told["detail"] = detail.as_str().into();
            }
        }
    }
    Some(json!({ KIND: told }))
}

/// Why a scan ended early.
#[derive(Debug)]
enum End {
    Stopped,
    Failed(&'static str, Option<String>),
    /// The directory of the project's owner `owner` is not at `directory`:
    /// `code`, unless it was moved.
    Astray { code: &'static str, directory: String, owner: String },
}

impl From<Full> for End {
    fn from(full: Full) -> End {
        let why = match full {
            Full::Scan => "the project needs more memory than one scan may use",
            Full::Session => "the session has no memory left for the scan now",
            Full::Memory => "memory for the scan could not be allocated",
        };
        End::Failed(SCAN_CAPACITY_EXCEEDED, Some(why.to_owned()))
    }
}

impl From<Abort> for End {
    fn from(abort: Abort) -> End {
        match abort {
            Abort::Stopped => End::Stopped,
            Abort::Full(full) => full.into(),
            Abort::Storage(kind) => End::Failed(SCAN_UNREADABLE, Some(kind.name().to_owned())),
            Abort::Name => End::Failed(SCAN_UNREADABLE, Some("an entry's name is not valid UTF-8".to_owned())),
        }
    }
}

impl From<PersistenceError> for End {
    fn from(error: PersistenceError) -> End {
        End::Failed(SCAN_DATABASE_FAILED, Some(error.class().name().to_owned()))
    }
}

impl From<&'static str> for End {
    fn from(code: &'static str) -> End {
        End::Failed(code, None)
    }
}

const OUTGROWN: &str = "too many paths of the project are protected";

fn outgrown() -> End {
    End::Failed(SCAN_CAPACITY_EXCEEDED, Some(OUTGROWN.to_owned()))
}

/// What the next step of a scan does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Walk,
    Examine,
    Verify,
    Inspect,
    Reconcile,
}

/// A scan under way. Its budget is dropped last, once everything it was
/// reserved for is gone.
struct Working {
    generation: String,
    phase: Phase,
    root: Root,
    walk: Walk,
    set: Set,
    examined: Set,
    verify: Verify,
    began: Paths,
    held: Paths,
    vanished: Paths,
    watch: Arc<Watch>,
    marks: Marks,
    began_assets: AssetsStamp,
    compared: Compared,
    reexamined: u8,
    directory: String,
    owner: String,
    inspected: Vec<u8>,
    /// The connection the files are looked at again with, open only then.
    reader: Option<Store>,
    share: usize,
    /// The storage of each set the transaction holds.
    writing: usize,
    budget: Budget,
}

impl Working {
    /// Reads what the scan begins from and proves its directory.
    fn begin(composition: &Composition, asked: &Asked, execution: &Execution<'_>, share: usize) -> Result<Option<Working>, End> {
        let mut budget = Budget::default();
        budget.grow(execution, (4 * share).div_ceil(CHUNK_BYTES))?;
        let mut began = Paths::within(Names::Folded, share)?;
        let held = Paths::within(Names::Folded, share)?;
        let vanished = Paths::within(Names::Exact, share)?;
        let request = asked.request.as_ref().map(|(_, request)| &**request);
        let label = composition.root_label();
        let store = open(composition)?;
        if asked.scheduled.as_ref().is_some_and(|generation| generation != store.generation()) {
            return Err(scheduled::GENERATION_CHANGED.into());
        }
        let watch = store.watch_holds(asked.project, label, share).ok_or(Full::Memory)?;
        let opened = store.read(|store| store.open_scan(asked.project, label, request, &mut began)).and_then(|opened| opened);
        let generation = store.generation().to_owned();
        store.close()?;
        let opening = match opened? {
            Ok(opening) => opening,
            Err(Unopened::Outgrown) => return Ok(None),
            Err(Unopened::Refused(code, detail)) => return Err(End::Failed(code, detail)),
        };
        began.seal();
        let root = match Root::open(composition.projects(), asked.project, &opening.directory, &opening.owner) {
            Ok(root) => root,
            Err(code @ root::PROJECT_DIRECTORY_MISSING) => return Err(End::Astray { code, directory: opening.directory, owner: opening.owner }),
            Err(code) => return Err(code.into()),
        };
        Ok(Some(Working {
            generation,
            phase: Phase::Walk,
            root,
            walk: Walk::default(),
            set: Set::new()?,
            examined: Set::new()?,
            verify: Verify::new()?,
            began,
            held,
            vanished,
            watch,
            marks: opening.marks,
            began_assets: opening.assets,
            compared: Compared::default(),
            reexamined: 0,
            directory: opening.directory,
            owner: opening.owner,
            inspected: Vec::new(),
            reader: None,
            share,
            writing: 0,
            budget,
        }))
    }

    /// Does the next slice of the scan; whether only the transaction is left.
    fn advance(&mut self, composition: &Composition, asked: &Asked, execution: &Execution<'_>) -> Result<bool, End> {
        let stop = || execution.stop_requested();
        let request = asked.request.as_ref().map(|(_, request)| &**request);
        match self.phase {
            Phase::Walk => {
                let mut slice = Slice { set: &mut self.set, budget: &mut self.budget, capacity: execution, stop: &stop };
                if self.walk.advance(&self.root.directory, &mut slice)? {
                    self.note_vanished()?;
                    self.set.sort();
                    self.phase = Phase::Examine;
                }
            }
            Phase::Examine => {
                self.examine(composition, asked, execution)?;
                self.phase = if self.reader.is_some() { Phase::Verify } else { Phase::Inspect };
            }
            Phase::Verify => {
                let Some(store) = self.reader.as_ref() else { return Err(SCAN_DATABASE_FAILED.into()) };
                let until = Instant::now() + walk::SLICE;
                let mut looking = Looking {
                    store,
                    root: &self.root.directory,
                    project: asked.project,
                    root_label: composition.root_label(),
                    request,
                    set: &mut self.set,
                    examined: &mut self.examined,
                    held: &mut self.held,
                    budget: &mut self.budget,
                    capacity: execution,
                    stop: &stop,
                };
                loop {
                    let all = self.verify.advance(&mut looking).map_err(|unverified| match unverified {
                        Unverified::Abort(abort) => abort.into(),
                        Unverified::Database(error) => error.into(),
                        Unverified::Outgrown => outgrown(),
                    })?;
                    if all {
                        self.phase = Phase::Inspect;
                        if let Some(store) = self.reader.take() {
                            store.close()?;
                        }
                        break;
                    }
                    if Instant::now() >= until {
                        break;
                    }
                }
            }
            Phase::Inspect => {
                if self.inspect(request, execution)? {
                    if let Err(code) = self.root.still(composition.projects()) {
                        return Err(End::Astray { code, directory: self.directory.clone(), owner: self.owner.clone() });
                    }
                    self.phase = Phase::Reconcile;
                    // Kept, and perhaps grown, where the scan was here before.
                    if self.writing == 0 {
                        self.reserve_writing(self.share, execution)?;
                    }
                }
            }
            Phase::Reconcile => {}
        }
        Ok(self.phase == Phase::Reconcile)
    }

    fn note_vanished(&mut self) -> Result<(), End> {
        if self.walk.vanished > 0 {
            for index in 0..self.set.len() {
                let entry = *self.set.get(index);
                if entry.flags & VANISHED != 0 {
                    self.vanished.add(self.set.path(&entry)).map_err(|Outgrown| outgrown())?;
                }
            }
        }
        self.vanished.seal();
        Ok(())
    }

    /// Goes back to compare the files with the rows as they are now. What was
    /// found stays, as does the storage of what was observed again.
    fn reexamine(&mut self) {
        self.reexamined += 1;
        self.examined.truncate(Mark::default());
        self.verify.reset();
        self.inspected.clear();
        self.phase = Phase::Examine;
    }

    /// Collects the files that have to be observed again before the scan may
    /// change their rows, and keeps the connection if there are any.
    fn examine(&mut self, composition: &Composition, asked: &Asked, execution: &Execution<'_>) -> Result<(), End> {
        let store = open(composition)?;
        let (set, began, examined, budget) = (&self.set, &self.began, &mut self.examined, &mut self.budget);
        let records = (&self.marks, &self.began_assets);
        let mut seen = 0usize;
        let compared = store
            .read(|store| {
                store.examine_scan(asked.project, set, began, records, |path, flags, mark| {
                    seen += 1;
                    if seen % walk::SLICE_ENTRIES == 0 && execution.stop_requested() {
                        return ControlFlow::Break(End::Stopped);
                    }
                    match examined.push(path, flags, mark, budget, execution) {
                        Ok(()) => ControlFlow::Continue(()),
                        Err(full) => ControlFlow::Break(full.into()),
                    }
                })
            })
            .and_then(|compared| compared)?;
        self.compared = compared?;
        if self.examined.len() > 0 {
            self.reader = Some(store);
        } else {
            store.close()?;
        }
        Ok(())
    }

    /// Inspects the next requested paths the scan's rules exclude; whether
    /// that was all of them.
    fn inspect(&mut self, request: Option<&ReconciliationRequest>, execution: &Execution<'_>) -> Result<bool, End> {
        let Some(request) = request else { return Ok(true) };
        let paths = request.path_count();
        if self.inspected.capacity() < paths {
            self.budget.grow(execution, paths.div_ceil(CHUNK_BYTES))?;
            self.inspected.try_reserve_exact(paths).map_err(|_| Full::Memory)?;
        }
        let until = Instant::now() + walk::SLICE;
        let left = request.items.iter().flat_map(|item| &item.paths).skip(self.inspected.len());
        for path in left {
            if execution.stop_requested() {
                return Err(End::Stopped);
            }
            self.inspected.push(walk::inspect_excluded(&self.root.directory, path));
            if Instant::now() >= until {
                break;
            }
        }
        Ok(self.inspected.len() == paths)
    }

    /// Reserves what the transaction holds with sets of `share` bytes: the
    /// paths protected then, the project's categories, and the rows it leaves.
    fn reserve_writing(&mut self, share: usize, execution: &Execution<'_>) -> Result<(), End> {
        let chunks = |share: usize| (2 * share + share / 4).div_ceil(CHUNK_BYTES);
        let held = if self.writing == 0 { 0 } else { chunks(self.writing) };
        self.budget.grow(execution, chunks(share) - held)?;
        self.writing = share;
        Ok(())
    }
}

fn open(composition: &Composition) -> Result<Store, End> {
    composition.reader().map_err(|_| End::from(SCAN_DATABASE_FAILED))
}

/// The scan of one project as a job.
pub(crate) struct Scanning {
    composition: Arc<Composition>,
    asked: Asked,
    working: Option<Box<Working>>,
    /// The unfinished move the scan waited for, and whether no job has it: what
    /// an interruption left is not waited for again.
    awaited: Option<String>,
    abandoned: bool,
    /// Called before each step once the scan has begun, with what the step
    /// does and what the scan holds.
    #[cfg(test)]
    before: Option<Before>,
}

#[cfg(test)]
type Before = Box<dyn FnMut(Phase, &Working) + Send>;

impl Scanning {
    pub(crate) fn new(composition: Arc<Composition>, asked: Asked) -> Scanning {
        Scanning {
            composition,
            asked,
            working: None,
            awaited: None,
            abandoned: false,
            #[cfg(test)]
            before: None,
        }
    }

    fn step(&mut self, execution: &Execution<'_>) -> Result<bool, End> {
        if execution.stop_requested() {
            return Err(End::Stopped);
        }
        let Some(working) = self.working.as_mut() else {
            let mut share = SHARE_BYTES;
            while self.working.is_none() {
                if share > MOST_SHARE_BYTES {
                    return Err(outgrown());
                }
                self.working = Working::begin(&self.composition, &self.asked, execution, share)?.map(Box::new);
                share *= 4;
            }
            return Ok(false);
        };
        // A Restore that replaced the database left nothing of what this scan
        // began from.
        if self.composition.generation() != working.generation {
            return Err(End::Failed(SCAN_DATABASE_FAILED, Some("the database was replaced".to_owned())));
        }
        #[cfg(test)]
        if let Some(before) = self.before.as_mut() {
            before(working.phase, working);
        }
        working.advance(&self.composition, &self.asked, execution)
    }

    /// Goes on where the project's directory is now, once that is recorded, or
    /// ends with `code`.
    fn astray(mut self: Box<Self>, execution: &Execution<'_>, code: &'static str, directory: &str, owner: &str) -> Next {
        let observed = execution.settlement_epoch();
        let project = self.asked.project;
        let read = open(&self.composition).and_then(|store| {
            let found = store.read(|store| store.whereabouts(project, directory, owner)).and_then(|found| found)?;
            let generation = store.generation().to_owned();
            store.close()?;
            Ok((generation, found?))
        });
        match read {
            Ok((_, Whereabouts::At(name))) => {
                if let Some(working) = self.working.as_mut() {
                    if let Err(code) = working.root.follow(project, &name) {
                        return self.end(execution, Err(code.into()));
                    }
                    working.directory = name;
                    working.phase = Phase::Inspect;
                }
                Next::Await(self, Wait::Yield)
            }
            Ok((generation, Whereabouts::Moving(operation))) if !(self.abandoned && self.awaited.as_ref() == Some(&operation)) => {
                self.abandoned = false;
                self.awaited = Some(operation.clone());
                Next::Await(self, Wait::Settle { generation: generation.into(), operation: operation.into(), observed })
            }
            Ok(_) => self.end(execution, Err(code.into())),
            Err(end) => self.end(execution, Err(end)),
        }
    }

    fn send(self: Box<Self>, reservation: Reservation) -> Next {
        Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation })
    }

    fn end(mut self: Box<Self>, execution: &Execution<'_>, ended: Result<Reconciled, End>) -> Next {
        // Its memory is given back before its result is told.
        self.working = None;
        let (ended, settled) = match ended {
            Ok(done) => (Ok(done), Ok(())),
            Err(End::Stopped) => return Next::Done(Ok(())),
            Err(End::Failed(code, detail)) => {
                let message = format!("the project scan failed ({code})");
                (Err((code, detail)), Err(message))
            }
            // Never ended with (`Scanning::astray`), and nothing but its code to tell.
            Err(End::Astray { code, .. }) => (Err((code, None)), Err(format!("the project scan failed ({code})"))),
        };
        execution.retain_held(Arc::new(Outcome { project: self.asked.project, ended, request: self.asked.request.clone() }));
        Next::Done(settled)
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let disposition = written.disposition();
        let Written { outcome, reservation, .. } = written;
        let decided = match outcome {
            WriteOutcome::Committed(decision) => decision.take::<Decided>(),
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => {
                let code = if disposition == Disposition::Uncertain { SCAN_OUTCOME_UNKNOWN } else { SCAN_DATABASE_FAILED };
                return self.end(execution, Err(End::Failed(code, Some(fault.class.name().to_owned()))));
            }
            WriteOutcome::NotAttempted(_) => {
                return self.end(execution, Err(End::Failed(SCAN_DATABASE_FAILED, Some("not attempted".to_owned()))));
            }
        };
        match decided {
            Some(Decided::Done(done)) => self.end(execution, Ok(done)),
            Some(Decided::Refused(code, detail)) => self.end(execution, Err(End::Failed(code, detail))),
            Some(Decided::Changed) => {
                drop(reservation);
                let Some(working) = self.working.as_mut() else { return self.end(execution, Err(SCAN_DATABASE_FAILED.into())) };
                working.reexamine();
                Next::Await(self, Wait::Yield)
            }
            Some(Decided::Moved) => {
                drop(reservation);
                let Some(working) = self.working.as_ref() else { return self.end(execution, Err(SCAN_DATABASE_FAILED.into())) };
                let (directory, owner) = (working.directory.clone(), working.owner.clone());
                self.astray(execution, IDENTITY_CHANGED, &directory, &owner)
            }
            Some(Decided::Outgrown) => {
                let grown = match self.working.as_mut() {
                    Some(working) if working.writing < MOST_SHARE_BYTES => working.reserve_writing(4 * working.writing, execution),
                    _ => Err(outgrown()),
                };
                match grown {
                    Ok(()) => self.send(reservation),
                    Err(end) => self.end(execution, Err(end)),
                }
            }
            Some(Decided::Unwatched) => self.end(execution, Err(outgrown())),
            None => self.end(execution, Err(SCAN_DATABASE_FAILED.into())),
        }
    }
}

impl Continuation for Scanning {
    fn kind(&self) -> &'static str {
        if self.asked.scheduled.is_some() { scheduled::KIND } else { KIND }
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.working.as_ref().map_or_else(|| self.composition.generation(), |working| working.generation.clone()).into()),
            operation: None,
            phase: match self.working.as_ref().map(|working| working.phase) {
                None => "begin",
                Some(Phase::Walk) => "walk",
                Some(Phase::Examine) => "examine",
                Some(Phase::Verify) => "verify",
                Some(Phase::Inspect) => "inspect",
                Some(Phase::Reconcile) => "reconcile",
            },
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        self.abandoned |= matches!(completion, Completion::Unowned);
        match completion {
            Completion::Started | Completion::Authorized(_) | Completion::Resumed | Completion::Settled | Completion::Unowned => match self.step(execution) {
                Ok(false) => Next::Await(self, Wait::Yield),
                Ok(true) => Next::Await(
                    self,
                    Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::DatabaseRequests, Need::count(1))] },
                ),
                Err(End::Astray { code, directory, owner }) => self.astray(execution, code, &directory, &owner),
                Err(end) => self.end(execution, Err(end)),
            },
            Completion::Reserved(reservation) => self.send(reservation),
            Completion::Written(written) => self.written(execution, written),
            Completion::Stopped | Completion::Retired => self.end(execution, Err(End::Stopped)),
            _ => self.end(execution, Err(Full::Session.into())),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let Some(working) = self.working.as_ref().filter(|working| working.phase == Phase::Reconcile) else {
            return Err(PersistenceError::Conflict("the scan has nothing to reconcile".to_owned()));
        };
        if self.asked.scheduled.as_ref().is_some_and(|generation| w.of_generation(generation).is_some()) {
            return Ok(Decision::new(Decided::Refused(scheduled::GENERATION_CHANGED, None)));
        }
        w.reconcile_scan(&Reconciling {
            project: self.asked.project,
            root_label: self.composition.root_label(),
            directory: &working.directory,
            owner: &working.owner,
            set: &working.set,
            examined: &working.examined,
            compared: working.compared,
            can_reexamine: working.reexamined < REEXAMINATIONS,
            vanished: &working.vanished,
            began: &working.began,
            marks: &working.marks,
            watch: &working.watch,
            kind: self.asked.log,
            request: self.asked.request.as_ref().map(|(_, request)| &**request),
            inspected: &working.inspected,
            bytes: working.writing,
        })
        .map(Decision::new)
    }

    /// Repeated after an uncertain commit it would find its own rows and
    /// report that it changed nothing.
    fn retries_uncertain(&self) -> bool {
        false
    }
}

const _: () = assert!(CONFIRMED & FOUND == 0 && (CONFIRMED | FOUND) & UNRECORDED == 0);

#[cfg(test)]
mod tests;
