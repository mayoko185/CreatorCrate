//! Covers the application keeps itself: an image that is sent, and the change of
//! the Notes it belongs to. One gated continuation job kind, [`KIND`], whose
//! specification names one operation ([`Request`]).
//!
//! **Two requests.** `stage` brings one image; it is verified and kept aside
//! ([`storage`]). `create_book`, `update_book` and `import_books` then name what
//! was staged for them. So an archive is brought cover by cover and its Books by
//! one plan that names them, however much it holds, while no request is larger
//! than one image. `discard` takes away what an operation staged and will not
//! use.
//!
//! **Whose a staged cover is.** Each of these is authorized by the page that
//! completes its specification, as every job is, with the request's own CSRF
//! evidence. What is staged belongs to the requester that authority derived, and
//! to the operation that named itself; neither alone is given it. The requester
//! is told apart as the owner of deleted Pages is, the one identity such an
//! authorization carries.
//!
//! **Order.** The images are moved to their places first, with no transaction
//! open. One transaction then records them, the Books and which image is whose
//! cover, or nothing. A change that is refused or fails takes its own images
//! away again and no other: an image of an earlier cover stays, whoever used it.
//!
//! **Interruption.** Until its records say otherwise an image has its staging
//! directory. A start takes away what was never recorded
//! ([`storage::recover`]). Where a commit cannot be told, the records are read;
//! if they cannot be, everything stays for the next start.
//!
//! **No project.** The managed root is the application's alone, so the job
//! takes no grant and no footprint: it holds up nothing.
//!
//! **What it tells** ([`summary`]): `done`; `refused`, with nothing changed;
//! `failed`, likewise, with why; `recovery_required`, not changed either, but
//! with an image left that the next start takes away; `unknown`.

pub(crate) mod storage;

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::jobs::{
    Bound, Class, Completion, Continuation, Decision, Declared, Disposition, Execution, Identity, Need, Next, Reservation, Resource, Retained,
    Specification, SpecificationAuthority, Wait, WriteClass, WriteOutcome, Written,
};
use crate::persistence::PersistenceError;
use crate::persistence::category::management::MAX_SAFE_INTEGER;
use crate::persistence::covers::{Managed, Saved, Source};
use crate::persistence::creation::{Decided, Entity, Refusal};
use crate::persistence::defaults::Submitted;
use crate::persistence::records::Write;
use crate::persistence::transfer::{Import, Imported};
use crate::recovery::job::Composition;
use crate::specification::ALLOCATION_OVERHEAD;
use crate::specification::json::{self as text, Node};
use storage::{Claim, Covers, Declared as Image, Refused, Staged, Unkept};

/// The job kind, and the key of its retained result's summary.
pub const KIND: &str = "cover_change";
/// The one engine label its jobs are submitted under: they take no grant.
pub const GRANT: &str = "cover-change";

/// What was named is not staged for this operation of this requester.
const UNAVAILABLE: &str = "STAGED_COVER_UNAVAILABLE";
/// The bytes are not the image that was declared.
const INVALID: &str = "INVALID_IMAGE";
/// More than one operation, or all of them, may have staged.
const TOO_MUCH: &str = "STAGED_COVERS_LIMIT";
const FULL: &str = "STAGED_COVERS_FULL";
const STORAGE: &str = "STORAGE_ERROR";
const DATABASE: &str = "DATABASE_ERROR";

const fn allocated(bytes: usize) -> u64 {
    bytes as u64 + ALLOCATION_OVERHEAD
}

/// The longest path of the managed root, which each staged cover repeats.
const ROOT_BYTES: usize = 4096;
/// What a staged cover holds between two requests: its entry in storage that
/// may have grown to twice it, its paths, id, digest and operation.
const ENTRY_BYTES: u64 = 2 * allocated(size_of::<Staged>() + size_of::<Claim>() + 2 * size_of::<usize>()) + allocated(ROOT_BYTES) + 4 * allocated(128);
/// What a job holds beside its request and its covers: itself, its outcome, a
/// Book's texts as decided and as told, a failure's text, a part of an image
/// on its way, paths and statements.
const FIXED_BYTES: u64 = allocated(size_of::<Covering>()) + 128 * 1024;
/// What each cover holds of a job that uses it: as handed over, as recorded and
/// what it was named by.
const COVER_BYTES: u64 = allocated(size_of::<Staged>()) + allocated(size_of::<Managed>()) + 4 * allocated(128);
/// A title as submitted, trimmed, bound and stored.
const TEXT_COPIES: u64 = 4;

/// One operation, validated from its specification.
#[derive(Debug)]
enum Request {
    /// Its bytes stay in the specification.
    Stage(Image),
    Discard,
    CreateBook { title: String },
    /// Without a title it keeps its own.
    UpdateBook { book: i64, title: Option<Submitted>, expected: Option<Source> },
    ImportBooks(Import),
}

impl Request {
    fn name(&self) -> &'static str {
        match self {
            Request::Stage(_) => "stage",
            Request::Discard => "discard",
            Request::CreateBook { .. } => "create_book",
            Request::UpdateBook { .. } => "update_book",
            Request::ImportBooks(_) => "import_books",
        }
    }

    fn held_bytes(&self) -> u64 {
        match self {
            Request::Stage(_) => ENTRY_BYTES,
            Request::Discard => 0,
            Request::CreateBook { title } => TEXT_COPIES * allocated(title.capacity()),
            Request::UpdateBook { title, expected, .. } => {
                let title = match title {
                    Some(Submitted::One(title)) => title.capacity(),
                    _ => 0,
                };
                let expected = match expected {
                    Some(Source::Managed(id)) => id.capacity(),
                    _ => 0,
                };
                // With the cover the Book has, whose name is no longer.
                TEXT_COPIES * allocated(title) + allocated(expected) + allocated(ROOT_BYTES)
            }
            Request::ImportBooks(import) => import.working_bytes(),
        }
    }
}

/// Decodes the specification: the operation, what names it and the covers it
/// uses.
fn parse(bytes: &[u8], admission: &SpecificationAuthority) -> Result<(Request, String, Vec<String>), String> {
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
    // Found in one pass: an image is most of its specification, and each pass
    // reads all of it.
    let [operation, staged_for, title, cover, book, expected, media_type, extension, size, width, height, sha256, data] = root.fields([
        "operation",
        "staged_for",
        "title",
        "cover",
        "book",
        "expected",
        "mime_type",
        "extension",
        "size_bytes",
        "width",
        "height",
        "sha256",
        "data",
    ]);
    let string = |node: Option<Node<'_>>, name: &str| {
        node.filter(Node::is_string).and_then(|node| node.string()).ok_or_else(|| format!("\"{name}\" must be a string"))
    };
    let integer = |node: Option<Node<'_>>, name: &str| {
        node.filter(|node| !node.is_object() && !node.is_array())
            .and_then(|node| node.value().as_i64())
            .filter(|number| (1..=MAX_SAFE_INTEGER).contains(number))
            .ok_or_else(|| format!("\"{name}\" must be a positive safe integer"))
    };
    let staged_for = string(staged_for, "staged_for")?;
    if staged_for.len() != 64 || !staged_for.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return Err("\"staged_for\" names an operation by 64 lowercase hexadecimal digits".to_owned());
    }
    let operation = string(operation, "operation")?;
    let (request, covers) = match operation.as_str() {
        "stage" => {
            let image = Image::of(
                &string(media_type, "mime_type")?,
                &string(extension, "extension")?,
                integer(size, "size_bytes")?,
                [integer(width, "width")?, integer(height, "height")?],
                string(sha256, "sha256")?,
            );
            let image = image.ok_or("what is declared is no image a cover can be")?;
            data.filter(Node::is_string).ok_or("\"data\" must be a string")?;
            (Request::Stage(image), Vec::new())
        }
        "discard" => (Request::Discard, Vec::new()),
        "create_book" => (Request::CreateBook { title: string(title, "title")? }, vec![string(cover, "cover")?]),
        "update_book" => {
            let title = title.map(|node| node.string().map_or(Submitted::Unusable, Submitted::One));
            let expected = crate::changes::cover(expected.ok_or("\"expected\" tells the cover that is replaced")?)?;
            (Request::UpdateBook { book: integer(book, "book")?, title, expected }, vec![string(cover, "cover")?])
        }
        "import_books" => {
            let import = Import::of(bytes)?;
            if !import.brings_covers() {
                return Err("an import without a cover of its own is a change of the database alone".to_owned());
            }
            (Request::ImportBooks(import), Vec::new())
        }
        _ => return Err("\"operation\" names no change of a cover".to_owned()),
    };
    Ok((request, staged_for, covers))
}

/// What an operation established.
#[derive(Debug)]
enum Told {
    Nothing,
    /// The name of a staged cover.
    Staged(String),
    /// How many were discarded.
    Discarded(usize),
    /// A Book and its new cover.
    Book(Saved, String),
    Books(Imported),
}

#[derive(Debug)]
pub struct Outcome {
    operation: &'static str,
    /// `done`, `refused`, `failed`, `recovery_required` or `unknown`.
    outcome: &'static str,
    refusal: Option<Refusal>,
    told: Told,
    generation: String,
    /// For the log of the worker alone.
    detail: Option<String>,
    /// What the job reserved for telling an import, held for its release.
    coverage: Option<Reservation>,
}

/// The job's retained result as the job reply reports it, under [`KIND`].
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<Outcome>()?;
    let refusal = outcome.refusal.as_ref();
    let fields: Map<String, Value> =
        refusal.into_iter().flat_map(|refusal| &refusal.fields).map(|field| (field.field.to_owned(), field.message.as_str().into())).collect();
    let mut told = json!({
        "operation": outcome.operation, "outcome": outcome.outcome, "code": refusal.map(|refusal| refusal.code),
        "fields": if fields.is_empty() { Value::Null } else { fields.into() }, "generation": outcome.generation,
    });
    match &outcome.told {
        Told::Nothing => {}
        Told::Staged(id) => told["staged"] = id.as_str().into(),
        Told::Discarded(count) => told["discarded"] = (*count).into(),
        Told::Book(saved, image) => {
            told["record"] = Entity::Book(saved.book.clone()).json();
            told["retitled"] = saved.retitled.into();
            told["managed"] = image.as_str().into();
        }
        // Assigned, as `json!` copies whatever it is given.
        Told::Books(imported) => {
            told["books"] = imported.books.iter().map(|book| json!([book.id, book.suffix, book.chapter, book.page])).collect();
            told["unresolved"] = imported.unresolved.as_str().into();
        }
    }
    let mut under = Map::new();
    under.insert(KIND.to_owned(), told);
    Some(under.into())
}

/// Where the job is between two steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Before anything was done.
    Before,
    /// So many images are in their places.
    Publishing(usize),
    /// The one transaction is waited for.
    Committing,
}

/// An operation, as a job.
pub struct Covering {
    composition: Arc<Composition>,
    request: Option<Request>,
    claim: Option<Claim>,
    outcome: Outcome,
    step: Step,
    /// The covers it uses, in the order of their Books. Whatever ends the job
    /// before they are recorded takes them away.
    covers: Vec<Staged>,
    /// As they are recorded.
    records: Vec<Managed>,
    held: Option<Reservation>,
    unit: Option<Reservation>,
    /// The specification of a cover to stage, with its claim.
    bytes: Vec<u8>,
    decoded: Option<Reservation>,
}

impl Covering {
    pub fn new(composition: Arc<Composition>) -> Covering {
        let generation = composition.generation();
        Covering {
            composition,
            request: None,
            claim: None,
            outcome: Outcome { operation: "unknown", outcome: "failed", refusal: None, told: Told::Nothing, generation, detail: None, coverage: None },
            step: Step::Before,
            covers: Vec::new(),
            records: Vec::new(),
            held: None,
            unit: None,
            bytes: Vec::new(),
            decoded: None,
        }
    }

    fn storage(&self) -> Option<Arc<Covers>> {
        self.composition.covers().map(Arc::clone)
    }

    fn start(mut self: Box<Self>, execution: &Execution<'_>, specification: Specification) -> Next {
        let Specification { reservation, bytes, admission, .. } = specification;
        let (mut request, operation, mut covers) = match parse(&bytes, &admission) {
            Ok(parsed) => parsed,
            Err(error) => return Next::Done(Err(crate::assets::detail(&error))),
        };
        self.outcome.operation = request.name();
        let owner = match admission {
            SpecificationAuthority::Authorized(Bound::DeletedPages(owner)) => Some(owner),
            // Whoever may write is someone. Without that nothing is theirs.
            SpecificationAuthority::Authorized(_) => return self.refuse(execution, Refusal::code(UNAVAILABLE)),
            SpecificationAuthority::Unbound => None,
        };
        let claim = Claim { owner, operation, generation: self.outcome.generation.clone() };
        let Some(storage) = self.storage() else { return self.fail(execution, STORAGE, "the session manages no covers") };
        match &mut request {
            Request::Stage(_) => self.bytes = bytes,
            Request::ImportBooks(import) => {
                import.keep(bytes);
                covers = match import.staged() {
                    Ok(staged) => staged,
                    Err(error) => return Next::Done(Err(crate::assets::detail(&error))),
                };
            }
            _ => drop(bytes),
        }
        if !covers.is_empty() {
            let Some(taken) = storage.take(&claim, &covers) else { return self.refuse(execution, Refusal::code(UNAVAILABLE)) };
            self.records = taken.iter().map(Staged::record).collect();
            self.covers = taken;
        }
        let mut needs = Vec::with_capacity(2);
        if !self.covers.is_empty() {
            needs.push((Resource::DatabaseRequests, Need::count(1)));
        }
        needs.push((Resource::Structures, Need::new(0, FIXED_BYTES + request.held_bytes() + self.covers.len() as u64 * COVER_BYTES)));
        self.request = Some(request);
        self.claim = Some(claim);
        self.decoded = reservation;
        Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs })
    }

    fn reserved(mut self: Box<Self>, execution: &Execution<'_>, mut reservation: Reservation) -> Next {
        if !self.covers.is_empty() {
            let Ok(unit) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
                return self.fail(execution, DATABASE, "the reservation holds no database request unit");
            };
            self.unit = Some(unit);
        }
        self.held = Some(reservation);
        match self.request {
            Some(Request::Stage(_)) => self.stage(execution),
            Some(Request::Discard) => {
                let discarded = self.storage().zip(self.claim.as_ref()).map_or(0, |(storage, claim)| storage.discard(claim));
                self.outcome.told = Told::Discarded(discarded);
                self.done(execution)
            }
            Some(_) => {
                drop(self.decoded.take());
                self.publish(execution, 0)
            }
            None => self.fail(execution, STORAGE, "the request was not validated"),
        }
    }

    fn stage(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let (Some(storage), Some(claim), Some(Request::Stage(image))) = (self.storage(), self.claim.take(), self.request.take()) else {
            return self.fail(execution, STORAGE, "the request was not validated");
        };
        // Asked before anything is written, and again as it is kept.
        if let Err(unkept) = storage.room(&claim, image.size) {
            return self.unkept(execution, unkept);
        }
        let coverage = self.held.as_mut().and_then(|held| held.split(Resource::Structures, Need::new(0, ENTRY_BYTES)).ok());
        let [data] = Node::root(&self.bytes).fields(["data"]);
        let staged = match data.and_then(|data| data.text()) {
            Some(data) => Staged::stage(storage.root(), image, &data, coverage),
            None => Err(Refused::Mismatch),
        };
        self.bytes = Vec::new();
        drop(self.decoded.take());
        match staged {
            Ok(staged) => {
                let id = staged.id().to_owned();
                match storage.keep(claim, staged) {
                    Ok(()) => {
                        self.outcome.told = Told::Staged(id);
                        self.done(execution)
                    }
                    Err(unkept) => self.unkept(execution, unkept),
                }
            }
            Err(Refused::Mismatch) => self.refuse(execution, Refusal::code(INVALID)),
            Err(Refused::Storage(why)) => self.fail(execution, STORAGE, &why),
        }
    }

    fn unkept(self: Box<Self>, execution: &Execution<'_>, unkept: Unkept) -> Next {
        match unkept {
            Unkept::TooMuch => self.refuse(execution, Refusal::code(TOO_MUCH)),
            Unkept::Full => self.refuse(execution, Refusal::code(FULL)),
            Unkept::Closed => self.fail(execution, STORAGE, "the session is ending"),
        }
    }

    /// Moves the image `at` to its place, and turns to the next at its next
    /// turn, so that many hold up nothing else.
    fn publish(mut self: Box<Self>, execution: &Execution<'_>, at: usize) -> Next {
        if execution.stop_requested() {
            return self.withdraw(execution, STORAGE, "it was stopped before it was recorded");
        }
        let Some(cover) = self.covers.get_mut(at) else {
            let Some(reservation) = self.unit.take() else { return self.withdraw(execution, DATABASE, "the job holds no database request unit") };
            self.step = Step::Committing;
            self.covers.iter_mut().for_each(Staged::record_now);
            return Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation });
        };
        match cover.publish() {
            Ok(()) => {
                self.step = Step::Publishing(at + 1);
                Next::Await(self, Wait::Yield)
            }
            Err(refused) => self.withdraw(execution, STORAGE, &format!("{refused:?}")),
        }
    }

    /// Takes the images of the operation away again, which changed nothing.
    fn withdraw(mut self: Box<Self>, execution: &Execution<'_>, code: &'static str, why: &str) -> Next {
        if self.cleared() { self.fail(execution, code, why) } else { self.uncleared(execution, why) }
    }

    /// Whether nothing is left of the images of the operation.
    fn cleared(&mut self) -> bool {
        // Every one is tried, whatever came of another.
        std::mem::take(&mut self.covers).into_iter().rev().fold(true, |cleared, cover| cover.withdraw() && cleared)
    }

    fn uncleared(mut self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        self.outcome.outcome = "recovery_required";
        self.outcome.refusal = None;
        self.outcome.detail = Some(crate::assets::detail(&format!("an image that is not recorded was left behind: {why}")));
        self.end(execution)
    }

    fn settle(&mut self) {
        for cover in std::mem::take(&mut self.covers) {
            cover.settle();
        }
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let disposition = written.disposition();
        let Written { outcome, reservation, .. } = written;
        self.unit = Some(reservation);
        match outcome {
            WriteOutcome::Committed(decision) => match decision.take::<Decided<Told>>() {
                Some(Ok(told)) => {
                    self.settle();
                    self.outcome.told = told;
                    self.done(execution)
                }
                Some(Err(refusal)) if self.cleared() => self.refuse(execution, refusal),
                Some(Err(refusal)) => self.uncleared(execution, refusal.code),
                None => self.withdraw(execution, DATABASE, "nothing was decided"),
            },
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => {
                let why = fault.detail.to_string();
                if disposition == Disposition::Uncertain { self.uncertain(execution, &why) } else { self.withdraw(execution, DATABASE, &why) }
            }
            WriteOutcome::NotAttempted(refusal) => self.withdraw(execution, DATABASE, &format!("not attempted: {refusal:?}")),
        }
    }

    /// The commit may have applied. All of the operation is one transaction and
    /// nobody else could record an image of its, so one tells for all.
    fn uncertain(mut self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        let Some(image) = self.records.first().map(|image| image.id.clone()) else {
            return self.fail(execution, DATABASE, why);
        };
        let recorded = crate::assets::read(&self.composition, &self.outcome.generation, |store| {
            Ok((store.records_managed(&image)?, store.covered_book(&image)?))
        });
        match recorded {
            Ok((false, _)) => self.withdraw(execution, DATABASE, why),
            Ok((true, book)) => {
                self.settle();
                match (&self.request, book) {
                    // Whether its title is another is no longer known: it is
                    // told as if, which only the record of the activity shows.
                    (Some(Request::CreateBook { .. } | Request::UpdateBook { .. }), Some(book)) => {
                        self.outcome.told = Told::Book(Saved { book, retitled: true }, image);
                        self.done(execution)
                    }
                    _ => self.unknown(execution, why),
                }
            }
            Err(_) => {
                for cover in std::mem::take(&mut self.covers) {
                    cover.leave();
                }
                self.unknown(execution, why)
            }
        }
    }

    fn done(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        self.outcome.outcome = "done";
        if let (Some(held), Some(Request::ImportBooks(import)), Told::Books(_)) = (&mut self.held, &self.request, &self.outcome.told) {
            self.outcome.coverage = held.split(Resource::Structures, Need::new(0, import.told_bytes())).ok();
        }
        self.end(execution)
    }

    fn refuse(mut self: Box<Self>, execution: &Execution<'_>, refusal: Refusal) -> Next {
        self.outcome.outcome = "refused";
        self.outcome.refusal = Some(refusal);
        self.end(execution)
    }

    /// Nothing was changed, for no reason of the request's.
    fn fail(mut self: Box<Self>, execution: &Execution<'_>, code: &'static str, why: &str) -> Next {
        self.outcome.outcome = "failed";
        self.outcome.refusal = Some(Refusal::code(code));
        self.outcome.detail = Some(crate::assets::detail(why));
        self.end(execution)
    }

    fn unknown(mut self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        self.outcome.outcome = "unknown";
        self.outcome.detail = Some(crate::assets::detail(why));
        self.end(execution)
    }

    fn end(self: Box<Self>, execution: &Execution<'_>) -> Next {
        let Covering { outcome, request, covers, records, bytes, decoded, held, unit, .. } = *self;
        // What is reserved goes after what it covers.
        drop((request, covers, records, bytes));
        drop((decoded, held, unit));
        let settled = execution.settle_processing(
            &format!("cover {}", outcome.operation),
            matches!(outcome.outcome, "done" | "refused"),
            outcome.detail.as_deref(),
            || Some(format!("the cover's {} ended {}", outcome.operation, outcome.outcome)),
        );
        execution.retain_held(Arc::new(outcome));
        Next::Done(settled)
    }
}

impl Continuation for Covering {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn specification_claim(&self, declared: Declared) -> u64 {
        crate::specification::archive_claim(declared.bytes)
    }

    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.outcome.generation.as_str().into()),
            operation: None,
            phase: match self.step {
                Step::Before => "between",
                Step::Publishing(_) => "publish",
                Step::Committing => "commit",
            },
            item: match self.step {
                Step::Publishing(at) => Some(at as u64),
                _ => None,
            },
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match (completion, self.step) {
            (Completion::Authorized(specification), _) => self.start(execution, specification),
            (Completion::Reserved(reservation), _) => self.reserved(execution, reservation),
            (Completion::Resumed, Step::Publishing(at)) => self.publish(execution, at),
            (Completion::Written(written), _) => self.written(execution, written),
            // It may be written still.
            (_, Step::Committing) => {
                for cover in std::mem::take(&mut self.covers) {
                    cover.leave();
                }
                self.unknown(execution, "the session is ending")
            }
            (Completion::Unreservable(exhausted), _) => {
                self.withdraw(execution, STORAGE, &format!("the change's capacity can never be reserved: {exhausted}"))
            }
            _ => self.withdraw(execution, STORAGE, "it was stopped before it began"),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let nothing = || PersistenceError::Conflict("the job has nothing to write".to_owned());
        let image = || self.records.first().ok_or_else(nothing);
        let told: Decided<Told> = match self.request.as_ref().ok_or_else(nothing)? {
            Request::CreateBook { title } => w.add_covered_book(title, image()?)?.map(|saved| Told::Book(saved, self.records[0].id.clone())),
            Request::UpdateBook { book, title, expected } => {
                w.update_covered_book(*book, title.as_ref(), expected, image()?)?.map(|saved| Told::Book(saved, self.records[0].id.clone()))
            }
            Request::ImportBooks(import) => w.import_books(import, &self.records)?.map(Told::Books),
            Request::Stage(_) | Request::Discard => return Err(nothing()),
        };
        Ok(Decision::new(told))
    }
}

#[cfg(test)]
mod tests;
