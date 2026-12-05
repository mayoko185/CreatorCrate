//! Generated-output destinations: whether a processing operation may publish
//! a generated output at its destination, or replace the generated output
//! that the application recorded there.
//!
//! Replacement is authorized explicitly by the application, never inferred
//! here: it names the generated output its catalogue records at the
//! destination, for the project and operation it planned, and offers it only
//! where the user enabled replacing it. The authorization carries the
//! recorded SHA-256, and an occupant is eligible only while it holds exactly
//! those bytes, read once, in one stream, when the operation establishes its
//! eligibility at execution time. The occupant's filesystem identity is not
//! compared with anything recorded, so an authorized output substituted by a
//! byte-identical copy between operations stays eligible; equal bytes without
//! the authorization grant nothing.
//!
//! The established eligibility is carried forward into the shared replacement
//! ([`replacement_authority`]), which keeps its own protections and hashes
//! nothing again. A destination found free is published to only without
//! replacing anything, so an occupant that appears later is refused, never
//! replaced. Which outputs a caller may authorize, and the catalogue
//! expectations of its registration, stay with the caller. An explicitly
//! authorized modification of a selected original is not a generated output
//! and does not use this.
//!
//! The durable execution of a batch of generated outputs is shared here too
//! ([`create`]): the operation is prepared, the caller's own staging run in
//! its private directory, and every staged output then published or
//! replaced, registered and cleaned up. What is staged, and how, stays with
//! the caller.

use std::collections::HashSet;
use std::sync::Arc;

use rustix::fs::Stat;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::durable::{self, Executing, OperationDir, OperationSpec};
use crate::filesystem::movement::DisposalMode;
use crate::filesystem::publish::{Publication as Linked, Unpublished};
use crate::filesystem::replacement::{Authority, Replacement};
use crate::filesystem::workspace::{
    self, CHUNK_BYTES, ContainedRoot, Flow, FsErrorKind, Stage, Workspace,
};
use crate::jobs::{Execution, Retained};
use crate::persistence::Store;
use crate::persistence::records::{Effect, ItemRecord, OperationRecord, Phase};
use crate::persistence::registration::RoundSettlement;
use crate::recovery::job::register;

/// The application's authorization to replace the generated output it
/// recorded at a destination: that output's recorded SHA-256.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Incumbent {
    pub sha256: [u8; 32],
}

impl Incumbent {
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

/// What a destination is eligible for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    /// Nothing is there: publish without replacing.
    Free,
    /// The authorized incumbent is there: replace it
    /// ([`replacement_authority`]).
    Incumbent,
}

/// The eligibility of the destination `path` beneath `root`, looked up
/// without following a link. A free name is eligible for publication. A
/// regular file is eligible for replacement only under `incumbent`, and only
/// while it holds exactly the recorded bytes, hashed here through `buffer`.
/// Anything else is refused. `None` once `stopped` reports a stop, checked
/// between chunks.
pub fn eligibility(
    root: &ContainedRoot,
    path: &str,
    incumbent: Option<&Incumbent>,
    buffer: &mut [u8],
    stopped: &dyn Fn() -> bool,
) -> Result<Option<Destination>, String> {
    let (mut file, incumbent) = match (root.open_regular_file_nofollow(path), incumbent) {
        (Err(error), _) if error.kind == FsErrorKind::Missing => return Ok(Some(Destination::Free)),
        (Ok(file), Some(incumbent)) => (file, incumbent),
        (Ok(_), None) => {
            return Err(
                "the destination already exists and replacing it is not authorized".to_owned(),
            );
        }
        (Err(error), _) if matches!(error.kind, FsErrorKind::WrongType | FsErrorKind::Link) => {
            return Err(format!(
                "the destination is occupied by something CreatorCrate may not replace: {error}"
            ));
        }
        (Err(error), _) => return Err(error.to_string()),
    };
    let len = file.len();
    let mut hasher = Sha256::new();
    let streamed = workspace::stream(&mut file, path, len, buffer, |chunk| {
        hasher.update(chunk);
        Ok(if stopped() { Flow::Stop } else { Flow::Continue })
    })
    .map_err(|e| format!("the destination could not be verified: {e}"))?;
    if streamed.stopped {
        return Ok(None);
    }
    if streamed.bytes != len || hasher.finalize()[..] != incumbent.sha256[..] {
        return Err(
            "the destination no longer holds the generated output CreatorCrate recorded there"
                .to_owned(),
        );
    }
    Ok(Some(Destination::Incumbent))
}

/// The shared replacement's authority over a destination found eligible for
/// replacement: the incumbent must still be there, as a regular file reached
/// without following a link, and is otherwise accepted as already verified.
pub fn replacement_authority() -> Authority<'static> {
    Authority::IncumbentRequired(&established)
}

fn established(_: &Stat) -> bool {
    true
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
}

/// What the application authorizes for one planned output besides staging
/// it.
#[derive(Debug, PartialEq, Eq)]
pub struct Publication {
    /// The generated output the application recorded at the destination,
    /// present only when the user authorized its replacement; without it the
    /// destination must be free.
    pub incumbent: Option<Incumbent>,
    /// The output's registration context: opaque here, and returned to the
    /// registration transaction with the facts of what was published.
    pub registration: Value,
}

impl Publication {
    /// A `"registration"` object ([`MAX_OUTPUT_CONTEXT_BYTES`]) and
    /// optionally `"incumbent": { "sha256" }` ([`Incumbent::parse`]).
    pub fn parse(value: &Value) -> Result<Publication, String> {
        let registration = registration_context(value.get("registration"), MAX_OUTPUT_CONTEXT_BYTES)
            .map_err(|e| format!("\"registration\" {e}"))?;
        let incumbent = value
            .get("incumbent")
            .map(Incumbent::parse)
            .transpose()
            .map_err(|e| format!("\"incumbent\" {e}"))?;
        Ok(Publication {
            incumbent,
            registration,
        })
    }
}

/// A registration context: a JSON object of at most `limit` bytes.
pub fn registration_context(value: Option<&Value>, limit: usize) -> Result<Value, String> {
    match value {
        Some(object @ Value::Object(_)) if object.to_string().len() <= limit => Ok(object.clone()),
        Some(Value::Object(_)) => Err(format!("exceeds {limit} bytes")),
        _ => Err("must be an object".to_owned()),
    }
}

/// What became of one planned output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputState {
    /// Published under a free name.
    Published,
    /// Published in place of the authorized incumbent, which was captured.
    Replaced,
    /// Refused with nothing of it public: the destination is as it was, a
    /// captured incumbent included once recovery restores it.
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
    pub size_bytes: u64,
    pub sha256: [u8; 32],
    /// Why it was not published, if it was not.
    pub detail: Option<String>,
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
    /// An accepted stop withheld the uncommitted registration round before
    /// it was presented: the stop's outcome, not a registration failure.
    pub withheld: bool,
    /// The operation's phase once the job's own cleanup pass ended; `None`
    /// when the job ended on an error before it.
    pub phase: Option<Phase>,
    /// The error that ended the job once effects could be public, which the
    /// operation's recovery settles: the job's failure unless every output
    /// was published and registered, then an outstanding obligation.
    pub failure: Option<String>,
}

/// The bounded summary a job reply carries for a retained [`CreateOutcome`].
/// One entry per planned output, as for the specification that planned
/// them, under the member its [`Kind`] names.
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<CreateOutcome>()?;
    let mut summary = json!({
        "operation": outcome.kind.operation,
        "operation_id": outcome.operation_id,
        "phase": outcome.phase.map(|phase| phase.as_str()),
        "registered": outcome.registered,
    });
    summary[outcome.kind.outputs] = outcome
        .outputs
        .iter()
        .map(|output| {
            json!({
                "path": output.path,
                "state": output.state.name(),
                "size_bytes": output.size_bytes,
                "sha256": hex(&output.sha256),
                "detail": output.detail.as_deref().map(|detail| bounded(detail, 256)),
            })
        })
        .collect();
    Some(summary)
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
/// commit. A stop leaves the outputs it reached before their publication, or
/// the registration round it withheld, unapplied, which is its outcome, not a
/// failure.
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
        (None, Some(false)) if !outcome.withheld => Some(format!(
            "the registration of the published {} did not commit",
            outcome.kind.outputs
        )),
        _ => None,
    }
}

/// One staged output and what its publication needs: its destination
/// beneath the operation's root, the completed stage of exactly its bytes,
/// their SHA-256, computed as they were written, and the destination's
/// eligibility ([`eligible`]).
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
/// registration context and `contexts`, one per planned output, as each
/// output's.
///
/// 1. The operation is recorded and its private directory created and bound
///    to it (`durable::prepare`) before anything is staged, so an
///    interruption from here on leaves staging that recovery removes.
/// 2. `stage` establishes the batch's eligibility ([`eligible`]), stages
///    every planned output, in plan order, in that directory, and creates
///    each destination's missing directories. It returns `None` once a stop
///    was observed, and on a stop or failure leaves nothing of the batch in
///    the directory, an output's own workspace being removed as it is
///    dropped.
/// 3. The intent is recorded (`Prepared::begin`) and every output published
///    or replaced through the durable operation, in plan order, each outcome
///    recorded before the next is attempted. A free destination is published
///    to without replacing anything; an eligible incumbent is replaced
///    without being hashed again. A stop observed between outputs, or at the
///    final stop boundary of a capture or publication, leaves that output
///    and the rest unapplied. The private stage of an output that was
///    definitely not published, or never attempted, is discarded; an
///    uncertain publication's is kept for recovery.
/// 4. What was published is registered in one round through the existing
///    registration transaction (`recovery::job::register`), settled from
///    its receipt alone.
/// 5. The operation's own recovery pass then completes its ordinary
///    cleanup: an incumbent whose replacement was not published is restored,
///    a replaced incumbent is disposed of once its replacement's
///    registration committed, and emptied private directories are removed.
///    What it cannot settle stays for recovery.
///
/// Before the intent is recorded, a refusal, stop or failure removes the
/// staging and settles the preparation as abandoned, or leaves it to
/// recovery if that removal fails. Selected sources are never written,
/// moved, captured or removed. The outcome is returned once staging
/// completed, whatever the job settles as, an error after the intent was
/// recorded included ([`CreateOutcome::failure`]).
pub fn create<'a, F>(
    store: &mut Store,
    scope: &'a durable::Scope,
    kind: &'static Kind,
    registration: &Value,
    contexts: &[&Value],
    execution: &Execution,
    stage: F,
) -> Result<CreateOutcome, String>
where
    F: for<'d> FnOnce(
        &'d OperationDir<'a>,
        &mut dyn FnMut() -> Flow,
    ) -> Result<Option<Vec<Output<'d>>>, String>,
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
    let spec = OperationSpec {
        id: id.clone(),
        label: kind.label.to_owned(),
        registration_context: Some(registration.to_string()),
    };
    let (prepared, dir) = durable::prepare(store, scope, spec, WORKSPACE_BYTES)
        .map_err(|e| e.to_string())?;

    // Until the intent is recorded, nothing public has changed, so every
    // refusal, stop or failure removes the private work and abandons.
    // A batch that does not match its plan is discarded unpublished.
    let staged = match stage(&dir, &mut decide).and_then(|staged| match staged {
        Some(staged) if staged.len() != contexts.len() => {
            let found = staged.len();
            discard_unpublished(&dir, staged);
            Err(format!(
                "{found} {} were staged for {} planned",
                kind.outputs,
                contexts.len()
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
                    withheld: false,
                    phase: Some(Phase::Settled),
                    failure: None,
                }),
                (Ok(_), Err(cleanup)) => Err(format!(
                    "stopped; its private staging is left to recovery: {cleanup}"
                )),
            };
        }
    };

    let items = staged
        .iter()
        .zip(contexts)
        .map(|(output, registration)| {
            let owner = output.workspace.as_ref().unwrap_or(dir.workspace());
            let context = item_context(kind, owner, output, registration)?;
            Ok(match output.destination {
                Destination::Free => vec![item(Effect::Publish, &output.path, Some(context))],
                Destination::Incumbent => vec![
                    item(Effect::Capture, &output.path, Some(SUPERSEDED.to_owned())),
                    item(Effect::Replace, &output.path, Some(context)),
                ],
            })
        })
        .collect::<Result<Vec<_>, String>>()?
        .into_iter()
        .flatten()
        .collect();
    let mut executing = prepared.begin(items).map_err(|e| e.to_string())?;
    let mut outcome = CreateOutcome {
        kind,
        operation_id: id.as_str().to_owned(),
        outputs: staged
            .iter()
            .map(|output| OutputResult {
                path: output.path.clone(),
                state: OutputState::NotAttempted,
                size_bytes: output.stage.len(),
                sha256: output.sha256,
                detail: None,
            })
            .collect(),
        registered: None,
        withheld: false,
        phase: None,
        failure: None,
    };
    // From here effects may be public, so an error ends the job with what it
    // established retained beside it; the operation's recovery settles the
    // rest from its records, so nothing further is attempted here.
    let ended: Result<(), String> = 'applied: {
        let mut pending = staged.into_iter();
        let mut halted = None;
        for result in &mut outcome.outputs {
            if execution.stop_requested() {
                break;
            }
            let Some(output) = pending.next() else {
                break;
            };
            match execute(&mut executing, &dir, output, result, &mut decide) {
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
        discard_unpublished(&dir, pending);
        if let Some(error) = halted {
            break 'applied Err(error);
        }
        let finished = match executing.finish() {
            Ok(finished) => finished,
            Err(error) => break 'applied Err(error.to_string()),
        };
        if let Some(request) = &finished.registration {
            match register(store, execution, request, finished.after_registration) {
                Ok((RoundSettlement::Committed { unsettled, .. }, _)) => {
                    outcome.registered = Some(true);
                    if let Some(error) = unsettled {
                        break 'applied Err(format!(
                            "the registration committed, but its operation could not move on: {error}"
                        ));
                    }
                }
                Ok((RoundSettlement::Uncommitted, withheld)) => {
                    outcome.registered = Some(false);
                    outcome.withheld = withheld;
                }
                Err(error) => break 'applied Err(error.to_string()),
            }
        }
        drop(dir);
        let reports =
            match crate::recovery::recover_operation(store, scope, 0, &disposition, &mut decide, &id) {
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
/// was applied: never for a withheld, uncertain or unregistered capture.
pub fn disposition(_: &OperationRecord, item: &ItemRecord) -> Option<DisposalMode> {
    (item.effect == Effect::Capture && item.registration_context.as_deref() == Some(SUPERSEDED))
        .then_some(DisposalMode::File)
}

/// The eligibility of the whole batch, established before any rendering, so
/// that a predictable refusal of any planned output costs no codec work and
/// changes nothing public: every source opens as a regular file reached
/// without following a link, and every destination, with the incumbent the
/// application authorized replacing there, if any, is eligible as
/// [`eligibility`] decides, each authorized incumbent being hashed here,
/// once. The application established which destinations are planned, their
/// catalogue authorization and their distinctness when it built the
/// specification. `None` once a stop was observed.
pub fn eligible<'p>(
    root: &ContainedRoot,
    kind: &Kind,
    sources: impl IntoIterator<Item = &'p str>,
    destinations: impl IntoIterator<Item = (&'p str, Option<&'p Incumbent>)>,
    execution: &Execution,
) -> Result<Option<Vec<Destination>>, String> {
    let stopped = || execution.stop_requested();
    let mut opened = HashSet::new();
    for source in sources {
        if stopped() {
            return Ok(None);
        }
        if opened.insert(source) {
            root.open_regular_file_nofollow(source)
                .map_err(|e| e.to_string())?;
        }
    }
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let mut eligible = Vec::new();
    for (path, incumbent) in destinations {
        let Some(destination) = eligibility(root, path, incumbent, &mut buffer, &stopped)
            .map_err(|e| format!("{} {path:?}: {e}", kind.output))?
        else {
            return Ok(None);
        };
        eligible.push(destination);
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
/// output's own context and the facts of its stage, held by `owner`, which
/// publication keeps, since the published name is a link to the stage itself
/// or the stage renamed: its bytes, size, modification time and, where the
/// same metadata reports a birth time, the output provenance the catalogue
/// records (`v1:<dev>:<ino>:<birth ns>`); without one it is `null`.
fn item_context(
    kind: &Kind,
    owner: &Workspace<'_>,
    output: &Output<'_>,
    registration: &Value,
) -> Result<String, String> {
    use std::os::unix::fs::MetadataExt as _;
    let file = owner
        .open_stage(&output.stage)
        .map_err(|e| e.to_string())?
        .into_std();
    let metadata = file
        .metadata()
        .map_err(|e| format!("inspect the staged {} {:?}: {e}", kind.output, output.path))?;
    let provenance = metadata
        .created()
        .ok()
        .and_then(|created| created.duration_since(std::time::UNIX_EPOCH).ok())
        .filter(|birth| !birth.is_zero() && metadata.ino() > 0)
        .map(|birth| format!("v1:{}:{}:{}", metadata.dev(), metadata.ino(), birth.as_nanos()));
    Ok(json!({
        "plan": registration,
        "sha256": hex(&output.sha256),
        "size_bytes": output.stage.len(),
        "modified": { "seconds": metadata.mtime(), "nanoseconds": metadata.mtime_nsec() },
        "provenance": provenance,
    })
    .to_string())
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
/// and notes its result. The outer error is a refusal of the durable layer,
/// with nothing attempted; the inner one a recorded outcome that could not
/// be persisted, which halts the operation.
fn execute<'a>(
    executing: &mut Executing<'_, '_>,
    dir: &'a OperationDir<'_>,
    output: Output<'a>,
    result: &mut OutputResult,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<Result<(), String>, String> {
    let Output {
        path,
        stage,
        destination,
        workspace,
        ..
    } = output;
    let (state, detail, recorded) = match (destination, workspace) {
        (Destination::Free, workspace) => {
            let owner = workspace.as_ref().unwrap_or(dir.workspace());
            let executed = executing
                .publish_unless_stopped(dir, owner, stage, || decide())
                .map_err(|e| e.to_string())?;
            let (state, detail, unpublished) = match executed.outcome {
                Ok(Linked::Published(_)) => (OutputState::Published, None, None),
                Ok(Linked::Stopped(stage)) => (OutputState::Stopped, None, Some(stage)),
                Err(Unpublished { error, stage: None }) => {
                    (OutputState::Uncertain, Some(error.to_string()), None)
                }
                Err(Unpublished {
                    error,
                    stage: Some(stage),
                }) => (OutputState::NotPublished, Some(error.to_string()), Some(stage)),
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
            (state, detail, executed.recorded)
        }
        (Destination::Incumbent, Some(candidate)) => {
            let executed = executing
                .replace(
                    dir,
                    candidate,
                    stage,
                    replacement_authority(),
                    &mut *decide,
                )
                .map_err(|refused| refused.error.to_string())?;
            let (state, detail) = match &executed.outcome {
                Replacement::Published { incumbent, .. } => (
                    if incumbent.is_some() {
                        OutputState::Replaced
                    } else {
                        OutputState::Published
                    },
                    None,
                ),
                Replacement::Unchanged { error: None, .. } => (OutputState::Stopped, None),
                Replacement::CapturedUnpublished { error: None, .. } => (
                    OutputState::Stopped,
                    Some("stopped after the incumbent was captured".to_owned()),
                ),
                Replacement::Unchanged {
                    error: Some(error), ..
                }
                | Replacement::CapturedUnpublished {
                    error: Some(error), ..
                } => (OutputState::NotPublished, Some(error.to_string())),
                Replacement::Uncertain { error, .. } => {
                    (OutputState::Uncertain, Some(error.to_string()))
                }
            };
            (state, detail, executed.recorded)
        }
        (Destination::Incumbent, None) => {
            return Err(format!(
                "the replacement of {path:?} has no candidate workspace"
            ));
        }
    };
    result.state = state;
    result.detail = detail;
    Ok(recorded.map_err(|e| e.to_string()))
}

