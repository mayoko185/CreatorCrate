//! Selecting a Krita document as a project's primary image or a Book's cover.
//! One gated continuation job kind, [`KIND`], whose specification names one
//! selection. Every other image is selected by its record alone
//! (`crate::changes`); a document can be selected only if it holds a merged
//! image, which its file tells.
//!
//! **Order.** The records tell which file is meant. The directory of its
//! project is proven the project's own, as its content is about to decide what
//! is recorded, and the file is opened beneath it without following a link.
//! The codec adapter then reads it through that descriptor
//! ([`Operation::KritaMergedProbe`]); it is given no path. Before the selection
//! is sent to the write owner, the directory is proven and the file opened
//! again: a file that was changed, replaced, moved or deleted meanwhile is
//! refused ([`SOURCE_CHANGED`]). The transaction decides everything the records
//! tell once more, and asks no storage.
//!
//! **What it holds up.** Nothing. It takes no grant and claims no name. All it
//! ever holds of [`Resource::Structures`] is reserved before it opens anything
//! and asked for once: a job that asked for more of it while holding some could
//! wait behind an older waiter that waits for what the job holds. It waits
//! for a codec unit without a worker, and gives that back as soon as the
//! adapter was reaped. However many documents are read, an execution slot is
//! left for other changes ([`codec_unit`]). It holds no database request unit
//! before it has something to write, and no transaction is open while a
//! document is read.
//!
//! **Recognizing a file.** By its number, size and time. Storage that reports no
//! number shows two files of one size and time as one, so there the content is
//! compared as well.
//!
//! **What it tells** ([`summary`]): `done`; `refused` or `failed`, with nothing
//! changed; `unknown`.

use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::assets::storage::facts;
use crate::assets::{detail, read};
use crate::codec::{Codec, Operation, Ran};
use crate::filesystem::workspace::CHUNK_BYTES;
use crate::jobs::{
    Bound, Class, Completion, Continuation, Decision, Declared, Disposition, Execution, Identity, Need, Next, Reservation, Resource, Retained,
    Specification, SpecificationAuthority, Wait, WriteClass, WriteOutcome, Written, codec_unit,
};
use crate::persistence::PersistenceError;
use crate::persistence::assets::{Facts, NAME_BYTES, PATH_BYTES};
use crate::persistence::category::management::MAX_SAFE_INTEGER;
use crate::persistence::covers::{ASSET_UNSUPPORTED, Selected, Source};
use crate::persistence::creation::Decided;
use crate::persistence::documents::{Document, SOURCE_CHANGED, Selection};
use crate::persistence::records::Write;
#[cfg(test)]
use crate::projects::storage::fault;
use crate::recovery::job::Composition;
use crate::scan::root::Root;
use crate::specification::ALLOCATION_OVERHEAD;
use crate::specification::json::{self as text, Node};

/// The job kind, and the key of its retained result's summary.
pub const KIND: &str = "krita_selection";
/// The one engine label its jobs are submitted under: they take no grant.
pub const GRANT: &str = "krita-selection";

/// The most the adapter may answer.
const ANSWER_BYTES: usize = 64;
/// What a file is read by to compare its content.
const COMPARED_BYTES: usize = 64 * 1024;
/// What a job holds for as long as it runs, but for the cover it expects and
/// [`RUN_BYTES`]: itself, the document as planned, kept and decided again, a
/// buffer to compare by, and statements.
const FIXED_BYTES: u64 =
    (size_of::<Selecting>() + 4 * (PATH_BYTES + 3 * NAME_BYTES) + COMPARED_BYTES + 64 * 1024) as u64 + 16 * ALLOCATION_OVERHEAD;
/// What one run of the adapter holds here beside its process, reserved with
/// [`FIXED_BYTES`] and kept as long.
const RUN_BYTES: u64 = (CHUNK_BYTES + crate::codec::DIAGNOSTIC_BYTES + ANSWER_BYTES) as u64 + 4 * ALLOCATION_OVERHEAD;

fn parse(bytes: &[u8], admission: &SpecificationAuthority) -> Result<(&'static str, Selection), String> {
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
    let [operation, project, book, asset, expected] = root.fields(["operation", "project", "book", "asset", "expected"]);
    let id = |node: Option<Node<'_>>, name: &str| {
        node.filter(|node| !node.is_object() && !node.is_array())
            .and_then(|node| node.value().as_i64())
            .filter(|id| (1..=MAX_SAFE_INTEGER).contains(id))
            .ok_or_else(|| format!("\"{name}\" must be a positive safe integer"))
    };
    let asset = id(asset, "asset")?;
    match operation.and_then(|operation| operation.string()).as_deref() {
        Some("select_primary_image") => Ok(("select_primary_image", Selection::PrimaryImage { project: id(project, "project")?, asset })),
        Some("select_cover") => {
            let expected = expected.map(crate::changes::cover).transpose()?;
            Ok(("select_cover", Selection::Cover { book: id(book, "book")?, asset, expected }))
        }
        _ => Err("\"operation\" must be \"select_primary_image\" or \"select_cover\"".to_owned()),
    }
}

fn expected_bytes(selection: &Selection) -> u64 {
    match selection {
        Selection::Cover { expected: Some(Some(Source::Managed(id))), .. } => 2 * (id.len() as u64 + ALLOCATION_OVERHEAD),
        _ => 0,
    }
}

#[derive(Debug)]
pub struct Outcome {
    operation: &'static str,
    /// `done`, `refused`, `failed` or `unknown`.
    outcome: &'static str,
    code: Option<&'static str>,
    asset: Option<i64>,
    selected: Option<Selected>,
    generation: String,
    /// For the log of the worker alone.
    detail: Option<String>,
}

/// The job's retained result as the job reply reports it, under [`KIND`].
pub fn summary(retained: &Retained) -> Option<Value> {
    let told = retained.0.downcast_ref::<Outcome>()?;
    Some(json!({ KIND: {
        "operation": told.operation, "outcome": told.outcome, "code": told.code, "id": told.asset,
        "changed": told.selected.map(|selected| selected.changed), "project_id": told.selected.and_then(|selected| selected.project),
        "generation": told.generation,
    } }))
}

/// A document's file, as it was opened to be read.
struct Opened {
    document: Document,
    root: Root,
    file: File,
    facts: Facts,
    /// Its content, where the storage reports no number to tell it by.
    content: Option<[u8; 32]>,
}

impl Opened {
    /// Opens the document beneath the proven directory of its project, or
    /// tells why it cannot be.
    fn open(composition: &Composition, document: &Document, stopped: &dyn Fn() -> bool) -> Result<Opened, String> {
        let root = Root::open(composition.projects(), document.project, &document.directory, &document.owner)?;
        let file = root.directory.open_listed_file(&document.path).map_err(|e| e.to_string())?.into_std();
        let stat = rustix::fs::fstat(&file).map_err(|e| format!("the document could not be examined: {e}"))?;
        let facts = facts(&stat);
        #[cfg(test)]
        let facts = if document.path.contains(tests::WITHOUT_FILE_ID) { Facts { file: 0, ..facts } } else { facts };
        let content = if facts.file == 0 { Some(content(&file, stopped)?) } else { None };
        Ok(Opened { document: document.clone(), root, file, facts, content })
    }

    /// Whether the document at its path is still the file that was opened, in
    /// the directory that was proven, which still proves itself.
    fn unchanged(&self, composition: &Composition, stopped: &dyn Fn() -> bool) -> bool {
        self.root.still(composition.projects()).is_ok()
            && Opened::open(composition, &self.document, stopped).is_ok_and(|now| (now.facts, now.content) == (self.facts, self.content))
    }
}

fn content(file: &File, stopped: &dyn Fn() -> bool) -> Result<[u8; 32], String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; COMPARED_BYTES];
    let mut at = 0;
    loop {
        if stopped() {
            return Err("it was stopped while the document was read".to_owned());
        }
        match file.read_at(&mut buffer, at) {
            Ok(0) => return Ok(hasher.finalize().into()),
            Ok(read) => {
                hasher.update(&buffer[..read]);
                at += read as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("the document could not be read: {e}")),
        }
    }
}

/// What the job does once what it waits for is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Opens the document.
    Open,
    /// Has the adapter read it.
    Probe,
    /// Looks at it again.
    Confirm,
    /// Goes on from what the write owner answered.
    Commit,
}

/// A selection, as a job.
pub struct Selecting {
    composition: Arc<Composition>,
    codec: Arc<Codec>,
    selection: Option<Selection>,
    opened: Option<Opened>,
    outcome: Outcome,
    step: Step,
    /// What it holds, for its release alone.
    held: Option<Reservation>,
}

impl Selecting {
    pub fn new(composition: Arc<Composition>, codec: Arc<Codec>) -> Selecting {
        let generation = composition.generation();
        Selecting {
            composition,
            codec,
            selection: None,
            opened: None,
            outcome: Outcome { operation: "unknown", outcome: "failed", code: None, asset: None, selected: None, generation, detail: None },
            step: Step::Open,
            held: None,
        }
    }

    fn start(mut self: Box<Self>, specification: Specification) -> Next {
        let Specification { reservation, bytes, admission, .. } = specification;
        let (operation, selection) = match parse(&bytes, &admission) {
            Ok(parsed) => parsed,
            Err(error) => return Next::Done(Err(detail(&error))),
        };
        self.outcome.operation = operation;
        self.outcome.asset = Some(selection.asset());
        let need = (FIXED_BYTES + RUN_BYTES).saturating_add(expected_bytes(&selection));
        self.selection = Some(selection);
        drop((bytes, reservation));
        Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::Structures, Need::new(0, need))] })
    }

    /// Finds the document and opens it, before a codec unit is asked for: slow
    /// storage keeps no codec waiting.
    fn open(mut self: Box<Self>, execution: &Execution<'_>, reservation: Reservation) -> Next {
        self.held = Some(reservation);
        let Some(selection) = &self.selection else { return self.fail(execution, "the job has no selection") };
        let plan = || read(&self.composition, &self.outcome.generation, |store| store.plan_document(selection));
        let document = match plan() {
            Ok(Ok(Some(document))) => document,
            // Nothing proves which file it is.
            Ok(Ok(None)) => return self.refuse(execution, ASSET_UNSUPPORTED),
            Ok(Err(refusal)) => return self.refuse(execution, refusal.code),
            Err(error) => return self.fail(execution, &error.to_string()),
        };
        match Opened::open(&self.composition, &document, &|| execution.stop_requested()) {
            Ok(opened) => self.opened = Some(opened),
            Err(why) if execution.stop_requested() => return self.fail(execution, &why),
            // It may be recorded elsewhere since it was planned.
            Err(_) => {
                let moved = !matches!(plan(), Ok(Ok(Some(now))) if now == document);
                return self.refuse(execution, if moved { SOURCE_CHANGED } else { ASSET_UNSUPPORTED });
            }
        }
        #[cfg(test)]
        if let Some(opened) = &self.opened {
            fault::at(&opened.root.directory, "opened", &opened.document.path);
        }
        self.step = Step::Probe;
        Next::Await(self, codec_unit())
    }

    /// Has the adapter tell whether the document holds a merged image: `None`
    /// if it was stopped. Its units go as soon as the adapter was reaped.
    fn merged(&self, execution: &Execution<'_>, units: Reservation) -> Result<Option<bool>, String> {
        let opened = self.opened.as_ref().ok_or("no document was opened")?;
        let input = opened.file.try_clone().map_err(|e| format!("the document could not be handed over: {e}"))?;
        let size = u64::try_from(opened.facts.size).map_err(|_| "the document has no size".to_owned())?;
        let mut answer = Vec::with_capacity(ANSWER_BYTES);
        let ran = self.codec.run_expecting(
            Operation::KritaMergedProbe,
            size,
            input,
            ANSWER_BYTES as u64,
            &mut |chunk| {
                answer.extend_from_slice(chunk);
                Ok(())
            },
            &|| execution.stop_requested(),
        );
        drop(units);
        if let Ran::Stopped(_) = ran? {
            return Ok(None);
        }
        let told: Value = serde_json::from_slice(&answer).map_err(|e| format!("the adapter's answer is not JSON: {e}"))?;
        match told.get("quality") {
            Some(Value::String(quality)) if quality == "merged" => Ok(Some(true)),
            Some(Value::String(quality)) if quality == "thumbnail" => Ok(Some(false)),
            Some(Value::Null) => Ok(Some(false)),
            _ => Err("the adapter's answer tells no image".to_owned()),
        }
    }

    fn probe(mut self: Box<Self>, execution: &Execution<'_>, units: Reservation) -> Next {
        let merged = self.merged(execution, units);
        #[cfg(test)]
        if let Some(opened) = &self.opened {
            fault::at(&opened.root.directory, "probed", &opened.document.path);
        }
        match merged {
            Ok(Some(true)) => {
                self.step = Step::Confirm;
                Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::DatabaseRequests, Need::count(1))] })
            }
            Ok(None) => self.fail(execution, "it was stopped while the document was read"),
            // A document that is being written looks like a broken one.
            Ok(Some(false)) | Err(_) if !self.unchanged(execution) => self.refuse(execution, SOURCE_CHANGED),
            Ok(Some(false)) => self.refuse(execution, ASSET_UNSUPPORTED),
            Err(why) => self.fail(execution, &why),
        }
    }

    fn unchanged(&self, execution: &Execution<'_>) -> bool {
        self.opened.as_ref().is_some_and(|opened| opened.unchanged(&self.composition, &|| execution.stop_requested()))
    }

    /// Looks at the document last before its selection is sent to be written.
    fn confirm(mut self: Box<Self>, execution: &Execution<'_>, reservation: Reservation) -> Next {
        let unchanged = self.unchanged(execution);
        if execution.stop_requested() {
            return self.fail(execution, "it was stopped before it was recorded");
        }
        if !unchanged {
            return self.refuse(execution, SOURCE_CHANGED);
        }
        #[cfg(test)]
        if let Some(opened) = &self.opened {
            fault::at(&opened.root.directory, "confirmed", &opened.document.path);
        }
        self.step = Step::Commit;
        Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation })
    }

    fn written(self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let disposition = written.disposition();
        match written.outcome {
            WriteOutcome::Committed(decision) => match decision.take::<Decided<Selected>>() {
                Some(Ok(selected)) => self.done(execution, selected),
                Some(Err(refusal)) => self.refuse(execution, refusal.code),
                None => self.fail(execution, "nothing was decided"),
            },
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => {
                let why = fault.detail.to_string();
                if disposition == Disposition::Uncertain { self.uncertain(execution, &why) } else { self.fail(execution, &why) }
            }
            WriteOutcome::NotAttempted(refusal) => self.fail(execution, &format!("not attempted: {refusal:?}")),
        }
    }

    /// The commit may have applied. What is selected now tells that it did;
    /// where something else is, another change may have followed it.
    fn uncertain(mut self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        let selects = self.selection.as_ref().is_some_and(|selection| {
            read(&self.composition, &self.outcome.generation, |store| store.selects(selection)).unwrap_or(false)
        });
        if selects {
            let project = self.opened.as_ref().map(|opened| opened.document.project);
            // Whether it was selected before is no longer known.
            return self.done(execution, Selected { changed: true, project });
        }
        self.outcome.outcome = "unknown";
        self.outcome.detail = Some(detail(why));
        self.end(execution)
    }

    fn done(mut self: Box<Self>, execution: &Execution<'_>, selected: Selected) -> Next {
        self.outcome.outcome = "done";
        self.outcome.selected = Some(selected);
        self.end(execution)
    }

    fn refuse(mut self: Box<Self>, execution: &Execution<'_>, code: &'static str) -> Next {
        self.outcome.outcome = "refused";
        self.outcome.code = Some(code);
        self.end(execution)
    }

    /// Nothing was changed, for no reason of the request's.
    fn fail(mut self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        self.outcome.outcome = "failed";
        self.outcome.detail = Some(detail(why));
        self.end(execution)
    }

    fn end(self: Box<Self>, execution: &Execution<'_>) -> Next {
        let Selecting { outcome, opened, selection, held, .. } = *self;
        // What is reserved goes after what it covers.
        drop((opened, selection));
        drop(held);
        let settled = execution.settle_processing(
            &format!("document {}", outcome.operation),
            matches!(outcome.outcome, "done" | "refused"),
            outcome.detail.as_deref(),
            || Some(format!("the document's {} ended {}", outcome.operation, outcome.outcome)),
        );
        execution.retain_held(Arc::new(outcome));
        Next::Done(settled)
    }
}

impl Continuation for Selecting {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn specification_claim(&self, declared: Declared) -> u64 {
        crate::specification::archive_claim(declared.bytes)
    }

    fn phased(&self) -> bool {
        true
    }

    /// A selection made again could replace a later one.
    fn retries_uncertain(&self) -> bool {
        false
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.outcome.generation.as_str().into()),
            operation: None,
            phase: match self.step {
                Step::Open => "open",
                Step::Probe => "probe",
                Step::Confirm => "confirm",
                Step::Commit => "commit",
            },
            item: self.outcome.asset.and_then(|asset| asset.try_into().ok()),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match (completion, self.step) {
            (Completion::Authorized(specification), _) => self.start(specification),
            (Completion::Reserved(reservation), Step::Open) => self.open(execution, reservation),
            (Completion::Reserved(units), Step::Probe) => self.probe(execution, units),
            (Completion::Reserved(reservation), Step::Confirm) => self.confirm(execution, reservation),
            (Completion::Written(written), Step::Commit) => self.written(execution, written),
            // It may be written still.
            (_, Step::Commit) => {
                self.outcome.outcome = "unknown";
                self.outcome.detail = Some("the session is ending".to_owned());
                self.end(execution)
            }
            (Completion::Unreservable(exhausted), _) => self.fail(execution, &format!("the selection's capacity can never be reserved: {exhausted}")),
            _ => self.fail(execution, "it was stopped before it was recorded"),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let (Some(selection), Some(opened)) = (&self.selection, &self.opened) else {
            return Err(PersistenceError::Conflict("the job has nothing to write".to_owned()));
        };
        Ok(Decision::new(w.select_document(selection, &opened.document)?))
    }
}

#[cfg(test)]
mod tests;
