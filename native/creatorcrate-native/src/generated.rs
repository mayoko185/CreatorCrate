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
//! The durable execution of a batch of generated outputs is shared here too,
//! as continuation steps on the engine: from an owned staging result to the
//! operation's registration-ready boundary ([`resumable`]), the registration
//! of its round through the session's write owner ([`registration`]), its
//! cleanup ([`cleanup`]) and its complete result ([`result`]). What is staged,
//! and how, stays with the caller. An output's own failure, at validation,
//! while it is rendered (its own source missing, linked or unreadable
//! included) or at its admission or publication, is that output's outcome: the
//! outputs independent of it go on.

pub mod authorization;
pub mod cleanup;
pub mod registration;
pub mod result;
pub mod resumable;

pub use authorization::Authorization;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::filesystem::movement::DisposalMode;
use crate::filesystem::replacement::Occupant;
use crate::filesystem::workspace::{
    self, CHUNK_BYTES, ContainedRoot, Flow, FsError, FsErrorKind, Stage, Workspace,
};
use crate::jobs::Execution;
use crate::persistence::records::{Effect, ItemRecord, OperationRecord, Phase};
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
#[derive(Debug, PartialEq, Eq)]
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
        crate::persistence::conversions::LABEL => Some(&crate::convert::CONVERT),
        crate::persistence::conversions::PROMPTS => Some(&crate::convert::prompts::PROMPTS),
        crate::persistence::conversions::REMOVING => Some(&crate::watermark::production::REMOVING),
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
    /// The authorization of the output planned at `path`: a `"registration"`
    /// object, optionally
    /// `"incumbent": { "sha256" }` ([`Incumbent::parse`]) and the required
    /// `"authorization"` ([`Authorization::parse`]); the registration and
    /// authorization together within [`MAX_OUTPUT_CONTEXT_BYTES`], so the
    /// item's context fits its column with the published facts.
    #[cfg(test)]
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
    /// There was nothing to change in the file at its path, which is as it was
    /// and is recorded nowhere. [`OutputResult::detail`] says why.
    Unchanged,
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
            OutputState::Unchanged => "unchanged",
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

/// What an execution of generated outputs that ended before its registration
/// established ([`result::Interrupted`]): its operation, every planned output in plan order once staging completed,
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

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Why the work on `outputs` of `kind` failed, if it did: an output refused,
/// uncertain or, without a stop, never attempted, or a registration round that
/// did not commit (`registered`, if one was requested) or was refused for
/// `refusal`. A stop leaves the outputs it reached before their publication
/// unapplied, which is its outcome, not a failure; it never withholds the
/// registration of what is already public.
pub(crate) fn unfinished(
    kind: &Kind,
    outputs: &[OutputResult],
    registered: Option<bool>,
    refusal: Option<&str>,
    stopped: bool,
) -> Option<String> {
    let failure = outputs.iter().find(|output| match output.state {
        OutputState::Published | OutputState::Replaced | OutputState::Unchanged | OutputState::Stopped => false,
        OutputState::NotAttempted => !stopped,
        OutputState::NotPublished | OutputState::Uncertain => true,
    });
    match (failure, registered) {
        (Some(output), _) => Some(format!(
            "{} {:?} was not published ({}){}",
            kind.output,
            output.path,
            output.state.name(),
            output
                .detail
                .as_deref()
                .or(output.reason.map(|reason| reason.name()))
                .map(|detail| format!(": {detail}"))
                .unwrap_or_default()
        )),
        (None, Some(false)) => Some(match refusal {
            Some(refusal) => format!("the registration of the published {} was refused: {refusal}", kind.outputs),
            None => format!("the registration of the published {} did not commit", kind.outputs),
        }),
        _ => None,
    }
}

/// The disposition of a generated output, or of a source, that an operation
/// captured, shared by the operation's own cleanup and by the
/// composition's recovery after a restart or a registration retry: disposed
/// of as a file. The authority is persisted, never a label: the capture's
/// recorded registration context ([`SUPERSEDED`]), which the operation
/// records only for an incumbent the application authorized it to replace and
/// for a source it was asked to delete, and the committed receipt of the round
/// that registered the replacement or the deletion. The recovery pass consults
/// it only for an applied capture that is a member of a committed round, which
/// the capture of an incumbent is only when its replacement was applied: never
/// for an uncertain or unregistered capture.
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

/// The registration context of the publication item of the output planned at
/// `path`, staged as `stage` of `owner` with the SHA-256 `sha256`: the
/// output's own context (`plan`), its business authorization in canonical
/// form (`authorization`, which its admission checked and the registration
/// transaction relies on) and the facts of its stage, which
/// publication keeps, since the published name is a link to the stage itself
/// or the stage renamed: its bytes, size, modification time and, where the
/// storage tells it, the output provenance the catalogue records
/// ([`provenance`]); without one it is `null`.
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
    let provenance = provenance(&file, &metadata);
    let facts = json!({
        "authorization": publication.authorization.to_json(),
        "sha256": hex(sha256),
        "size_bytes": stage.len(),
        "modified": { "seconds": metadata.mtime(), "nanoseconds": metadata.mtime_nsec() },
        "provenance": provenance,
    });
    Ok(with_context(facts, "plan", &publication.registration))
}

/// The output provenance the catalogue records of the open `file`, whose
/// metadata is `metadata`: `v1:<dev>:<ino>:<birth ns>`, or `None` where the
/// storage does not tell all three.
pub(crate) fn provenance(file: &std::fs::File, metadata: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt as _;
    crate::filesystem::birth::birth_ns(file)
        .filter(|birth| *birth > 0 && metadata.ino() > 0)
        .map(|birth| format!("v1:{}:{}:{birth}", metadata.dev(), metadata.ino()))
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::filesystem::publish::Publication as Linked;
    use crate::filesystem::replacement::{Authority, Replacement, replace};
    use crate::filesystem::workspace::WorkspaceArea;
    use crate::filesystem::workspace::tests::Scratch;
    use std::cell::Cell;

    /// The provenance an output's context records is that of the file under
    /// its public name, with its time of birth: the published name is the
    /// staged file. Never `null` where the storage tells a birth.
    #[test]
    fn a_staged_output_records_the_provenance_its_public_name_has() {
        use std::os::unix::fs::MetadataExt as _;
        let scratch = Scratch::new();
        let work = scratch.subdir("work");
        let out = ContainedRoot::open_ambient(&scratch.subdir("out")).unwrap();
        let dir = cap_std::fs::Dir::open_ambient_dir(&work, cap_std::ambient_authority()).unwrap();
        let area = WorkspaceArea::new(dir, work, "test-stage", u64::MAX);
        let workspace = area.create().unwrap();
        let mut writer = workspace.create_stage("s", u64::MAX).unwrap();
        writer.write(b"an output").unwrap();
        let stage = writer.finish().unwrap();
        let publication = Publication {
            incumbent: None,
            registration: Context::parse(Some(&json!({})), MAX_OUTPUT_CONTEXT_BYTES).unwrap(),
            authorization: Authorization::Convert(authorization::ConvertAuthorization {
                source: (3, "a.png".into()),
                in_place: false,
            }),
        };
        let context = stage_context(&crate::convert::CONVERT, &workspace, "a.webp", &stage, &[7; 32], &publication).unwrap();
        let context: Value = serde_json::from_str(&context).unwrap();
        let published = workspace.publish_unless_stopped(stage, &out, "a.webp", || Flow::Continue);
        assert!(matches!(published, Ok(Linked::Published(_))), "{published:?}");

        let path = scratch.path.join("out/a.webp");
        let metadata = std::fs::metadata(&path).unwrap();
        let birth = crate::filesystem::birth::tests::birth_of(&path);
        assert_eq!(context["provenance"], format!("v1:{}:{}:{birth}", metadata.dev(), metadata.ino()));
        let file = std::fs::File::open(&path).unwrap();
        assert_eq!(provenance(&file, &metadata).as_deref(), context["provenance"].as_str());
        // A file whose storage tells no birth has none, rather than half of it.
        let unborn = std::fs::File::open("/proc/self/status").unwrap();
        assert_eq!(provenance(&unborn, &unborn.metadata().unwrap()), None);
    }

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
