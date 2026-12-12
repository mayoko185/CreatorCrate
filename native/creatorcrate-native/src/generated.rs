//! Generated-output destinations: whether a processing operation may publish
//! a generated output at its destination, or replace the generated output
//! that the application recorded there.
//!
//! Replacement is authorized explicitly by the application, never inferred
//! here: it names the generated output its catalogue records at the
//! destination, for the project and operation it planned, and offers it only
//! where the user enabled replacing it. The authorization carries the
//! recorded SHA-256, and an occupant is replaced only if it holds exactly
//! those bytes at the moment it is captured: the shared replacement's
//! authorization check ([`replacement_authority`]) reads it once, in one
//! stream, after the capture and its replacement were admitted against every
//! other unsettled operation's effects and immediately before the capture's
//! rename. An earlier look, such as the inexpensive validation before
//! rendering ([`eligibility`]), authorizes nothing. The occupant's filesystem
//! identity is not compared with anything recorded, so an authorized output
//! substituted by a byte-identical copy stays replaceable; equal bytes
//! without the authorization grant nothing.
//!
//! A destination found free is published to only without replacing
//! anything, so an occupant that appears later is refused, never replaced.
//! An explicitly authorized modification of a selected original is not a
//! generated output and does not use this.
//!
//! The business authorization of every output, what the application planned
//! for its catalogue row and its required references ([`Authorization`]), is
//! checked against the current catalogue inside the admission transaction of
//! its publication or replacement, before anything of it is attempted
//! (WP3-D1): an unmet expectation refuses that output alone as not admitted,
//! with no incumbent read, captured or published and nothing left protected.
//! The expectation is bound to the publication item's registration context,
//! so the registration transaction registers exactly what was admitted.
//!
//! The durable execution of a batch of generated outputs is shared here too
//! ([`create`]): the operation is prepared, the caller's own staging run in
//! its private directory, and every staged output then published or
//! replaced, registered and cleaned up. What is staged, and how, stays with
//! the caller. An output's own failure, at validation, while it is rendered
//! (its own source missing, linked or unreadable included) or at its
//! admission or publication, is that output's outcome: the outputs
//! independent of it go on. Its physical execution after staging also runs
//! as continuation steps on the engine ([`resumable`]), from an owned staging
//! result to the operation's registration-ready boundary, whose round is then
//! registered through the session's write owner ([`registration`]).

pub mod authorization;
pub mod cleanup;
pub mod registration;
pub mod result;
pub mod resumable;

use std::sync::Arc;

pub use authorization::Authorization;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::durable::{self, Executing, OperationDir, OperationSpec, Precondition};
use crate::filesystem::movement::DisposalMode;
use crate::filesystem::publish::{Publication as Linked, Unpublished};
use crate::filesystem::replacement::{Authority, Occupant, Replacement};
use crate::filesystem::workspace::{
    self, CHUNK_BYTES, ContainedRoot, Flow, FsError, FsErrorKind, Stage, Workspace,
};
use crate::jobs::{Execution, Retained};
use crate::persistence::Store;
use crate::persistence::records::{Effect, ItemRecord, OperationRecord, Phase, Write};
use crate::persistence::registration::RoundSettlement;
use crate::recovery::job::{Settled, register};
use crate::specification::json::{self, Halt, Node, Shape};

/// The application's authorization to replace the generated output it
/// recorded at a destination: that output's recorded SHA-256.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Incumbent {
    pub sha256: [u8; 32],
}

impl Incumbent {
    /// What [`Incumbent::parse`] reads of its value.
    const SHAPE: Shape = Shape::Object(&[("sha256", Shape::Leaf)]);

    /// `{ "sha256": <64 lower-case hexadecimal digits> }`. Other members are
    /// ignored; a missing or malformed digest authorizes nothing.
    pub fn parse(value: &Value) -> Result<Incumbent, String> {
        let Value::Object(incumbent) = value else {
            return Err("must be an object".to_owned());
        };
        let sha256 = incumbent
            .get("sha256")
            .and_then(Value::as_str)
            .and_then(parse_digest)
            .ok_or("\"sha256\" must be 64 lower-case hexadecimal digits")?;
        Ok(Incumbent { sha256 })
    }
}

fn parse_digest(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    let mut digest = [0u8; 32];
    for (byte, pair) in digest.iter_mut().zip(text.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(digest)
}

/// How an output is to be published, as the inexpensive validation before
/// rendering found its destination ([`eligibility`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    /// Nothing was there: publish without replacing anything.
    Free,
    /// A regular file was there, and the application authorized replacing
    /// the generated output it recorded there: replace it if, when it is
    /// captured, it holds those bytes ([`replacement_authority`]).
    Incumbent(Incumbent),
}

/// The inexpensive validation of the destination `path` beneath `root`,
/// looked up without following a link and read not at all: a free name is
/// published to, and a regular file is replaced only under `incumbent`,
/// which this does not verify. Anything else refuses this output, with the
/// lookup's classification: an occupant the application did not authorize
/// replacing (`Occupied`), an entry that is not a regular file or is a link,
/// a path through a component that is not a directory, or a lookup that
/// failed.
pub fn eligibility(
    root: &ContainedRoot,
    path: &str,
    incumbent: Option<&Incumbent>,
) -> Result<Destination, FsError> {
    match (root.open_regular_file_nofollow(path), incumbent) {
        (Err(error), _) if error.kind == FsErrorKind::Missing => Ok(Destination::Free),
        (Ok(_), Some(incumbent)) => Ok(Destination::Incumbent(*incumbent)),
        (Ok(_), None) => Err(FsError::new(
            FsErrorKind::Occupied,
            "the destination already exists and replacing it is not authorized",
        )),
        (Err(error), _) if matches!(error.kind, FsErrorKind::WrongType | FsErrorKind::Link) => {
            Err(FsError::new(
                error.kind,
                format!("the destination is occupied by something CreatorCrate may not replace: {error}"),
            ))
        }
        (Err(error), _) => Err(error),
    }
}

/// The authorization check of the shared replacement of `incumbent`
/// (`Authority::IncumbentRequired`), run where the capture finds the
/// occupant, after the capture and its replacement were admitted and
/// immediately before the capture's rename: the occupant must be a regular
/// file reached without following a link that holds exactly the recorded
/// bytes, read here once, in one stream. Admission keeps every other
/// operation's incompatible effect off the path from before this read until
/// the replacement settles. A refusal, an unreadable occupant included,
/// captures nothing, so its items settle as not applied and protect nothing.
/// `stopped` is consulted between chunks; a stop ends the read, and the
/// capture's own stop decision then settles it as stopped.
pub fn replacement_authority<'c>(
    incumbent: &'c Incumbent,
    stopped: &'c dyn Fn() -> bool,
) -> impl Fn(&Occupant<'_>) -> Result<(), FsError> + 'c {
    move |occupant| {
        let mut file = occupant
            .directory
            .open_regular_file_nofollow(occupant.name)
            .map_err(|e| {
                FsError::new(e.kind, format!("the incumbent could not be opened: {e}"))
            })?;
        let len = file.len();
        let mut buffer = vec![0u8; CHUNK_BYTES];
        let mut hasher = Sha256::new();
        let streamed = workspace::stream(&mut file, occupant.name, len, &mut buffer, |chunk| {
            hasher.update(chunk);
            Ok(if stopped() { Flow::Stop } else { Flow::Continue })
        })
        .map_err(|e| FsError::new(e.kind, format!("the incumbent could not be verified: {e}")))?;
        if streamed.stopped {
            return Err(FsError::new(
                FsErrorKind::Changed,
                "stopped while the incumbent was verified",
            ));
        }
        if streamed.bytes != len || hasher.finalize()[..] != incumbent.sha256[..] {
            return Err(FsError::new(
                FsErrorKind::Changed,
                "the destination no longer holds the generated output CreatorCrate recorded there",
            ));
        }
        Ok(())
    }
}

/// Production staging writes what its outputs need: the storage, not a
/// workload cap, bounds its private workspaces.
pub const WORKSPACE_BYTES: u64 = u64::MAX;
/// The registration context an operation records on the capture of an
/// incumbent the application authorized it to replace: the captured
/// generated output is superseded once its replacement's registration
/// commits ([`disposition`]). The registration registers nothing for a
/// capture.
pub const SUPERSEDED: &str = r#"{"superseded":"dispose_file"}"#;
/// An output's registration context may hold this much, leaving room in its
/// item's column (`schema/effects.sql`) for the published facts.
pub const MAX_OUTPUT_CONTEXT_BYTES: usize = 15 << 10;
/// The operation's registration context column.
pub const MAX_OPERATION_CONTEXT_BYTES: usize = 64 << 10;

/// What a processing operation that publishes generated outputs is called
/// where its durable operation is recorded and its outcome reported.
#[derive(Debug)]
pub struct Kind {
    /// The label of its durable operation's record.
    pub label: &'static str,
    /// Its job kind, as its result and settlement name it.
    pub operation: &'static str,
    /// One output, as its messages name it.
    pub output: &'static str,
    /// Its outputs, as its messages and its result's member name them.
    pub outputs: &'static str,
    /// Whether its operation has one registration round, issued before its
    /// cleanup by a transition of its own (a category deletion's eligibility,
    /// L2-D1): its cleanup then never issues a further round.
    pub single_round: bool,
}

/// The kind whose durable operation records `label`: a recovered generated
/// operation is registered and cleaned up as that kind
/// (`crate::recovery::generated`).
pub fn kind_of(label: &str) -> Option<&'static Kind> {
    match label {
        crate::persistence::generated::ARCHIVE_LABEL => Some(&crate::archive::CREATE),
        crate::persistence::generated::WATERMARK_LABEL => Some(&crate::watermark::production::CREATE),
        _ => None,
    }
}

/// What the application authorizes for one planned output besides staging
/// it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Publication {
    /// The generated output the application recorded at the destination,
    /// present only when the user authorized its replacement; without it the
    /// destination must be free.
    pub incumbent: Option<Incumbent>,
    /// The output's registration context: opaque here, and returned to the
    /// registration transaction with the facts of what was published.
    pub registration: Context,
    /// The output's business authorization, checked at its admission and
    /// bound to its publication item.
    pub authorization: Authorization,
}

impl Publication {
    /// For the output planned at `path`: a `"registration"` object, optionally
    /// `"incumbent": { "sha256" }` ([`Incumbent::parse`]) and the required
    /// `"authorization"` ([`Authorization::parse`]); the registration and
    /// authorization together within [`MAX_OUTPUT_CONTEXT_BYTES`], so the
    /// item's context fits its column with the published facts.
    pub fn parse(value: &Value, path: &str) -> Result<Publication, String> {
        let registration = Context::parse(value.get("registration"), MAX_OUTPUT_CONTEXT_BYTES)
            .map_err(|e| format!("\"registration\" {e}"))?;
        let incumbent = value
            .get("incumbent")
            .map(Incumbent::parse)
            .transpose()
            .map_err(|e| format!("\"incumbent\" {e}"))?;
        let authorization = Authorization::parse(value.get("authorization"), path, incumbent.as_ref())?;
        Publication::bounded(incumbent, registration, authorization)
    }

    /// [`Publication::parse`] of the planned output `node` of accepted text
    /// ([`json`](crate::specification::json)), without a tree of it: the
    /// context is written from its span, and the incumbent and authorization
    /// are read through trees of only the members their validation reads.
    /// `None` once a stop was observed.
    pub(crate) fn decode(
        node: Node<'_>,
        path: &str,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Option<Publication>, String> {
        let [registration, incumbent, authorization] = node.fields(["registration", "incumbent", "authorization"]);
        let Some(registration) = Context::decode(registration, MAX_OUTPUT_CONTEXT_BYTES, stopped)
            .map_err(|e| format!("\"registration\" {e}"))?
        else {
            return Ok(None);
        };
        let incumbent = incumbent
            .map(|incumbent| Incumbent::parse(&incumbent.pruned(&Incumbent::SHAPE)))
            .transpose()
            .map_err(|e| format!("\"incumbent\" {e}"))?;
        // The pruned tree ends here: a leaf of it may be nearly as large as
        // the specification, and the typed authorization holds its own copy.
        let authorization = {
            let tree = authorization.map(|authorization| authorization.pruned(&Authorization::SHAPE));
            Authorization::parse(tree.as_ref(), path, incumbent.as_ref())?
        };
        Publication::bounded(incumbent, registration, authorization).map(Some)
    }

    fn bounded(
        incumbent: Option<Incumbent>,
        registration: Context,
        authorization: Authorization,
    ) -> Result<Publication, String> {
        if registration.as_str().len().saturating_add(canonical_len(&authorization.to_json())) > MAX_OUTPUT_CONTEXT_BYTES {
            return Err(format!(
                "\"registration\" and \"authorization\" together exceed {MAX_OUTPUT_CONTEXT_BYTES} bytes"
            ));
        }
        Ok(Publication {
            incumbent,
            registration,
            authorization,
        })
    }

    /// The heap it holds, by the allocation model of `crate::specification`.
    pub(crate) fn heap_bytes(&self) -> u64 {
        self.registration.heap_bytes() + self.authorization.heap_bytes()
    }

    /// The bytes of the canonical texts its item context is made of, its
    /// registration's and its authorization's ([`stage_context`] adds at
    /// most [`FACTS_BYTES`] to them): what [`MAX_OUTPUT_CONTEXT_BYTES`]
    /// bounds. Counted, never written.
    pub(crate) fn context_bytes(&self) -> usize {
        self.registration.as_str().len().saturating_add(canonical_len(&self.authorization.to_json()))
    }
}

/// The most bytes an output's item context ([`stage_context`]) holds beside
/// its registration's and authorization's canonical texts
/// ([`Publication::context_bytes`]): the member names and punctuation, a
/// SHA-256 in hexadecimal, the widest integers the facts can hold and the
/// widest provenance text, 315 bytes, and a margin.
pub(crate) const FACTS_BYTES: usize = 384;

/// The length of the canonical compact text of `value`, the text
/// `Value::to_string` writes, counted as it is serialized: a value whose
/// leaves are refused for their size is never written out, so measuring it
/// holds no text of it.
fn canonical_len(value: &Value) -> usize {
    struct Counted(usize);
    impl std::io::Write for Counted {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counted = Counted(0);
    // Neither the counter nor serializing a `Value` can fail.
    match serde_json::to_writer(&mut counted, value) {
        Ok(()) => counted.0,
        Err(_) => usize::MAX,
    }
}

/// A registration context: a JSON object, opaque to the worker, of at most
/// its limit's bytes as canonical compact text. It is kept as exactly that
/// text, the text `serde_json::Value::to_string` writes for the parsed
/// object (members ordered by key, each key once with its last value, no
/// whitespace), which is what the registration records: never as a tree,
/// whose nodes would take many times its size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context(Box<str>);

impl Context {
    /// The context `value` gives, which must be an object of at most `limit`
    /// bytes of canonical text.
    pub fn parse(value: Option<&Value>, limit: usize) -> Result<Context, String> {
        match value {
            Some(object @ Value::Object(_)) => {
                let text = object.to_string();
                if text.len() > limit {
                    return Err(format!("exceeds {limit} bytes"));
                }
                Ok(Context(text.into_boxed_str()))
            }
            _ => Err("must be an object".to_owned()),
        }
    }

    /// [`Context::parse`] of `node` of accepted text: its canonical text,
    /// written from the span without a tree ([`json::canonical`]). `None`
    /// once a stop was observed.
    pub(crate) fn decode(
        node: Option<Node<'_>>,
        limit: usize,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Option<Context>, String> {
        let Some(object) = node.filter(Node::is_object) else {
            return Err("must be an object".to_owned());
        };
        match json::canonical(object, limit, stopped) {
            Ok(text) => Ok(Some(Context(text))),
            Err(Halt::Exceeds) => Err(format!("exceeds {limit} bytes")),
            Err(Halt::Stopped) => Ok(None),
            Err(Halt::Unallocated) => Err("could not be allocated".to_owned()),
        }
    }

    /// Its canonical compact text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The heap it holds, by the allocation model of `crate::specification`.
    pub(crate) fn heap_bytes(&self) -> u64 {
        crate::specification::allocation(self.0.len() as u64)
    }
}

/// The canonical text of `object` with the member `name` added, whose value
/// is the canonical text `context`: what `Value::to_string` writes for the
/// object holding that context's parsed value, built without parsing it.
fn with_context(object: Value, name: &str, context: &Context) -> String {
    fn member(out: &mut String, first: &mut bool, key: &str, value: &str) {
        if !*first {
            out.push(',');
        }
        *first = false;
        out.push_str(&Value::from(key).to_string());
        out.push(':');
        out.push_str(value);
    }
    let Value::Object(members) = object else {
        return object.to_string();
    };
    let mut out = String::from("{");
    let mut first = true;
    let mut placed = false;
    for (key, value) in &members {
        if !placed && name < key.as_str() {
            member(&mut out, &mut first, name, context.as_str());
            placed = true;
        }
        member(&mut out, &mut first, key, &value.to_string());
    }
    if !placed {
        member(&mut out, &mut first, name, context.as_str());
    }
    out.push('}');
    out
}

/// What became of one planned output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputState {
    /// Published under a free name.
    Published,
    /// Published in place of the authorized incumbent, which was captured.
    Replaced,
    /// Refused, or never staged, with nothing of it public: the destination
    /// is as it was, a captured incumbent included once recovery restores
    /// it. [`OutputResult::reason`] classifies the refusal.
    NotPublished,
    /// A stop was observed at its final boundary, before its publication was
    /// attempted: nothing of it is public, and a captured incumbent is
    /// restored as for `NotPublished`. The stop's outcome, not a failure.
    Stopped,
    /// Its outcome is unknown; its paths stay protected and its data kept.
    Uncertain,
    /// The job ended before it was attempted.
    NotAttempted,
}

impl OutputState {
    pub fn name(self) -> &'static str {
        match self {
            OutputState::Published => "published",
            OutputState::Replaced => "replaced",
            OutputState::NotPublished => "not_published",
            OutputState::Stopped => "stopped",
            OutputState::Uncertain => "uncertain",
            OutputState::NotAttempted => "not_attempted",
        }
    }
}

/// One planned output's result, as its job retains it.
#[derive(Debug)]
pub struct OutputResult {
    pub path: String,
    pub state: OutputState,
    /// The staged output's size and digest; 0 and `None` for an output that
    /// was never staged.
    pub size_bytes: u64,
    pub sha256: Option<[u8; 32]>,
    /// The classification of why it was not published, where an operation
    /// established one, so that a caller tells an admission refusal
    /// (`NotAdmitted`: another unsettled operation holds an incompatible
    /// effect, and nothing was attempted) from an occupied destination
    /// (`Occupied`), an incumbent that no longer holds the recorded bytes
    /// (`Changed`) or another failure without reading `detail`. `None` for a
    /// published or stopped output and for one whose rendering failed.
    pub reason: Option<FsErrorKind>,
    /// Why it was not published, if it was not.
    pub detail: Option<String>,
}

/// A planned output that was not staged, with nothing of it public: its
/// destination was refused by the inexpensive validation ([`eligible`]) or
/// its rendering failed. Its independent outputs go on; it records no
/// durable item, so nothing protects its path or awaits recovery.
#[derive(Debug)]
pub struct Unstaged {
    pub path: String,
    pub reason: Option<FsErrorKind>,
    pub detail: String,
}

impl Unstaged {
    /// An output refused by the filesystem classification `error`.
    pub fn refused(path: &str, error: FsError) -> Unstaged {
        Unstaged {
            path: path.to_owned(),
            reason: Some(error.kind),
            detail: error.to_string(),
        }
    }

    /// An output whose rendering failed.
    pub fn failed(path: &str, detail: String) -> Unstaged {
        Unstaged {
            path: path.to_owned(),
            reason: None,
            detail,
        }
    }
}

/// What a job that executed generated outputs ([`create`]) retains: its
/// operation, every planned output in plan order once staging completed,
/// and whether the registration of what was published committed (`None`
/// when no round was settled from its receipt).
#[derive(Debug)]
pub struct CreateOutcome {
    pub kind: &'static Kind,
    pub operation_id: String,
    pub outputs: Vec<OutputResult>,
    pub registered: Option<bool>,
    /// Why the business registration refused the round, when it did.
    pub refusal: Option<String>,
    /// The operation's phase once the job's own cleanup pass ended; `None`
    /// when the job ended on an error before it.
    pub phase: Option<Phase>,
    /// The error that ended the job once effects could be public, which the
    /// operation's recovery settles: the job's failure unless every output
    /// was published and registered, then an outstanding obligation.
    pub failure: Option<String>,
    /// The call whose known outcome the write owner handed back unrecorded,
    /// with its database settlement (SET-01); its output's state above is
    /// that physical outcome, never a failure of the recording.
    pub unrecorded: Option<crate::durable::resumable::UnrecordedOutcome>,
}

/// The bounded summary a job reply carries for a retained [`CreateOutcome`].
/// One entry per planned output, as for the specification that planned
/// them, under the member its [`Kind`] names, with its state, its staged
/// size and digest (`null` if it was never staged) and, if it was not
/// published, the stable name of its classification (`"reason"`,
/// [`OutputResult::reason`]) beside the bounded human-readable `"detail"`.
///
/// A summary is encoded straight into the reply's bounded frame storage
/// ([`SummaryView`]); a whole tree of up to the affected-path limit of
/// outputs is never built. This tree form is the reference the encoding is
/// tested against.
#[cfg(test)]
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<CreateOutcome>()?;
    let mut summary = summary_members(outcome);
    summary[outcome.kind.outputs] = outcome.outputs.iter().map(output_summary).collect();
    Some(summary)
}

/// The summary of a retained [`CreateOutcome`] as [`summary`] describes it,
/// encoded member by member: only the bounded members and one output's
/// bounded object exist at a time, and an encoding that outgrows its
/// storage stops at that output.
pub fn summary_view(retained: &Retained) -> Option<SummaryView<'_>> {
    let outcome = retained.0.downcast_ref::<CreateOutcome>()?;
    Some(SummaryView {
        members: summary_members(outcome),
        outcome,
    })
}

pub struct SummaryView<'a> {
    /// Every member but the outputs: bounded.
    members: Value,
    outcome: &'a CreateOutcome,
}

impl serde::Serialize for SummaryView<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Value::Object(members) = &self.members else {
            return Err(serde::ser::Error::custom("a summary's members are an object"));
        };
        crate::protocol::encode::WithMember {
            members,
            name: self.outcome.kind.outputs,
            value: &Outputs(&self.outcome.outputs),
        }
        .serialize(serializer)
    }
}

struct Outputs<'a>(&'a [OutputResult]);

impl serde::Serialize for Outputs<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut sequence = serializer.serialize_seq(Some(self.0.len()))?;
        for output in self.0 {
            sequence.serialize_element(&output_summary(output))?;
        }
        sequence.end()
    }
}

fn summary_members(outcome: &CreateOutcome) -> Value {
    let mut summary = json!({
        "operation": outcome.kind.operation,
        "operation_id": outcome.operation_id,
        "phase": outcome.phase.map(|phase| phase.as_str()),
        "registered": outcome.registered,
    });
    if let Some(unrecorded) = &outcome.unrecorded {
        summary["unrecorded"] = unrecorded.summary();
    }
    summary
}

fn output_summary(output: &OutputResult) -> Value {
    json!({
        "path": output.path,
        "state": output.state.name(),
        "size_bytes": output.size_bytes,
        "sha256": output.sha256.as_ref().map(|digest| hex(digest)),
        "reason": output.reason.map(FsErrorKind::name),
        "detail": output.detail.as_deref().map(|detail| bounded(detail, 256)),
    })
}

fn bounded(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether the requested work completed: every planned output public and
/// registered. Selected sources are only read, so no source effect is
/// required.
pub fn completed(outcome: &CreateOutcome) -> bool {
    !outcome.outputs.is_empty()
        && outcome.registered == Some(true)
        && outcome
            .outputs
            .iter()
            .all(|output| matches!(output.state, OutputState::Published | OutputState::Replaced))
}

/// Why incomplete work failed, if it did: an output refused, uncertain or,
/// without a stop, never attempted, or a registration round that did not
/// commit. A stop leaves the outputs it reached before their publication
/// unapplied, which is its outcome, not a failure; it never withholds the
/// registration of what is already public.
pub fn incomplete(outcome: &CreateOutcome, stopped: bool) -> Option<String> {
    let failure = outcome.outputs.iter().find(|output| match output.state {
        OutputState::Published | OutputState::Replaced | OutputState::Stopped => false,
        OutputState::NotAttempted => !stopped,
        OutputState::NotPublished | OutputState::Uncertain => true,
    });
    match (failure, outcome.registered) {
        (Some(output), _) => Some(format!(
            "{} {:?} was not published ({}){}",
            outcome.kind.output,
            output.path,
            output.state.name(),
            output
                .detail
                .as_deref()
                .map(|detail| format!(": {detail}"))
                .unwrap_or_default()
        )),
        (None, Some(false)) => Some(match &outcome.refusal {
            Some(refusal) => format!("the registration of the published {} was refused: {refusal}", outcome.kind.outputs),
            None => format!("the registration of the published {} did not commit", outcome.kind.outputs),
        }),
        _ => None,
    }
}

/// One staged output and what its publication needs: its destination
/// beneath the operation's root, the completed stage of exactly its bytes,
/// their SHA-256, computed as they were written, and how its destination is
/// to be published to ([`eligible`]).
///
/// `workspace` is a workspace of the operation's area that holds this
/// output's stage and nothing of another output's: the replacement of an
/// incumbent takes it as its candidate, and a publication to a free
/// destination removes it once the publication ended. `None` is a stage kept
/// directly in the operation directory beside the stages of other outputs:
/// its publication links it from there, and a stage that was definitely not
/// published, or never attempted, is discarded on its own, so the directory
/// retires once its outputs are settled. An incumbent's replacement requires
/// a workspace.
pub struct Output<'d> {
    pub path: String,
    pub stage: Stage,
    pub sha256: [u8; 32],
    pub destination: Destination,
    pub workspace: Option<Workspace<'d>>,
}

/// Executes a batch of generated outputs of `kind` as one durable native
/// operation beneath `scope`, recording `registration` as the operation's
/// registration context and, for each planned output, the registration
/// context and business authorization of its `publications` entry.
///
/// 1. The job takes the ownership of the new operation, which it keeps until
///    this returns, and only then is the operation recorded and its private
///    directory created and bound to it (`durable::prepare`) before anything
///    is staged, so recovery never takes the live preparation for an
///    interrupted one, and an interruption from here on leaves staging that
///    recovery removes.
/// 2. `stage` runs the batch's inexpensive validation ([`eligible`]) and
///    stages every planned output, in plan order, in that directory,
///    changing nothing public and protecting none of the destinations. It
///    returns one entry per planned output: the staged output, or why it was
///    not staged ([`Unstaged`]), a refused destination or a failed rendering
///    (its own source unreadable included) being that output's alone, with
///    private data it could not remove left as accounted residue of the
///    operation directory. It returns `None` once a stop was observed, and
///    on a stop or a failure of the whole batch leaves nothing of the batch
///    in the directory that it could remove, an output's own workspace being
///    removed as it is dropped. An output whose stage cannot be inspected
///    for its registration is not staged either, its stage discarded.
/// 3. Unless no output was staged, the intent is recorded
///    (`Prepared::begin`) for the staged outputs, which protects none of
///    their destinations, and every staged output published or replaced
///    through the durable operation, in plan order, each output admitted
///    against the other operations' unsettled effects immediately before it
///    is issued and its outcome recorded before the next is attempted. The
///    same admission transaction checks the output's business authorization
///    against the current catalogue ([`Authorization::check`]). An output
///    whose admission is refused is not published, with a precise reason
///    (`not_admitted`) and nothing attempted. A free destination is published to
///    without replacing anything, its missing directories created only once
///    it is admitted (`Executing::publish_unless_stopped`). An incumbent is
///    replaced only if, read once where the capture finds it after the
///    admission, it holds the recorded bytes ([`replacement_authority`]);
///    otherwise nothing is captured, the incumbent stays, and the output's
///    items settle as not applied, protecting nothing. An output that is
///    refused or uncertain, or was not staged, leaves the batch going on
///    with the next output: its paths and private data stay as its own
///    outcome requires, and every later output is admitted on its own. A
///    stop observed between outputs, or at the final stop boundary of a
///    capture or publication, leaves that output and the rest unapplied. The
///    private stage of an output that was definitely not published, or never
///    attempted, is discarded; an uncertain publication's is kept for
///    recovery. The batch halts only where going on is unsafe: an outcome or
///    admission that could not be recorded (the record would no longer
///    reflect what may have been issued, so recovery must reconcile it), or
///    a refusal of the durable layer itself, an operation no longer in its
///    state or a stage that is not where its record says.
/// 4. What was published is registered in one round by the native
///    registration transaction (`recovery::job::register`,
///    `Store::register_generated`): its catalogue rows, its receipt and its
///    settlement commit together. A stop does not withhold it; a refusal
///    leaves the round unconfirmed in `attention`, and a database failure
///    leaves it `registering` for recovery, never refused.
/// 5. The operation's own recovery pass then completes its ordinary
///    cleanup: an incumbent whose replacement was not published is restored,
///    a replaced incumbent is disposed of once its replacement's
///    registration committed, and emptied private directories are removed.
///    What it cannot settle stays for recovery.
///
/// Before the intent is recorded, a stop or a failure of the whole batch
/// removes the staging and settles the preparation as abandoned, or leaves
/// it to recovery if that removal fails; so does a batch none of whose
/// outputs was staged, whose outcome reports each output's reason. Selected
/// sources are never written, moved, captured or removed. The outcome is
/// returned once staging completed, whatever the job settles as, an error
/// after the intent was recorded included ([`CreateOutcome::failure`]).
pub fn create<'a, F>(
    store: &mut Store,
    scope: &'a durable::Scope,
    kind: &'static Kind,
    registration: &Context,
    publications: &[&Publication],
    execution: &Execution,
    stage: F,
) -> Result<CreateOutcome, String>
where
    F: for<'d> FnOnce(
        &'d OperationDir<'a>,
    ) -> Result<Option<Vec<Result<Output<'d>, Unstaged>>>, String>,
{
    let mut decide = || {
        if execution.stop_requested() {
            Flow::Stop
        } else {
            Flow::Continue
        }
    };
    let id = store
        .write(|w| w.random_operation_id())
        .map_err(|e| e.to_string())?;
    // A fresh identifier is owned by nobody; a refusal means only that the
    // session is retiring.
    let owned = execution
        .own(store.generation(), id.as_str())
        .map_err(|refused| format!("the operation could not be owned: {refused:?}"))?;
    let spec = OperationSpec {
        id: id.clone(),
        label: kind.label.to_owned(),
        registration_context: Some(registration.as_str().to_owned()),
    };
    let (prepared, dir) = durable::prepare(store, scope, spec, WORKSPACE_BYTES, &owned)
        .map_err(|e| e.to_string())?;

    // Until the intent is recorded, nothing public has changed, so a stop
    // or a failure of the whole batch removes the private work and abandons.
    // A batch that does not match its plan is discarded unpublished.
    let staged = match stage(&dir).and_then(|staged| match staged {
        Some(staged) if staged.len() != publications.len() => {
            let found = staged.len();
            discard_unpublished(&dir, staged.into_iter().flatten());
            Err(format!(
                "{found} {} were staged for {} planned",
                kind.outputs,
                publications.len()
            ))
        }
        staged => Ok(staged),
    }) {
        Ok(Some(staged)) => staged,
        ended => {
            // Its workspaces were dropped, and so removed, as it returned.
            let ended = ended.map(|_| ());
            let abandoned = prepared.abandon(dir).map_err(|e| e.to_string());
            return match (ended, abandoned) {
                (Err(e), Ok(())) => Err(e),
                (Err(e), Err(cleanup)) => Err(format!(
                    "{e}; its private staging is left to recovery: {cleanup}"
                )),
                (Ok(_), Ok(())) => Ok(CreateOutcome {
                    kind,
                    operation_id: id.as_str().to_owned(),
                    outputs: Vec::new(),
                    registered: None,
                    refusal: None,
                    phase: Some(Phase::Settled),
                    failure: None,
                    unrecorded: None,
                }),
                (Ok(_), Err(cleanup)) => Err(format!(
                    "stopped; its private staging is left to recovery: {cleanup}"
                )),
            };
        }
    };

    // An output's registration facts are read from its stage now; one whose
    // stage cannot be inspected is that output's failure alone.
    let mut outputs = Vec::with_capacity(staged.len());
    let mut planned = Vec::with_capacity(staged.len());
    let mut items = Vec::new();
    for (output, publication) in staged.into_iter().zip(publications) {
        let output = output.and_then(|output| {
            let owner = output.workspace.as_ref().unwrap_or(dir.workspace());
            match item_context(kind, owner, &output, publication) {
                Ok(context) => Ok((output, context)),
                Err(error) => {
                    let unstaged = Unstaged::failed(&output.path, error);
                    discard_unpublished(&dir, [output]);
                    Err(unstaged)
                }
            }
        });
        match output {
            Ok((output, context)) => {
                match output.destination {
                    Destination::Free => {
                        items.push(item(Effect::Publish, &output.path, Some(context)));
                    }
                    Destination::Incumbent(_) => {
                        items.push(item(Effect::Capture, &output.path, Some(SUPERSEDED.to_owned())));
                        items.push(item(Effect::Replace, &output.path, Some(context)));
                    }
                }
                outputs.push(OutputResult {
                    path: output.path.clone(),
                    state: OutputState::NotAttempted,
                    size_bytes: output.stage.len(),
                    sha256: Some(output.sha256),
                    reason: None,
                    detail: None,
                });
                planned.push(Some((output, *publication)));
            }
            Err(unstaged) => {
                outputs.push(OutputResult {
                    path: unstaged.path,
                    state: OutputState::NotPublished,
                    size_bytes: 0,
                    sha256: None,
                    reason: unstaged.reason,
                    detail: Some(unstaged.detail),
                });
                planned.push(None);
            }
        }
    }
    if items.is_empty() {
        // Nothing was staged, so nothing is to be published or recorded: the
        // preparation ends as one that never began.
        drop(planned);
        let abandoned = prepared.abandon(dir).map_err(|e| e.to_string());
        return Ok(CreateOutcome {
            kind,
            operation_id: id.as_str().to_owned(),
            outputs,
            registered: None,
            refusal: None,
            phase: abandoned.is_ok().then_some(Phase::Settled),
            failure: abandoned
                .err()
                .map(|cleanup| format!("its private staging is left to recovery: {cleanup}")),
            unrecorded: None,
        });
    }
    let mut executing = prepared.begin(items).map_err(|e| e.to_string())?;
    let mut outcome = CreateOutcome {
        kind,
        operation_id: id.as_str().to_owned(),
        outputs,
        registered: None,
        refusal: None,
        phase: None,
        failure: None,
        unrecorded: None,
    };
    // From here effects may be public, so an error ends the job with what it
    // established retained beside it; the operation's recovery settles the
    // rest from its records, so nothing further is attempted here.
    let ended: Result<(), String> = 'applied: {
        let mut pending = planned.into_iter();
        let mut halted = None;
        let stopped = || execution.stop_requested();
        for result in &mut outcome.outputs {
            if execution.stop_requested() {
                break;
            }
            let Some(output) = pending.next() else {
                break;
            };
            // Not staged: it already has its outcome, and nothing of it runs.
            let Some((output, publication)) = output else {
                continue;
            };
            let (project_id, path) = (scope.project_id(), output.path.clone());
            let authorized = |w: &Write<'_>| match project_id {
                Some(project_id) => publication.authorization.check(w, project_id, &path),
                None => Ok(Err("its operation's scope names no project".to_owned())),
            };
            match execute(&mut executing, &dir, output, result, &authorized, &mut decide, &stopped) {
                Ok(Ok(())) => {}
                // The output keeps the state its filesystem call established:
                // a persistence failure is no evidence about the filesystem.
                // The durable operation is halted with the call's items still
                // planned, so they stay protected and recovery reconciles them.
                Ok(Err(error)) => {
                    halted = Some(format!(
                        "an outcome could not be recorded, so the operation is left to recovery: {error}"
                    ));
                    break;
                }
                Err(refused) => {
                    halted = Some(refused);
                    break;
                }
            }
        }
        // Never attempted, so definitely unpublished; their items record no
        // stage, so neither settlement nor recovery needs them.
        discard_unpublished(&dir, pending.flatten().map(|(output, _)| output));
        if let Some(error) = halted {
            break 'applied Err(error);
        }
        let finished = match executing.finish() {
            Ok(finished) => finished,
            Err(error) => break 'applied Err(error.to_string()),
        };
        if let Some(request) = &finished.registration {
            match register(store, execution, &owned, request, finished.after_registration) {
                Ok(Settled {
                    round: RoundSettlement::Committed { unsettled, .. },
                    ..
                }) => {
                    outcome.registered = Some(true);
                    if let Some(error) = unsettled {
                        break 'applied Err(format!(
                            "the registration committed, but its operation could not move on: {error}"
                        ));
                    }
                }
                Ok(Settled {
                    round: RoundSettlement::Uncommitted,
                    refusal,
                    ..
                }) => {
                    outcome.registered = Some(false);
                    outcome.refusal = refusal;
                }
                // The round stays `registering`, its outcome for a later
                // attempt to establish: never a refusal.
                Err(error) => break 'applied Err(format!(
                    "the registration of the published {} could not be attempted: {error}",
                    kind.outputs
                )),
            }
        }
        drop(dir);
        // The operation's own cleanup acts under the ownership it was
        // prepared under, so no other actor can begin on it in between.
        let reports =
            match crate::recovery::recover_operation(store, scope, 0, &disposition, &mut decide, &owned) {
                Ok(reports) => reports,
                Err(error) => break 'applied Err(error.to_string()),
            };
        // A stop ends the pass before it reports, so the record states the phase.
        outcome.phase = match reports.iter().find(|report| report.operation_id == id) {
            Some(report) => Some(report.phase),
            None => match store.operation(&id) {
                Ok(record) => Some(record.map_or(finished.phase, |record| record.phase)),
                Err(error) => break 'applied Err(error.to_string()),
            },
        };
        Ok(())
    };
    outcome.failure = ended.err();
    Ok(outcome)
}

/// The disposition of a generated output an operation of [`create`]
/// captured, shared by the operation's own cleanup pass and by the
/// composition's recovery after a restart or a registration retry: disposed
/// of as a file. The authority is persisted, never a label: the capture's
/// recorded registration context ([`SUPERSEDED`]), which the operation
/// records only for an incumbent the application authorized it to replace,
/// and the committed receipt of the round that registered the replacement.
/// The recovery pass consults it only for an applied capture that is a
/// member of a committed round, which a capture is only when its replacement
/// was applied: never for an uncertain or unregistered capture.
pub fn disposition(_: &OperationRecord, item: &ItemRecord) -> Option<DisposalMode> {
    (item.effect == Effect::Capture && item.registration_context.as_deref() == Some(SUPERSEDED))
        .then_some(DisposalMode::File)
}

/// The batch's inexpensive validation of its destinations before any
/// rendering, which reads no content and authorizes no later replacement.
/// Each destination, with the incumbent the application authorized replacing
/// there, if any, is validated as [`eligibility`] decides; a refused
/// destination is that output's alone ([`Unstaged`]), so it is not rendered
/// and the other outputs go on. Sources are not opened here: a source that is
/// missing, linked or unreadable fails only the outputs whose rendering reads
/// it, through the renderer's own no-follow open, so it never refuses an
/// independent output. The application established which destinations are
/// planned, their catalogue authorization and their distinctness when it
/// built the specification, whose structure, scope and containment were
/// validated before this. `None` once a stop was observed.
pub fn eligible<'p>(
    root: &ContainedRoot,
    kind: &Kind,
    destinations: impl IntoIterator<Item = (&'p str, Option<&'p Incumbent>)>,
    execution: &Execution,
) -> Result<Option<Vec<Result<Destination, Unstaged>>>, String> {
    let mut eligible = Vec::new();
    for (path, incumbent) in destinations {
        if execution.stop_requested() {
            return Ok(None);
        }
        eligible.push(eligibility(root, path, incumbent).map_err(|error| {
            Unstaged::refused(
                path,
                FsError::new(error.kind, format!("{} {path:?}: {error}", kind.output)),
            )
        }));
    }
    Ok(Some(eligible))
}

fn item(effect: Effect, path: &str, registration_context: Option<String>) -> durable::ItemSpec {
    durable::ItemSpec {
        effect,
        path: path.to_owned(),
        source_path: None,
        registration_context,
    }
}

/// The registration context of a planned output's publication item: the
/// output's own context (`plan`), its business authorization in canonical
/// form (`authorization`, which its admission checked and the registration
/// transaction relies on) and the facts of its stage, held by `owner`, which
/// publication keeps, since the published name is a link to the stage itself
/// or the stage renamed: its bytes, size, modification time and, where the
/// same metadata reports a birth time, the output provenance the catalogue
/// records (`v1:<dev>:<ino>:<birth ns>`); without one it is `null`.
fn item_context(
    kind: &Kind,
    owner: &Workspace<'_>,
    output: &Output<'_>,
    publication: &Publication,
) -> Result<String, String> {
    stage_context(kind, owner, &output.path, &output.stage, &output.sha256, publication)
}

/// [`item_context`] of the output planned at `path`, staged as `stage` of
/// `owner` with the SHA-256 `sha256`.
pub(crate) fn stage_context(
    kind: &Kind,
    owner: &Workspace<'_>,
    path: &str,
    stage: &Stage,
    sha256: &[u8; 32],
    publication: &Publication,
) -> Result<String, String> {
    use std::os::unix::fs::MetadataExt as _;
    let file = owner
        .open_stage(stage)
        .map_err(|e| e.to_string())?
        .into_std();
    let metadata = file
        .metadata()
        .map_err(|e| format!("inspect the staged {} {path:?}: {e}", kind.output))?;
    let provenance = metadata
        .created()
        .ok()
        .and_then(|created| created.duration_since(std::time::UNIX_EPOCH).ok())
        .filter(|birth| !birth.is_zero() && metadata.ino() > 0)
        .map(|birth| format!("v1:{}:{}:{}", metadata.dev(), metadata.ino(), birth.as_nanos()));
    let facts = json!({
        "authorization": publication.authorization.to_json(),
        "sha256": hex(sha256),
        "size_bytes": stage.len(),
        "modified": { "seconds": metadata.mtime(), "nanoseconds": metadata.mtime_nsec() },
        "provenance": provenance,
    });
    Ok(with_context(facts, "plan", &publication.registration))
}

/// Discards outputs that were definitely not published: a stage of the
/// operation directory through the directory's own handle, while an output's
/// own workspace is removed as it is dropped. A stage that cannot be removed
/// stays for the operation's cleanup pass, which reports it.
fn discard_unpublished<'d>(dir: &OperationDir<'_>, outputs: impl IntoIterator<Item = Output<'d>>) {
    for output in outputs {
        if output.workspace.is_none() {
            let _ = dir.workspace().discard(output.stage);
        }
    }
}

/// Settles a job of [`create`] once its database connection `store` is
/// closed: a connection that does not close is the job's failure unless an
/// earlier one ended it, then `result`, the job's outcome or the error that
/// ended it before its staging completed, is settled from what it
/// established ([`completed`], [`incomplete`], `Execution::settle_processing`).
/// Once every output was published and registered the job succeeds whatever
/// failed later; otherwise it fails on an error, a refused or uncertain
/// output or an uncommitted registration, and a stop settles it as
/// cancelled. The outcome is retained however the job settles.
pub fn settle(
    execution: &Execution,
    store: Store,
    result: Result<CreateOutcome, String>,
) -> Result<(), String> {
    let closed = store
        .close()
        .map_err(|e| format!("the native database connection did not close: {e}"));
    let mut outcome = result?;
    if let Err(error) = closed {
        outcome.failure.get_or_insert(error);
    }
    let stopped = execution.stop_requested();
    let settled = execution.settle_processing(
        &format!("{} {}", outcome.kind.operation, outcome.operation_id),
        completed(&outcome),
        outcome.failure.as_deref(),
        || incomplete(&outcome, stopped),
    );
    execution.retain(Arc::new(outcome));
    settled
}

/// Publishes or replaces one staged output through the durable operation
/// and notes its result, with the classification of a refusal. The outer
/// error is a refusal of the durable layer, with nothing attempted; the
/// inner one a recorded outcome that could not be persisted, which halts the
/// operation. `stopped` ends the read of an incumbent being verified.
fn execute<'a>(
    executing: &mut Executing<'_, '_>,
    dir: &'a OperationDir<'_>,
    output: Output<'a>,
    result: &mut OutputResult,
    authorized: Precondition<'_>,
    decide: &mut dyn FnMut() -> Flow,
    stopped: &dyn Fn() -> bool,
) -> Result<Result<(), String>, String> {
    let Output {
        path,
        stage,
        destination,
        workspace,
        ..
    } = output;
    let (state, recorded) = match (destination, workspace) {
        (Destination::Free, workspace) => {
            let owner = workspace.as_ref().unwrap_or(dir.workspace());
            let executed = executing
                .publish_if(dir, owner, stage, Some(authorized), || decide())
                .map_err(|e| e.to_string())?;
            let (state, error, unpublished) = match executed.outcome {
                Ok(Linked::Published(_)) => (OutputState::Published, None, None),
                Ok(Linked::Stopped(stage)) => (OutputState::Stopped, None, Some(stage)),
                Err(Unpublished { error, stage: None }) => {
                    (OutputState::Uncertain, Some(error), None)
                }
                Err(Unpublished {
                    error,
                    stage: Some(stage),
                }) => (OutputState::NotPublished, Some(error), Some(stage)),
            };
            // The published name is a link to the stage, so removing the
            // output's own workspace leaves it public. An uncertain
            // publication kept its stage, which its record locates for
            // recovery and which neither removal touches. A stage that was
            // definitely not published is needed by nothing: a stage of the
            // operation directory is discarded alone, beside the directory's
            // other stages. A removal failure leaves it to the cleanup pass,
            // which reports it.
            match workspace {
                Some(workspace) => {
                    drop(unpublished);
                    let _ = workspace.remove();
                }
                None => {
                    if let Some(stage) = unpublished {
                        let _ = dir.workspace().discard(stage);
                    }
                }
            }
            result.reason = error.as_ref().map(|error| error.kind);
            result.detail = error.map(|error| error.to_string());
            (state, executed.recorded)
        }
        (Destination::Incumbent(incumbent), Some(candidate)) => {
            let check = replacement_authority(&incumbent, stopped);
            let executed = executing
                .replace_if(
                    dir,
                    candidate,
                    stage,
                    Authority::IncumbentRequired(&check),
                    Some(authorized),
                    &mut *decide,
                )
                .map_err(|refused| refused.error.to_string())?;
            let (state, error) = match &executed.outcome {
                Replacement::Published { incumbent, .. } => (
                    if incumbent.is_some() {
                        OutputState::Replaced
                    } else {
                        OutputState::Published
                    },
                    None,
                ),
                Replacement::Unchanged { error: None, .. } => (OutputState::Stopped, None),
                Replacement::CapturedUnpublished { error: None, .. } => {
                    result.detail = Some("stopped after the incumbent was captured".to_owned());
                    (OutputState::Stopped, None)
                }
                Replacement::Unchanged {
                    error: Some(error), ..
                }
                | Replacement::CapturedUnpublished {
                    error: Some(error), ..
                } => (OutputState::NotPublished, Some(error)),
                Replacement::Uncertain { error, .. } => (OutputState::Uncertain, Some(error)),
            };
            if let Some(error) = error {
                result.reason = Some(error.kind);
                result.detail = Some(error.to_string());
            }
            (state, executed.recorded)
        }
        (Destination::Incumbent(_), None) => {
            return Err(format!(
                "the replacement of {path:?} has no candidate workspace"
            ));
        }
    };
    result.state = state;
    Ok(recorded.map_err(|e| e.to_string()))
}


#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(outputs: usize) -> Retained {
        Retained(Arc::new(CreateOutcome {
            kind: &crate::archive::CREATE,
            operation_id: "op".into(),
            outputs: (0..outputs)
                .map(|index| OutputResult {
                    path: format!("outputs/{index:05}.zip"),
                    state: if index % 2 == 0 { OutputState::Published } else { OutputState::NotPublished },
                    size_bytes: index as u64,
                    sha256: (index % 2 == 0).then_some([7; 32]),
                    reason: (index % 2 == 1).then_some(FsErrorKind::Occupied),
                    detail: (index % 2 == 1).then(|| "\u{e9}".repeat(300)),
                })
                .collect(),
            registered: Some(true),
            refusal: None,
            phase: Some(Phase::Settled),
            failure: None,
            unrecorded: None,
        }))
    }

    /// The streamed summary is byte for byte the summary tree, and one that
    /// cannot fit a frame stops encoding at the frame instead of being built
    /// whole: 60,000 outputs, the production affected-path limit.
    #[test]
    fn a_summary_is_encoded_as_its_tree_and_never_built_whole() {
        for outputs in [0, 1, 2, 17] {
            let retained = outcome(outputs);
            assert_eq!(
                serde_json::to_vec(&summary_view(&retained).unwrap()).unwrap(),
                serde_json::to_vec(&summary(&retained).unwrap()).unwrap(),
                "{outputs} outputs"
            );
        }
        let retained = outcome(60_000);
        let mut backing = crate::protocol::encode::Backing::default();
        let started = std::time::Instant::now();
        crate::protocol::encode::frame(&mut backing, &summary_view(&retained).unwrap(), Some(3));
        let bytes = backing.bytes();
        let reply: Value = serde_json::from_slice(&bytes[crate::protocol::HEADER_BYTES..]).unwrap();
        assert_eq!(reply["code"], "message_too_large");
        assert_eq!(reply["id"], 3);
        assert!(backing.capacity() <= crate::protocol::encode::FRAME_BYTES);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    use crate::filesystem::replacement::{Replacement, replace};
    use crate::filesystem::workspace::WorkspaceArea;
    use crate::filesystem::workspace::tests::Scratch;
    use std::cell::Cell;

    /// The replacement check reads the incumbent once, where the capture
    /// finds it, and only there: the recorded bytes are replaced, other
    /// bytes are kept with nothing captured (`Changed`), and a stop during
    /// the read settles as the stop, with nothing captured.
    #[test]
    fn the_incumbent_is_read_once_where_it_is_captured() {
        let scratch = Scratch::new();
        let area = |name: &str, prefix: &'static str| {
            let path = scratch.subdir(name);
            let dir = cap_std::fs::Dir::open_ambient_dir(&path, cap_std::ambient_authority()).unwrap();
            WorkspaceArea::new(dir, path, prefix, u64::MAX)
        };
        let (work, retention) = (area("work", "test-candidate"), area("retention", "test-retain"));
        let out = ContainedRoot::open_ambient(&scratch.subdir("out")).unwrap();
        let recorded = vec![7u8; 3 * CHUNK_BYTES + 5];
        let incumbent = Incumbent {
            sha256: Sha256::digest(&recorded).into(),
        };
        let candidate = || {
            let workspace = work.create().unwrap();
            let mut writer = workspace.create_stage("s", u64::MAX).unwrap();
            writer.write(b"replacement").unwrap();
            let stage = writer.finish().unwrap();
            (workspace, stage)
        };
        let path = scratch.path.join("out/a.bin");
        let go = || Flow::Continue;

        let reads = Cell::new(0);
        let never = || false;
        let check = replacement_authority(&incumbent, &never);
        let counted = |occupant: &Occupant<'_>| {
            reads.set(reads.get() + 1);
            check(occupant)
        };
        std::fs::write(&path, &recorded).unwrap();
        let (workspace, stage) = candidate();
        let replaced = replace(workspace, stage, &out, "a.bin", Authority::IncumbentRequired(&counted), &retention, go);
        assert!(matches!(replaced, Replacement::Published { incumbent: Some(_), .. }));
        assert_eq!(reads.get(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
        drop(replaced);

        std::fs::write(&path, b"other bytes").unwrap();
        let (workspace, stage) = candidate();
        let replaced = replace(workspace, stage, &out, "a.bin", Authority::IncumbentRequired(&check), &retention, go);
        let Replacement::Unchanged { error: Some(error), .. } = replaced else {
            panic!("other bytes were not refused before the capture")
        };
        assert_eq!(error.kind, FsErrorKind::Changed);
        assert_eq!(std::fs::read(&path).unwrap(), b"other bytes");

        std::fs::write(&path, &recorded).unwrap();
        let chunks = Cell::new(0);
        let stop_after_first = || {
            chunks.set(chunks.get() + 1);
            chunks.get() > 1
        };
        let stopping = replacement_authority(&incumbent, &stop_after_first);
        let (workspace, stage) = candidate();
        let replaced = replace(
            workspace,
            stage,
            &out,
            "a.bin",
            Authority::IncumbentRequired(&stopping),
            &retention,
            || if chunks.get() > 1 { Flow::Stop } else { Flow::Continue },
        );
        assert!(matches!(replaced, Replacement::Unchanged { error: None, .. }));
        assert_eq!(chunks.get(), 2, "the read ended at the stop");
        assert_eq!(std::fs::read(&path).unwrap(), recorded);
    }
}
