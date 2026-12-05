//! Private Node-to-worker protocol over the worker's stdin and stdout.
//!
//! Each frame is a 4-byte big-endian payload length followed by that many
//! bytes of UTF-8 JSON holding one object with a string `type`. stdout carries
//! only frames; every human-readable diagnostic goes to stderr so logging can
//! never corrupt the stream. Unknown object fields are ignored.
//!
//! The first client frame must be `hello` with this worker's exact protocol
//! version. Framing errors (oversized or truncated frames) and handshake
//! failures end the session with exit status 1, because the stream position or
//! peer compatibility can no longer be trusted. After the handshake, a
//! well-framed but malformed or unsupported message is answered with an error
//! and the session continues. End of input at a frame boundary ends the
//! session with exit status 0.
//!
//! Job requests exist only in the explicit job-qualification composition,
//! which passes a job engine, its authorized staging roots and optionally the
//! codec to `serve`. A request names only relative inputs beneath those roots,
//! archive entry names and bounded Watermark renderer options; it can never
//! supply a root, a workspace, an output path, a program or a codec operation. A client asks for them with
//! `"capabilities": ["jobs"]` in `hello`; the reply then lists the granted
//! capabilities, and `jobs` is granted only when an engine is present. Without
//! that grant every job request is `unsupported_message`. A `hello` without
//! `capabilities` gets the original reply. The session stays strictly
//! request/reply: job state is reported only in answer to a request, and the
//! engine, not this module, owns every job transition. `job_release` ends the
//! hold of a terminal record whose result the client no longer needs.
//!
//! The `recovery` capability exists only in the recovery qualification
//! composition, which adds the native effect store and the recovery roots to
//! a job session, and is granted only together with `jobs`. It adds the
//! `recovery` job kind and the records-only `recovery_view`,
//! `recovery_obligations` and `recovery_result` requests
//! (`crate::recovery::job`); without the grant they are `unsupported_job` and
//! `unsupported_message`. A job reply carries the bounded summary of a
//! terminal recovery job's retained outcome as `result`.
//!
//! In the production composition every admitted job is gated
//! (`crate::jobs`): `job_submit` stays bounded, naming only the kind, project
//! and options, and declares no specification. A selected job's replies
//! carry `gate`; while it is `waiting`, `job_proceed` delivers the detailed
//! specification in ordered pages (`offset`, `data`) bound to the gate's
//! `token`, and `"proceed": true` on the last page authorizes execution. The
//! first page the gate accepts declares `"specification": { "bytes", "paths"
//! }`, which the gate then reports and never accepts again; only an empty
//! specification may be authorized without one. A refused page changes
//! nothing. The production composition offers none of the qualification
//! workloads. Its `archive_staging` kind (`{ "kind", "project" }`) receives
//! its Archive plans as that specification and stages every planned archive
//! privately; it publishes nothing. Its `archive_create` kind receives the
//! same plans, with registration context and replacement authority, and
//! performs Archive as one durable native operation: staging, publication
//! or authorized replacement, registration and cleanup; its
//! `watermark_create` kind performs Watermark the same way. Their replies
//! carry the retained outcome as `result` (`crate::generated::summary`).
//!
//! A running job that needs a registration round registered by Node.js, in
//! any composition with jobs, reports `gate` as `registration`, naming the
//! round's `operation_id`, `generation`, `round` and `permit_token` under the
//! gate's `token`. `job_registration` reports how Node.js's attempt ended
//! (`attempt`: `committed`, `refused` or `failed`), naming the same token,
//! operation and round; the job then settles the round from the persisted
//! receipt, never from the report. Once presented, the attempt stays
//! authorized, and the job keeps its grants, until it is reported: a stop
//! does not end the wait, only the end of the session does.
//!
//! The production composition also admits the transitional legacy-body
//! kinds `legacy_convert` and `legacy_workflow_prompt` (`{ "kind",
//! "project" }`, see `crate::jobs`), which carry no specification and are
//! authorized by one empty `job_proceed` page. Once its body is executing,
//! such a job reports `gate` as `executing` under the gate's `token`, and
//! only then may Node.js start the legacy body. `job_report` (`{ "job_id",
//! "token", "progress"?: { "completed", "total" }, "outcome"?: "succeeded" |
//! "failed" }`) reports its progress and, once it has finished, its outcome,
//! after which the gate reports `reported` until the job settles from it.

use std::io::{self, ErrorKind, Read, Write};

use serde_json::{Map, Value, json};

#[cfg(target_os = "linux")]
use crate::archive::{ArchiveEntry, ArchiveJob, Container, MAX_ENTRIES};
#[cfg(target_os = "linux")]
use crate::codec::Codec;
use crate::jobs::{
    AdmissionError, Attempt, Declared, Engine, GateView, JobState, LegacyOperation,
    LegacyOutcome, ProceedError, Progress, Snapshot, Summary, UnknownJob, Work,
};
#[cfg(target_os = "linux")]
use crate::persistence::Store;
#[cfg(target_os = "linux")]
use crate::recovery::job as recovery;
#[cfg(target_os = "linux")]
use crate::staging::{StageFile, Staging};
#[cfg(target_os = "linux")]
use crate::watermark::WatermarkJob;
#[cfg(target_os = "linux")]
use std::sync::Arc;

/// Version 2 adds the execution gate (`job_proceed`, `job_registration` and
/// the `gate` of a job reply). Node and the worker ship together, so only the
/// exact version is spoken.
pub const PROTOCOL_VERSION: u64 = 2;
pub const HEADER_BYTES: usize = 4;
/// Upper bound on a frame payload in either direction. The length is checked
/// before any payload buffer is allocated.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// Request IDs stay within the range JavaScript numbers represent exactly.
const MAX_REQUEST_ID: u64 = (1 << 53) - 1;
pub const JOBS_CAPABILITY: &str = "jobs";
pub const RECOVERY_CAPABILITY: &str = "recovery";
const MAX_REQUESTED_CAPABILITIES: usize = 16;

/// What the handshake granted.
#[derive(Clone, Copy, Default)]
struct Granted {
    jobs: bool,
    recovery: bool,
}

pub struct Identity {
    pub name: &'static str,
    pub version: &'static str,
    pub target: &'static str,
    pub profile: &'static str,
}

enum Frame {
    Message(Vec<u8>),
    End,
}

struct Failure {
    code: &'static str,
    message: String,
    id: Option<u64>,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Failure {
            code,
            message: message.into(),
            id: None,
        }
    }
}

enum ReadError {
    Fatal(Failure),
    Io(io::Error),
}

/// Fills `buf` completely, tolerating short reads. Returns how many bytes were
/// read before end of input, so a partial frame can be told apart from a clean
/// end at a frame boundary.
fn read_full(input: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match input.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn read_frame(input: &mut impl Read) -> Result<Frame, ReadError> {
    let mut header = [0u8; HEADER_BYTES];
    match read_full(input, &mut header).map_err(ReadError::Io)? {
        0 => return Ok(Frame::End),
        HEADER_BYTES => {}
        n => {
            return Err(ReadError::Fatal(Failure::new(
                "truncated_message",
                format!("input ended after {n} of {HEADER_BYTES} frame header bytes"),
            )));
        }
    }
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_MESSAGE_BYTES {
        return Err(ReadError::Fatal(Failure::new(
            "message_too_large",
            format!("frame of {len} bytes exceeds the {MAX_MESSAGE_BYTES}-byte limit"),
        )));
    }
    let mut payload = vec![0u8; len];
    let got = read_full(input, &mut payload).map_err(ReadError::Io)?;
    if got < len {
        return Err(ReadError::Fatal(Failure::new(
            "truncated_message",
            format!("input ended after {got} of {len} frame payload bytes"),
        )));
    }
    Ok(Frame::Message(payload))
}

/// Writes one frame. A response that would exceed the limit is replaced by an
/// error so the peer never receives a frame it must reject.
fn write_frame(output: &mut impl Write, message: &Value) -> io::Result<()> {
    let mut payload = serde_json::to_vec(message).map_err(io::Error::other)?;
    if payload.len() > MAX_MESSAGE_BYTES {
        payload = serde_json::to_vec(&error_message(&Failure {
            code: "message_too_large",
            message: "response exceeds the frame limit".into(),
            id: message.get("id").and_then(Value::as_u64),
        }))
        .map_err(io::Error::other)?;
    }
    let mut frame = Vec::with_capacity(HEADER_BYTES + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&payload);
    output.write_all(&frame)?;
    output.flush()
}

fn error_message(failure: &Failure) -> Value {
    json!({
        "type": "error",
        "id": failure.id,
        "code": failure.code,
        "message": failure.message,
    })
}

fn parse_object(payload: &[u8]) -> Result<Map<String, Value>, Failure> {
    match serde_json::from_slice::<Value>(payload) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(Failure::new(
            "malformed_message",
            "message is not a JSON object",
        )),
        Err(e) => Err(Failure::new(
            "malformed_message",
            format!("message is not valid JSON: {e}"),
        )),
    }
}

fn message_type(object: &Map<String, Value>) -> Result<&str, Failure> {
    object
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new("malformed_message", "message has no string \"type\""))
}

/// A request id is a JSON number written as a non-negative integer, without a
/// fraction, exponent or sign: serde_json parses `1.0`, `1e0` and `-0` as
/// floats, which `as_u64` refuses. The Node decoder enforces the same spelling
/// on the source text, because JavaScript would round `9007199254740990.5` to
/// an integer.
fn request_id(object: &Map<String, Value>) -> Option<u64> {
    integer_field(object, "id")
}

/// Request ids, job ids and submission numbers share the request-id spelling
/// and range.
fn integer_field(object: &Map<String, Value>, name: &str) -> Option<u64> {
    object
        .get(name)
        .and_then(Value::as_u64)
        .filter(|value| *value <= MAX_REQUEST_ID)
}

/// Returns the reply and the capabilities granted. `available` is what the
/// composition offers.
fn handshake(
    payload: &[u8],
    identity: &Identity,
    available: Granted,
) -> Result<(Value, Granted), Failure> {
    let object = parse_object(payload)?;
    if message_type(&object)? != "hello" {
        return Err(Failure::new(
            "handshake_required",
            "the first message must be \"hello\"",
        ));
    }
    let protocol = object
        .get("protocol")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            Failure::new(
                "malformed_message",
                "\"hello\" requires a non-negative integer \"protocol\"",
            )
        })?;
    if protocol != PROTOCOL_VERSION {
        return Err(Failure::new(
            "incompatible_protocol",
            format!(
                "client protocol {protocol} is not supported; this worker supports protocol {PROTOCOL_VERSION}"
            ),
        ));
    }
    let requested = match object.get("capabilities") {
        None => None,
        Some(Value::Array(names))
            if names.len() <= MAX_REQUESTED_CAPABILITIES && names.iter().all(Value::is_string) =>
        {
            Some(names)
        }
        Some(_) => {
            return Err(Failure::new(
                "malformed_message",
                format!(
                    "\"capabilities\" must be an array of at most {MAX_REQUESTED_CAPABILITIES} strings"
                ),
            ));
        }
    };
    let mut hello = json!({
        "type": "hello",
        "protocol": PROTOCOL_VERSION,
        "worker": {
            "name": identity.name,
            "version": identity.version,
            "target": identity.target,
            "profile": identity.profile,
        },
    });
    let mut granted = Granted::default();
    if let Some(names) = requested {
        // Unknown names are not granted, so a newer client can ask for
        // capabilities this worker does not have. Recovery runs as jobs, so
        // it is granted only together with them.
        let asked = |capability: &str| names.iter().any(|name| name == capability);
        granted.jobs = available.jobs && asked(JOBS_CAPABILITY);
        granted.recovery = granted.jobs && available.recovery && asked(RECOVERY_CAPABILITY);
        let mut names = Vec::new();
        if granted.jobs {
            names.push(JOBS_CAPABILITY);
        }
        if granted.recovery {
            names.push(RECOVERY_CAPABILITY);
        }
        hello["capabilities"] = json!(names);
    }
    Ok((hello, granted))
}

fn job_reply(id: u64, job: &Snapshot) -> Value {
    let mut reply = json!({
        "type": "job",
        "id": id,
        "job_id": job.id,
        "kind": job.kind,
        "project": job.project,
        "state": job.state.name(),
        "stop_requested": job.stop_requested,
        "progress": { "completed": job.progress.completed, "total": job.progress.total },
    });
    if let JobState::Failed(message) = &job.state {
        reply["failure"] = message.as_str().into();
    }
    if let Some(gate) = &job.gate {
        reply["gate"] = match gate {
            GateView::Waiting {
                token,
                declared,
                received,
            } => {
                let mut waiting = json!({
                    "state": "waiting",
                    "token": token,
                    "received": received,
                });
                if let Some(declared) = declared {
                    waiting["bytes"] = declared.bytes.into();
                    waiting["paths"] = declared.paths.into();
                }
                waiting
            }
            GateView::Authorized => json!({ "state": "authorized" }),
            GateView::Closed => json!({ "state": "closed" }),
            GateView::Registration {
                token,
                registration,
            } => json!({
                "state": "registration",
                "token": token,
                "operation_id": registration.operation_id,
                "generation": registration.generation,
                "round": registration.round,
                "permit_token": registration.permit_token,
            }),
            GateView::Attempted => json!({ "state": "attempted" }),
            GateView::Executing { token } => json!({ "state": "executing", "token": token }),
            GateView::Reported => json!({ "state": "reported" }),
        };
    }
    #[cfg(target_os = "linux")]
    if let Some(summary) = job
        .result
        .as_ref()
        .and_then(|result| recovery::summary(result).or_else(|| crate::generated::summary(result)))
    {
        reply["result"] = summary;
    }
    reply
}

fn engine_reply(id: u64, summary: &Summary) -> Value {
    json!({
        "type": "engine",
        "id": id,
        "admission": summary.admission.name(),
        "queued": summary.queued,
        "running": summary.running,
        "stopping": summary.stopping,
        "retained": summary.retained,
        "codec_active": summary.codec,
        "settled": summary.settled(),
    })
}

/// The job side of a session: the engine, the staging roots a qualification
/// composition authorized for its workloads and, if configured, the codec
/// and the recovery composition.
pub struct Jobs<'a> {
    pub engine: &'a Engine,
    /// Absent in the production composition, which therefore admits none of
    /// the qualification workloads.
    #[cfg(target_os = "linux")]
    pub staging: Option<&'a Arc<Staging>>,
    #[cfg(target_os = "linux")]
    pub codec: Option<&'a Arc<Codec>>,
    #[cfg(target_os = "linux")]
    pub recovery: Option<Recovery<'a>>,
    /// Every job is admitted gated: the production composition.
    pub gated: bool,
}

/// The recovery side of a session: the session's own connection, used only
/// for records-only requests on this thread, and the composition every
/// recovery job is granted.
#[cfg(target_os = "linux")]
pub struct Recovery<'a> {
    pub store: &'a Store,
    pub composition: &'a Arc<recovery::Composition>,
}

impl Jobs<'_> {
    fn offers(&self) -> Granted {
        Granted {
            jobs: true,
            #[cfg(target_os = "linux")]
            recovery: self.recovery.is_some(),
            #[cfg(not(target_os = "linux"))]
            recovery: false,
        }
    }
}

/// Parses the entries and options of an `archive` job.
#[cfg(target_os = "linux")]
fn archive_job(job: &Map<String, Value>) -> Result<ArchiveJob, String> {
    let format = job
        .get("format")
        .and_then(Value::as_str)
        .ok_or("an \"archive\" job requires a string \"format\"")?;
    let container = Container::parse(format)?;
    let Some(Value::Array(entries)) = job.get("entries") else {
        return Err("an \"archive\" job requires an \"entries\" array".into());
    };
    if entries.len() > MAX_ENTRIES {
        return Err(format!("an archive needs 1 to {MAX_ENTRIES} entries"));
    }
    let entries = entries
        .iter()
        .map(|entry| {
            let field = |name| entry.get(name).and_then(Value::as_str).map(str::to_owned);
            match (field("input"), field("name")) {
                (Some(input), Some(name)) => Ok(ArchiveEntry { input, name }),
                _ => Err("each archive entry requires a string \"input\" and \"name\"".to_owned()),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let verify = match job.get("verify") {
        None => false,
        Some(Value::Bool(verify)) => *verify,
        Some(_) => return Err("\"verify\" must be a boolean".into()),
    };
    ArchiveJob::new(container, entries, verify)
}

/// Parses the `job` object of `job_submit`. Job kinds:
/// - `stage_file`: `{ "kind": "stage_file", "project", "input", "verify"? }`;
/// - `archive`, only with a codec:
///   `{ "kind": "archive", "project", "format": "zip" | "cbz",
///   "entries": [{ "input", "name" }], "verify"? }`;
/// - `watermark`, only with a codec:
///   `{ "kind": "watermark", "project", "watermark", "options"?,
///   "images": [{ "input", "format": "png" | "jpeg" | "webp",
///   "max_dimension"?, "expect"? }] }` (see `watermark`).
///
/// - `recovery`, only with the granted `recovery` capability (see
///   `recovery::parse`);
/// - `legacy_convert` and `legacy_workflow_prompt`: `{ "kind", "project" }`,
///   only in a gated session, whose gate orders the legacy body after the
///   job's grants;
/// - `archive_staging`: `{ "kind", "project" }`, only in the production
///   composition; its plans are the specification delivered at its gate
///   (`crate::archive::StagingRequest`).
/// - `archive_create`: likewise; its specification is a
///   `crate::archive::CreateRequest`.
/// - `watermark_create`: likewise; its specification is a
///   `crate::watermark::production::WatermarkRequest`.
///
/// Every `input` is a relative path beneath the composition's input root.
/// Only syntax is checked here; inputs are opened in the execution lane.
/// The qualification kinds exist only where the composition authorized
/// staging roots.
fn submitted_work(
    object: &Map<String, Value>,
    jobs: &Jobs,
    granted: Granted,
) -> Result<(String, Work), (&'static str, String)> {
    let malformed = |message: &str| ("malformed_message", message.to_owned());
    let Some(Value::Object(job)) = object.get("job") else {
        return Err(malformed("\"job_submit\" requires a \"job\" object"));
    };
    let kind = job
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("a job requires a string \"kind\""))?;
    let unsupported = || {
        Err((
            "unsupported_job",
            format!("unsupported job kind \"{kind}\""),
        ))
    };
    if let Some(operation) = LegacyOperation::from_kind(kind) {
        // Ungated, the legacy body could start before the client holds the
        // coordination the grant must precede.
        if !jobs.gated {
            return unsupported();
        }
        let project = job
            .get("project")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("a job requires a string \"project\""))?;
        return Ok((project.to_owned(), Work::LegacyBody(operation)));
    }
    #[cfg(target_os = "linux")]
    if ["archive_staging", "archive_create", "watermark_create"].contains(&kind) {
        // Its plans arrive at the gate, so only the production composition,
        // which gates every job and grants the roots and the codec, has it.
        let (true, Some(codec), Some(recovery)) = (jobs.gated, jobs.codec, &jobs.recovery) else {
            return unsupported();
        };
        let project = job
            .get("project")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("a job requires a string \"project\""))?;
        let (composition, codec, grant) = (
            Arc::clone(recovery.composition),
            Arc::clone(codec),
            project.to_owned(),
        );
        let work = if kind == "archive_create" {
            Work::ArchiveCreate {
                composition,
                codec,
                project: grant,
            }
        } else if kind == "watermark_create" {
            Work::WatermarkCreate {
                composition,
                codec,
                project: grant,
            }
        } else {
            Work::ArchiveStaging {
                composition,
                codec,
                project: grant,
            }
        };
        return Ok((project.to_owned(), work));
    }
    let recovery = kind == "recovery" && granted.recovery;
    #[cfg(target_os = "linux")]
    let qualification = jobs.staging.is_some();
    #[cfg(not(target_os = "linux"))]
    let qualification = true;
    if !(qualification && ["stage_file", "archive", "watermark"].contains(&kind)) && !recovery {
        return unsupported();
    }
    let project = job
        .get("project")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("a job requires a string \"project\""))?;
    #[cfg(target_os = "linux")]
    if let (true, Some(composition)) = (recovery, &jobs.recovery) {
        let request = recovery::parse(job, project, jobs.engine)?;
        let work = Work::Recovery {
            composition: Arc::clone(composition.composition),
            request,
        };
        return Ok((project.to_owned(), work));
    }
    #[cfg(target_os = "linux")]
    let Some(staging) = jobs.staging else {
        return unsupported();
    };
    #[cfg(target_os = "linux")]
    if kind == "archive" || kind == "watermark" {
        let Some(codec) = jobs.codec else {
            return Err((
                "unsupported_job",
                format!("\"{kind}\" jobs require the codec composition"),
            ));
        };
        let (staging, codec) = (Arc::clone(staging), Arc::clone(codec));
        let work = if kind == "archive" {
            Work::Archive {
                staging,
                codec,
                request: archive_job(job).map_err(|message| malformed(&message))?,
            }
        } else {
            Work::Watermark {
                staging,
                codec,
                request: WatermarkJob::parse(job).map_err(|message| malformed(&message))?,
            }
        };
        return Ok((project.to_owned(), work));
    }
    #[cfg(target_os = "linux")]
    {
        let input = job
            .get("input")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("a \"stage_file\" job requires a string \"input\""))?;
        let verify = match job.get("verify") {
            None => false,
            Some(Value::Bool(verify)) => *verify,
            Some(_) => return Err(malformed("\"verify\" must be a boolean")),
        };
        let request = StageFile::new(input, verify).map_err(|e| malformed(&e.to_string()))?;
        let work = Work::StageFile {
            staging: Arc::clone(staging),
            request,
        };
        Ok((project.to_owned(), work))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (project, jobs);
        unsupported()
    }
}

/// A record pruned once terminal (`job_expired`) is ordinary retention; an ID
/// this session never issued (`unknown_job`) contradicts any client that
/// holds it from an admission, so the two are never reported alike.
fn unknown_job(job_id: u64, unknown: UnknownJob) -> (&'static str, String) {
    if unknown.expired {
        ("job_expired", format!("job {job_id} is no longer retained"))
    } else {
        ("unknown_job", format!("job {job_id} was not issued by this worker session"))
    }
}

fn job_request(
    kind: &str,
    object: &Map<String, Value>,
    id: u64,
    jobs: &Jobs,
    granted: Granted,
) -> Result<Value, Failure> {
    let fail = |(code, message): (&'static str, String)| Failure {
        code,
        message,
        id: Some(id),
    };
    let job_id = || {
        integer_field(object, "job_id").ok_or_else(|| {
            fail((
                "malformed_message",
                format!("\"{kind}\" requires an integer \"job_id\" from 0 to 2^53-1"),
            ))
        })
    };
    match kind {
        "job_submit" => {
            let submission = integer_field(object, "submission").ok_or_else(|| {
                fail((
                    "malformed_message",
                    "\"job_submit\" requires an integer \"submission\" from 0 to 2^53-1".into(),
                ))
            })?;
            if object.contains_key("specification") {
                return Err(fail((
                    "malformed_message",
                    if jobs.gated {
                        "a specification is declared at the job's gate, by \"job_proceed\""
                    } else {
                        "only a gated job receives a specification, and this session admits none"
                    }
                    .into(),
                )));
            }
            let (project, work) = submitted_work(object, jobs, granted).map_err(fail)?;
            let admitted = if jobs.gated {
                jobs.engine.submit_gated(submission, &project, work)
            } else {
                jobs.engine.submit(submission, &project, work)
            };
            match admitted {
                Ok(job) => Ok(job_reply(id, &job)),
                Err(AdmissionError::Invalid(message)) => {
                    Err(fail(("malformed_message", message.into())))
                }
                Err(AdmissionError::Duplicate) => Err(fail((
                    "duplicate_submission",
                    format!("submission {submission} is not above the last admitted submission"),
                ))),
                Err(AdmissionError::CapacityReached) => Err(fail((
                    "capacity_reached",
                    "the waiting queue is full".into(),
                ))),
                Err(AdmissionError::Closed) => Err(fail((
                    "admission_closed",
                    "the job engine is no longer admitting jobs".into(),
                ))),
            }
        }
        "job_query" => {
            let job_id = job_id()?;
            match jobs.engine.status(job_id) {
                Ok(job) => Ok(job_reply(id, &job)),
                Err(unknown) => Err(fail(unknown_job(job_id, unknown))),
            }
        }
        "job_cancel" => {
            let job_id = job_id()?;
            match jobs.engine.cancel(job_id) {
                Ok(job) => Ok(job_reply(id, &job)),
                Err(unknown) => Err(fail(unknown_job(job_id, unknown))),
            }
        }
        "job_release" => {
            let job_id = job_id()?;
            match jobs.engine.release(job_id) {
                Ok(job) => Ok(job_reply(id, &job)),
                Err(unknown) => Err(fail(unknown_job(job_id, unknown))),
            }
        }
        "job_proceed" => {
            let job_id = job_id()?;
            let page = proceed_page(object).map_err(|message| fail(("malformed_message", message)))?;
            // The kind of a job never changes, so this holds for the gate
            // the page reaches.
            let kind = jobs.engine.status(job_id).map(|job| job.kind).ok();
            if page.declaration.is_some_and(|d| d != Declared::default())
                && let Some(kind) = kind
                && (kind == "recovery" || LegacyOperation::from_kind(kind).is_some())
            {
                return Err(fail((
                    "malformed_message",
                    format!("a {kind} job carries no specification"),
                )));
            }
            let answer = jobs.engine.proceed(
                job_id,
                page.token,
                page.declaration,
                page.offset,
                page.data.as_bytes(),
                page.proceed,
            );
            match answer {
                Ok(job) => Ok(job_reply(id, &job)),
                Err(refused) => Err(fail(refused_page(job_id, refused))),
            }
        }
        "job_registration" => {
            let job_id = job_id()?;
            let report =
                registration_report(object).map_err(|message| fail(("malformed_message", message)))?;
            let answer = jobs.engine.registered(
                job_id,
                report.token,
                report.operation_id,
                report.round,
                report.attempt,
            );
            match answer {
                Ok(job) => Ok(job_reply(id, &job)),
                Err(ProceedError::NotWaiting) => Err(fail((
                    "gate_unavailable",
                    format!("job {job_id} is not waiting for a registration"),
                ))),
                Err(ProceedError::Mismatch) => Err(fail((
                    "gate_mismatch",
                    format!("the report does not name the registration job {job_id} waits for"),
                ))),
                Err(refused) => Err(fail(refused_page(job_id, refused))),
            }
        }
        "job_report" => {
            let job_id = job_id()?;
            let report = legacy_report(object).map_err(|message| fail(("malformed_message", message)))?;
            match jobs
                .engine
                .report(job_id, report.token, report.progress, report.outcome)
            {
                Ok(job) => Ok(job_reply(id, &job)),
                Err(ProceedError::NotWaiting) => Err(fail((
                    "gate_unavailable",
                    format!("job {job_id} is not executing a legacy body"),
                ))),
                Err(ProceedError::Mismatch) => Err(fail((
                    "gate_mismatch",
                    format!("the token does not name the executing gate of job {job_id}"),
                ))),
                Err(refused) => Err(fail(refused_page(job_id, refused))),
            }
        }
        "engine_query" => Ok(engine_reply(id, &jobs.engine.summary())),
        "engine_drain" => Ok(engine_reply(id, &jobs.engine.drain())),
        "engine_shutdown" => Ok(engine_reply(id, &jobs.engine.shutdown())),
        other => Err(fail((
            "unsupported_message",
            format!("unsupported message type \"{other}\""),
        ))),
    }
}

/// What a `job_proceed` page declares in `"specification": { "bytes",
/// "paths" }`, both optional counts defaulting to 0, or `None` without it.
fn declaration(object: &Map<String, Value>) -> Result<Option<Declared>, String> {
    let Some(value) = object.get("specification") else {
        return Ok(None);
    };
    let Value::Object(specification) = value else {
        return Err(
            "\"specification\" must be { \"bytes\", \"paths\" } of non-negative integers".into(),
        );
    };
    let count = |name: &str| {
        if !specification.contains_key(name) {
            return Ok(0);
        }
        integer_field(specification, name)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("\"specification.{name}\" must be an integer from 0 to 2^53-1"))
    };
    Ok(Some(Declared {
        bytes: count("bytes")?,
        paths: count("paths")?,
    }))
}

/// One `job_proceed` page: `{ "job_id", "token", "specification"?, "offset",
/// "data"?, "proceed"? }`. `data` is UTF-8 text whose bytes continue the
/// specification at byte `offset`; the frame limit bounds every page.
struct Page<'a> {
    token: &'a str,
    declaration: Option<Declared>,
    offset: usize,
    data: &'a str,
    proceed: bool,
}

fn proceed_page(object: &Map<String, Value>) -> Result<Page<'_>, String> {
    let token = object
        .get("token")
        .and_then(Value::as_str)
        .ok_or("\"job_proceed\" requires the string \"token\" of the job's gate")?;
    let offset = integer_field(object, "offset")
        .and_then(|n| usize::try_from(n).ok())
        .ok_or("\"job_proceed\" requires an integer \"offset\" from 0 to 2^53-1")?;
    let data = match object.get("data") {
        None => "",
        Some(Value::String(data)) => data,
        Some(_) => return Err("\"data\" must be a string".into()),
    };
    let proceed = match object.get("proceed") {
        None => false,
        Some(Value::Bool(proceed)) => *proceed,
        Some(_) => return Err("\"proceed\" must be a boolean".into()),
    };
    Ok(Page {
        token,
        declaration: declaration(object)?,
        offset,
        data,
        proceed,
    })
}

/// One `job_registration` report: `{ "job_id", "token", "operation_id",
/// "round", "attempt": "committed" | "refused" | "failed" }`.
struct RegistrationReport<'a> {
    token: &'a str,
    operation_id: &'a str,
    round: u32,
    attempt: Attempt,
}

fn registration_report(object: &Map<String, Value>) -> Result<RegistrationReport<'_>, String> {
    let text = |name: &str| {
        object
            .get(name)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("\"job_registration\" requires the string \"{name}\""))
    };
    let round = integer_field(object, "round")
        .and_then(|n| u32::try_from(n).ok())
        .filter(|round| *round > 0)
        .ok_or("\"job_registration\" requires the positive integer \"round\"")?;
    let attempt = match object.get("attempt").and_then(Value::as_str) {
        Some("committed") => Attempt::Committed,
        Some("refused") => Attempt::Refused,
        Some("failed") => Attempt::Failed,
        _ => return Err("\"attempt\" must be \"committed\", \"refused\" or \"failed\"".into()),
    };
    Ok(RegistrationReport {
        token: text("token")?,
        operation_id: text("operation_id")?,
        round,
        attempt,
    })
}

/// One `job_report` of a legacy body: `{ "job_id", "token", "progress"?: {
/// "completed", "total" }, "outcome"?: "succeeded" | "failed" }`, reporting
/// at least one of them.
struct LegacyReport<'a> {
    token: &'a str,
    progress: Option<Progress>,
    outcome: Option<LegacyOutcome>,
}

fn legacy_report(object: &Map<String, Value>) -> Result<LegacyReport<'_>, String> {
    let token = object
        .get("token")
        .and_then(Value::as_str)
        .ok_or("\"job_report\" requires the string \"token\" of the job's gate")?;
    let progress = match object.get("progress") {
        None => None,
        Some(Value::Object(progress)) => {
            let count = |name| integer_field(progress, name);
            match (count("completed"), count("total")) {
                (Some(completed), Some(total)) if completed <= total => {
                    Some(Progress { completed, total })
                }
                _ => {
                    return Err(
                        "\"progress\" must be { \"completed\", \"total\" } with completed within total"
                            .into(),
                    );
                }
            }
        }
        Some(_) => return Err("\"progress\" must be an object".into()),
    };
    let outcome = match object.get("outcome") {
        None => None,
        Some(Value::String(outcome)) if outcome == "succeeded" => Some(LegacyOutcome::Succeeded),
        Some(Value::String(outcome)) if outcome == "failed" => Some(LegacyOutcome::Failed),
        Some(_) => return Err("\"outcome\" must be \"succeeded\" or \"failed\"".into()),
    };
    if progress.is_none() && outcome.is_none() {
        return Err("\"job_report\" requires \"progress\" or \"outcome\"".into());
    }
    Ok(LegacyReport {
        token,
        progress,
        outcome,
    })
}

fn refused_page(job_id: u64, refused: ProceedError) -> (&'static str, String) {
    match refused {
        ProceedError::Unknown(unknown) => unknown_job(job_id, unknown),
        ProceedError::NotWaiting => (
            "gate_unavailable",
            format!("job {job_id} is not waiting at an open execution gate"),
        ),
        ProceedError::Mismatch => (
            "gate_mismatch",
            format!("the token does not name the execution gate of job {job_id}"),
        ),
        ProceedError::AlreadyDeclared => (
            "specification_declared",
            format!("job {job_id}'s specification is already declared"),
        ),
        ProceedError::Undeclared => (
            "specification_undeclared",
            format!("job {job_id}'s specification must be declared by its first page"),
        ),
        ProceedError::Exceeds(message) => ("limit_exceeded", message.into()),
        ProceedError::OutOfOrder { received } => (
            "specification_out_of_order",
            format!("the next page of job {job_id}'s specification starts at byte {received}"),
        ),
        ProceedError::TooLarge { declared } => (
            "specification_too_large",
            format!("job {job_id}'s specification was declared as {declared} bytes"),
        ),
        ProceedError::Incomplete { received, declared } => (
            "specification_incomplete",
            format!(
                "job {job_id} proceeds only with its complete specification: {received} of {declared} bytes"
            ),
        ),
        ProceedError::Unavailable { declared } => (
            "specification_unavailable",
            format!("the {declared} bytes of job {job_id}'s specification cannot be allocated"),
        ),
    }
}

const JOB_REQUESTS: [&str; 10] = [
    "job_submit",
    "job_query",
    "job_cancel",
    "job_release",
    "job_proceed",
    "job_registration",
    "job_report",
    "engine_query",
    "engine_drain",
    "engine_shutdown",
];

/// `jobs` is present only when the session was granted the capability.
fn respond(payload: &[u8], jobs: Option<&Jobs>, granted: Granted) -> Result<Value, Failure> {
    let object = parse_object(payload)?;
    let id = request_id(&object);
    let fail = |code, message: &str| Failure {
        code,
        message: message.into(),
        id,
    };
    let kind = message_type(&object).map_err(|failure| fail(failure.code, &failure.message))?;
    let required = |capability: &str| {
        fail(
            "unsupported_message",
            &format!("\"{kind}\" requires the negotiated \"{capability}\" capability"),
        )
    };
    let request_id = || {
        id.ok_or_else(|| {
            fail(
                "malformed_message",
                &format!("\"{kind}\" requires an integer \"id\" from 0 to 2^53-1"),
            )
        })
    };
    if JOB_REQUESTS.contains(&kind) {
        let Some(jobs) = jobs else {
            return Err(required(JOBS_CAPABILITY));
        };
        return job_request(kind, &object, request_id()?, jobs, granted);
    }
    #[cfg(target_os = "linux")]
    if recovery::REQUESTS.contains(&kind) {
        let (Some(jobs), true) = (jobs, granted.recovery) else {
            return Err(required(RECOVERY_CAPABILITY));
        };
        let Some(composition) = &jobs.recovery else {
            return Err(required(RECOVERY_CAPABILITY));
        };
        let id = request_id()?;
        let session = recovery::Session {
            store: composition.store,
            composition: composition.composition,
            engine: jobs.engine,
        };
        return session
            .respond(kind, &object, id)
            .map_err(|(code, message)| Failure {
                code,
                message,
                id: Some(id),
            });
    }
    match kind {
        "ping" => {
            let id = id.ok_or_else(|| {
                fail(
                    "malformed_message",
                    "\"ping\" requires an integer \"id\" from 0 to 2^53-1",
                )
            })?;
            let mut pong = json!({ "type": "pong", "id": id });
            match object.get("payload") {
                None => {}
                Some(Value::String(text)) => {
                    pong["payload"] = Value::String(text.clone());
                }
                Some(_) => {
                    return Err(fail("malformed_message", "\"payload\" must be a string"));
                }
            }
            Ok(pong)
        }
        "hello" => Err(fail(
            "unsupported_message",
            "the handshake has already completed",
        )),
        other => Err(fail(
            "unsupported_message",
            &format!("unsupported message type \"{other}\""),
        )),
    }
}

/// Runs one protocol session and returns the process exit status. `jobs` is
/// the job side of the job-qualification composition; the caller owns its
/// engine and shuts it down after the session ends.
pub fn serve(
    input: &mut impl Read,
    output: &mut impl Write,
    diagnostics: &mut impl Write,
    identity: &Identity,
    jobs: Option<&Jobs>,
) -> u8 {
    // Diagnostics are best effort: a closed stderr must not end the session.
    let _ = writeln!(
        diagnostics,
        "{}: protocol session started (protocol {PROTOCOL_VERSION})",
        identity.name
    );
    // `None` until the handshake; then what it granted.
    let mut session: Option<Granted> = None;
    let available = jobs.map(Jobs::offers).unwrap_or_default();
    loop {
        let fatal = match read_frame(input) {
            Ok(Frame::End) => {
                let _ = writeln!(diagnostics, "{}: input ended; exiting", identity.name);
                return 0;
            }
            Ok(Frame::Message(payload)) if session.is_none() => {
                match handshake(&payload, identity, available) {
                    Ok((hello, granted)) => {
                        session = Some(granted);
                        match write_frame(output, &hello) {
                            Ok(()) => continue,
                            Err(e) => return output_failed(diagnostics, identity, &e),
                        }
                    }
                    Err(failure) => failure,
                }
            }
            Ok(Frame::Message(payload)) => {
                let granted = session.unwrap_or_default();
                let granted_jobs = jobs.filter(|_| granted.jobs);
                let reply = respond(&payload, granted_jobs, granted).unwrap_or_else(|failure| {
                    let _ = writeln!(
                        diagnostics,
                        "{}: rejected message: {}: {}",
                        identity.name, failure.code, failure.message
                    );
                    error_message(&failure)
                });
                match write_frame(output, &reply) {
                    Ok(()) => continue,
                    Err(e) => return output_failed(diagnostics, identity, &e),
                }
            }
            Err(ReadError::Fatal(failure)) => failure,
            Err(ReadError::Io(e)) => {
                let _ = writeln!(diagnostics, "{}: input failed: {e}", identity.name);
                return 1;
            }
        };
        let _ = writeln!(
            diagnostics,
            "{}: protocol session failed: {}: {}",
            identity.name, fatal.code, fatal.message
        );
        // The peer may already be gone; the exit status still reports the failure.
        let _ = write_frame(output, &error_message(&fatal));
        return 1;
    }
}

fn output_failed(diagnostics: &mut impl Write, identity: &Identity, e: &io::Error) -> u8 {
    let _ = writeln!(diagnostics, "{}: output failed: {e}", identity.name);
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use crate::jobs::Limits;

    const IDENTITY: Identity = Identity {
        name: "creatorcrate-native-worker",
        version: "0.1.0",
        target: "test-target",
        profile: "debug",
    };

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(payload);
        out
    }

    fn json_frame(value: Value) -> Vec<u8> {
        frame(&serde_json::to_vec(&value).unwrap())
    }

    fn hello() -> Vec<u8> {
        json_frame(json!({ "type": "hello", "protocol": PROTOCOL_VERSION }))
    }

    /// Delivers at most `step` bytes per read to exercise partial reads.
    struct Trickle<'a> {
        data: &'a [u8],
        step: usize,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.step.min(buf.len()).min(self.data.len());
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    /// Splits worker output into decoded frames, failing on any stray byte.
    fn decode(mut out: &[u8]) -> Vec<Value> {
        let mut messages = Vec::new();
        while !out.is_empty() {
            assert!(out.len() >= HEADER_BYTES, "stray bytes on output");
            let len = u32::from_be_bytes(out[..HEADER_BYTES].try_into().unwrap()) as usize;
            assert!(len <= MAX_MESSAGE_BYTES);
            let end = HEADER_BYTES + len;
            messages.push(serde_json::from_slice(&out[HEADER_BYTES..end]).unwrap());
            out = &out[end..];
        }
        messages
    }

    fn session_with(input: &mut impl Read) -> (u8, Vec<Value>, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = serve(input, &mut out, &mut err, &IDENTITY, None);
        (code, decode(&out), String::from_utf8(err).unwrap())
    }

    fn session(input: &[u8]) -> (u8, Vec<Value>, String) {
        session_with(&mut &input[..])
    }

    /// A session with a job engine that has no execution threads, so every
    /// admitted job stays queued, no input is ever opened and replies are
    /// deterministic.
    #[cfg(target_os = "linux")]
    fn job_session(input: &[u8], waiting_jobs: usize) -> (u8, Vec<Value>) {
        job_session_with(input, waiting_jobs, None)
    }

    #[cfg(target_os = "linux")]
    fn job_session_with(
        input: &[u8],
        waiting_jobs: usize,
        codec: Option<&Arc<Codec>>,
    ) -> (u8, Vec<Value>) {
        let roots = crate::staging::tests::Roots::new();
        let engine = Engine::new(Limits {
            execution_threads: 0,
            waiting_jobs,
            ..Limits::QUALIFICATION
        })
        .unwrap();
        let mut out = Vec::new();
        let jobs = Jobs {
            engine: &engine,
            staging: Some(&roots.staging),
            codec,
            recovery: None,
            gated: false,
        };
        let code = serve(
            &mut &input[..],
            &mut out,
            &mut io::sink(),
            &IDENTITY,
            Some(&jobs),
        );
        engine.join();
        (code, decode(&out))
    }

    #[cfg(target_os = "linux")]
    fn jobs_hello() -> Vec<u8> {
        json_frame(json!({ "type": "hello", "protocol": 2, "capabilities": ["other", "jobs"] }))
    }

    #[cfg(target_os = "linux")]
    fn stage_job(project: &str) -> Value {
        json!({ "kind": "stage_file", "project": project, "input": "inputs/a.bin" })
    }

    #[cfg(target_os = "linux")]
    fn submit(id: u64, submission: u64, project: &str) -> Vec<u8> {
        json_frame(json!({
            "type": "job_submit",
            "id": id,
            "submission": submission,
            "job": stage_job(project),
        }))
    }

    fn concat(frames: &[Vec<u8>]) -> Vec<u8> {
        frames.concat()
    }

    fn assert_error(message: &Value, code: &str, id: Value) {
        assert_eq!(message["type"], "error");
        assert_eq!(message["code"], code);
        assert_eq!(message["id"], id);
        assert!(message["message"].as_str().is_some_and(|m| !m.is_empty()));
    }

    #[test]
    fn handshake_reports_protocol_and_identity() {
        let (code, messages, err) = session(&hello());
        assert_eq!(code, 0);
        assert_eq!(
            messages,
            [json!({
                "type": "hello",
                "protocol": 2,
                "worker": {
                    "name": "creatorcrate-native-worker",
                    "version": "0.1.0",
                    "target": "test-target",
                    "profile": "debug",
                },
            })]
        );
        assert!(err.contains("protocol session started"));
        assert!(err.contains("input ended"));
    }

    #[test]
    fn empty_input_ends_cleanly_without_output() {
        let (code, messages, _) = session(&[]);
        assert_eq!(code, 0);
        assert!(messages.is_empty());
    }

    #[test]
    fn incompatible_protocol_is_fatal() {
        // Protocol 1 lacked the execution gate; only the exact version is spoken.
        for protocol in [0, 1, 3] {
            let input = concat(&[
                json_frame(json!({ "type": "hello", "protocol": protocol })),
                hello(),
            ]);
            let (code, messages, err) = session(&input);
            assert_eq!(code, 1);
            assert_eq!(messages.len(), 1);
            assert_error(&messages[0], "incompatible_protocol", Value::Null);
            assert!(err.contains("incompatible_protocol"));
        }
    }

    #[test]
    fn handshake_must_come_first_and_be_well_formed() {
        let cases = [
            (json!({ "type": "ping", "id": 1 }), "handshake_required"),
            (json!({ "type": "hello" }), "malformed_message"),
            (
                json!({ "type": "hello", "protocol": "1" }),
                "malformed_message",
            ),
            (
                json!({ "type": "hello", "protocol": 1.5 }),
                "malformed_message",
            ),
            (json!({ "protocol": 1 }), "malformed_message"),
            (json!([1]), "malformed_message"),
        ];
        for (message, expected) in cases {
            let (code, messages, _) = session(&json_frame(message));
            assert_eq!(code, 1);
            assert_eq!(messages.len(), 1);
            assert_error(&messages[0], expected, Value::Null);
        }
    }

    #[test]
    fn ping_is_answered_with_matching_id_and_payload() {
        let input = concat(&[
            hello(),
            json_frame(json!({ "type": "ping", "id": 7 })),
            json_frame(json!({ "type": "ping", "id": 0, "payload": "abc", "extra": true })),
            json_frame(json!({ "type": "ping", "id": MAX_REQUEST_ID })),
        ]);
        let (code, messages, _) = session(&input);
        assert_eq!(code, 0);
        assert_eq!(messages[1], json!({ "type": "pong", "id": 7 }));
        assert_eq!(
            messages[2],
            json!({ "type": "pong", "id": 0, "payload": "abc" })
        );
        assert_eq!(messages[3], json!({ "type": "pong", "id": MAX_REQUEST_ID }));
    }

    #[test]
    fn partial_reads_are_reassembled() {
        let input = concat(&[hello(), json_frame(json!({ "type": "ping", "id": 3 }))]);
        for step in [1, 2, 3, 5] {
            let (code, messages, _) = session_with(&mut Trickle { data: &input, step });
            assert_eq!(code, 0);
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[1], json!({ "type": "pong", "id": 3 }));
        }
    }

    #[test]
    fn frame_of_exactly_the_limit_is_accepted_and_echoed() {
        let skeleton = serde_json::to_vec(&json!({ "type": "ping", "id": 1, "payload": "" }))
            .unwrap()
            .len();
        let payload = "x".repeat(MAX_MESSAGE_BYTES - skeleton);
        let request = json_frame(json!({ "type": "ping", "id": 1, "payload": payload }));
        assert_eq!(request.len(), HEADER_BYTES + MAX_MESSAGE_BYTES);
        let mut out = Vec::new();
        let code = serve(
            &mut &concat(&[hello(), request])[..],
            &mut out,
            &mut io::sink(),
            &IDENTITY,
            None,
        );
        assert_eq!(code, 0);
        let messages = decode(&out);
        assert_eq!(
            messages[1]["payload"].as_str().unwrap().len(),
            payload.len()
        );
        let hello_len = HEADER_BYTES + serde_json::to_vec(&messages[0]).unwrap().len();
        assert_eq!(out.len() - hello_len, HEADER_BYTES + MAX_MESSAGE_BYTES);
    }

    #[test]
    fn oversized_frame_is_rejected_from_its_header() {
        for len in [MAX_MESSAGE_BYTES as u32 + 1, u32::MAX] {
            // Only the header is supplied: rejection must not wait for or buffer the payload.
            let input = concat(&[hello(), len.to_be_bytes().to_vec()]);
            let (code, messages, err) = session(&input);
            assert_eq!(code, 1);
            assert_eq!(messages.len(), 2);
            assert_error(&messages[1], "message_too_large", Value::Null);
            assert!(err.contains("message_too_large"));
        }
    }

    #[test]
    fn truncated_input_is_fatal() {
        let ping = json_frame(json!({ "type": "ping", "id": 1 }));
        for cut in [1, 3, HEADER_BYTES, HEADER_BYTES + 2, ping.len() - 1] {
            let input = concat(&[hello(), ping[..cut].to_vec()]);
            let (code, messages, _) = session(&input);
            assert_eq!(code, 1);
            assert_eq!(messages.len(), 2);
            assert_error(&messages[1], "truncated_message", Value::Null);
        }
    }

    #[test]
    fn malformed_and_unsupported_messages_do_not_end_the_session() {
        let input = concat(&[
            hello(),
            frame(b"not json"),
            frame(b""),
            frame(&[0xff, 0xfe]),
            json_frame(json!("text")),
            json_frame(json!({ "id": 4 })),
            json_frame(json!({ "type": "ping" })),
            json_frame(json!({ "type": "ping", "id": -1 })),
            json_frame(json!({ "type": "ping", "id": MAX_REQUEST_ID + 1 })),
            json_frame(json!({ "type": "ping", "id": 5, "payload": 9 })),
            json_frame(json!({ "type": "frobnicate", "id": 6 })),
            json_frame(json!({ "type": "hello", "protocol": 2 })),
            json_frame(json!({ "type": "ping", "id": 8 })),
        ]);
        let (code, messages, err) = session(&input);
        assert_eq!(code, 0);
        assert_eq!(messages.len(), 13);
        for message in &messages[1..5] {
            assert_error(message, "malformed_message", Value::Null);
        }
        assert_error(&messages[5], "malformed_message", json!(4));
        for message in &messages[6..9] {
            assert_error(message, "malformed_message", Value::Null);
        }
        assert_error(&messages[9], "malformed_message", json!(5));
        assert_error(&messages[10], "unsupported_message", json!(6));
        assert_error(&messages[11], "unsupported_message", Value::Null);
        assert_eq!(messages[12], json!({ "type": "pong", "id": 8 }));
        assert!(err.contains("rejected message: unsupported_message"));
    }

    #[test]
    fn request_ids_must_be_written_as_non_negative_integers() {
        let invalid = [
            "9007199254740990.5",
            "9007199254740990.0",
            "1.0",
            "1e0",
            "1E2",
            "-0",
            "-1",
            "9007199254740992",
            "18446744073709551616",
            "\"1\"",
            "null",
        ];
        let mut input = hello();
        for id in invalid {
            input.extend(frame(format!(r#"{{"type":"ping","id":{id}}}"#).as_bytes()));
        }
        for id in ["0", "9007199254740991"] {
            input.extend(frame(format!(r#"{{"type":"ping","id":{id}}}"#).as_bytes()));
        }
        let (code, messages, _) = session(&input);
        assert_eq!(code, 0);
        assert_eq!(messages.len(), 1 + invalid.len() + 2);
        for message in &messages[1..=invalid.len()] {
            assert_error(message, "malformed_message", Value::Null);
        }
        assert_eq!(
            messages[invalid.len() + 1],
            json!({ "type": "pong", "id": 0 })
        );
        assert_eq!(
            messages[invalid.len() + 2],
            json!({ "type": "pong", "id": MAX_REQUEST_ID })
        );
    }

    #[test]
    fn escaped_lone_surrogate_is_rejected() {
        let input = concat(&[
            hello(),
            frame(br#"{"type":"ping","id":1,"payload":"\ud800"}"#),
            frame(r#"{"type":"ping","id":2,"payload":"é漢😀"}"#.as_bytes()),
        ]);
        let (code, messages, _) = session(&input);
        assert_eq!(code, 0);
        assert_error(&messages[1], "malformed_message", Value::Null);
        assert_eq!(
            messages[2],
            json!({ "type": "pong", "id": 2, "payload": "é漢😀" })
        );
    }

    #[test]
    fn oversized_response_is_replaced_by_an_error() {
        let mut out = Vec::new();
        let big = json!({ "type": "pong", "id": 2, "payload": "x".repeat(MAX_MESSAGE_BYTES) });
        write_frame(&mut out, &big).unwrap();
        let messages = decode(&out);
        assert_error(&messages[0], "message_too_large", json!(2));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn job_capability_is_granted_only_when_requested_from_an_engine() {
        let query = json_frame(json!({ "type": "job_query", "id": 1, "job_id": 1 }));
        let ping = json_frame(json!({ "type": "ping", "id": 2 }));

        // The original worker mode grants nothing, even when asked.
        let (code, messages, _) = session(&concat(&[jobs_hello(), query.clone(), ping.clone()]));
        assert_eq!(code, 0);
        assert_eq!(messages[0]["capabilities"], json!([]));
        assert_error(&messages[1], "unsupported_message", json!(1));
        assert_eq!(messages[2], json!({ "type": "pong", "id": 2 }));

        // An engine without the requested capability is not usable either,
        // and the hello reply keeps its original shape.
        let (code, messages) = job_session(&concat(&[hello(), query.clone(), ping.clone()]), 16);
        assert_eq!(code, 0);
        assert!(messages[0].get("capabilities").is_none());
        assert_error(&messages[1], "unsupported_message", json!(1));
        assert_eq!(messages[2], json!({ "type": "pong", "id": 2 }));

        let unrelated =
            json_frame(json!({ "type": "hello", "protocol": 2, "capabilities": ["other"] }));
        let (_, messages) = job_session(&concat(&[unrelated, query.clone()]), 16);
        assert_eq!(messages[0]["capabilities"], json!([]));
        assert_error(&messages[1], "unsupported_message", json!(1));

        let (code, messages) = job_session(&concat(&[jobs_hello(), query, ping]), 16);
        assert_eq!(code, 0);
        assert_eq!(messages[0]["capabilities"], json!(["jobs"]));
        assert_error(&messages[1], "unknown_job", json!(1));
        assert_eq!(messages[2], json!({ "type": "pong", "id": 2 }));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn malformed_capabilities_fail_the_handshake() {
        for capabilities in [json!("jobs"), json!([1]), json!({}), json!(vec!["x"; 17])] {
            let request = json!({ "type": "hello", "protocol": 2, "capabilities": capabilities });
            let (code, messages) = job_session(&json_frame(request), 16);
            assert_eq!(code, 1);
            assert_eq!(messages.len(), 1);
            assert_error(&messages[0], "malformed_message", Value::Null);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn job_requests_are_answered_from_the_engine() {
        let request = |value: Value| json_frame(value);
        let input = concat(&[
            jobs_hello(),
            submit(1, 10, "p"),
            submit(2, 10, "p"),
            submit(3, 11, "q"),
            submit(4, 12, "r"),
            request(json!({ "type": "job_query", "id": 5, "job_id": 1 })),
            request(json!({ "type": "job_query", "id": 6, "job_id": 99 })),
            request(json!({ "type": "job_cancel", "id": 7, "job_id": 1 })),
            request(json!({ "type": "engine_query", "id": 8 })),
            request(json!({ "type": "engine_drain", "id": 9 })),
            submit(10, 13, "s"),
            request(json!({ "type": "engine_shutdown", "id": 11 })),
            request(json!({ "type": "job_query", "id": 12, "job_id": 2 })),
            request(json!({ "type": "ping", "id": 13 })),
        ]);
        let (code, messages) = job_session(&input, 2);
        assert_eq!(code, 0);
        let queued = |id: u64, job_id: u64, project: &str| {
            json!({
                "type": "job", "id": id, "job_id": job_id, "kind": "stage_file",
                "project": project, "state": "queued", "stop_requested": false,
                "progress": { "completed": 0, "total": 0 },
            })
        };
        assert_eq!(messages[1], queued(1, 1, "p"));
        assert_error(&messages[2], "duplicate_submission", json!(2));
        assert!(messages[2].get("job_id").is_none());
        assert_eq!(messages[3], queued(3, 2, "q"));
        assert_error(&messages[4], "capacity_reached", json!(4));
        assert!(messages[4].get("job_id").is_none());
        assert_eq!(messages[5], queued(5, 1, "p"));
        assert_error(&messages[6], "unknown_job", json!(6));
        assert_eq!(messages[7]["state"], "cancelled");
        assert_eq!(messages[7]["job_id"], 1);
        assert_eq!(
            messages[8],
            json!({
                "type": "engine", "id": 8, "admission": "open", "queued": 1,
                "running": 0, "stopping": 0, "retained": 1, "codec_active": 0,
                "settled": false,
            })
        );
        assert_eq!(messages[9]["admission"], "draining");
        assert_error(&messages[10], "admission_closed", json!(10));
        assert_eq!(messages[11]["admission"], "stopping");
        assert_eq!(messages[11]["queued"], 0);
        assert_eq!(messages[11]["settled"], true);
        assert_eq!(messages[12]["state"], "cancelled");
        assert_eq!(messages[13], json!({ "type": "pong", "id": 13 }));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn duplicate_submissions_never_name_a_job_on_the_wire() {
        let other_contents = json_frame(json!({
            "type": "job_submit", "id": 4, "submission": 10,
            "job": { "kind": "stage_file", "project": "p", "input": "other.bin", "verify": true },
        }));
        let input = concat(&[
            jobs_hello(),
            submit(1, 10, "p"),
            submit(2, 10, "p"),
            submit(3, 10, "other"),
            other_contents,
            submit(5, 9, "p"),
            submit(6, 11, ""),
            submit(7, 11, "q"),
            json_frame(json!({ "type": "engine_query", "id": 8 })),
        ]);
        let (code, messages) = job_session(&input, 16);
        assert_eq!(code, 0);
        assert_eq!(messages[1]["job_id"], 1);
        for (n, message) in messages[2..=5].iter().enumerate() {
            assert_error(message, "duplicate_submission", json!(n + 2));
            assert!(message.get("job_id").is_none(), "{message}");
        }
        // The invalid submission did not consume its number.
        assert_error(&messages[6], "malformed_message", json!(6));
        assert_eq!(messages[7]["job_id"], 2);
        assert_eq!(messages[8]["queued"], 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn invalid_job_requests_are_rejected_before_admission() {
        let job = |fields: Value| {
            let mut job = stage_job("p");
            for (key, value) in fields.as_object().unwrap() {
                job[key] = value.clone();
            }
            json_frame(json!({ "type": "job_submit", "id": 1, "submission": 1, "job": job }))
        };
        let cases = [
            (
                json_frame(json!({ "type": "engine_query" })),
                "malformed_message",
                Value::Null,
            ),
            (
                json_frame(json!({ "type": "job_submit", "id": 1, "job": {} })),
                "malformed_message",
                json!(1),
            ),
            (
                json_frame(json!({ "type": "job_submit", "id": 1, "submission": -1, "job": {} })),
                "malformed_message",
                json!(1),
            ),
            (
                json_frame(json!({ "type": "job_submit", "id": 1, "submission": 1, "job": [] })),
                "malformed_message",
                json!(1),
            ),
            (
                job(json!({ "kind": "archive" })),
                "unsupported_job",
                json!(1),
            ),
            // The synthetic WP 2.1 workload is no longer on the wire.
            (
                job(json!({ "kind": "qualification_steps", "steps": 1, "step_ms": 0 })),
                "unsupported_job",
                json!(1),
            ),
            (job(json!({ "kind": 3 })), "malformed_message", json!(1)),
            (job(json!({ "project": 3 })), "malformed_message", json!(1)),
            (job(json!({ "project": "" })), "malformed_message", json!(1)),
            (job(json!({ "input": 3 })), "malformed_message", json!(1)),
            (job(json!({ "input": null })), "malformed_message", json!(1)),
            (
                job(json!({ "verify": "yes" })),
                "malformed_message",
                json!(1),
            ),
            // A request cannot reach outside the composition's input root.
            (
                job(json!({ "input": "/etc/passwd" })),
                "malformed_message",
                json!(1),
            ),
            (
                job(json!({ "input": "../work/x" })),
                "malformed_message",
                json!(1),
            ),
            (
                job(json!({ "input": "a/../../x" })),
                "malformed_message",
                json!(1),
            ),
            (job(json!({ "input": "" })), "malformed_message", json!(1)),
            (
                job(json!({ "input": "a/".repeat(600) })),
                "malformed_message",
                json!(1),
            ),
            (
                json_frame(json!({ "type": "job_query", "id": 2 })),
                "malformed_message",
                json!(2),
            ),
            (
                json_frame(json!({ "type": "job_cancel", "id": 2, "job_id": "1" })),
                "malformed_message",
                json!(2),
            ),
        ];
        let mut input = jobs_hello();
        for (frame, _, _) in &cases {
            input.extend_from_slice(frame);
        }
        input.extend(json_frame(json!({ "type": "engine_query", "id": 3 })));
        let (code, messages) = job_session(&input, 16);
        assert_eq!(code, 0);
        for (n, (_, expected, id)) in cases.iter().enumerate() {
            assert_error(&messages[n + 1], expected, id.clone());
        }
        // Nothing was admitted.
        assert_eq!(messages[cases.len() + 1]["queued"], 0);
        assert_eq!(messages[cases.len() + 1]["retained"], 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn root_and_output_fields_in_a_request_grant_no_authority() {
        // Unknown fields are ignored, so a request naming its own roots or
        // output is admitted exactly like one that does not, and only the
        // composition's roots are ever used.
        let job = json!({
            "kind": "stage_file", "project": "p", "input": "a.bin",
            "root": "/", "input_root": "/etc", "workspace": "/tmp", "output": "/srv/out",
        });
        let input = concat(&[
            jobs_hello(),
            json_frame(json!({ "type": "job_submit", "id": 1, "submission": 1, "job": job })),
        ]);
        let (code, messages) = job_session(&input, 16);
        assert_eq!(code, 0);
        assert_eq!(messages[1]["kind"], "stage_file");
        assert_eq!(messages[1]["state"], "queued");
        assert!(messages[1].get("input").is_none());
    }

    #[cfg(target_os = "linux")]
    fn archive_job(fields: Value) -> Value {
        let mut job = json!({
            "kind": "archive", "project": "p", "format": "cbz",
            "entries": [{ "input": "pages/001.jpg", "name": "001.jpg" },
                        { "input": "pages/002.jpg", "name": "002.jpg" }],
        });
        for (key, value) in fields.as_object().unwrap() {
            job[key] = value.clone();
        }
        job
    }

    #[cfg(target_os = "linux")]
    fn codec() -> Arc<Codec> {
        Arc::new(crate::codec::tests::script(
            "exit 1",
            std::time::Duration::from_secs(1),
        ))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn archive_jobs_are_admitted_only_with_a_codec_and_validated_first() {
        let submit = |n: u64, job: Value| {
            json_frame(json!({ "type": "job_submit", "id": n, "submission": n, "job": job }))
        };
        let too_many: Vec<Value> = (0..=crate::archive::MAX_ENTRIES)
            .map(|n| json!({ "input": "a", "name": format!("{n}") }))
            .collect();
        let rejected = [
            json!({ "format": null }),
            json!({ "format": "rar" }),
            json!({ "format": "7z" }),
            json!({ "format": "cb7" }),
            json!({ "entries": {} }),
            json!({ "entries": [] }),
            json!({ "entries": too_many }),
            json!({ "entries": [{ "input": "a" }] }),
            json!({ "entries": [{ "input": 1, "name": "a" }] }),
            json!({ "entries": [{ "input": "../a", "name": "a" }] }),
            json!({ "entries": [{ "input": "/a", "name": "a" }] }),
            json!({ "entries": [{ "input": "a", "name": "../a" }] }),
            json!({ "entries": [{ "input": "a", "name": "/a" }] }),
            json!({ "entries": [{ "input": "a", "name": "a\\b" }] }),
            json!({ "entries": [{ "input": "a", "name": "dir/" }] }),
            json!({ "entries": [{ "input": "a", "name": "Page.jpg" },
                                { "input": "b", "name": "page.JPG" }] }),
            json!({ "verify": 1 }),
        ];
        let mut input = jobs_hello();
        for (n, fields) in rejected.iter().enumerate() {
            input.extend(submit(n as u64 + 1, archive_job(fields.clone())));
        }
        let accepted = archive_job(json!({
            "format": "zip", "verify": true,
            // Fields naming programs, scripts, roots or outputs grant nothing.
            "program": "/bin/sh", "adapter": "/tmp/evil.js", "operation": "shell",
            "root": "/", "workspace": "/tmp", "output": "/srv/out",
        }));
        input.extend(submit(100, accepted));
        input.extend(json_frame(json!({ "type": "engine_query", "id": 101 })));
        let (code, messages) = job_session_with(&input, 16, Some(&codec()));
        assert_eq!(code, 0);
        for n in 0..rejected.len() {
            assert_error(&messages[n + 1], "malformed_message", json!(n + 1));
        }
        let admitted = &messages[rejected.len() + 1];
        assert_eq!(admitted["kind"], "archive");
        assert_eq!(admitted["state"], "queued");
        assert_eq!(messages[rejected.len() + 2]["queued"], 1);

        // Without the codec composition the kind exists but is unsupported.
        let input = concat(&[jobs_hello(), submit(1, archive_job(json!({})))]);
        let (_, messages) = job_session(&input, 16);
        assert_error(&messages[1], "unsupported_job", json!(1));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn watermark_jobs_are_admitted_only_with_a_codec_and_validated_first() {
        let submit = |n: u64, job: Value| {
            json_frame(json!({ "type": "job_submit", "id": n, "submission": n, "job": job }))
        };
        let watermark_job = |fields: Value| {
            let mut job = json!({
                "kind": "watermark", "project": "p", "watermark": "wm/logo.png",
                "options": { "position": "br", "opacity": 0.65 },
                "images": [{ "input": "a.jpg", "format": "webp" },
                           { "input": "b.png", "format": "jpeg", "max_dimension": 1100 }],
            });
            for (key, value) in fields.as_object().unwrap() {
                job[key] = value.clone();
            }
            job
        };
        let rejected = [
            json!({ "watermark": null }),
            json!({ "watermark": "../logo.png" }),
            json!({ "images": [] }),
            json!({ "images": [{ "input": "/etc/passwd", "format": "png" }] }),
            json!({ "images": [{ "input": "a.png", "format": "tiff" }] }),
            json!({ "options": { "watermarkPath": "/srv/logo.png" } }),
            json!({ "options": { "opacity": 2 } }),
        ];
        let mut input = jobs_hello();
        for (n, fields) in rejected.iter().enumerate() {
            input.extend(submit(n as u64 + 1, watermark_job(fields.clone())));
        }
        // Fields naming programs, roots or outputs grant nothing.
        let accepted = watermark_job(json!({
            "program": "/bin/sh", "operation": "shell", "root": "/", "output": "/srv/out",
        }));
        input.extend(submit(100, accepted));
        let (code, messages) = job_session_with(&input, 16, Some(&codec()));
        assert_eq!(code, 0);
        for n in 0..rejected.len() {
            assert_error(&messages[n + 1], "malformed_message", json!(n + 1));
        }
        let admitted = &messages[rejected.len() + 1];
        assert_eq!(admitted["kind"], "watermark");
        assert_eq!(admitted["state"], "queued");

        let input = concat(&[jobs_hello(), submit(1, watermark_job(json!({})))]);
        let (_, messages) = job_session(&input, 16);
        assert_error(&messages[1], "unsupported_job", json!(1));
    }

    #[test]
    fn failed_jobs_report_their_failure() {
        let job = Snapshot {
            id: 4,
            kind: "stage_file",
            project: "p".into(),
            state: JobState::Failed("boom".into()),
            stop_requested: false,
            progress: Default::default(),
            result: None,
            gate: None,
        };
        let reply = job_reply(9, &job);
        assert_eq!(reply["state"], "failed");
        assert_eq!(reply["failure"], "boom");
        assert!(
            job_reply(
                9,
                &Snapshot {
                    state: JobState::Succeeded,
                    ..job
                }
            )
            .get("failure")
            .is_none()
        );
    }

    /// The execution gate over the wire: a gated job admitted directly (the
    /// production composition's kinds need its database and roots, see
    /// `recovery::job`), then paged, refused and authorized by `job_proceed`.
    #[cfg(target_os = "linux")]
    #[test]
    fn job_proceed_delivers_a_bounded_specification_and_authorizes_execution() {
        use crate::jobs::Specification;
        use std::sync::Mutex;
        use std::time::{Duration, Instant};

        let engine = Engine::new(Limits {
            execution_threads: 1,
            specification_bytes: 16,
            affected_paths: 4,
            ..Limits::QUALIFICATION
        })
        .unwrap();
        let ran: Arc<Mutex<Option<Option<Specification>>>> = Arc::default();
        let recorded = Arc::clone(&ran);
        let declared = Declared { bytes: 9, paths: 2 };
        let work = Work::Test(Box::new(move |execution| {
            *recorded.lock().unwrap() = Some(execution.specification());
            Ok(())
        }));
        engine.submit_gated(1, "p", work).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let token = loop {
            if let Some(GateView::Waiting { token, .. }) = engine.status(1).unwrap().gate {
                break token;
            }
            assert!(Instant::now() < deadline, "the job never reached its gate");
            std::thread::sleep(Duration::from_millis(1));
        };
        let proceed = |id: u64, fields: Value| {
            let mut request = json!({ "type": "job_proceed", "id": id, "job_id": 1 });
            for (key, value) in fields.as_object().unwrap() {
                request[key] = value.clone();
            }
            json_frame(request)
        };
        let spec = json!({ "bytes": 9, "paths": 2 });
        let input = concat(&[
            json_frame(json!({ "type": "hello", "protocol": 2, "capabilities": ["jobs"] })),
            json_frame(json!({ "type": "job_query", "id": 1, "job_id": 1 })),
            proceed(2, json!({ "token": "0".repeat(32), "specification": spec, "offset": 0, "data": "{\"a\":" })),
            proceed(3, json!({ "token": token, "offset": 0, "data": "{\"a\":" })),
            proceed(4, json!({ "token": token, "specification": { "bytes": 17 }, "offset": 0 })),
            proceed(5, json!({ "token": token, "specification": { "paths": 5 }, "offset": 0 })),
            proceed(6, json!({ "token": token, "specification": { "bytes": -1 }, "offset": 0 })),
            proceed(7, json!({ "token": token, "specification": spec, "offset": 0, "data": "{\"a\":" })),
            proceed(8, json!({ "token": token, "specification": spec, "offset": 5, "data": "[1]}" })),
            proceed(9, json!({ "token": token, "offset": 0, "data": "{\"a\":" })),
            proceed(10, json!({ "token": token, "offset": 5, "data": "[1,2]}" })),
            proceed(11, json!({ "token": token, "offset": 5, "proceed": true })),
            proceed(12, json!({ "token": token, "offset": 5, "data": 7 })),
            proceed(13, json!({ "token": token, "offset": 5, "data": "[1]}", "proceed": true })),
            proceed(14, json!({ "token": token, "offset": 9, "proceed": true })),
            // The production composition admits no qualification workload,
            // and no submission declares a specification.
            json_frame(json!({
                "type": "job_submit", "id": 15, "submission": 2,
                "job": stage_job("p"),
            })),
            json_frame(json!({
                "type": "job_submit", "id": 16, "submission": 2,
                "job": stage_job("p"), "specification": spec,
            })),
        ]);
        let jobs = Jobs {
            engine: &engine,
            staging: None,
            codec: None,
            recovery: None,
            gated: true,
        };
        let mut out = Vec::new();
        let code = serve(
            &mut &input[..],
            &mut out,
            &mut io::sink(),
            &IDENTITY,
            Some(&jobs),
        );
        assert_eq!(code, 0);
        engine.join();
        let messages = decode(&out);
        assert_eq!(messages.len(), 17);
        // Selected, the gate waits undeclared.
        assert_eq!(
            messages[1]["gate"],
            json!({ "state": "waiting", "token": token, "received": 0 })
        );
        assert_eq!(messages[1]["state"], "running");
        assert_error(&messages[2], "gate_mismatch", json!(2));
        assert_error(&messages[3], "specification_undeclared", json!(3));
        assert_error(&messages[4], "limit_exceeded", json!(4));
        assert_error(&messages[5], "limit_exceeded", json!(5));
        assert_error(&messages[6], "malformed_message", json!(6));
        assert_eq!(
            messages[7]["gate"],
            json!({ "state": "waiting", "token": token, "bytes": 9, "paths": 2, "received": 5 })
        );
        assert_error(&messages[8], "specification_declared", json!(8));
        assert_error(&messages[9], "specification_out_of_order", json!(9));
        assert_error(&messages[10], "specification_too_large", json!(10));
        assert_error(&messages[11], "specification_incomplete", json!(11));
        assert_error(&messages[12], "malformed_message", json!(12));
        assert_eq!(messages[13]["gate"], json!({ "state": "authorized" }));
        assert_error(&messages[14], "gate_unavailable", json!(14));
        assert_error(&messages[15], "unsupported_job", json!(15));
        assert_error(&messages[16], "malformed_message", json!(16));
        assert_eq!(
            ran.lock().unwrap().take(),
            Some(Some(Specification {
                declared,
                bytes: b"{\"a\":[1]}".to_vec()
            }))
        );
    }

    /// The wire form of a legacy body: admitted only gated, and its report.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_legacy_body_is_admitted_only_gated_and_reported_by_job_report() {
        let engine = Engine::new(Limits {
            execution_threads: 0,
            ..Limits::QUALIFICATION
        })
        .unwrap();
        let jobs = |gated| Jobs {
            engine: &engine,
            staging: None,
            codec: None,
            recovery: None,
            gated,
        };
        let submitted = |gated, job: Value| {
            let request = json!({ "job": job });
            submitted_work(request.as_object().unwrap(), &jobs(gated), Granted::default())
                .map(|(project, work)| (project, work.kind()))
        };
        let convert = json!({ "kind": "legacy_convert", "project": "7" });
        assert_eq!(submitted(false, convert.clone()).unwrap_err().0, "unsupported_job");
        assert_eq!(
            submitted(true, convert).unwrap(),
            ("7".to_owned(), "legacy_convert")
        );
        assert_eq!(
            submitted(true, json!({ "kind": "legacy_workflow_prompt", "project": "7" })).unwrap(),
            ("7".to_owned(), "legacy_workflow_prompt")
        );
        assert_eq!(
            submitted(true, json!({ "kind": "legacy_archive", "project": "7" })).unwrap_err().0,
            "unsupported_job"
        );

        let report = |fields: Value| {
            legacy_report(fields.as_object().unwrap())
                .map(|report| (report.token.to_owned(), report.progress, report.outcome))
        };
        assert_eq!(
            report(json!({ "token": "t", "progress": { "completed": 1, "total": 2 } })),
            Ok(("t".to_owned(), Some(Progress { completed: 1, total: 2 }), None))
        );
        assert_eq!(
            report(json!({ "token": "t", "outcome": "failed" })),
            Ok(("t".to_owned(), None, Some(LegacyOutcome::Failed)))
        );
        for malformed in [
            json!({ "token": "t" }),
            json!({ "progress": { "completed": 1, "total": 2 } }),
            json!({ "token": "t", "progress": { "completed": 3, "total": 2 } }),
            json!({ "token": "t", "outcome": "cancelled" }),
        ] {
            assert!(report(malformed).is_err());
        }
        engine.join();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_session_without_gates_refuses_a_declared_specification() {
        let (code, messages) = job_session(
            &concat(&[
                jobs_hello(),
                json_frame(json!({
                    "type": "job_submit", "id": 1, "submission": 1,
                    "job": stage_job("p"), "specification": { "bytes": 1 },
                })),
                json_frame(json!({
                    "type": "job_proceed", "id": 2, "job_id": 1, "token": "x", "offset": 0,
                })),
            ]),
            16,
        );
        assert_eq!(code, 0);
        assert_error(&messages[1], "malformed_message", json!(1));
        assert_error(&messages[2], "unknown_job", json!(2));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_expired_record_is_reported_apart_from_an_id_never_issued() {
        // One cancelled record more than the engine retains evicts job 1.
        let retained = Limits::QUALIFICATION.retained_terminal as u64;
        let mut frames = vec![jobs_hello()];
        for n in 1..=retained + 1 {
            let cancel = json!({ "type": "job_cancel", "id": 2 * n + 1, "job_id": n });
            frames.extend([submit(2 * n, n, "p"), json_frame(cancel)]);
        }
        let never = retained + 2;
        for (id, kind, job_id) in [
            (1_000, "job_query", 1),
            (1_001, "job_cancel", 1),
            (1_002, "job_release", 1),
            (1_003, "job_query", never),
            (1_004, "job_query", 2),
        ] {
            frames.push(json_frame(json!({ "type": kind, "id": id, "job_id": job_id })));
        }
        frames.push(json_frame(json!({
            "type": "job_proceed", "id": 1_005, "job_id": 1, "token": "x", "offset": 0,
        })));
        let (code, messages) = job_session(&concat(&frames), 16);
        assert_eq!(code, 0);
        let answers = &messages[messages.len() - 6..];
        assert_error(&answers[0], "job_expired", json!(1_000));
        assert_error(&answers[1], "job_expired", json!(1_001));
        assert_error(&answers[2], "job_expired", json!(1_002));
        assert_error(&answers[3], "unknown_job", json!(1_003));
        assert_eq!(answers[4]["state"], "cancelled");
        assert_error(&answers[5], "job_expired", json!(1_005));
    }
}
