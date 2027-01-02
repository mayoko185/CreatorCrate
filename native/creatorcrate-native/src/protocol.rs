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
//! The `recovery` capability exists only in the compositions with the
//! session's database and the recovery roots (the recovery qualification
//! composition and the production composition), and is granted only together
//! with `jobs`. It adds the `recovery` job kind and the records-only
//! `recovery_view`, `recovery_obligations` and `recovery_result` requests
//! (`crate::recovery::job`); without the grant they are `unsupported_job` and
//! `unsupported_message`. A job reply carries the bounded summary of a
//! terminal recovery job's retained outcome as `result`. Where the
//! composition manages Backups, the same grant adds the records-only
//! `backup_list` and `backup_inspect` reads (`crate::backup::READS`). In a
//! correlated session it also adds the catalogue reads
//! (`crate::catalogue::REQUESTS`), and what an owner reads of its keyed
//! creations (`crate::creations::READS`).
//!
//! **Prompt exchanges (AR-02).** Every exchange is answered promptly: this
//! thread never reads or writes the database. A request whose answer needs a
//! database read (`recovery_view`, `recovery_obligations`) is validated, then
//! accepted at once for the session's read service (`crate::reads`) with
//! `{ "type": "read", "id", "read_id", "state": "pending" }`, or refused at
//! once (`read_capacity`, `read_unavailable`). Acceptance is not completion:
//! `read_query` (`{ "read_id" }`) reports the read `pending`, `completed`
//! with its `result` (the reply the request names, such as `{ "type":
//! "recovery_view", "page" }`) or `failed` with its `error` (`{ "code",
//! "message" }`, the code the request would have been refused with), and
//! `read_release` (`{ "read_id" }`) ends it, `released`. A read number this
//! session never issued is `unknown_read`; one no longer retained (released,
//! or completed and unreleased for longer than its retention) is
//! `read_expired`. A read whose complete result may exceed one reply
//! completes with `{ "delivery": "paged", "bytes", "format": 1 }`, and
//! `read_page` (`{ "read_id", "owner", "offset" }`) then delivers its records
//! in order, `{ "type": "read_page", "id", "read_id", "offset", "next",
//! "records": [...] }`, from 0 until `next` is `bytes`; any other page is
//! `read_page_invalid`. Only the read's owner has pages: a session without
//! delivery ownership accepts no such read. Database writes are jobs: admission is acceptance, and
//! while a job's continuation waits for the session's write owner its reply
//! carries `write`: `{ "state": "accepted" }` until attempted, then `{
//! "state": "deferred", "reason", "uncertain", "reopening" }` while a
//! recoverable failure of class `reason` defers it, to be attempted again
//! automatically, `reopening` once that failure closed the write owner's
//! connection to be opened again, `uncertain` once an attempt's commit may
//! have taken effect. A write that will never be attempted again is not
//! reported: the job settles with its typed result. That is engine state,
//! never what the database holds.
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
//! nothing. In a correlated session the job's delivery owner may instead
//! end it with `job_abandon` (`{ "job_id", "owner" }`; protected control,
//! no request authority): accepted only while its execution has not been
//! accepted at its gate (`Engine::abandon`), it settles the job as
//! cancelled without any step, and is otherwise refused as
//! `execution_accepted` or `not_abandonable`, changing nothing. It is the
//! settlement of work nothing authorized, never a cancellation of accepted
//! work, which `job_cancel` alone performs under its own authority. The
//! application's own scan of a project (`crate::scan::scheduled`) has no
//! request to cancel it under, so there its owner's `job_abandon` also stops
//! one already accepted, as `job_cancel` stops others. The
//! production composition offers none of the qualification workloads. Its
//! `archive_staging` kind (`{ "kind", "project" }`) receives its Archive plans
//! as that specification and stages every planned archive privately, as
//! continuation steps that wait for codec capacity holding no worker; it
//! publishes nothing. Its `archive_create` kind receives the
//! same plans, with registration context and replacement authority, or the
//! selection they all hold, named once, and
//! performs Archive as one durable native operation: staging, publication
//! or authorized replacement, registration and cleanup, as continuation
//! steps too. Where the session owns deliveries the job bears an owned
//! result, never carried by its replies and published as its report. The
//! `watermark_create` kind performs Watermark the same way: the planned images
//! and archives of them in one operation, registered in one transaction, with
//! the deletion of their sources where the specification names any. So do
//! `convert_create`, with what becomes of its originals, and
//! `workflow_prompt_edit`, which rewrites images in their own places
//! (`crate::convert`).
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
//! **Retirement.** `engine_shutdown` (`{ "budget_ms"? }`) is the connected
//! beginning of the session's one retirement (`crate::jobs`): `budget_ms` is
//! what remains of its client's own retirement deadline, less what the
//! client keeps for its escalation, and becomes the session's deadline on the
//! worker's monotonic clock; a later `engine_shutdown`, poll or the end of
//! input may shorten that deadline, never extend it. Without `budget_ms` the
//! worker's provisional default applies. Every `engine` reply once retirement
//! has begun carries `retirement`: `{ "remaining_ms", "issuing", "writing" }`,
//! the physical calls still issued and the writes still waiting. The end of
//! input retires the session within the same deadline; the process's exit
//! status says how it ended (`main`).
//!
//! **Compact status and complete results (correlated sessions).**
//! `job_status` (`{ "job_id", "owner"? }`) answers one coherent observation
//! of a job (`jobs::Engine::observe`): its identity, state, stop, progress
//! (canonical decimal strings), compact failure, gate and write, and
//! `result`: `null` for a job that bears no owned result, else its exact
//! identity (`{ "session", "job" }`, canonical decimal strings) and `state`
//! `pending`, `available` or `released` with `how` (`acknowledged` or
//! `surrendered`). It never reads a result's payload. The delivery owner of
//! a terminal result-bearing job passes its ownership to the result's
//! retained-result owner by `job_release`, whose reply carries that owner.
//! With it, `result_read` (`{ "job_id", "result", "owner", "start"?,
//! "restart"? }`) delivers the result's next page of typed segments
//! (`cursor`; protected bulk), the last page again when `start` names it,
//! or the first page again with `"restart": true`; and `result_release`
//! (`{ "job_id", "result", "owner", "how" }`; protected control)
//! acknowledges the result as consumed or surrenders it unconsumed, ending
//! its ownership. A release repeated once the owner has ended answers the
//! recorded disposition while the job's record lasts; a result no longer
//! recorded establishes nothing about its consumption (`result_unknown`).

use std::io::Write;

use serde_json::{Map, Value, json};

#[cfg(target_os = "linux")]
mod authentication;
mod cursor;
pub(crate) mod encode;
mod fields;
pub(crate) mod owners;
mod transport;
pub mod wire;

#[cfg(all(test, target_os = "linux"))]
mod results_tests;

use encode::{Backing, WithMember};
use fields::{Field, Fields, Hello, HelloType, NotObject, Requested, Typed};
use owners::{Bound, Owners, Pool, Refusal, Transfer};
use transport::{Class, Head, Key, Session};
#[cfg(test)]
pub use transport::Occupancy;

#[cfg(target_os = "linux")]
use crate::archive::{ArchiveEntry, ArchiveJob, Container, MAX_ENTRIES};
#[cfg(target_os = "linux")]
use crate::codec::Codec;
#[cfg(target_os = "linux")]
use crate::authentication::admission::{Action, Authorization, Binding, Owner, Refused as AdmissionRefused, Target};
use crate::jobs::{
    AbandonRefused, AdmissionError, Bound as JobBound, SpecificationAuthority, Attempt, Declared, Engine, GateView, JobState, OwnedView,
    Passing, ProceedError, Released, ResultId, ResultRefused, Snapshot, Summary, UnknownJob, Work,
    WriteView,
};
#[cfg(target_os = "linux")]
use crate::reads::{self, Reads};
#[cfg(target_os = "linux")]
use crate::recovery::job as recovery;
#[cfg(target_os = "linux")]
use crate::staging::{StageFile, Staging};
#[cfg(target_os = "linux")]
use crate::watermark::WatermarkJob;
#[cfg(target_os = "linux")]
use std::sync::Arc;

/// Version 2 added the execution gate (`job_proceed`, `job_registration` and
/// the `gate` of a job reply); version 3 answers database reads by
/// acceptance and later completion (`read_query`, `read_release`) and adds
/// the `write` of a job reply. Node and the worker ship together, so only the
/// exact version is spoken.
pub const PROTOCOL_VERSION: u64 = 3;
pub const HEADER_BYTES: usize = 4;
/// Upper bound on a frame payload in either direction. The length is checked
/// before any payload buffer is allocated.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// Request IDs stay within the range JavaScript numbers represent exactly.
const MAX_REQUEST_ID: u64 = (1 << 53) - 1;
pub const JOBS_CAPABILITY: &str = "jobs";
pub const RECOVERY_CAPABILITY: &str = "recovery";
/// The permanent correlated interface (D3-DEC11): bounded exchanges answered
/// by id as each completes, protected ownership and reader-side retirement
/// (`transport`). Offered by every composition; a client that does not ask
/// for it keeps the original strictly ordered request/reply contract.
pub const CORRELATED_CAPABILITY: &str = "correlated";
/// Correlated authentication communication (WP5-D03, `authentication`):
/// granted only together with `jobs` and `correlated`, on Linux.
pub const AUTHENTICATION_CAPABILITY: &str = "authentication";
const MAX_REQUESTED_CAPABILITIES: usize = Hello::MAX_REQUESTED;
const _: () = assert!(MAX_REQUESTED_CAPABILITIES == 16);

/// What the handshake granted.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Granted {
    jobs: bool,
    recovery: bool,
    correlated: bool,
    authentication: bool,
}

pub struct Identity {
    pub name: &'static str,
    pub version: &'static str,
    pub target: &'static str,
    pub profile: &'static str,
}

#[derive(Debug)]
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

fn error_message(failure: &Failure) -> Value {
    json!({
        "type": "error",
        "id": failure.id,
        "code": failure.code,
        "message": failure.message,
    })
}

/// Why a frame holds no request object, as every decoding reports it.
fn not_object(refused: NotObject) -> Failure {
    match refused {
        NotObject::Shape => Failure::new("malformed_message", "message is not a JSON object"),
        NotObject::Invalid(e) => Failure::new("malformed_message", format!("message is not valid JSON: {e}")),
    }
}

/// The request object of a frame decoded typed and borrowed.
fn parse_typed(payload: &[u8]) -> Result<Typed<'_>, Failure> {
    Typed::decode(payload).map_err(not_object)
}

fn message_type(object: &dyn Fields) -> Result<&str, Failure> {
    object
        .text("type")
        .ok_or_else(|| Failure::new("malformed_message", "message has no string \"type\""))
}

/// A request id is a JSON number written as a non-negative integer, without a
/// fraction, exponent or sign: serde_json parses `1.0`, `1e0` and `-0` as
/// floats, which `as_u64` refuses. The Node decoder enforces the same spelling
/// on the source text, because JavaScript would round `9007199254740990.5` to
/// an integer.
fn request_id(object: &dyn Fields) -> Option<u64> {
    integer_field(object, "id")
}

/// Request ids, job ids and submission numbers share the request-id spelling
/// and range.
fn integer_field(object: &dyn Fields, name: &str) -> Option<u64> {
    object.integer(name, MAX_REQUEST_ID)
}

/// Returns the reply and the capabilities granted. `available` is what the
/// composition offers; every composition offers the correlated interface.
/// A correlated session's reply names the session's identity, the engine's
/// own (the identity its results carry), as a canonical decimal, and its
/// exchange limits.
fn handshake(
    payload: &[u8],
    identity: &Identity,
    available: Granted,
    jobs: Option<&Jobs>,
) -> Result<(Value, Granted), Failure> {
    // Decoded on the reader, against the session's shared allowance: typed,
    // with no tree and nothing of the frame kept (`fields::Hello`).
    let object = Hello::decode(payload).map_err(not_object)?;
    match object.kind {
        HelloType::Missing => {
            return Err(Failure::new("malformed_message", "message has no string \"type\""));
        }
        HelloType::Other => {
            return Err(Failure::new(
                "handshake_required",
                "the first message must be \"hello\"",
            ));
        }
        HelloType::Hello => {}
    }
    let protocol = object.protocol.ok_or_else(|| {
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
    let requested = match object.capabilities {
        Requested::Absent => None,
        Requested::Names {
            jobs,
            recovery,
            correlated,
            authentication,
        } => Some((jobs, recovery, correlated, authentication)),
        Requested::Invalid => {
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
    if let Some((jobs_asked, recovery_asked, correlated_asked, authentication_asked)) = requested {
        // Unknown names are not granted, so a newer client can ask for
        // capabilities this worker does not have. Recovery runs as jobs, so
        // it is granted only together with them. Authentication requests
        // are owned and correlated: granted only with both.
        granted.jobs = available.jobs && jobs_asked;
        granted.recovery = granted.jobs && available.recovery && recovery_asked;
        granted.correlated = correlated_asked;
        granted.authentication = granted.jobs && granted.correlated && available.authentication && authentication_asked;
        let mut names = Vec::new();
        if granted.jobs {
            names.push(JOBS_CAPABILITY);
        }
        if granted.recovery {
            names.push(RECOVERY_CAPABILITY);
        }
        if granted.authentication {
            names.push(AUTHENTICATION_CAPABILITY);
        }
        if granted.correlated {
            names.push(CORRELATED_CAPABILITY);
            hello["exchanges"] = json!({
                "ordinary": transport::ORDINARY,
                "bulk": transport::BULK,
                "control": transport::CONTROL,
                "retirement": transport::RETIREMENT,
            });
            if let Some(jobs) = jobs.filter(|_| granted.jobs) {
                hello["session"] = owners::decimal(jobs.engine.session()).into();
            }
        }
        hello["capabilities"] = json!(names);
    }
    Ok((hello, granted))
}

/// A reply, before it is encoded into its exchange's frame storage.
enum Reply {
    Tree(Value),
    /// A job reply; `owner` is the delivery ownership its admission or
    /// release issued, in a correlated session.
    Job {
        id: u64,
        job: Snapshot,
        owner: Option<u64>,
    },
    /// `read_query`: encoded from the read service's own result, under its
    /// lock, without a copy of the result.
    #[cfg(target_os = "linux")]
    ReadQuery { id: u64, read_id: u64 },
    /// `read_page`: the records of one page, copied from the read's retained
    /// result under the read service's lock.
    #[cfg(target_os = "linux")]
    ReadPage { id: u64, read_id: u64, offset: u64 },
    /// `auth_query`: encoded from the request's receiving slot, under its
    /// lock, its result never copied.
    #[cfg(target_os = "linux")]
    Authentication { id: u64, auth_id: u64 },
    /// `result_read`: one page of a retained result, encoded from the
    /// cursor checked out of its descriptor `token`, which it returns to.
    #[cfg(target_os = "linux")]
    Page {
        header: cursor::Header,
        token: u64,
        cursor: cursor::Cursor,
        request: cursor::Request,
    },
    /// `report_read`: one report page, its items written into the frame as
    /// the page encoded them ([`report_page_frame`]).
    #[cfg(target_os = "linux")]
    ReportPage {
        id: u64,
        job_id: u64,
        result: ResultId,
        summary: crate::reports::ReportSummary,
        page: crate::reports::Page,
    },
}

/// A report page's frame, written once into the exchange's storage: its
/// envelope (`type`, `id`, `job_id`, `result`), then `report` last, which is
/// the page's `section`, `total`, `next` and `summary`, then its `items`
/// last, copied as the page encoded them (a JSON array), never parsed back.
/// The page's content is at most `PAGE_CONTENT_BYTES` and the rest bounded,
/// so it fits one frame; the client relies on the fixed member order to take
/// `report` without decoding `items`.
#[cfg(target_os = "linux")]
fn report_page_frame(
    backing: &mut Backing,
    id: u64,
    job_id: u64,
    result: ResultId,
    summary: &crate::reports::ReportSummary,
    page: &crate::reports::Page,
) -> std::io::Result<()> {
    use std::io::Write as _;
    encode::open(backing)?;
    let next = page
        .next
        .map(|next| json!({ "position": next.position, "offset": next.offset }));
    write!(backing, "{{\"type\":\"report_page\",\"id\":{id},\"job_id\":{job_id},\"result\":")?;
    serde_json::to_writer(&mut *backing, &result_reply(result)).map_err(std::io::Error::other)?;
    write!(
        backing,
        ",\"report\":{{\"section\":\"{}\",\"total\":{},\"next\":",
        page.section.name(),
        page.total
    )?;
    serde_json::to_writer(&mut *backing, &next).map_err(std::io::Error::other)?;
    backing.write_all(b",\"summary\":")?;
    serde_json::to_writer(&mut *backing, &summary.json()).map_err(std::io::Error::other)?;
    backing.write_all(b",\"items\":")?;
    backing.write_all(&page.items)?;
    backing.write_all(b"}}")?;
    encode::close(backing)
}

/// A retained read's page frame, written once into the exchange's storage:
/// its envelope, then `records` last, a JSON array of the records as they are
/// stored, the line feed between two of them written as the comma it stands
/// for. The envelope is at most [`crate::jobs::resources::READ_ENVELOPE_BYTES`]
/// and the records one page, so it always fits one frame.
#[cfg(target_os = "linux")]
fn read_page_frame(backing: &mut Backing, id: u64, read_id: u64, offset: u64, page: reads::Page<'_>) -> std::io::Result<()> {
    use std::io::Write as _;
    encode::open(backing)?;
    write!(
        backing,
        "{{\"type\":\"read_page\",\"id\":{id},\"read_id\":{read_id},\"offset\":{offset},\"next\":{},\"records\":[",
        page.next
    )?;
    for (index, record) in page.records.split_inclusive(|byte| *byte == b'\n').enumerate() {
        if index > 0 {
            backing.write_all(b",")?;
        }
        backing.write_all(record.strip_suffix(b"\n").unwrap_or(record))?;
    }
    backing.write_all(b"]}")?;
    encode::close(backing)
}

/// The complete job reply frame of `job`, header included, encoded exactly
/// as a session encodes it, with the largest delivery ownership token: for
/// the tests of the domains whose retained results it summarizes.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn job_reply_frame(id: u64, job: Snapshot) -> Vec<u8> {
    const IDENTITY: Identity = Identity {
        name: "creatorcrate-native-worker",
        version: "0.1.0",
        target: "test-target",
        profile: "debug",
    };
    let session = Session {
        jobs: None,
        identity: &IDENTITY,
        owners: None,
        #[cfg(target_os = "linux")]
        authentication: None,
        granted: Granted::default(),
    };
    let mut backing = Backing::default();
    encode_reply(
        Reply::Job {
            id,
            job,
            owner: Some(u64::MAX),
        },
        &session,
        &mut backing,
    );
    backing.bytes().to_vec()
}

/// Encodes `reply` as one complete frame.
fn encode_reply(reply: Reply, session: &Session, backing: &mut Backing) {
    match reply {
        Reply::Tree(value) => {
            let id = value.get("id").and_then(Value::as_u64);
            encode::frame(backing, &value, id);
        }
        Reply::Job { id, job, owner } => {
            let mut envelope = job_reply(id, &job);
            if let Some(owner) = owner {
                envelope["owner"] = owners::decimal(owner).into();
            }
            #[cfg(target_os = "linux")]
            if let Some(result) = &job.result {
                if let Some(summary) = recovery::summary(result)
                    .or_else(|| crate::category::summary(result))
                    .or_else(|| crate::category::management::summary(result))
                    .or_else(|| crate::category::creation::summary(result))
                    .or_else(|| crate::backup::summary(result))
                    .or_else(|| crate::restore::summary(result))
                    .or_else(|| crate::issuance::summary(result))
                    .or_else(|| crate::changes::summary(result))
                    .or_else(|| crate::creations::summary(result))
                    .or_else(|| crate::helper::summary(result))
                    .or_else(|| crate::notifications::summary(result))
                    .or_else(|| crate::observations::summary(result))
                    .or_else(|| crate::publications::summary(result))
                    .or_else(|| crate::scan::summary(result))
                    .or_else(|| crate::ownership::recovery::summary(result))
                    .or_else(|| crate::watermark::scan::summary(result))
                    .or_else(|| crate::projects::summary(result))
                    .or_else(|| crate::assets::summary(result))
                    .or_else(|| crate::covers::summary(result))
                    .or_else(|| crate::krita::summary(result))
                    .or_else(|| crate::scan::scheduled::summary(result))
                {
                    envelope["result"] = summary;
                }
            }
            encode::frame(backing, &envelope, Some(id));
            #[cfg(target_os = "linux")]
            crate::issuance::clear_summary(&mut envelope);
        }
        #[cfg(target_os = "linux")]
        Reply::ReadQuery { id, read_id } => {
            let Some(reads) = session
                .granted_jobs()
                .and_then(|jobs| jobs.recovery.as_ref())
                .map(|recovery| recovery.reads)
            else {
                return encode::frame(backing, &read_reply(id, read_id, "pending"), Some(id));
            };
            let encoded = reads.query_with(read_id, |viewed| match viewed {
                reads::Viewed::Pending => encode::frame(backing, &read_reply(id, read_id, "pending"), Some(id)),
                reads::Viewed::Completed(result) => {
                    let envelope = read_reply(id, read_id, "completed");
                    if let Value::Object(members) = &envelope {
                        let completed = WithMember {
                            members,
                            name: "result",
                            value: result,
                        };
                        encode::frame(backing, &completed, Some(id));
                    }
                }
                reads::Viewed::Failed(code, message) => {
                    let mut reply = read_reply(id, read_id, "failed");
                    reply["error"] = json!({ "code": code, "message": message });
                    encode::frame(backing, &reply, Some(id));
                }
            });
            if let Err(unknown) = encoded {
                let failure = read_unknown(id, read_id, unknown);
                encode::frame(backing, &error_message(&failure), Some(id));
            }
        }
        #[cfg(target_os = "linux")]
        Reply::ReadPage { id, read_id, offset } => {
            let paged = session
                .granted_jobs()
                .and_then(|jobs| jobs.recovery.as_ref())
                .map(|recovery| recovery.reads.page_with(read_id, offset, |page| read_page_frame(backing, id, read_id, offset, page)));
            let failure = match paged {
                Some(Ok(Ok(()))) => return,
                Some(Err(reads::PageRefused::Unknown(unknown))) => read_unknown(id, read_id, unknown),
                Some(Ok(Err(_)) | Err(reads::PageRefused::Invalid)) | None => Failure {
                    code: "read_page_invalid",
                    message: format!("offset {offset} is not the next page of a retained result of read {read_id}"),
                    id: Some(id),
                },
            };
            encode::frame(backing, &error_message(&failure), Some(id));
        }
        #[cfg(target_os = "linux")]
        Reply::Authentication { id, auth_id } => match session.authentication {
            Some(channel) => channel.encode_query(backing, id, auth_id),
            None => encode::frame(
                backing,
                &json!({ "type": "error", "id": id, "code": "unknown_authentication", "message": "no authentication request is held" }),
                Some(id),
            ),
        },
        #[cfg(target_os = "linux")]
        Reply::Page {
            header,
            token,
            mut cursor,
            request,
        } => {
            if let Err(refused) = cursor::page(backing, &header, &mut cursor, request, cursor::CONTENT_BYTES) {
                encode::frame(backing, &error_message(&page_refused(&header, refused)), Some(header.id));
            }
            // A cursor whose owner ended meanwhile is dropped here, with no
            // lock held: its reader takes the engine's lock.
            let returned = session.owners.and_then(|owners| owners.put_cursor(token, cursor));
            drop(returned);
        }
        #[cfg(target_os = "linux")]
        Reply::ReportPage {
            id,
            job_id,
            result,
            summary,
            page,
        } => {
            if report_page_frame(backing, id, job_id, result, &summary, &page).is_err() {
                let replacement = json!({
                    "type": "error",
                    "id": id,
                    "code": "message_too_large",
                    "message": "response exceeds the frame limit",
                });
                encode::frame(backing, &replacement, Some(id));
            }
        }
    }
}

/// Why no page was delivered.
#[cfg(target_os = "linux")]
fn page_refused(header: &cursor::Header, refused: cursor::PageRefused) -> Failure {
    let job = header.job_id;
    let (code, message) = match refused {
        cursor::PageRefused::CursorRequired => (
            "cursor_required",
            format!("job {job}'s result has delivered a page: \"start\" must name the next page or the last one, or \"restart\" be true"),
        ),
        cursor::PageRefused::CursorMismatch => (
            "cursor_mismatch",
            format!("\"start\" names neither the next page of job {job}'s result nor its last page"),
        ),
        cursor::PageRefused::Unrepresentable => (
            "result_unrepresentable",
            format!("job {job}'s result holds a payload the result schema does not represent"),
        ),
        cursor::PageRefused::Encoding => (
            "result_encoding",
            format!("a page of job {job}'s result could not be encoded within its frame"),
        ),
    };
    Failure {
        code,
        message,
        id: Some(header.id),
    }
}

/// The reply of job `id`'s snapshot `job`, without its retained result,
/// which [`encode_reply`] adds.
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
        reply["gate"] = gate_reply(gate);
    }
    if let Some(write) = job.write {
        reply["write"] = write_reply(write);
    }
    reply
}

fn gate_reply(gate: &GateView) -> Value {
    match gate {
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
    }
}

fn write_reply(write: WriteView) -> Value {
    match write {
        WriteView::Accepted => json!({ "state": "accepted" }),
        WriteView::Deferred {
            reason,
            uncertain,
            reopening,
        } => {
            json!({ "state": "deferred", "reason": reason, "uncertain": uncertain, "reopening": reopening })
        }
    }
}

/// A result's identity on the wire: both components as canonical decimal
/// strings, exact at full width.
fn result_reply(result: ResultId) -> Value {
    json!({ "session": owners::decimal(result.session), "job": owners::decimal(result.job) })
}

fn released_name(how: Released) -> &'static str {
    match how {
        Released::Acknowledged => "acknowledged",
        Released::Surrendered => "surrendered",
    }
}

/// The compact status of one coherent observation ([`Engine::observe`]):
/// no retained outcome or payload of any result, and every full-width
/// counter as a canonical decimal string.
fn status_reply(id: u64, job: &Snapshot, owned: Option<(ResultId, OwnedView)>) -> Value {
    let mut reply = json!({
        "type": "job_status",
        "id": id,
        "job_id": job.id,
        "kind": job.kind,
        "project": job.project,
        "state": job.state.name(),
        "stop_requested": job.stop_requested,
        "progress": {
            "completed": owners::decimal(job.progress.completed),
            "total": owners::decimal(job.progress.total),
        },
        "result": null,
    });
    if let JobState::Failed(message) = &job.state {
        reply["failure"] = message.as_str().into();
    }
    if let Some(gate) = &job.gate {
        reply["gate"] = gate_reply(gate);
    }
    if let Some(write) = job.write {
        reply["write"] = write_reply(write);
    }
    if let Some((result, view)) = owned {
        let mut disposition = result_reply(result);
        match view {
            OwnedView::Pending => disposition["state"] = "pending".into(),
            OwnedView::Available => disposition["state"] = "available".into(),
            OwnedView::Released(how) => {
                disposition["state"] = "released".into();
                disposition["how"] = released_name(how).into();
            }
        }
        reply["result"] = disposition;
    }
    reply
}

fn engine_reply(id: u64, summary: &Summary) -> Value {
    let mut reply = json!({
        "type": "engine",
        "id": id,
        "admission": summary.admission.name(),
        "queued": summary.queued,
        "running": summary.running,
        "stopping": summary.stopping,
        "retained": summary.retained,
        "codec_active": summary.codec,
        "settled": summary.settled(),
    });
    // Once retirement began: what may still be under way, and the time left
    // until its deadline, as the worker's own monotonic clock measures it.
    if let Some(remaining) = summary.retiring {
        reply["retirement"] = json!({
            "remaining_ms": u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX),
            "issuing": summary.issuing,
            "writing": summary.writing,
        });
    }
    reply
}

/// The longest retirement budget a client may give `engine_shutdown`: an
/// hour, far beyond any deployment's stop allowance, so a malformed budget
/// is refused rather than holding the session open indefinitely.
const MAX_RETIREMENT_BUDGET_MS: u64 = 60 * 60 * 1000;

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
    /// The session owns the engine's retirement: however the session ends
    /// (end of input, failed input or output, a fatal framing or contract
    /// failure), its end at once fences admission and begins the engine's
    /// retirement within the deadline already in force, or one budget from
    /// then, before its remaining output is drained; the composition's own
    /// retirement afterwards reuses that deadline. Every worker composition
    /// sets it; only fixtures that run several sessions over one engine
    /// leave it unset.
    pub retires: bool,
}

/// The recovery side of a session: the session's read service, which reads
/// the database for records-only requests, and the composition every
/// recovery job is granted. This thread holds no database connection.
#[cfg(target_os = "linux")]
pub struct Recovery<'a> {
    pub reads: &'a Reads,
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
            correlated: false,
            // A protocol capability: whether the engine has an installed
            // authentication owner is answered per request.
            authentication: cfg!(target_os = "linux"),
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
/// - `archive_staging`: `{ "kind", "project" }`, only in the production
///   composition; its plans are the specification delivered at its gate
///   (`crate::archive::StagingRequest`).
/// - `archive_create`: likewise; its specification is a
///   `crate::archive::CreateRequest`.
/// - `watermark_create`: likewise; its specification is a
///   `crate::watermark::production::specification::WatermarkRequest`.
/// - `convert_create` and `workflow_prompt_edit`: likewise; the specification of
///   each is the one its `crate::convert::Work` decodes.
/// - `category_delete`: likewise; its specification is a
///   `crate::category::Deletion`.
/// - `category_catalogue`: likewise, under the grant
///   `category-catalogue:<project>`; its specification is a
///   `crate::category::management::Specified`.
/// - `category_create`: likewise, under the grant
///   `crate::category::creation::grant` of its target; its specification is
///   a `crate::category::creation::Request` (an enabled Add, or an
///   enablement whose directory exists or is created).
/// - `catalogue_change`: likewise, under the grant
///   `crate::changes::GRANT`; its specification is a
///   `crate::changes::Request`.
/// - `database_backup`: likewise, under the grant
///   `crate::backup::GRANT`, only where the composition grants the managed
///   Backup authority; its specification is a `crate::backup::Request`
///   (a creation or a deletion; listing and validation are reads).
/// - `project_scan`: only where the composition grants the projects root and
///   the database, gated as the session is; it names its project, and its
///   scans run under their own grant (`crate::scan::grant`). It carries no
///   specification (see `crate::scan::parse`).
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
    // The kind is request-supplied: quoted bounded, so refusing it never
    // builds a message larger than any reply carries.
    let unsupported = || {
        Err((
            "unsupported_job",
            format!("unsupported job kind {:?}", crate::specification::shown(kind)),
        ))
    };
    #[cfg(all(test, target_os = "linux"))]
    if kind == results_tests::BEARING_KIND {
        let project = job
            .get("project")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("a job requires a string \"project\""))?;
        return Ok((project.to_owned(), results_tests::bearing(project)));
    }
    #[cfg(all(test, target_os = "linux"))]
    if kind == results_tests::HELD_KIND {
        if !jobs.gated {
            return unsupported();
        }
        let project = job
            .get("project")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("a job requires a string \"project\""))?;
        return Ok((project.to_owned(), results_tests::held()));
    }
    #[cfg(target_os = "linux")]
    if ["archive_staging", "archive_create", "watermark_create", "convert_create", "workflow_prompt_edit"].contains(&kind) {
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
        // Each waits for its codec units as a continuation, holding no worker,
        // as everything that shares them must (see `crate::jobs`).
        let work: Box<dyn crate::jobs::Continuation> = match kind {
            "archive_create" => Box::new(crate::archive::resumable::create(composition, codec, grant)),
            "watermark_create" => Box::new(crate::watermark::production::create(composition, codec, grant)),
            "convert_create" => Box::new(crate::convert::create::<crate::convert::Conversions>(composition, codec, grant)),
            "workflow_prompt_edit" => Box::new(crate::convert::create::<crate::convert::prompts::Prompts>(composition, codec, grant)),
            _ => Box::new(crate::archive::resumable::StagePrivately::new(composition, codec, grant)),
        };
        return Ok((project.to_owned(), Work::Continuation(work)));
    }
    #[cfg(target_os = "linux")]
    if kind == "category_delete" {
        // Its category arrives at the gate, so only the production
        // composition, which gates every job and grants the projects root,
        // has it. The deletion runs as continuation steps under the
        // category's own grant (`crate::category::grant`) and registers
        // natively (L2).
        let (true, Some(recovery)) = (jobs.gated, &jobs.recovery) else {
            return unsupported();
        };
        let grant = job
            .get("project")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("a job requires a string \"project\""))?;
        let work = Work::Continuation(Box::new(crate::category::Deleting::new(
            Arc::clone(recovery.composition),
            grant.to_owned(),
        )));
        return Ok((grant.to_owned(), work));
    }
    #[cfg(target_os = "linux")]
    if kind == crate::category::management::KIND {
        // Its operation arrives at the gate, so only the production
        // composition has it. Database-only and phased: it takes no project
        // grant and no physical authority (L3-D2).
        let (true, Some(recovery)) = (jobs.gated, &jobs.recovery) else {
            return unsupported();
        };
        let grant = job
            .get("project")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("a job requires a string \"project\""))?;
        let work = Work::Continuation(Box::new(crate::category::management::Managing::new(
            Arc::clone(recovery.composition),
            grant.to_owned(),
        )));
        return Ok((grant.to_owned(), work));
    }
    #[cfg(target_os = "linux")]
    if kind == crate::changes::KIND {
        // Its operation arrives at the gate, so only the production
        // composition has it. Database-only and phased: no project grant and
        // no physical authority.
        let (true, Some(recovery)) = (jobs.gated, &jobs.recovery) else {
            return unsupported();
        };
        if job.get("project").and_then(Value::as_str) != Some(crate::changes::GRANT) {
            return Err(malformed("a catalogue change is submitted only under its own grant"));
        }
        let work = Work::Continuation(Box::new(crate::changes::Changing::new(Arc::clone(recovery.composition))));
        return Ok((crate::changes::GRANT.to_owned(), work));
    }
    #[cfg(target_os = "linux")]
    if kind == crate::category::creation::KIND.operation {
        // Its target arrives at the gate, so only the production composition
        // has it. It runs under its target's own grant and registers
        // natively (L3-D1).
        let (true, Some(recovery)) = (jobs.gated, &jobs.recovery) else {
            return unsupported();
        };
        let grant = job
            .get("project")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("a job requires a string \"project\""))?;
        let work = Work::Continuation(Box::new(crate::category::creation::Creating::new(
            Arc::clone(recovery.composition),
            grant.to_owned(),
        )));
        return Ok((grant.to_owned(), work));
    }
    #[cfg(target_os = "linux")]
    if kind == crate::backup::KIND {
        // Its operation arrives at the gate, so only the production
        // composition has it, and only where it grants the managed Backup
        // authority (the connected deployment). Phased: it takes no project
        // grant and excludes nothing.
        let (true, Some(recovery)) = (jobs.gated, &jobs.recovery) else {
            return unsupported();
        };
        if recovery.composition.backups().is_none() {
            return unsupported();
        }
        let grant = job
            .get("project")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("a job requires a string \"project\""))?;
        if grant != crate::backup::GRANT {
            return Err(malformed("a database Backup job is submitted only under its own grant"));
        }
        let work = Work::Continuation(Box::new(crate::backup::Backing::new(
            Arc::clone(recovery.composition),
            grant.to_owned(),
        )));
        return Ok((grant.to_owned(), work));
    }
    #[cfg(target_os = "linux")]
    if kind == crate::scan::KIND {
        let Some(recovery) = &jobs.recovery else {
            return unsupported();
        };
        let asked = crate::scan::parse(job, jobs.engine)?;
        let grant = crate::scan::grant(asked.project);
        let work = Work::Continuation(Box::new(crate::scan::Scanning::new(Arc::clone(recovery.composition), asked)));
        return Ok((grant, work));
    }
    #[cfg(target_os = "linux")]
    if kind == crate::watermark::scan::KIND {
        // It names nothing, and runs under a grant that only these scans take.
        let Some(recovery) = &jobs.recovery else {
            return unsupported();
        };
        if job.get("project").and_then(Value::as_str) != Some(crate::watermark::scan::GRANT) {
            return Err(malformed("a scan of the Watermarks is submitted only under its own grant"));
        }
        let composition = Arc::clone(recovery.composition);
        let generation = composition.generation().into();
        let scanning = crate::watermark::scan::Scanning::new(composition, generation, crate::watermark::scan::Origin::Operator);
        return Ok((crate::watermark::scan::GRANT.to_owned(), Work::Continuation(Box::new(scanning))));
    }
    #[cfg(target_os = "linux")]
    if kind == crate::ownership::recovery::KIND {
        let Some(recovery) = &jobs.recovery else {
            return unsupported();
        };
        let asked = crate::ownership::recovery::parse(job)?;
        let grant = crate::ownership::recovery::grant(asked.project);
        let work = Work::Continuation(Box::new(crate::ownership::recovery::Recovering::new(Arc::clone(recovery.composition), asked)));
        return Ok((grant, work));
    }
    #[cfg(target_os = "linux")]
    if kind == crate::projects::KIND {
        // Its operation arrives at the gate, so only the production
        // composition has it. It takes no project's grant: what it needs of a
        // project's storage it claims itself, at once or not at all.
        let (true, Some(recovery)) = (jobs.gated, &jobs.recovery) else {
            return unsupported();
        };
        if job.get("project").and_then(Value::as_str) != Some(crate::projects::GRANT) {
            return Err(malformed("a project's lifecycle is submitted only under its own grant"));
        }
        let work = Work::Continuation(Box::new(crate::projects::Living::new(Arc::clone(recovery.composition))));
        return Ok((crate::projects::GRANT.to_owned(), work));
    }
    #[cfg(target_os = "linux")]
    if kind == crate::assets::KIND {
        // Likewise: it claims the two names it concerns, and nothing else of
        // the project.
        let (true, Some(recovery)) = (jobs.gated, &jobs.recovery) else {
            return unsupported();
        };
        if job.get("project").and_then(Value::as_str) != Some(crate::assets::GRANT) {
            return Err(malformed("a change of an asset's file is submitted only under its own grant"));
        }
        let work = Work::Continuation(Box::new(crate::assets::Changing::new(Arc::clone(recovery.composition))));
        return Ok((crate::assets::GRANT.to_owned(), work));
    }
    #[cfg(target_os = "linux")]
    if kind == crate::covers::KIND {
        // Its operation arrives at the gate, so only the production
        // composition has it, and only where it is given the installation the
        // covers are in (the connected deployment). It takes no project's
        // grant: what it changes of storage is no project's.
        let (true, Some(recovery)) = (jobs.gated, &jobs.recovery) else {
            return unsupported();
        };
        if recovery.composition.covers().is_none() {
            return unsupported();
        }
        if job.get("project").and_then(Value::as_str) != Some(crate::covers::GRANT) {
            return Err(malformed("a change of a managed cover is submitted only under its own grant"));
        }
        let work = Work::Continuation(Box::new(crate::covers::Covering::new(Arc::clone(recovery.composition))));
        return Ok((crate::covers::GRANT.to_owned(), work));
    }
    #[cfg(target_os = "linux")]
    if kind == crate::krita::KIND {
        // Its selection arrives at the gate, so only the production
        // composition, which grants the roots and the codec, has it. It takes
        // no project's grant: it only reads the document it selects.
        let (true, Some(codec), Some(recovery)) = (jobs.gated, jobs.codec, &jobs.recovery) else {
            return unsupported();
        };
        if job.get("project").and_then(Value::as_str) != Some(crate::krita::GRANT) {
            return Err(malformed("the selection of a Krita document is submitted only under its own grant"));
        }
        let work = Work::Continuation(Box::new(crate::krita::Selecting::new(Arc::clone(recovery.composition), Arc::clone(codec))));
        return Ok((crate::krita::GRANT.to_owned(), work));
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
        return Ok((project.to_owned(), recovery::work(composition.composition, request)));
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

/// Whether `work` is admitted result-bearing ([`Engine::submit_result_bearing`]):
/// its complete result is then owned until acknowledged or surrendered,
/// delivered by the result cursor and published as its report. Every durable
/// generated operation does, whose last step installs it
/// (`crate::archive::resumable::create`, `crate::watermark::production::create`,
/// `crate::convert::create`).
/// Verification admits its own.
fn bears_result(work: &Work) -> bool {
    #[cfg(target_os = "linux")]
    if let Work::Continuation(continuation) = work {
        #[cfg(test)]
        if continuation.kind() == results_tests::BEARING_KIND {
            return true;
        }
        return [
            crate::archive::CREATE.operation,
            crate::watermark::production::CREATE.operation,
            crate::convert::CONVERT.operation,
            crate::convert::prompts::PROMPTS.operation,
        ]
        .contains(&continuation.kind());
    }
    let _ = work;
    false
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

/// The transitions of one job, which a correlated session keeps in arrival
/// order and, for a job with a delivery owner, serves only to that owner.
const JOB_TRANSITIONS: [&str; 7] = [
    "job_proceed",
    "notification_proceed",
    "scan_proceed",
    "job_cancel",
    "job_abandon",
    "job_registration",
    "job_release",
];
/// The retrieval and release of one job's retained result, which a
/// correlated session keeps in arrival order with that job's transitions,
/// and serves only to the result's owner.
const RESULT_REQUESTS: [&str; 3] = ["result_read", "result_release", "result_publish_report"];
/// Protected control: an owner's gate progression, queued cancellation,
/// abandonment of its own unaccepted job, registration reports, a result's report publication (D3-DEC15) and its
/// acknowledgement or surrender.
const CONTROL_REQUESTS: [&str; 8] = [
    "job_proceed",
    "notification_proceed",
    "scan_proceed",
    "job_cancel",
    "job_abandon",
    "job_registration",
    "result_release",
    "result_publish_report",
];
/// Protected bulk: an owner's status and record retrieval and release, its
/// result's pages, an owned recovery job's retained reconciliation request
/// (`recovery_result`, in a session granted recovery), and an accepted
/// read's query, pages and release.
const BULK_REQUESTS: [&str; 8] = [
    "job_query",
    "job_status",
    "job_release",
    "result_read",
    "recovery_result",
    "read_query",
    "read_page",
    "read_release",
];

fn owner_failure(id: u64, refusal: Refusal) -> Failure {
    let (code, message) = match refusal {
        Refusal::Malformed => (
            "malformed_message",
            "\"owner\" must be a canonical decimal owner token".to_owned(),
        ),
        Refusal::Unknown => (
            "owner_unknown",
            "the owner token names no delivery owner of this worker session".to_owned(),
        ),
        Refusal::Mismatch => (
            "owner_mismatch",
            "the owner token owns another job or read than the request names".to_owned(),
        ),
    };
    Failure {
        code,
        message,
        id: Some(id),
    }
}

/// The delivery owner a request presents, checked against what it names:
/// `Ok(None)` without one, an error for one that owns nothing it names.
fn presented_owner(object: &dyn Fields, session: &Session, id: u64, names: Bound) -> Result<Option<u64>, Failure> {
    let Some(owners) = session.owners else {
        return Ok(None);
    };
    match object.field("owner") {
        Field::Absent => Ok(None),
        Field::Text(owner) => owners
            .check(owner, |bound| bound == names)
            .map(|_| owners::parse_decimal(owner))
            .map_err(|refusal| owner_failure(id, refusal)),
        _ => Err(owner_failure(id, Refusal::Malformed)),
    }
}

/// Passes the delivery ownership `token` of job `job_id` to a
/// retained-result owner of `result`, the sealed result it bears, under the
/// engine's lock ([`Engine::release_passing`], whose `live` this is). When
/// every retained-result descriptor is held, those whose result is no longer
/// live are reclaimed first; one of a live result never is. The
/// retained-result invariant (`owners`) then leaves one free, so a refusal
/// for want of one is a broken invariant, never a capacity of accepted work:
/// it changes nothing and is reported as such.
fn pass_result(
    owners: &Owners,
    token: u64,
    job_id: u64,
    result: ResultId,
    live: &dyn Fn(ResultId) -> bool,
) -> Result<u64, Transfer> {
    owners.transfer(token, job_id, result).or_else(|refused| match refused {
        Transfer::Exhausted => {
            owners.sweep(Pool::Retained, |bound| matches!(bound, Bound::Result(held) if !live(held)));
            owners.transfer(token, job_id, result)
        }
        Transfer::NotOwner => Err(refused),
    })
}

/// The canonical identity a result request names: `"result": { "session",
/// "job" }`, both canonical decimal strings within `u64`.
fn result_identity(object: &dyn Fields) -> Result<ResultId, String> {
    let malformed = || {
        "\"result\" must be { \"session\", \"job\" } written as canonical decimal strings from 0 to 18446744073709551615"
            .to_owned()
    };
    let Field::Object(result) = object.field("result") else {
        return Err(malformed());
    };
    let part = |name: &str| result.text(name).and_then(owners::parse_decimal);
    match (part("session"), part("job")) {
        (Some(session), Some(job)) => Ok(ResultId { session, job }),
        _ => Err(malformed()),
    }
}

/// Why a request about job `job_id`'s owned result was refused.
fn result_refused(job_id: u64, refused: ResultRefused) -> (&'static str, String) {
    match refused {
        ResultRefused::Unknown => (
            "result_unknown",
            format!(
                "job {job_id}'s result is no longer recorded; this establishes nothing about whether it was consumed"
            ),
        ),
        ResultRefused::WrongSession => (
            "result_wrong_session",
            "the result identity names another worker session".to_owned(),
        ),
        ResultRefused::Mismatch => (
            "result_mismatch",
            format!("the result identity is not the owned result of job {job_id}"),
        ),
        ResultRefused::Pending => ("result_pending", format!("job {job_id}'s result is not sealed yet")),
        ResultRefused::Released(how) => (
            "result_released",
            format!("job {job_id}'s result was {}", released_name(how)),
        ),
        ResultRefused::Reading => (
            "result_reading",
            format!("job {job_id}'s result has its one reader outstanding"),
        ),
    }
}

/// The retained-result owner a result request presents, validated against
/// the result it names: its token and the result it owns. The identity is
/// checked before ownership is granted: syntax, then the owner, then the
/// identity's session and job against what the owner holds.
fn owned_result(
    object: &dyn Fields,
    session: &Session,
    job_id: u64,
) -> Result<(u64, ResultId), (&'static str, String)> {
    let Some(owners) = session.owners else {
        return Err((
            "unsupported_message",
            format!("result requests require the negotiated \"{CORRELATED_CAPABILITY}\" capability"),
        ));
    };
    let presented = result_identity(object).map_err(|message| ("malformed_message", message))?;
    let owner = match object.field("owner") {
        Field::Text(owner) => owner,
        Field::Absent => {
            return Err((
                "owner_required",
                format!("job {job_id}'s result is its retained-result owner's; the request must present its \"owner\""),
            ));
        }
        _ => return Err(owner_parts(Refusal::Malformed)),
    };
    let held = owners
        .check(owner, |bound| matches!(bound, Bound::Result(held) if held.job == job_id))
        .map_err(owner_parts)?;
    let Bound::Result(held) = held else {
        unreachable!("checked to be a result owner");
    };
    let token = owners::parse_decimal(owner).ok_or_else(|| owner_parts(Refusal::Malformed))?;
    if presented.session != held.session {
        return Err(result_refused(job_id, ResultRefused::WrongSession));
    }
    if presented != held {
        return Err(result_refused(job_id, ResultRefused::Mismatch));
    }
    Ok((token, held))
}

/// A result request whose owner names nothing live. The presented identity
/// is checked first, as `Engine::owned_result` checks it, whatever became of
/// the job's record: another session is `result_wrong_session`, another job
/// `result_mismatch`. Then: the recorded released disposition of exactly
/// that result, while its job's record lasts; `result_unknown` once no
/// record remains, which establishes nothing about consumption;
/// `result_mismatch` for a job that bears no result; and for a result still
/// held, the owner's own refusal, `unknown`, which serves nothing of it.
fn ended_owner(
    object: &dyn Fields,
    engine: &Engine,
    job_id: u64,
    unknown: (&'static str, String),
) -> Result<(ResultId, Released), (&'static str, String)> {
    let presented = result_identity(object).map_err(|message| ("malformed_message", message))?;
    if presented.session != engine.session() {
        return Err(result_refused(job_id, ResultRefused::WrongSession));
    }
    if presented.job != job_id {
        return Err(result_refused(job_id, ResultRefused::Mismatch));
    }
    match engine.result_status(job_id) {
        Ok(Some((held, OwnedView::Released(recorded)))) if held == presented => Ok((held, recorded)),
        Ok(Some((_, OwnedView::Released(_))) | None) => Err(result_refused(job_id, ResultRefused::Mismatch)),
        Ok(Some((_, OwnedView::Pending | OwnedView::Available))) => Err(unknown),
        Err(UnknownJob { .. }) => Err(result_refused(job_id, ResultRefused::Unknown)),
    }
}

fn owner_parts(refusal: Refusal) -> (&'static str, String) {
    let failure = owner_failure(0, refusal);
    (failure.code, failure.message)
}

/// Which page a `result_read` asks for: the first, by `"start"` the next or
/// the last again, or by `"restart": true` the first again.
#[cfg(target_os = "linux")]
fn page_request(object: &dyn Fields) -> Result<cursor::Request, String> {
    let restart = match object.field("restart") {
        Field::Absent => false,
        Field::Bool(restart) => restart,
        _ => return Err("\"restart\" must be a boolean".to_owned()),
    };
    match (object.field("start"), restart) {
        (Field::Absent, false) => Ok(cursor::Request::First),
        (Field::Absent, true) => Ok(cursor::Request::Restart),
        (Field::Text(start), false) => cursor::Position::parse(start).map(cursor::Request::From).ok_or_else(|| {
            "\"start\" must be a cursor position: eight canonical decimals separated by '.', then ':' and a canonical decimal offset".to_owned()
        }),
        (Field::Text(_), true) => Err("a restart names no \"start\"".to_owned()),
        _ => Err("\"start\" must be a cursor position string".to_owned()),
    }
}

fn job_request(kind: &str, object: &dyn Fields, id: u64, session: &Session, admission: SpecificationAuthority) -> Result<Reply, Failure> {
    let Some(jobs) = session.granted_jobs() else {
        return Err(Failure {
            code: "unsupported_message",
            message: format!("\"{kind}\" requires the negotiated \"{JOBS_CAPABILITY}\" capability"),
            id: Some(id),
        });
    };
    let granted = session.granted;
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
    let snapshot = |job: Snapshot| Reply::Job { id, job, owner: None };
    // A creation ticket is a credential for its derived owner, a
    // notification operation may tell a claim's token, and an observation, a
    // change of the generated images' index and the application's own scans are
    // no request's to see: a job that retains
    // one is queried, transitioned and released only by the exact live delivery
    // owner of that job, never under an ordinary query's authorization, and
    // never in a session without delivery ownership.
    #[cfg(target_os = "linux")]
    let bears_ticket = |job: u64| {
        let kinds = [crate::issuance::KIND, crate::notifications::KIND, crate::observations::KIND, crate::publications::KIND];
        jobs.engine.status(job).is_ok_and(|job| kinds.contains(&job.kind) || crate::scan::scheduled::is_scheduled(job.kind))
    };
    #[cfg(not(target_os = "linux"))]
    let bears_ticket = |_: u64| false;
    let ticket_required = |job: u64| {
        fail((
            "owner_required",
            format!("job {job}'s outcome is its delivery owner's; \"{kind}\" must present that \"owner\""),
        ))
    };
    // In a correlated session, the transitions of a job with a delivery
    // owner are its owner's alone; any request may still query any other job.
    let addressed = JOB_TRANSITIONS.contains(&kind) || kind == "job_query";
    let owner = match (session.owners, integer_field(object, "job_id")) {
        (Some(owners), Some(job)) if addressed => {
            let presented = presented_owner(object, session, id, Bound::Job(job))?;
            if presented.is_none() && bears_ticket(job) {
                return Err(ticket_required(job));
            }
            if presented.is_none() && kind != "job_query" && owners.holder(Bound::Job(job)).is_some() {
                return Err(fail((
                    "owner_required",
                    format!("job {job}'s transitions are its delivery owner's; \"{kind}\" must present its \"owner\""),
                )));
            }
            presented
        }
        (None, Some(job)) if addressed && bears_ticket(job) => return Err(ticket_required(job)),
        _ => None,
    };
    match kind {
        "job_submit" => {
            let Some(object) = object.tree() else {
                return Err(fail(("malformed_message", "\"job_submit\" is decoded only whole".into())));
            };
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
            // The delivery ownership of its communication is reserved before
            // the job is accepted, and bound to the job it was accepted as.
            let delivery = match session.owners {
                None => None,
                Some(owners) => Some(reserve(owners, Pool::Active, |bound| match bound {
                    Bound::Job(job) => jobs.engine.status(job).is_err(),
                    _ => false,
                })
                .ok_or_else(|| {
                    fail((
                        "delivery_capacity",
                        "every delivery owner of the session is held; try again once one is released".into(),
                    ))
                })?),
            };
            // Without delivery ownership nobody could ever release the
            // result, which would keep its slot for the whole session: the
            // job then reports its outcome by its state alone.
            let admitted = if session.owners.is_some() && bears_result(&work) {
                jobs.engine.submit_result_bearing(submission, &project, work)
            } else if jobs.gated {
                jobs.engine.submit_gated(submission, &project, work)
            } else {
                jobs.engine.submit(submission, &project, work)
            };
            if let (Some(owners), Some(token)) = (session.owners, delivery) {
                match &admitted {
                    Ok(job) => owners.bind(token, Bound::Job(job.id)),
                    Err(_) => owners.free(token),
                }
            }
            match admitted {
                Ok(job) => Ok(Reply::Job {
                    id,
                    job,
                    owner: delivery,
                }),
                Err(AdmissionError::Invalid(message)) => {
                    Err(fail(("malformed_message", message.into())))
                }
                Err(AdmissionError::Duplicate) => Err(fail((
                    "duplicate_submission",
                    format!("submission {submission} is not above the last admitted submission"),
                ))),
                // No submission here asks to be alone under its grant.
                Err(AdmissionError::CapacityReached | AdmissionError::Occupied) => Err(fail((
                    "capacity_reached",
                    "the waiting queue is full".into(),
                ))),
                Err(AdmissionError::Closed) => Err(fail((
                    "admission_closed",
                    "the job engine is no longer admitting jobs".into(),
                ))),
                // A managed Restore excludes new work, inside the engine's
                // own admission (`crate::restore`); accepted work, results
                // and releases are unaffected.
                Err(AdmissionError::Excluded) => Err(fail((
                    "database_unavailable",
                    "the application database is being replaced or adopted; no job is accepted until its Restore settles".into(),
                ))),
            }
        }
        "job_query" => {
            let job_id = job_id()?;
            match jobs.engine.status(job_id) {
                Ok(job) => Ok(snapshot(job)),
                Err(unknown) => {
                    // A record no longer retained ends its owner's delivery.
                    if let (Some(owners), Some(token)) = (session.owners, owner) {
                        owners.free(token);
                    }
                    Err(fail(unknown_job(job_id, unknown)))
                }
            }
        }
        "job_cancel" => {
            let job_id = job_id()?;
            match jobs.engine.cancel(job_id) {
                Ok(job) => Ok(snapshot(job)),
                Err(unknown) => Err(fail(unknown_job(job_id, unknown))),
            }
        }
        "job_abandon" => {
            let job_id = job_id()?;
            // Settlement of its own unaccepted work by the exact live
            // delivery owner of the job (NAA-RQ1-D01), which the owner check
            // above verified; it never substitutes for request authority:
            // without that owner it is refused, whatever else is presented.
            let Some(owners) = session.owners else {
                return Err(fail((
                    "unsupported_message",
                    format!("\"job_abandon\" requires the negotiated \"{CORRELATED_CAPABILITY}\" capability"),
                )));
            };
            let Some(token) = owner else {
                return Err(fail((
                    "owner_required",
                    format!("job {job_id} is abandoned only by its delivery owner; \"job_abandon\" must present its \"owner\""),
                )));
            };
            match jobs.engine.abandon(job_id) {
                Ok(job) => Ok(snapshot(job)),
                Err(AbandonRefused::Unknown(unknown)) => {
                    // A record no longer retained ends its owner's delivery.
                    owners.free(token);
                    Err(fail(unknown_job(job_id, unknown)))
                }
                Err(AbandonRefused::Ungated) => Err(fail((
                    "not_abandonable",
                    format!("job {job_id} has no execution gate: its admission accepted it, and only its settlement ends it"),
                ))),
                // No request stands behind the application's own scan whose
                // authority a cancellation could be asked under.
                #[cfg(target_os = "linux")]
                Err(AbandonRefused::Accepted)
                    if jobs.engine.status(job_id).is_ok_and(|job| job.kind == crate::scan::scheduled::KIND) =>
                {
                    jobs.engine.cancel(job_id).map(snapshot).map_err(|unknown| fail(unknown_job(job_id, unknown)))
                }
                Err(AbandonRefused::Accepted) => Err(fail((
                    "execution_accepted",
                    format!("job {job_id}'s execution was accepted at its gate; only its settlement ends it"),
                ))),
            }
        }
        "job_release" => {
            let job_id = job_id()?;
            let (Some(owners), Some(token)) = (session.owners, owner) else {
                return match jobs.engine.release(job_id) {
                    Ok(job) => Ok(snapshot(job)),
                    Err(unknown) => Err(fail(unknown_job(job_id, unknown))),
                };
            };
            // Its delivery ends with its terminal record's release. The owned
            // result a terminal job bears passes to a retained-result owner
            // in the same critical section that ends the hold, so a job that
            // turns terminal meanwhile cannot have its hold ended without
            // its result passed on; the reply carries that owner, which lasts
            // until the result's acknowledgement or surrender.
            let mut passed = Err(Transfer::NotOwner);
            let released = jobs.engine.release_passing(job_id, |result, live| {
                passed = pass_result(owners, token, job_id, result, live);
                passed.is_ok()
            });
            match released {
                Ok((job, Passing::Passed)) => Ok(Reply::Job {
                    id,
                    job,
                    owner: passed.ok(),
                }),
                Ok((job, Passing::NoResult)) => {
                    // A terminal record released without a result to pass
                    // on ends its delivery; a job still running keeps it.
                    if !matches!(job.state, JobState::Queued | JobState::Running) {
                        owners.free(token);
                    }
                    Ok(snapshot(job))
                }
                Ok((_, Passing::Kept)) => Err(fail(match passed {
                    Err(Transfer::Exhausted) => (
                        "result_owner_invariant",
                        format!(
                            "internal invariant failure: no retained-result owner is free although each live one owns a distinct held result; job {job_id}'s record, its result and its owner are kept unchanged"
                        ),
                    ),
                    _ => owner_parts(Refusal::Unknown),
                })),
                Err(unknown) => {
                    owners.free(token);
                    Err(fail(unknown_job(job_id, unknown)))
                }
            }
        }
        "job_status" => {
            let job_id = job_id()?;
            let Some(owners) = session.owners else {
                return Err(fail((
                    "unsupported_message",
                    format!("\"job_status\" requires the negotiated \"{CORRELATED_CAPABILITY}\" capability"),
                )));
            };
            // An owner it presents must own this job or its result; none is
            // needed: status grants no authority.
            match object.field("owner") {
                Field::Absent => {}
                Field::Text(owner) => {
                    owners
                        .check(owner, |bound| {
                            bound == Bound::Job(job_id) || matches!(bound, Bound::Result(held) if held.job == job_id)
                        })
                        .map_err(|refusal| owner_failure(id, refusal))?;
                }
                _ => return Err(owner_failure(id, Refusal::Malformed)),
            }
            match jobs.engine.observe(job_id) {
                Ok((job, owned)) => Ok(Reply::Tree(status_reply(id, &job, owned))),
                Err(unknown) => Err(fail(unknown_job(job_id, unknown))),
            }
        }
        #[cfg(target_os = "linux")]
        "result_read" => {
            let job_id = job_id()?;
            let (token, result) = match owned_result(object, session, job_id) {
                Ok(owned) => owned,
                Err(refused @ ("owner_unknown", _)) => {
                    let refused = match ended_owner(object, jobs.engine, job_id, refused) {
                        Ok((_, recorded)) => result_refused(job_id, ResultRefused::Released(recorded)),
                        Err(refused) => refused,
                    };
                    return Err(fail(refused));
                }
                Err(refused) => return Err(fail(refused)),
            };
            let request = page_request(object).map_err(|message| fail(("malformed_message", message)))?;
            let Some(owners) = session.owners else {
                unreachable!("an owned result is a correlated session's");
            };
            let Some(checked) = owners.take_cursor(token) else {
                return Err(owner_failure(id, Refusal::Unknown));
            };
            // Dropped with no lock held: a reader takes the engine's lock.
            drop(checked.stale);
            let cursor = match checked.cursor {
                Some(cursor) if cursor.result() == result => cursor,
                other => {
                    drop(other);
                    match jobs.engine.read_result(job_id, result) {
                        Ok(reader) => cursor::Cursor::new(reader),
                        Err(refused) => return Err(fail(result_refused(job_id, refused))),
                    }
                }
            };
            Ok(Reply::Page {
                header: cursor::Header { id, job_id, result },
                token,
                cursor,
                request,
            })
        }
        #[cfg(target_os = "linux")]
        "result_publish_report" => {
            let job_id = job_id()?;
            let (token, result) = match owned_result(object, session, job_id) {
                Ok(owned) => owned,
                Err(refused @ ("owner_unknown", _)) => {
                    let refused = match ended_owner(object, jobs.engine, job_id, refused) {
                        Ok((_, recorded)) => result_refused(job_id, ResultRefused::Released(recorded)),
                        Err(refused) => refused,
                    };
                    return Err(fail(refused));
                }
                Err(refused) => return Err(fail(refused)),
            };
            let published = |summary: &crate::reports::ReportSummary, replayed: bool| {
                let mut reply = json!({
                    "type": "report_published",
                    "id": id,
                    "job_id": job_id,
                    "replayed": replayed,
                    "summary": summary.json(),
                });
                reply["result"] = result_reply(result);
                Reply::Tree(reply)
            };
            // Between pages the descriptor's cursor keeps the result's one
            // reader, which the publication needs. A complete traversal is
            // done with it; one under way keeps its place, and the
            // publication is refused as beside any other reader.
            if let Some(owners) = session.owners
                && let Some(checked) = owners.take_cursor(token)
            {
                // Dropped with no lock held, as for a page.
                drop(checked.stale);
                match checked.cursor {
                    Some(cursor) if !cursor.complete() => drop(owners.put_cursor(token, cursor)),
                    done => drop(done),
                }
            }
            match jobs.engine.publish_report(job_id, result) {
                Ok(crate::jobs::Published::Published(summary)) => Ok(published(&summary, false)),
                Ok(crate::jobs::Published::Replayed(summary)) => Ok(published(&summary, true)),
                Err(crate::jobs::PublishRefused::Result(refused)) => Err(fail(result_refused(job_id, refused))),
                Err(crate::jobs::PublishRefused::Absent) => Err(fail((
                    "report_absent",
                    format!("job {job_id} reserved no report: it ended before its physical authorization, and its terminal state is its whole outcome"),
                ))),
                Err(crate::jobs::PublishRefused::Failed(why) | crate::jobs::PublishRefused::Exceeded(_, why)) => {
                    Err(fail(("report_failed", format!("job {job_id}'s report was not published: {why}"))))
                }
                Err(crate::jobs::PublishRefused::Exists) => Err(fail((
                    "report_failed",
                    format!("job {job_id}'s report was not published: a report of its result already exists"),
                ))),
            }
        }
        #[cfg(target_os = "linux")]
        "report_read" | "report_release" => {
            let job_id = job_id()?;
            let result = result_identity(object).map_err(|message| fail(("malformed_message", message)))?;
            if result.job != job_id {
                return Err(fail(result_refused(job_id, ResultRefused::Mismatch)));
            }
            let refused = |refused: crate::reports::ReportRefused| {
                fail(match refused {
                    crate::reports::ReportRefused::Unknown => (
                        "report_unknown",
                        format!("no report of job {job_id}'s result is retained: never published, expired or evicted"),
                    ),
                    crate::reports::ReportRefused::WrongSession => result_refused(job_id, ResultRefused::WrongSession),
                    crate::reports::ReportRefused::Cursor => {
                        ("report_cursor", "\"cursor\" is not a position of that section".to_owned())
                    }
                    crate::reports::ReportRefused::Ineligible => (
                        "report_ineligible",
                        format!(
                            "job {job_id}'s report is not eligible for expiry: its result is not acknowledged, or a page of it is being read"
                        ),
                    ),
                })
            };
            if kind == "report_release" {
                jobs.engine.expire_report(result).map_err(refused)?;
                let mut reply = json!({ "type": "report_released", "id": id, "job_id": job_id });
                reply["result"] = result_reply(result);
                return Ok(Reply::Tree(reply));
            }
            let section = object
                .text("section")
                .and_then(crate::reports::Section::parse)
                .ok_or_else(|| {
                    fail((
                        "malformed_message",
                        "\"section\" must be \"sources\", \"artifacts\", \"members\", \"identities\" or \"diagnostics\""
                            .to_owned(),
                    ))
                })?;
            // A cursor names both of its parts as non-negative integers, or
            // is absent (the section's start): nothing else is read as a
            // position, so a malformed one never restarts the section.
            let malformed = || {
                fail((
                    "malformed_message",
                    "\"cursor\" must be { \"position\", \"offset\" } of non-negative integers".to_owned(),
                ))
            };
            let cursor = match object.field("cursor") {
                Field::Absent => crate::reports::Cursor::default(),
                Field::Object(cursor) => {
                    let part = |name: &str| match cursor.field(name) {
                        Field::Number(_) => integer_field(cursor, name),
                        _ => None,
                    };
                    match (part("position"), part("offset")) {
                        (Some(position), Some(offset)) => crate::reports::Cursor { position, offset },
                        _ => return Err(malformed()),
                    }
                }
                _ => return Err(malformed()),
            };
            let (summary, page) = jobs.engine.report_page(result, section, cursor).map_err(refused)?;
            Ok(Reply::ReportPage {
                id,
                job_id,
                result,
                summary,
                page,
            })
        }
        "result_release" => {
            let job_id = job_id()?;
            let how = match object.text("how") {
                Some("acknowledged") => Released::Acknowledged,
                Some("surrendered") => Released::Surrendered,
                _ => {
                    return Err(fail((
                        "malformed_message",
                        "\"how\" must be \"acknowledged\" or \"surrendered\"".to_owned(),
                    )));
                }
            };
            let released = |result: ResultId, how: Released, repeated: bool| {
                let mut reply = json!({
                    "type": "result_released",
                    "id": id,
                    "job_id": job_id,
                    "how": released_name(how),
                    "repeated": repeated,
                });
                reply["result"] = result_reply(result);
                Reply::Tree(reply)
            };
            let (token, result) = match owned_result(object, session, job_id) {
                Ok(owned) => owned,
                // An owner that ended with an earlier release of exactly this
                // result: the recorded disposition, while the record lasts.
                Err(refused @ ("owner_unknown", _)) => {
                    return match ended_owner(object, jobs.engine, job_id, refused) {
                        Ok((held, recorded)) => Ok(released(held, recorded, true)),
                        Err(refused) => Err(fail(refused)),
                    };
                }
                Err(refused) => return Err(fail(refused)),
            };
            let Some(owners) = session.owners else {
                unreachable!("an owned result is a correlated session's");
            };
            // The descriptor's cursor and its reader are taken out first and
            // dropped once nothing is locked; the ownership then ends.
            let checked = owners.take_cursor(token);
            let answer = match jobs.engine.release_result(job_id, result, how) {
                Ok(how) => {
                    owners.free(token);
                    Ok(released(result, how, false))
                }
                Err(ResultRefused::Released(recorded)) => {
                    owners.free(token);
                    Ok(released(result, recorded, true))
                }
                Err(ResultRefused::Unknown) => {
                    owners.free(token);
                    Err(fail(result_refused(job_id, ResultRefused::Unknown)))
                }
                Err(refused) => {
                    // Nothing was released: the cursor returns to its owner.
                    if let Some(owners::CheckedOut { cursor: Some(cursor), .. }) = checked {
                        drop(owners.put_cursor(token, cursor));
                    }
                    return Err(fail(result_refused(job_id, refused)));
                }
            };
            drop(checked);
            answer
        }
        "job_proceed" | "notification_proceed" | "scan_proceed" => {
            let job_id = job_id()?;
            let page = proceed_page(object).map_err(|message| fail(("malformed_message", message)))?;
            let request = kind;
            // The kind of a job never changes, so this holds for the gate
            // the page reaches.
            let kind = jobs.engine.status(job_id).map(|job| job.kind).ok();
            // No class of work is ever authorized as another.
            #[cfg(target_os = "linux")]
            if kind.is_some_and(|kind| {
                request
                    != match kind {
                        crate::notifications::KIND => crate::notifications::PROCEED,
                        kind if crate::scan::scheduled::is_scheduled(kind) => crate::scan::scheduled::PROCEED,
                        _ => "job_proceed",
                    }
            }) {
                return Err(fail(("gate_mismatch", format!("job {job_id}'s specification is not delivered by \"{request}\""))));
            }
            if page.declaration.is_some_and(|d| d != Declared::default())
                && let Some(kind) = kind
                && matches!(kind, "recovery" | "project_scan" | crate::ownership::recovery::KIND)
            {
                return Err(fail((
                    "malformed_message",
                    format!("a {kind} job carries no specification"),
                )));
            }
            let answer = jobs.engine.proceed_admitted(
                job_id,
                page.token,
                page.declaration,
                page.offset,
                page.data.as_bytes(),
                page.proceed,
                admission,
            );
            match answer {
                Ok(job) => Ok(snapshot(job)),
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
                Ok(job) => Ok(snapshot(job)),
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
        "engine_query" => Ok(Reply::Tree(engine_reply(id, &jobs.engine.summary()))),
        "engine_drain" => Ok(Reply::Tree(engine_reply(id, &jobs.engine.drain()))),
        "engine_shutdown" => {
            let summary = match object.field("budget_ms") {
                Field::Absent => jobs.engine.shutdown(),
                _ => {
                    let budget = integer_field(object, "budget_ms")
                        .filter(|ms| *ms <= MAX_RETIREMENT_BUDGET_MS)
                        .ok_or_else(|| {
                            fail((
                                "malformed_message",
                                format!(
                                    "\"budget_ms\" must be an integer from 0 to {MAX_RETIREMENT_BUDGET_MS}"
                                ),
                            ))
                        })?;
                    jobs.engine.shutdown_within(std::time::Duration::from_millis(budget))
                }
            };
            Ok(Reply::Tree(engine_reply(id, &summary)))
        }
        other => Err(fail((
            "unsupported_message",
            format!("unsupported message type \"{other}\""),
        ))),
    }
}

/// What a `job_proceed` page declares in `"specification": { "bytes",
/// "paths" }`, both optional counts defaulting to 0, or `None` without it.
fn declaration(object: &dyn Fields) -> Result<Option<Declared>, String> {
    let specification = match object.field("specification") {
        Field::Absent => return Ok(None),
        Field::Object(specification) => specification,
        _ => {
            return Err(
                "\"specification\" must be { \"bytes\", \"paths\" } of non-negative integers".into(),
            );
        }
    };
    let count = |name: &str| {
        if !specification.present(name) {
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

fn proceed_page(object: &dyn Fields) -> Result<Page<'_>, String> {
    let token = object
        .text("token")
        .ok_or("\"job_proceed\" requires the string \"token\" of the job's gate")?;
    let offset = integer_field(object, "offset")
        .and_then(|n| usize::try_from(n).ok())
        .ok_or("\"job_proceed\" requires an integer \"offset\" from 0 to 2^53-1")?;
    let data = match object.field("data") {
        Field::Absent => "",
        Field::Text(data) => data,
        _ => return Err("\"data\" must be a string".into()),
    };
    let proceed = match object.field("proceed") {
        Field::Absent => false,
        Field::Bool(proceed) => proceed,
        _ => return Err("\"proceed\" must be a boolean".into()),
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

fn registration_report(object: &dyn Fields) -> Result<RegistrationReport<'_>, String> {
    let text = |name: &str| {
        object
            .text(name)
            .ok_or_else(|| format!("\"job_registration\" requires the string \"{name}\""))
    };
    let round = integer_field(object, "round")
        .and_then(|n| u32::try_from(n).ok())
        .filter(|round| *round > 0)
        .ok_or("\"job_registration\" requires the positive integer \"round\"")?;
    let attempt = match object.text("attempt") {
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
        ProceedError::CreationMisplaced => (
            "authority_mismatch",
            format!("job {job_id} is not a keyed creation: a creation's authority opens no other gate"),
        ),
    }
}

const JOB_REQUESTS: [&str; 18] = [
    "job_submit",
    "job_query",
    "job_status",
    "job_cancel",
    "job_abandon",
    "job_release",
    "result_read",
    "result_release",
    "result_publish_report",
    "report_read",
    "report_release",
    "job_proceed",
    "notification_proceed",
    "scan_proceed",
    "job_registration",
    "engine_query",
    "engine_drain",
    "engine_shutdown",
];

/// Retrieval and release of the reads the session's read service accepted.
#[cfg(target_os = "linux")]
const READ_REQUESTS: [&str; 3] = ["read_query", "read_page", "read_release"];

#[cfg(target_os = "linux")]
pub(crate) fn read_reply(id: u64, read_id: u64, state: &str) -> Value {
    json!({ "type": "read", "id": id, "read_id": read_id, "state": state })
}

// Every result the read service accepts fits a reply within one frame.
#[cfg(target_os = "linux")]
const _: () = assert!(
    crate::jobs::resources::READ_RESULT_BYTES + crate::jobs::resources::READ_ENVELOPE_BYTES
        <= MAX_MESSAGE_BYTES as u64
);

#[cfg(target_os = "linux")]
fn read_unknown(id: u64, read_id: u64, unknown: reads::Unknown) -> Failure {
    let (code, message) = if unknown.expired {
        ("read_expired", format!("read {read_id} is no longer retained"))
    } else {
        ("unknown_read", format!("read {read_id} was not issued by this worker session"))
    };
    Failure {
        code,
        message,
        id: Some(id),
    }
}

/// `read_query`, `read_page` and `read_release` of `{ "read_id" }`. In a
/// correlated session an accepted read is its owner's: its query and release
/// present its `owner`, and its release ends that ownership. A page is
/// delivered to the read's live owner only, in every session.
#[cfg(target_os = "linux")]
fn read_request(kind: &str, object: &dyn Fields, id: u64, reads: &Reads, session: &Session) -> Result<Reply, Failure> {
    let read_id = integer_field(object, "read_id").ok_or_else(|| Failure {
        code: "malformed_message",
        message: format!("\"{kind}\" requires an integer \"read_id\" from 0 to 2^53-1"),
        id: Some(id),
    })?;
    let owner = match session.owners {
        None => None,
        Some(owners) => {
            let presented = presented_owner(object, session, id, Bound::Read(read_id))?;
            if presented.is_none() && owners.holder(Bound::Read(read_id)).is_some() {
                return Err(Failure {
                    code: "owner_required",
                    message: format!("read {read_id} is its owner's; \"{kind}\" must present its \"owner\""),
                    id: Some(id),
                });
            }
            presented.map(|token| (owners, token))
        }
    };
    if kind == "read_release" {
        let released = reads.release(read_id);
        if let Some((owners, token)) = owner {
            owners.free(token);
        }
        released.map_err(|unknown| read_unknown(id, read_id, unknown))?;
        return Ok(Reply::Tree(read_reply(id, read_id, "released")));
    }
    let page = if kind == "read_page" {
        if owner.is_none() {
            return Err(Failure {
                code: "owner_required",
                message: format!("read {read_id}'s pages are its owner's; \"{kind}\" must present its \"owner\""),
                id: Some(id),
            });
        }
        Some(integer_field(object, "offset").ok_or_else(|| Failure {
            code: "malformed_message",
            message: format!("\"{kind}\" requires an integer \"offset\" from 0 to 2^53-1"),
            id: Some(id),
        })?)
    } else {
        None
    };
    // A read no longer retained ends its owner's ownership.
    if let Some((owners, token)) = owner
        && reads.query_with(read_id, |_| ()).is_err()
    {
        owners.free(token);
    }
    Ok(match page {
        Some(offset) => Reply::ReadPage { id, read_id, offset },
        None => Reply::ReadQuery { id, read_id },
    })
}

/// `recovery_result` (`{ "job_id", "offset"? }`), from its typed or whole
/// decoding alike. In a correlated session an `owner` it presents must be
/// the live delivery owner of exactly that job: that ownership is what
/// classified it protected bulk, and it is checked again here.
#[cfg(target_os = "linux")]
fn recovery_result(
    object: &dyn Fields,
    id: u64,
    recovery: &recovery::Session,
    session: &Session,
) -> Result<Value, (&'static str, String)> {
    let number = |name: &str| match object.field(name) {
        Field::Number(number) => Some(number),
        _ => None,
    };
    let offset = match object.field("offset") {
        Field::Absent => None,
        _ => Some(number("offset")),
    };
    if let Some(job_id) = integer_field(object, "job_id") {
        presented_owner(object, session, id, Bound::Job(job_id))
            .map_err(|failure| (failure.code, failure.message))?;
    }
    recovery.result_at(number("job_id"), offset, id)
}

/// A records-only read to accept: one of the database, or a Backup read,
/// which is given no database connection and is answered with its own
/// failure code (`backup::READ_FAILED`) if it fails unexpectedly, or a
/// catalogue read.
#[cfg(target_os = "linux")]
enum Accepted {
    Database(reads::Read),
    /// A read of storage alone, with the code its failure is told by.
    Storage(&'static str, reads::BackupRead),
    Catalogue(crate::catalogue::Asked),
    Creations(reads::Read),
}

/// Accepts a records-only read for the read service; in a correlated
/// session its delivery ownership is reserved first and its token returned
/// with the acceptance.
#[cfg(target_os = "linux")]
fn accept_read(reads: &Reads, read: Accepted, id: u64, session: &Session) -> Result<Reply, Failure> {
    let failed = |(code, message): (&'static str, String)| Failure {
        code,
        message,
        id: Some(id),
    };
    let capacity = || {
        failed((
            "read_capacity",
            "the session holds as many reads as it can; try again once one is released".to_owned(),
        ))
    };
    let token = match session.owners {
        None => None,
        Some(owners) => Some(
            reserve(owners, Pool::Reads, |bound| {
                matches!(bound, Bound::Read(read_id) if reads.query_with(read_id, |_| ()).is_err())
            })
            .ok_or_else(capacity)?,
        ),
    };
    let submitted = match read {
        Accepted::Database(read) => reads.submit(recovery::READ_FAILED, read),
        Accepted::Creations(read) => reads.submit(crate::creations::READ_FAILED, read),
        Accepted::Storage(failure, read) => reads.submit_backup(failure, read),
        Accepted::Catalogue(crate::catalogue::Asked::Paged(read)) => reads.submit_paged(crate::catalogue::READ_FAILED, read),
        Accepted::Catalogue(crate::catalogue::Asked::Small(read)) => reads.submit(crate::catalogue::READ_FAILED, read),
    };
    match submitted {
        Ok(read_id) => {
            let mut reply = read_reply(id, read_id, "pending");
            if let (Some(owners), Some(token)) = (session.owners, token) {
                owners.bind(token, Bound::Read(read_id));
                reply["owner"] = owners::decimal(token).into();
            }
            Ok(Reply::Tree(reply))
        }
        Err(refused) => {
            if let (Some(owners), Some(token)) = (session.owners, token) {
                owners.free(token);
            }
            Err(match refused {
                reads::Refused::Capacity => capacity(),
                reads::Refused::Retired => failed((
                    "read_unavailable",
                    "the worker session is ending; no read is accepted".to_owned(),
                )),
                reads::Refused::Replacing => failed((
                    "read_unavailable",
                    "the application database is being replaced; try again once it is adopted".to_owned(),
                )),
            })
        }
    }
}

/// A descriptor of `pool`; when every one is held, those whose job or read
/// is `gone` are freed first.
fn reserve(owners: &Owners, pool: Pool, gone: impl Fn(Bound) -> bool) -> Option<u64> {
    owners.reserve(pool).or_else(|| {
        owners.sweep(pool, gone);
        owners.reserve(pool)
    })
}

/// What a creation-ticket issuance request names.
const ISSUANCE_MEMBERS: [&str; 9] =
    ["type", "id", "submission", "operation_type", "scope", "issuance", "operation_id", "authority", "authority_owner"];

/// What a read of an owner's creations names (`crate::creations`).
const CREATION_READ_MEMBERS: [&str; 9] =
    ["type", "id", "operation_type", "scope", "operation_id", "limit", "after", "authority", "authority_owner"];

/// What a catalogue read names (`crate::catalogue`).
const CATALOGUE_MEMBERS: [&str; 7] = ["type", "id", "read", "subject", "query", "authority", "authority_owner"];

/// What a helper's change names (`crate::helper`).
const HELPER_MEMBERS: [&str; 14] = [
    "type", "id", "submission", "change", "session", "token_digest", "platform", "status", "detail_code", "message", "link", "expected_link",
    "authority", "authority_owner",
];

/// The requests whose validation reads members whole, as object trees: the
/// members each reads whole, and those whose presence alone it reads.
const WHOLE: [(&str, &[&str], &[&str]); 28] = [
    // Creation-ticket issuance (NAA-WP5-C-C2).
    ("creation_issue", &ISSUANCE_MEMBERS, &[]),
    ("creation_prepare", &ISSUANCE_MEMBERS, &[]),
    ("creation_recover", &ISSUANCE_MEMBERS, &[]),
    ("creation_resume", &ISSUANCE_MEMBERS, &[]),
    ("creation_close", &ISSUANCE_MEMBERS, &[]),
    ("creation_status", &CREATION_READ_MEMBERS, &[]),
    ("creation_list", &CREATION_READ_MEMBERS, &[]),
    // `authority` and `authority_owner` name the request's own authority
    // (NAA-WP5-C).
    ("job_submit", &["type", "id", "submission", "job", "authority", "authority_owner"], &["specification"]),
    ("recovery_view", &["type", "id", "scope", "after", "reports", "authority", "authority_owner"], &[]),
    (
        "recovery_obligations",
        &["type", "id", "scope", "operation_id", "decision", "offset", "authority", "authority_owner"],
        &[],
    ),
    // The managed Backup reads (DBF-L4-WP3).
    ("backup_list", &["type", "id", "limit", "after", "before", "authority", "authority_owner"], &[]),
    ("backup_inspect", &["type", "id", "filename", "authority", "authority_owner"], &[]),
    ("catalogue_projects", &CATALOGUE_MEMBERS, &[]),
    ("catalogue_assets", &CATALOGUE_MEMBERS, &[]),
    ("catalogue_library", &CATALOGUE_MEMBERS, &[]),
    ("catalogue_release", &CATALOGUE_MEMBERS, &[]),
    ("catalogue_picker", &CATALOGUE_MEMBERS, &[]),
    ("catalogue_tags", &CATALOGUE_MEMBERS, &[]),
    ("catalogue_options", &CATALOGUE_MEMBERS, &[]),
    ("catalogue_settings", &CATALOGUE_MEMBERS, &[]),
    ("catalogue_processing", &CATALOGUE_MEMBERS, &[]),
    ("catalogue_books", &CATALOGUE_MEMBERS, &[]),
    ("catalogue_notes", &CATALOGUE_MEMBERS, &[]),
    ("catalogue_book_export", &CATALOGUE_MEMBERS, &[]),
    ("catalogue_releases", &CATALOGUE_MEMBERS, &[]),
    ("helper_read", &CATALOGUE_MEMBERS, &[]),
    ("helper_change", &HELPER_MEMBERS, &[]),
    ("notification_read", &CATALOGUE_MEMBERS, &[]),
];

/// An ordinary request, accepting every shape each request kind has always
/// accepted, with the same codes and messages. Decoded typed and borrowed
/// ([`Typed`]) unless its kind reads members whole ([`WHOLE`]); then only
/// those members become trees, every other member being validated and
/// skipped, so no ignored member of any size or depth is ever built.
fn respond(payload: &[u8], session: &Session) -> Result<Reply, Failure> {
    let typed = parse_typed(payload)?;
    #[cfg(target_os = "linux")]
    if let Some(answer) = authentication_request(&typed, payload, session)
        .or_else(|| unbound_request(&typed, payload, session))
        .or_else(|| scheduled_request(&typed, payload, session))
    {
        return answer;
    }
    let whole = (&typed as &dyn Fields)
        .text("type")
        .and_then(|kind| WHOLE.iter().find(|(whole, ..)| *whole == kind));
    let Some((_, keep, presence)) = whole else {
        return dispatch(&typed, session);
    };
    drop(typed);
    let tree = fields::kept(payload, keep, presence).map_err(not_object)?;
    dispatch(&tree, session)
}

/// A protected or retirement request, decoded typed and borrowed.
fn respond_typed(payload: &[u8], session: &Session) -> Result<Reply, Failure> {
    let typed = parse_typed(payload)?;
    #[cfg(target_os = "linux")]
    if let Some(answer) = authentication_request(&typed, payload, session).or_else(|| scheduled_request(&typed, payload, session)) {
        return answer;
    }
    dispatch(&typed, session)
}

/// An authentication request (`authentication::REQUESTS`), answered by the
/// session's authentication communication, which decodes its frame itself,
/// borrowed; `None` for any other request.
#[cfg(target_os = "linux")]
fn authentication_request(object: &dyn Fields, payload: &[u8], session: &Session) -> Option<Result<Reply, Failure>> {
    let kind = object.text("type").filter(|kind| authentication::REQUESTS.contains(kind))?;
    let id = request_id(object);
    let fail = |code, message: String| Failure { code, message, id };
    let (Some(channel), Some(owners), Some(jobs), true) =
        (session.authentication, session.owners, session.granted_jobs(), session.granted.authentication)
    else {
        return Some(Err(fail(
            "unsupported_message",
            format!("\"{kind}\" requires the negotiated \"{AUTHENTICATION_CAPABILITY}\" capability"),
        )));
    };
    let Some(id) = id else {
        return Some(Err(fail("malformed_message", format!("\"{kind}\" requires an integer \"id\" from 0 to 2^53-1"))));
    };
    let context = authentication::Context { channel, owners, engine: jobs.engine };
    Some(
        authentication::respond(kind, payload, id, &context)
            .map(|answered| match answered {
                authentication::Answered::Tree(reply) => Reply::Tree(reply),
                authentication::Answered::Query { id, auth_id } => Reply::Authentication { id, auth_id },
            })
            .map_err(|failed| match failed {
                authentication::Failed::Owner(refusal) => owner_failure(id, refusal),
                authentication::Failed::Code(code, message) => Failure { code, message, id: Some(id) },
            }),
    )
}

/// A request that acts for no web request and takes its members borrowed from
/// its frame: the application's observations (`crate::observations`), its
/// index of generated images (`crate::publications`) and the question whether
/// the database answers (`crate::health`); `None` for any other request. None
/// is an action, so none is ever admitted for want of an authority, and each
/// is refused with one.
#[cfg(target_os = "linux")]
fn unbound_request(object: &dyn Fields, payload: &[u8], session: &Session) -> Option<Result<Reply, Failure>> {
    let kind = object
        .text("type")
        .filter(|kind| *kind == crate::health::READ || crate::observations::REQUESTS.contains(kind) || crate::publications::REQUESTS.contains(kind))?;
    let id = request_id(object);
    let fail = |(code, message): (&'static str, String)| Failure { code, message, id };
    Some((|| {
        if object.present("authority") || object.present("authority_owner") {
            return Err(fail(("malformed_message", format!("\"{kind}\" acts for no request and takes no authority"))));
        }
        let Some(id) = id else {
            return Err(fail(("malformed_message", format!("\"{kind}\" requires an integer \"id\" from 0 to 2^53-1"))));
        };
        let (Some(jobs), true) = (session.granted_jobs(), session.granted.recovery) else {
            return Err(fail(("unsupported_message", format!("\"{kind}\" requires the negotiated \"{RECOVERY_CAPABILITY}\" capability"))));
        };
        let Some(recovery) = &jobs.recovery else {
            return Err(fail(("unsupported_message", format!("\"{kind}\" requires a composition with an application database"))));
        };
        // Its members were skipped when the frame was read, not checked.
        crate::specification::json::validate(payload, &|| false)
            .map_err(|_| fail(("malformed_message", format!("\"{kind}\" is not JSON"))))?;
        if kind == crate::health::READ {
            return accept_read(recovery.reads, Accepted::Database(crate::health::read(payload).map_err(fail)?), id, session);
        }
        let Some(owners) = session.owners else {
            return Err(fail(("unsupported_message", format!("\"{kind}\" requires the negotiated \"{CORRELATED_CAPABILITY}\" capability"))));
        };
        if kind == crate::publications::READ {
            return accept_read(recovery.reads, Accepted::Database(crate::publications::read(payload, recovery.composition).map_err(fail)?), id, session);
        }
        let submission = integer_field(object, "submission")
            .ok_or_else(|| fail(("malformed_message", format!("\"{kind}\" requires an integer \"submission\" from 0 to 2^53-1"))))?;
        if kind == crate::publications::CHANGE {
            let publishing = crate::publications::Publishing::accept(payload, recovery.composition, jobs.engine.resources()).map_err(fail)?;
            return owned_phased_job(submission, crate::publications::GRANT, Work::Continuation(Box::new(publishing)), id, jobs.engine, owners);
        }
        let observing = crate::observations::Observing::accept(kind, payload, recovery.composition, jobs.engine.resources()).map_err(fail)?;
        owned_phased_job(submission, crate::observations::GRANT, Work::Continuation(Box::new(observing)), id, jobs.engine, owners)
    })())
}

/// A request of the application's own project scans
/// (`crate::scan::scheduled`), checked by its frame alone; `None` for any
/// other request. None is an action, so none is ever admitted for want of an
/// authority, and each is refused with one.
#[cfg(target_os = "linux")]
fn scheduled_request(object: &dyn Fields, payload: &[u8], session: &Session) -> Option<Result<Reply, Failure>> {
    use crate::scan::scheduled::{self, Asking};
    let kind = object.text("type").filter(|kind| scheduled::REQUESTS.contains(kind))?;
    let id = request_id(object);
    let fail = |(code, message): (&'static str, String)| Failure { code, message, id };
    Some((|| {
        if object.present("authority") || object.present("authority_owner") {
            return Err(fail(("malformed_message", format!("\"{kind}\" acts for no request and takes no authority"))));
        }
        let id = id.ok_or_else(|| fail(("malformed_message", format!("\"{kind}\" requires an integer \"id\" from 0 to 2^53-1"))))?;
        let required = |capability: &str| fail(("unsupported_message", format!("\"{kind}\" requires the negotiated \"{capability}\" capability")));
        let (Some(jobs), true) = (session.granted_jobs(), session.granted.recovery) else { return Err(required(RECOVERY_CAPABILITY)) };
        let Some(owners) = session.owners else { return Err(required(CORRELATED_CAPABILITY)) };
        let Some(recovery) = &jobs.recovery else {
            return Err(fail(("unsupported_message", format!("\"{kind}\" requires a composition with an application database"))));
        };
        if kind != scheduled::READ && !jobs.gated {
            return Err(fail(("unsupported_message", format!("\"{kind}\" requires a session that gates its jobs"))));
        }
        // Its members were skipped when the frame was read, not checked.
        crate::specification::json::validate(payload, &|| false)
            .map_err(|_| fail(("malformed_message", format!("\"{kind}\" is not JSON"))))?;
        let scheduled::Request { generation, asking } = scheduled::Request::parse(kind, payload).map_err(fail)?;
        let composition = recovery.composition;
        let current = || scheduled::of_generation(composition, &generation).map_err(fail);
        let submission = || {
            integer_field(object, "submission")
                .ok_or_else(|| fail(("malformed_message", format!("\"{kind}\" requires an integer \"submission\" from 0 to 2^53-1"))))
        };
        match asking {
            Asking::EligibleProjects => {
                current()?;
                let read = scheduled::eligible_projects(generation);
                accept_read(recovery.reads, Accepted::Catalogue(crate::catalogue::Asked::Paged(read)), id, session)
            }
            Asking::Project(asked) => {
                let submission = submission()?;
                current()?;
                let project = asked.project;
                let work = Work::Continuation(Box::new(crate::scan::Scanning::new(Arc::clone(composition), asked)));
                let admitted = owned_job(submission, &crate::scan::grant(project), work, Engine::submit_gated_alone, id, jobs.engine, owners)?;
                Ok(admitted.unwrap_or_else(|| Reply::Tree(scheduled::skipped(id, project))))
            }
            Asking::Schedule(timing) => {
                let submission = submission()?;
                current()?;
                let work = Work::Continuation(Box::new(scheduled::Scheduling::new(Arc::clone(composition), generation, timing)));
                accepted(owned_job(submission, scheduled::SCHEDULE_GRANT, work, Engine::submit_gated, id, jobs.engine, owners)?, id)
            }
            Asking::Proceed(operation) => {
                let named = integer_field(object, "job_id").and_then(|job| jobs.engine.status(job).ok());
                if let Some(job) = named.filter(|job| scheduled::mismatched(job.kind, operation)) {
                    return Err(fail(("gate_mismatch", format!("job {} is not one \"{kind}\" of {operation:?} proceeds", job.id))));
                }
                current()?;
                job_request(kind, object, id, session, SpecificationAuthority::Unbound)
            }
        }
    })())
}

fn dispatch(object: &dyn Fields, session: &Session) -> Result<Reply, Failure> {
    let id = request_id(object);
    let fail = |code, message: &str| Failure {
        code,
        message: message.into(),
        id,
    };
    let kind = message_type(object).map_err(|failure| fail(failure.code, &failure.message))?;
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
    let jobs = session.granted_jobs();
    // Request-bound admission (NAA-WP5-C): once the session's engine has an
    // authentication owner, a protected request is accepted only under its
    // own authority, admitted here and held (shared) until its acceptance
    // below is complete, so no revoking transition commits in between.
    #[cfg(target_os = "linux")]
    let gate;
    #[cfg(target_os = "linux")]
    let mut admitting = None;
    #[cfg(target_os = "linux")]
    if let (Some(action), Some(granted)) = (authority_needed(kind, object, session), jobs)
        && let Some(submitter) = granted.engine.authentication()
    {
        gate = submitter.gate().ok_or_else(|| {
            fail(
                "authentication_unavailable",
                "the session's authentication authority is not established; no protected request is accepted",
            )
        })?;
        let presented = presented_binding(action, object).map_err(|message| fail("malformed_message", &message))?;
        let authorization = presented_authority(kind, object, request_id()?, session, granted.engine)?;
        admitting = Some(gate.admit(*authorization, presented).map_err(|refused| {
            fail(refused.code(), &format!("\"{kind}\" is not accepted: its authority is {}", refused_text(refused)))
        })?);
    }
    #[cfg(target_os = "linux")]
    let (issuance, deleted_pages, capability) = match admitting.as_mut().and_then(|admitting| admitting.take_owner()) {
        Some(Owner::Creation(owner)) => (Some(owner), None, None),
        Some(Owner::DeletedPages(owner)) => (None, Some(owner), None),
        Some(Owner::Capability(digest)) => (None, None, Some(digest)),
        None => (None, None, None),
    };
    #[cfg(target_os = "linux")]
    let admission = match admitting.as_mut() {
        Some(admitting) => SpecificationAuthority::Authorized(match (admitting.take_creation(), deleted_pages) {
            (Some(creation), _) => JobBound::Creation(creation),
            (None, Some(owner)) => JobBound::DeletedPages(owner),
            (None, None) => JobBound::Nothing,
        }),
        None => SpecificationAuthority::Unbound,
    };
    // An issuance is accepted here, still under its admission (NAA-TKT-D04).
    #[cfg(target_os = "linux")]
    if crate::issuance::REQUESTS.contains(&kind) {
        let id = request_id()?;
        return creation_issuance(kind, object, id, session, issuance);
    }
    #[cfg(target_os = "linux")]
    if kind == crate::creations::CLOSE {
        let id = request_id()?;
        return creation_closing(object, id, session, issuance);
    }
    #[cfg(target_os = "linux")]
    if kind == crate::helper::CHANGE {
        let id = request_id()?;
        return helper_change(object, id, session, capability);
    }
    #[cfg(not(target_os = "linux"))]
    let admission = SpecificationAuthority::Unbound;
    #[cfg(target_os = "linux")]
    if [crate::notifications::READ, crate::notifications::SUBMIT, crate::notifications::PROCEED].contains(&kind) {
        // What acts for a request is that request's, whatever this is.
        if object.present("authority") || object.present("authority_owner") {
            return Err(fail("malformed_message", &format!("\"{kind}\" acts for no request and takes no authority")));
        }
        if session.owners.is_none() {
            return Err(required(CORRELATED_CAPABILITY));
        }
        if kind == crate::notifications::SUBMIT {
            return notification_submission(object, request_id()?, session);
        }
    }
    if JOB_REQUESTS.contains(&kind) {
        if jobs.is_none() {
            return Err(required(JOBS_CAPABILITY));
        }
        return job_request(kind, object, request_id()?, session, admission);
    }
    #[cfg(target_os = "linux")]
    if recovery::REQUESTS.contains(&kind)
        || READ_REQUESTS.contains(&kind)
        || crate::backup::READS.contains(&kind)
        || crate::catalogue::REQUESTS.contains(&kind)
        || crate::creations::READS.contains(&kind)
        || kind == crate::helper::READ
        || kind == crate::notifications::READ
    {
        let (Some(jobs), true) = (jobs, session.granted.recovery) else {
            return Err(required(RECOVERY_CAPABILITY));
        };
        let Some(composition) = &jobs.recovery else {
            return Err(required(RECOVERY_CAPABILITY));
        };
        let id = request_id()?;
        let failed = |(code, message): (&'static str, String)| Failure {
            code,
            message,
            id: Some(id),
        };
        if READ_REQUESTS.contains(&kind) {
            return read_request(kind, object, id, composition.reads, session);
        }
        if crate::backup::READS.contains(&kind) {
            let Some(managed) = composition.composition.backups() else {
                return Err(failed(("unsupported_message", format!("\"{kind}\" requires a composition that manages Backups"))));
            };
            let Some(tree) = object.tree() else {
                return Err(failed(("malformed_message", format!("\"{kind}\" is decoded only whole"))));
            };
            let read = crate::backup::read(Arc::clone(managed), kind, tree).map_err(failed)?;
            return accept_read(composition.reads, Accepted::Storage(crate::backup::READ_FAILED, read), id, session);
        }
        if crate::catalogue::REQUESTS.contains(&kind) {
            // Its result has no way out but its owner's pages.
            if session.owners.is_none() {
                return Err(required(CORRELATED_CAPABILITY));
            }
            let Some(tree) = object.tree() else {
                return Err(failed(("malformed_message", format!("\"{kind}\" is decoded only whole"))));
            };
            if let Some(project) = crate::catalogue::ownership_inspected(kind, tree).map_err(failed)? {
                let read = crate::ownership::recovery::inspection(Arc::clone(composition.composition), project);
                return accept_read(composition.reads, Accepted::Storage(crate::catalogue::READ_FAILED, read), id, session);
            }
            let owner = match admitting {
                Some(_) => crate::catalogue::DeletedPages::Of(deleted_pages),
                None => crate::catalogue::DeletedPages::AsNamed,
            };
            let read = crate::catalogue::read(kind, tree, owner).map_err(failed)?;
            return accept_read(composition.reads, Accepted::Catalogue(read), id, session);
        }
        if kind == crate::helper::READ {
            // Its result has no way out but its owner's pages, and it answers
            // only the capability its own authority derived.
            if session.owners.is_none() {
                return Err(required(CORRELATED_CAPABILITY));
            }
            let Some(token) = capability else {
                return Err(failed(("authentication_unavailable", format!("\"{kind}\" is accepted only under the session's established authentication authority"))));
            };
            let Some(tree) = object.tree() else {
                return Err(failed(("malformed_message", format!("\"{kind}\" is decoded only whole"))));
            };
            let read = crate::helper::read(tree, token).map_err(failed)?;
            return accept_read(composition.reads, Accepted::Catalogue(crate::catalogue::Asked::Paged(read)), id, session);
        }
        if kind == crate::notifications::READ {
            let Some(tree) = object.tree() else {
                return Err(failed(("malformed_message", format!("\"{kind}\" is decoded only whole"))));
            };
            let read = crate::notifications::read(tree).map_err(failed)?;
            return accept_read(composition.reads, Accepted::Catalogue(crate::catalogue::Asked::Paged(read)), id, session);
        }
        if crate::creations::READS.contains(&kind) {
            // Only the owner the request's own authority derived is served.
            let Some(owner) = issuance else {
                return Err(failed(("authentication_unavailable", format!("\"{kind}\" is accepted only under the session's established authentication authority"))));
            };
            let Some(tree) = object.tree() else {
                return Err(failed(("malformed_message", format!("\"{kind}\" is decoded only whole"))));
            };
            let read = crate::creations::read(kind, tree, owner.hex()).map_err(failed)?;
            return accept_read(composition.reads, Accepted::Creations(read), id, session);
        }
        let recovery_session = recovery::Session {
            composition: composition.composition,
            engine: jobs.engine,
        };
        if kind == "recovery_result" {
            return recovery_result(object, id, &recovery_session, session)
                .map(Reply::Tree)
                .map_err(failed);
        }
        let Some(tree) = object.tree() else {
            return Err(failed(("malformed_message", format!("\"{kind}\" is decoded only whole"))));
        };
        return match recovery_session.respond(kind, tree, id).map_err(failed)? {
            recovery::Answer::Now(reply) => Ok(Reply::Tree(reply)),
            recovery::Answer::Read(read) => accept_read(composition.reads, Accepted::Database(read), id, session),
        };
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
            match object.field("payload") {
                Field::Absent => {}
                Field::Text(text) => {
                    pong["payload"] = Value::String(text.to_owned());
                }
                _ => {
                    return Err(fail("malformed_message", "\"payload\" must be a string"));
                }
            }
            Ok(Reply::Tree(pong))
        }
        "hello" => Err(fail(
            "unsupported_message",
            "the handshake has already completed",
        )),
        other => Err(fail(
            "unsupported_message",
            &format!("unsupported message type {:?}", crate::specification::shown(other)),
        )),
    }
}

/// The action a request's acceptance needs its own authority for once the
/// session's engine has an authentication owner (NAA-WP5-C; WP5-R2): new
/// work, control, the acceptance of a specification and a user-directed
/// report expiry change state; status, results, reports and the recovery
/// views read. Indispensable settlement of accepted work needs none: its
/// owner's releases, abandonment of its own job before its execution was
/// accepted (`job_abandon`), registration and legacy reports, report publication,
/// the retrieval and release of reads it accepted, and the engine's
/// supervision. Status and result retrieval need none only for the verified
/// delivery owner of exactly the job or result the request names
/// ([`verified_owner`]): a delivery owner is held only by the component that
/// accepted the work. An `owner` member's presence proves nothing, and
/// neither a protected lane nor an omitted capability admits anything.
#[cfg(target_os = "linux")]
fn authority_needed(kind: &str, object: &dyn Fields, session: &Session) -> Option<Action> {
    match kind {
        // Earlier pages prepare; the page that authorizes execution accepts.
        "job_proceed" => matches!(object.field("proceed"), Field::Bool(true)).then_some(Action::JobProceed),
        "job_query" | "job_status" | "result_read" if verified_owner(kind, object, session) => None,
        kind => Action::parse(kind),
    }
}

/// Whether the request presents the live delivery owner of exactly what it
/// names, in a correlated session: the job (`job_query`), the job or its
/// retained result (`job_status`), or the retained result itself
/// (`result_read`). An uncorrelated session has no delivery owners, so it
/// never has this exception.
#[cfg(target_os = "linux")]
fn verified_owner(kind: &str, object: &dyn Fields, session: &Session) -> bool {
    let (Some(owners), Some(owner), Some(job)) = (session.owners, object.text("owner"), integer_field(object, "job_id")) else {
        return false;
    };
    let result = result_identity(object).ok();
    let expects = |bound: Bound| match (kind, bound) {
        ("job_query" | "job_status", Bound::Job(held)) => held == job,
        ("job_status", Bound::Result(held)) => held.job == job,
        ("result_read", Bound::Result(held)) => held.job == job && result == Some(held),
        _ => false,
    };
    owners.check(owner, expects).is_ok()
}

/// What the request itself addresses, derived from it as its acceptance
/// reads it: compared with what its authorization was resolved for.
#[cfg(target_os = "linux")]
fn presented_binding(action: Action, object: &dyn Fields) -> Result<Binding, String> {
    let job = || integer_field(object, "job_id").ok_or_else(|| format!("\"{}\" requires an integer \"job_id\" from 0 to 2^53-1", action.name()));
    let target = match action {
        Action::JobSubmit => {
            let tree = object.tree().ok_or("\"job_submit\" is decoded only whole")?;
            let submission = integer_field(object, "submission").ok_or("\"job_submit\" requires an integer \"submission\" from 0 to 2^53-1")?;
            let described = tree.get("job").and_then(Value::as_object);
            let text = |name: &str| described.and_then(|job| job.get(name)).and_then(Value::as_str);
            return Ok(Binding::of(action, &Target::Submission { submission, kind: text("kind"), project: text("project") }));
        }
        // What is changed and the session named are part of what was
        // authorized, so neither can be exchanged afterwards.
        Action::HelperChange => {
            let submission = integer_field(object, "submission").ok_or("\"helper_change\" requires an integer \"submission\" from 0 to 2^53-1")?;
            return Ok(Binding::of(action, &Target::Submission { submission, kind: object.text("change"), project: object.text("session") }));
        }
        Action::JobCancel | Action::JobProceed | Action::JobQuery | Action::JobStatus => Target::Job(job()?),
        Action::ResultRead | Action::ReportRead | Action::ReportRelease => {
            let result = result_identity(object)?;
            Target::Result { job: job()?, session: result.session }
        }
        Action::RecoveryView | Action::RecoveryObligations | Action::BackupList | Action::BackupInspect => Target::None,
        Action::RecoveryResult => integer_field(object, "job_id").map_or(Target::None, Target::Job),
        Action::CatalogueProjects
        | Action::CatalogueAssets
        | Action::CatalogueLibrary
        | Action::CatalogueRelease
        | Action::CataloguePicker
        | Action::CatalogueTags
        | Action::CatalogueOptions
        | Action::CatalogueSettings
        | Action::CatalogueProcessing
        | Action::CatalogueBooks
        | Action::CatalogueNotes
        | Action::CatalogueBookExport
        | Action::CatalogueReleases
        | Action::HelperRead => {
            let tree = object.tree().ok_or_else(|| format!("\"{}\" is decoded only whole", action.name()))?;
            let (read, subject) = crate::catalogue::named(tree)?;
            return Ok(Binding::of(action, &Target::Catalogue { read, subject }));
        }
        Action::CreationIssue
        | Action::CreationPrepare
        | Action::CreationRecover
        | Action::CreationResume
        | Action::CreationStatus
        | Action::CreationList
        | Action::CreationClose => {
            let name = action.name();
            let owned = action.owned_creation().ok_or("not a request for a creation owner")?;
            let text = |member: &str| object.text(member).ok_or_else(|| format!("\"{name}\" requires a string \"{member}\""));
            let submission = owned
                .submitted
                .then(|| integer_field(object, "submission").ok_or_else(|| format!("\"{name}\" requires an integer \"submission\" from 0 to 2^53-1")))
                .transpose()?;
            let exclusive = match (owned.issuance, object.field("issuance")) {
                (true, Field::Text("ordinary")) => false,
                (true, Field::Text("exclusive")) => true,
                (false, Field::Absent) => false,
                (true, _) => return Err(format!("\"{name}\" requires its \"issuance\": \"ordinary\" or \"exclusive\"")),
                (false, _) => return Err(format!("\"{name}\" names no \"issuance\"")),
            };
            let operation = match (owned.operation, object.field("operation_id")) {
                (true, _) => Some(text("operation_id")?),
                (false, Field::Absent) => None,
                (false, _) => return Err(format!("\"{name}\" names no \"operation_id\"")),
            };
            return Ok(Binding::of(
                action,
                &Target::Creation { submission, operation_type: text("operation_type")?, scope: text("scope")?, exclusive, operation },
            ));
        }
    };
    Ok(Binding::of(action, &target))
}

/// Accepts one creation-ticket issuance (NAA-WP5-C-C2): what it names is
/// checked, its signing's complete Authentication reservation and its
/// delivery owner reserved, and its job admitted, all while the request's
/// admission holds the gate, so its acceptance is ordered against every
/// revoking transition. It is accepted only with the owner its own
/// authorization derived, and only in a session with delivery ownership,
/// the ticket's only way out: a composition without an authentication
/// owner, or a recovery composition, issues nothing.
#[cfg(target_os = "linux")]
fn creation_issuance(
    kind: &str,
    object: &dyn Fields,
    id: u64,
    session: &Session,
    owner: Option<crate::authentication::security::IssuanceOwner>,
) -> Result<Reply, Failure> {
    let fail = |(code, message): (&'static str, String)| Failure { code, message, id: Some(id) };
    let Some(jobs) = session.granted_jobs() else {
        return Err(fail(("unsupported_message", format!("\"{kind}\" requires the negotiated \"{JOBS_CAPABILITY}\" capability"))));
    };
    let (Some(owner), Some(submitter), Some(recovery)) = (owner, jobs.engine.authentication(), &jobs.recovery) else {
        return Err(fail((
            "authentication_unavailable",
            format!("\"{kind}\" is accepted only under the session's established authentication authority"),
        )));
    };
    // Its ticket is delivered only to the job's delivery owner, so a session
    // without delivery ownership could never receive what it accepted.
    let Some(owners) = session.owners else {
        return Err(fail((
            "unsupported_message",
            format!("\"{kind}\" requires the negotiated \"{CORRELATED_CAPABILITY}\" capability"),
        )));
    };
    let submission = integer_field(object, "submission")
        .ok_or_else(|| fail(("malformed_message", format!("\"{kind}\" requires an integer \"submission\" from 0 to 2^53-1"))))?;
    let text = |member: &str| object.text(member).unwrap_or_default();
    let request = crate::issuance::Request::new(
        kind,
        &owner,
        text("operation_type"),
        text("scope"),
        object.text("issuance") == Some("exclusive"),
        object.text("operation_id"),
    )
    .map_err(fail)?;
    // The signing's complete reservation is made before acceptance and held
    // by the job until it ends: an accepted issuance never needs ordinary
    // Authentication capacity again. A shortfall refuses only this request,
    // before anything is accepted or written.
    let signing = submitter.reserve(&request.signing()).map_err(|error| {
        fail(match error {
            crate::authentication::service::ServiceError::Capacity { never: false, .. } => (
                "authentication_busy",
                "the authentication capacity a creation ticket's signing needs is in use; try again shortly".into(),
            ),
            crate::authentication::service::ServiceError::Capacity { never: true, resource } => (
                "authentication_limit",
                format!("a creation ticket's signing can never fit the authentication {} capacity", resource.name()),
            ),
            other => ("authentication_unavailable", other.to_string()),
        })
    })?;
    let work = Work::Continuation(Box::new(crate::issuance::Issuing::new(
        Arc::clone(recovery.composition),
        signing,
        owner,
        request,
    )));
    owned_phased_job(submission, crate::issuance::PROJECT, work, id, jobs.engine, owners)
}

/// Accepts the closing of one of the owner's operations
/// (`crate::creations`), under the same conditions as an issuance and as a
/// job of the same kind: its outcome is told only to its delivery owner.
#[cfg(target_os = "linux")]
fn creation_closing(
    object: &dyn Fields,
    id: u64,
    session: &Session,
    owner: Option<crate::authentication::security::IssuanceOwner>,
) -> Result<Reply, Failure> {
    let kind = crate::creations::CLOSE;
    let fail = |(code, message): (&'static str, String)| Failure { code, message, id: Some(id) };
    let (Some(jobs), Some(owners)) = (session.granted_jobs(), session.owners) else {
        return Err(fail(("unsupported_message", format!("\"{kind}\" requires the negotiated \"{CORRELATED_CAPABILITY}\" capability"))));
    };
    let (Some(owner), Some(recovery)) = (owner, &jobs.recovery) else {
        return Err(fail((
            "authentication_unavailable",
            format!("\"{kind}\" is accepted only under the session's established authentication authority"),
        )));
    };
    let submission = integer_field(object, "submission")
        .ok_or_else(|| fail(("malformed_message", format!("\"{kind}\" requires an integer \"submission\" from 0 to 2^53-1"))))?;
    let tree = object.tree().ok_or_else(|| fail(("malformed_message", format!("\"{kind}\" is decoded only whole"))))?;
    let owned = crate::creations::owned(tree, owner.hex()).map_err(fail)?;
    let work = Work::Continuation(Box::new(crate::creations::Closer::new(Arc::clone(recovery.composition), owned)));
    owned_phased_job(submission, crate::issuance::PROJECT, work, id, jobs.engine, owners)
}

/// Accepts a helper's change (`crate::helper`) as a job of its own, under the
/// same conditions as a closing: its outcome is told only to its delivery
/// owner, and it acts for the capability its own authorization derived.
#[cfg(target_os = "linux")]
fn helper_change(
    object: &dyn Fields,
    id: u64,
    session: &Session,
    capability: Option<crate::authentication::admission::CapabilityDigest>,
) -> Result<Reply, Failure> {
    let kind = crate::helper::CHANGE;
    let fail = |(code, message): (&'static str, String)| Failure { code, message, id: Some(id) };
    let (Some(jobs), Some(owners)) = (session.granted_jobs(), session.owners) else {
        return Err(fail(("unsupported_message", format!("\"{kind}\" requires the negotiated \"{CORRELATED_CAPABILITY}\" capability"))));
    };
    let (Some(token), Some(recovery)) = (capability, &jobs.recovery) else {
        return Err(fail((
            "authentication_unavailable",
            format!("\"{kind}\" is accepted only under the session's established authentication authority"),
        )));
    };
    let submission = integer_field(object, "submission")
        .ok_or_else(|| fail(("malformed_message", format!("\"{kind}\" requires an integer \"submission\" from 0 to 2^53-1"))))?;
    let tree = object.tree().ok_or_else(|| fail(("malformed_message", format!("\"{kind}\" is decoded only whole"))))?;
    let change = crate::helper::Change::parse(tree).map_err(fail)?;
    let work = Work::Continuation(Box::new(crate::helper::Changer::new(Arc::clone(recovery.composition), change, token)));
    owned_phased_job(submission, crate::helper::GRANT, work, id, jobs.engine, owners)
}

/// Accepts one operation of the application's own notification work
/// (`crate::notifications`) as a gated job of its own, whose specification
/// `notification_proceed` delivers and whose outcome is told only to its
/// delivery owner.
#[cfg(target_os = "linux")]
fn notification_submission(object: &dyn Fields, id: u64, session: &Session) -> Result<Reply, Failure> {
    let kind = crate::notifications::SUBMIT;
    let fail = |(code, message): (&'static str, String)| Failure { code, message, id: Some(id) };
    let (Some(jobs), Some(owners)) = (session.granted_jobs().filter(|jobs| jobs.gated), session.owners) else {
        return Err(fail(("unsupported_message", format!("\"{kind}\" requires a session that gates its jobs"))));
    };
    let Some(recovery) = &jobs.recovery else {
        return Err(fail(("unsupported_message", format!("\"{kind}\" requires a composition with an application database"))));
    };
    let submission = integer_field(object, "submission")
        .ok_or_else(|| fail(("malformed_message", format!("\"{kind}\" requires an integer \"submission\" from 0 to 2^53-1"))))?;
    let work = Work::Continuation(Box::new(crate::notifications::Notifying::new(Arc::clone(recovery.composition))));
    accepted(owned_job(submission, crate::notifications::GRANT, work, Engine::submit_gated, id, jobs.engine, owners)?, id)
}

/// Admits a phased job that runs at once, its delivery owner reserved first.
#[cfg(target_os = "linux")]
fn owned_phased_job(submission: u64, project: &str, work: Work, id: u64, engine: &Engine, owners: &Owners) -> Result<Reply, Failure> {
    accepted(owned_job(submission, project, work, Engine::submit_issuance, id, engine, owners)?, id)
}

/// The reply to a submission that never asked to be alone under its grant, so
/// that it is never refused for that.
#[cfg(target_os = "linux")]
fn accepted(admitted: Option<Reply>, id: u64) -> Result<Reply, Failure> {
    admitted.ok_or_else(|| Failure { code: "capacity_reached", message: "the submission's grant is taken".into(), id: Some(id) })
}

/// Admits a job by `admit`, its delivery owner reserved first; `None` where
/// it was to be alone under its grant and is not.
#[cfg(target_os = "linux")]
fn owned_job(
    submission: u64,
    project: &str,
    work: Work,
    admit: fn(&Engine, u64, &str, Work) -> Result<Snapshot, AdmissionError>,
    id: u64,
    engine: &Engine,
    owners: &Owners,
) -> Result<Option<Reply>, Failure> {
    let fail = |(code, message): (&'static str, String)| Failure { code, message, id: Some(id) };
    let token = reserve(owners, Pool::Active, |bound| match bound {
        Bound::Job(job) => engine.status(job).is_err(),
        _ => false,
    })
    .ok_or_else(|| fail(("delivery_capacity", "every delivery owner of the session is held; try again once one is released".into())))?;
    let admitted = admit(engine, submission, project, work);
    match &admitted {
        Ok(job) => owners.bind(token, Bound::Job(job.id)),
        Err(_) => owners.free(token),
    }
    match admitted {
        Ok(job) => Ok(Some(Reply::Job { id, job, owner: Some(token) })),
        Err(AdmissionError::Occupied) => Ok(None),
        Err(AdmissionError::Invalid(message)) => Err(fail(("malformed_message", message.into()))),
        Err(AdmissionError::Duplicate) => {
            Err(fail(("duplicate_submission", format!("submission {submission} is not above the last admitted submission"))))
        }
        Err(AdmissionError::CapacityReached) => Err(fail(("capacity_reached", "the waiting queue is full".into()))),
        Err(AdmissionError::Closed) => Err(fail(("admission_closed", "the job engine is no longer admitting jobs".into()))),
        Err(AdmissionError::Excluded) => {
            Err(fail(("database_unavailable", "the application database is being replaced or adopted; no job is accepted until its Restore settles".into())))
        }
    }
}

#[cfg(target_os = "linux")]
fn refused_text(refused: AdmissionRefused) -> &'static str {
    match refused {
        AdmissionRefused::Stale => "no longer current: a security transition came first",
        AdmissionRefused::Expired => "an expired session",
        AdmissionRefused::Csrf => "not a verified state change",
        AdmissionRefused::Mismatch => "for another action or target",
    }
}

/// The request's own authority (`"authority"`, an `authorize` request of
/// this session, and its `"authority_owner"`), taken for this acceptance.
#[cfg(target_os = "linux")]
fn presented_authority(
    kind: &str,
    object: &dyn Fields,
    id: u64,
    session: &Session,
    engine: &Engine,
) -> Result<Box<Authorization>, Failure> {
    let required = || Failure {
        code: "authority_required",
        message: format!("\"{kind}\" is accepted only under its request's own \"authority\" and \"authority_owner\""),
        id: Some(id),
    };
    let (Some(auth_id), Some(owner)) = (integer_field(object, "authority"), object.text("authority_owner")) else {
        return Err(required());
    };
    let (Some(channel), Some(owners), true) = (session.authentication, session.owners, session.granted.authentication) else {
        return Err(required());
    };
    let context = authentication::Context { channel, owners, engine };
    authentication::take_authorization(&context, auth_id, owner).map_err(|failed| match failed {
        authentication::Failed::Owner(refusal) => owner_failure(id, refusal),
        authentication::Failed::Code(code, message) => Failure { code, message, id: Some(id) },
    })
}

/// Routes one request of a correlated session: its class, from the
/// delivery ownership it presents and what it names, and the key it stays
/// ordered by. Decoded typed: whatever else the frame holds is skipped. A
/// request that cannot be classified is ordinary, and is answered with the
/// error its compatibility decoding finds.
fn classify(payload: &[u8], session: &Session) -> Head {
    let ordinary = Head {
        class: Class::Ordinary,
        key: Key::None,
        id: None,
    };
    let Ok(typed) = Typed::decode(payload) else {
        return ordinary;
    };
    let object: &dyn Fields = &typed;
    let id = request_id(object);
    let Some(kind) = object.text("type") else {
        return Head { id, ..ordinary };
    };
    let job_id = integer_field(object, "job_id");
    let read_id = integer_field(object, "read_id");
    let reads = matches!(kind, "read_query" | "read_page" | "read_release");
    #[cfg(target_os = "linux")]
    let (authenticating, auth_id) = (authentication::NAMED.contains(&kind), integer_field(object, "auth_id"));
    #[cfg(not(target_os = "linux"))]
    let (authenticating, auth_id) = (false, None);
    #[cfg(target_os = "linux")]
    let issuing = crate::issuance::REQUESTS.contains(&kind)
        || crate::observations::REQUESTS.contains(&kind)
        || [crate::creations::CLOSE, crate::helper::CHANGE, crate::notifications::SUBMIT, crate::publications::CHANGE, crate::scan::scheduled::SUBMIT]
            .contains(&kind);
    #[cfg(not(target_os = "linux"))]
    let issuing = false;
    let key = match kind {
        // An issuance is admitted as a job under the same strictly increasing
        // submission identifiers, so it is dispatched in their arrival order.
        "job_submit" => Key::Submission,
        _ if issuing => Key::Submission,
        kind if JOB_TRANSITIONS.contains(&kind) || RESULT_REQUESTS.contains(&kind) => {
            job_id.map_or(Key::None, Key::Job)
        }
        _ if reads => read_id.map_or(Key::None, Key::Read),
        // The pages, settlement and release of one authentication request
        // stay in arrival order.
        _ if authenticating => auth_id.map_or(Key::None, Key::Authentication),
        _ => Key::None,
    };
    let class = if kind == "engine_shutdown" && session.granted_jobs().is_some() && id.is_some() {
        Class::Retirement
    } else if let (Some(owners), Some(owner), Some(_)) = (session.owners, object.text("owner"), id) {
        // A result's owner owns its retrieval and release; a job's status
        // is protected for the owner of the job or of its result.
        let result_of = |bound: Bound| matches!((bound, job_id), (Bound::Result(held), Some(job)) if held.job == job);
        let owned = if RESULT_REQUESTS.contains(&kind) {
            owners.check(owner, result_of).is_ok()
        } else if kind == "job_status" {
            owners.check(owner, |bound| result_of(bound) || job_id.map(Bound::Job) == Some(bound)).is_ok()
        } else {
            let names = if reads {
                read_id.map(Bound::Read)
            } else if authenticating {
                auth_id.map(Bound::Authentication)
            } else {
                job_id.map(Bound::Job)
            };
            names.is_some_and(|names| owners.check(owner, |bound| bound == names).is_ok())
        };
        // Recovery paging is protected only where it can be answered.
        let applicable = kind != "recovery_result" || session.granted.recovery;
        // An authentication request's settlement, query and release are
        // protected control for its owner; its input pages stay ordinary.
        #[cfg(target_os = "linux")]
        let settling = session.granted.authentication && authentication::CONTROL.contains(&kind);
        #[cfg(not(target_os = "linux"))]
        let settling = false;
        if owned && (CONTROL_REQUESTS.contains(&kind) || settling) {
            Class::Control
        } else if owned && applicable && BULK_REQUESTS.contains(&kind) {
            Class::Bulk
        } else {
            Class::Ordinary
        }
    } else {
        Class::Ordinary
    };
    Head { class, key, id }
}

/// Builds one exchange's reply into `backing`: decoded typed for the
/// protected and retirement classes, whole for ordinary requests.
fn build(payload: &[u8], session: &Session, backing: &mut Backing, typed: bool, mut rejected: impl FnMut(&Failure)) {
    #[cfg(test)]
    occupy_for_test(payload);
    let answer = if typed {
        respond_typed(payload, session)
    } else {
        respond(payload, session)
    };
    match answer {
        Ok(reply) => encode_reply(reply, session, backing),
        Err(failure) => {
            rejected(&failure);
            encode::frame(backing, &error_message(&failure), failure.id);
        }
    }
}

/// Verification only: a request carrying `"test_hold_ms": n` occupies the
/// builder that builds it for `n` milliseconds first, so a test can hold a
/// builder busy deterministically.
#[cfg(test)]
fn occupy_for_test(payload: &[u8]) {
    const MARK: &[u8] = b"\"test_hold_ms\":";
    if let Some(at) = payload.windows(MARK.len()).position(|window| window == MARK) {
        let digits: String = payload[at + MARK.len()..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .map(|byte| char::from(*byte))
            .collect();
        if let Ok(ms) = digits.parse::<u64>() {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
}

/// Runs one protocol session over `input` and `output` and returns the
/// process exit status. `jobs` is the job side of the composition; the
/// caller owns its engine and retires it after the session ends.
pub fn serve(
    input: &mut (impl wire::Input + ?Sized),
    output: &mut (impl wire::Output + ?Sized),
    diagnostics: &mut (impl Write + Send),
    identity: &Identity,
    jobs: Option<&Jobs>,
) -> u8 {
    // Diagnostics are best effort: a closed stderr must not end the session.
    let _ = writeln!(
        diagnostics,
        "{}: protocol session started (protocol {PROTOCOL_VERSION})",
        identity.name
    );
    transport::run(input, output, diagnostics, identity, jobs, None)
}

/// [`serve`], reporting what the transport held.
#[cfg(test)]
pub fn serve_observed(
    input: &mut (impl wire::Input + ?Sized),
    output: &mut (impl wire::Output + ?Sized),
    diagnostics: &mut (impl Write + Send),
    identity: &Identity,
    jobs: Option<&Jobs>,
) -> (u8, Occupancy) {
    let mut occupancy = Occupancy::default();
    let code = transport::run(input, output, diagnostics, identity, jobs, Some(&mut occupancy));
    (code, occupancy)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use crate::jobs::Limits;
    use std::io::{self, Read};

    /// Encodes one reply frame as every session does.
    fn write_frame(out: &mut Vec<u8>, message: &Value) -> io::Result<()> {
        let mut backing = Backing::default();
        encode::frame(&mut backing, message, message.get("id").and_then(Value::as_u64));
        out.extend_from_slice(backing.bytes());
        Ok(())
    }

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
            retires: false,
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
        json_frame(json!({ "type": "hello", "protocol": 3, "capabilities": ["other", "jobs"] }))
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
                "protocol": 3,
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
        // Protocol 1 lacked the execution gate and protocol 2 answered reads
        // synchronously; only the exact version is spoken.
        for protocol in [0, 1, 2, 4] {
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
            json_frame(json!({ "type": "hello", "protocol": 3 })),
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
            json_frame(json!({ "type": "hello", "protocol": 3, "capabilities": ["other"] }));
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
            let request = json!({ "type": "hello", "protocol": 3, "capabilities": capabilities });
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

    /// AR-04: `engine_shutdown` takes the client's remaining budget as the
    /// session's deadline; a malformed budget is refused and begins nothing;
    /// every later reply reports the retirement, and a later, longer budget
    /// never extends it.
    #[cfg(target_os = "linux")]
    #[test]
    fn engine_shutdown_takes_the_clients_budget_and_never_extends_it() {
        let request = |value: Value| json_frame(value);
        let input = concat(&[
            jobs_hello(),
            request(json!({ "type": "engine_shutdown", "id": 1, "budget_ms": -1 })),
            request(json!({ "type": "engine_shutdown", "id": 2, "budget_ms": 3_600_001 })),
            request(json!({ "type": "engine_shutdown", "id": 3, "budget_ms": "5" })),
            request(json!({ "type": "engine_query", "id": 4 })),
            request(json!({ "type": "engine_shutdown", "id": 5, "budget_ms": 30_000 })),
            request(json!({ "type": "engine_shutdown", "id": 6, "budget_ms": 3_600_000 })),
            request(json!({ "type": "engine_query", "id": 7 })),
        ]);
        let (code, messages) = job_session(&input, 2);
        assert_eq!(code, 0);
        for (index, id) in [(1, 1), (2, 2), (3, 3)] {
            assert_error(&messages[index], "malformed_message", json!(id));
        }
        assert_eq!(messages[4]["admission"], "open");
        assert!(messages[4].get("retirement").is_none());
        let remaining = |message: &Value| message["retirement"]["remaining_ms"].as_u64().unwrap();
        for message in &messages[5..=7] {
            assert_eq!(message["admission"], "stopping");
            assert_eq!(message["retirement"]["issuing"], 0);
            assert_eq!(message["retirement"]["writing"], 0);
            assert!(remaining(message) <= 30_000, "{message}");
        }
        assert!(remaining(&messages[7]) <= remaining(&messages[5]));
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

    /// A synchronous refusal quotes a long request value by its first bytes
    /// (`crate::specification::shown`), states the truncation, and keeps its
    /// classification and reason whole.
    #[cfg(target_os = "linux")]
    #[test]
    fn archive_job_refusals_quote_long_values_bounded() {
        let submit = |n: u64, job: Value| {
            json_frame(json!({ "type": "job_submit", "id": n, "submission": n, "job": job }))
        };
        let format = format!("r{}", "é".repeat(600));
        let directory = format!("{}/", "頁".repeat(400));
        let first = format!("P{}.jpg", "頁".repeat(400));
        let second = format!("p{}.JPG", "頁".repeat(400));
        let input = concat(&[
            jobs_hello(),
            submit(1, archive_job(json!({ "format": format }))),
            submit(2, archive_job(json!({ "entries": [{ "input": "a", "name": directory }] }))),
            submit(3, archive_job(json!({ "entries": [{ "input": "a", "name": first }, { "input": "b", "name": second }] }))),
        ]);
        let (code, messages) = job_session_with(&input, 16, Some(&codec()));
        assert_eq!(code, 0);
        for n in 1..=3 {
            assert_error(&messages[n], "malformed_message", json!(n));
        }
        let prefix = |text: &str, bytes: usize| format!("{:?}", &text[..bytes]);
        assert_eq!(
            messages[1]["message"],
            format!("unsupported archive format {} (truncated: the first 511 of 1201 bytes)", prefix(&format, 511))
        );
        assert_eq!(
            messages[2]["message"],
            format!(
                "entry name {} (truncated: the first 510 of 1201 bytes) is invalid: it has an empty, \".\" or \"..\" component",
                prefix(&directory, 510)
            )
        );
        assert_eq!(
            messages[3]["message"],
            format!(
                "entry names {} (truncated: the first 511 of 1205 bytes) and {} (truncated: the first 511 of 1205 bytes) collide ignoring case",
                prefix(&first, 511),
                prefix(&second, 511)
            )
        );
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
            write: None,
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
            json_frame(json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs"] })),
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
            retires: false,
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
        // The authorization was accepted (message 13); the body executes on
        // its own thread afterwards. The job is followed to its settlement
        // before the session retires, since a retirement that wins over an
        // authorization not yet taken rightly keeps the body from starting.
        assert!(engine.wait_settled(Duration::from_secs(30)).settled());
        assert_eq!(engine.status(1).unwrap().state, JobState::Succeeded);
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
                bytes: b"{\"a\":[1]}".to_vec(),
                reservation: None,
                admission: crate::jobs::SpecificationAuthority::Unbound,
            }))
        );
    }

    /// Everything the production composition admits that runs a codec is a
    /// continuation, which waits for its codec units holding no worker: a
    /// synchronous body beside them could keep every worker from the one a unit
    /// was granted to. Every generated operation bears its own result.
    #[cfg(target_os = "linux")]
    #[test]
    fn every_production_job_that_runs_a_codec_waits_for_it_as_a_continuation() {
        use crate::persistence::tests::{GENERATION, application_database};
        let scratch = crate::filesystem::workspace::tests::Scratch::new();
        let database = application_database(&scratch, "app.db", Some(include_str!("../schema/effects.sql")));
        let (projects, native) = (scratch.subdir("projects"), scratch.subdir("native"));
        let composition = Arc::new(recovery::Composition::open(&database, GENERATION, &projects, &native, "projects").unwrap());
        let engine = Engine::new(Limits { execution_threads: 0, ..Limits::QUALIFICATION }).unwrap();
        let reads = Reads::start(&database, GENERATION, Arc::clone(engine.resources())).unwrap();
        let codec = codec();
        let jobs = Jobs {
            engine: &engine,
            staging: None,
            codec: Some(&codec),
            recovery: Some(Recovery { reads: &reads, composition: &composition }),
            gated: true,
            retires: false,
        };
        let submitted = |kind: &str, project: &str| {
            let request = json!({ "job": { "kind": kind, "project": project } });
            submitted_work(request.as_object().unwrap(), &jobs, Granted::default())
        };
        for (kind, project, bears) in [
            ("archive_staging", "7", false),
            ("archive_create", "7", true),
            ("watermark_create", "7", true),
            ("convert_create", "7", true),
            ("workflow_prompt_edit", "7", true),
            (crate::krita::KIND, crate::krita::GRANT, false),
        ] {
            let (grant, work) = submitted(kind, project).unwrap();
            assert_eq!((grant.as_str(), work.kind(), bears_result(&work)), (project, kind, bears));
            assert!(matches!(work, Work::Continuation(_)), "{kind} runs synchronously");
        }
        // The synchronous workloads belong to the qualification alone, and no
        // body of the application runs outside Core.
        for kind in ["archive", "watermark", "stage_file", "legacy_convert", "legacy_workflow_prompt"] {
            assert_eq!(submitted(kind, "7").err().unwrap().0, "unsupported_job", "{kind}");
        }
    }

    /// Without a gate, a codec or the granted roots there is nothing a generated
    /// operation could be specified, rendered or placed with.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_generated_operation_is_admitted_by_the_production_composition_alone() {
        use crate::persistence::tests::{GENERATION, application_database};
        let scratch = crate::filesystem::workspace::tests::Scratch::new();
        let database = application_database(&scratch, "app.db", Some(include_str!("../schema/effects.sql")));
        let (projects, native) = (scratch.subdir("projects"), scratch.subdir("native"));
        let composition = Arc::new(recovery::Composition::open(&database, GENERATION, &projects, &native, "projects").unwrap());
        let engine = Engine::new(Limits { execution_threads: 0, ..Limits::QUALIFICATION }).unwrap();
        let reads = Reads::start(&database, GENERATION, Arc::clone(engine.resources())).unwrap();
        let codec = codec();
        let whole = || Jobs {
            engine: &engine,
            staging: None,
            codec: Some(&codec),
            recovery: Some(Recovery { reads: &reads, composition: &composition }),
            gated: true,
            retires: false,
        };
        for kind in ["archive_create", "watermark_create", "convert_create", "workflow_prompt_edit"] {
            let request = json!({ "job": { "kind": kind, "project": "7" } });
            let submitted = |jobs: Jobs<'_>| submitted_work(request.as_object().unwrap(), &jobs, Granted::default()).map(|_| ());
            assert_eq!(submitted(whole()), Ok(()), "{kind}");
            for lacking in [Jobs { gated: false, ..whole() }, Jobs { codec: None, ..whole() }, Jobs { recovery: None, ..whole() }] {
                assert_eq!(submitted(lacking).unwrap_err().0, "unsupported_job", "{kind}");
            }
            let unnamed = json!({ "job": { "kind": kind } });
            assert_eq!(submitted_work(unnamed.as_object().unwrap(), &whole(), Granted::default()).err().unwrap().0, "malformed_message");
        }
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

    /// WP3A-R1 F3: a completed read whose result fills all the bytes the read
    /// service accepts, with escaped and multibyte text and identifiers at
    /// their maximum, is delivered in one frame as itself; so is a failed read
    /// with the longest message the service keeps, escaped. A larger result is
    /// never accepted (`reads`' tests): it is answered as a failed read.
    #[cfg(target_os = "linux")]
    #[test]
    fn every_read_answer_the_service_keeps_fits_one_frame() {
        use crate::jobs::resources::{READ_ENVELOPE_BYTES, READ_RESULT_BYTES};
        const MAX_ID: u64 = 9_007_199_254_740_991;
        let mut text = "\"quoted\" \\ é漢字\u{1}\n".to_owned();
        let filled = |text: &str| serde_json::to_vec(&json!({ "detail": text })).unwrap().len() as u64;
        while filled(&text) < READ_RESULT_BYTES {
            text.push('x');
        }
        let result = json!({ "detail": text });
        assert_eq!(filled(&text), READ_RESULT_BYTES);

        let mut completed = read_reply(MAX_ID, MAX_ID, "completed");
        completed["result"] = result;
        let mut failed = read_reply(MAX_ID, MAX_ID, "failed");
        let message = "\u{1}".repeat(crate::reads::MAX_ERROR_BYTES);
        failed["error"] = json!({ "code": recovery::READ_FAILED, "message": message });
        for reply in [&completed, &failed] {
            let mut out = Vec::new();
            write_frame(&mut out, reply).unwrap();
            assert_eq!(&decode(&out)[0], reply);
        }
        let envelope = serde_json::to_vec(&completed).unwrap().len() as u64 - READ_RESULT_BYTES;
        assert!(envelope <= READ_ENVELOPE_BYTES, "{envelope}");
    }

    /// A whole frame of `prefix`, single-key object chains as deep as the
    /// decoder allows beside `levels` enclosing levels, and `suffix`: the
    /// costliest object-tree shape per input byte.
    fn chained(prefix: &str, suffix: &str, levels: usize) -> Vec<u8> {
        let depth = 127 - levels;
        let chain = format!("{}0{}", r#"{"":"#.repeat(depth), "}".repeat(depth));
        let mut text = prefix.to_owned();
        while text.len() + chain.len() + 1 + suffix.len() + 1 <= MAX_MESSAGE_BYTES {
            text.push_str(&chain);
            text.push(',');
        }
        text.push('0');
        text.push_str(suffix);
        assert!(text.len() <= MAX_MESSAGE_BYTES && text.len() + chain.len() + 2 > MAX_MESSAGE_BYTES);
        text.into_bytes()
    }

    fn bare_session(granted: Granted) -> Session<'static, 'static> {
        Session {
            jobs: None,
            identity: &IDENTITY,
            owners: None,
            #[cfg(target_os = "linux")]
            authentication: None,
            granted,
        }
    }

    /// Ordinary decoding builds no tree of what a request ignores: the
    /// costliest shape in an ignored member of any request costs no tree;
    /// only the members the three whole-member requests read become trees.
    /// Measured on this thread by the test allocator, raw and charged by the
    /// specification allocation model; the whole-tree decoding of the same
    /// frames (the decoding before this correction) is measured beside.
    #[test]
    fn ordinary_decoding_builds_no_tree_of_ignored_members() {
        let session = bare_session(Granted::default());
        let measured = |payload: &[u8]| {
            let ((answer, peak, _), charged) = crate::allocations::measure_charged(|| {
                crate::allocations::measure(|| respond(payload, &session).map(drop).map_err(|f| f.code))
            });
            (answer, peak, charged)
        };
        let tree = |payload: &[u8]| {
            let ((parsed, peak, _), charged) = crate::allocations::measure_charged(|| {
                crate::allocations::measure(|| serde_json::from_slice::<Value>(payload).map(drop).is_ok())
            });
            assert!(parsed);
            (peak, charged)
        };
        let ignored = [
            ("ping", chained(r#"{"type":"ping","id":1,"junk":["#, "]}", 2)),
            ("job_query", chained(r#"{"type":"job_query","id":1,"job_id":1,"junk":["#, "]}", 2)),
            ("job_submit", chained(r#"{"type":"job_submit","id":1,"submission":1,"junk":["#, r#"],"job":{}}"#, 2)),
            ("specification", chained(r#"{"type":"job_submit","id":1,"job":{},"specification":["#, "]}", 2)),
            ("unknown", chained(r#"{"type":"anything","id":1,"junk":["#, "]}", 2)),
        ];
        for (shape, payload) in &ignored {
            let (answer, peak, charged) = measured(payload);
            let (tree_peak, tree_charged) = tree(payload);
            println!(
                "N3 ignored {shape}: {} bytes; decoded peak {peak} raw / {charged} charged; whole tree {tree_peak} raw / {tree_charged} charged",
                payload.len()
            );
            let expected = if *shape == "ping" { Ok(()) } else { Err("unsupported_message") };
            assert_eq!(answer, expected, "{shape}");
            assert!(peak < 16 * 1024, "{shape}: {peak}");
        }
        // The members the whole-member requests read stay trees: their
        // worst case must fit the approved charged allowance of one ordinary
        // decoding workspace (D3-DEC20), both as measured and extrapolated in
        // proportion to a full frame, which the chains cannot fill exactly.
        let allowance = super::transport::ORDINARY_DECODING_BYTES;
        let read = [
            ("job_submit job", chained(r#"{"type":"job_submit","id":1,"submission":1,"job":{"kind":"convert_create","project":"p","junk":["#, "]}}", 3)),
            ("recovery_view scope", chained(r#"{"type":"recovery_view","id":1,"scope":{"junk":["#, "]}}", 3)),
        ];
        for (shape, payload) in &read {
            let (_, peak, charged) = measured(payload);
            let (tree_peak, tree_charged) = tree(payload);
            let full = charged * MAX_MESSAGE_BYTES as u64 / payload.len() as u64;
            println!(
                "N3 read {shape}: {} bytes; decoded peak {peak} raw / {charged} charged; whole tree {tree_peak} raw / {tree_charged} charged; full frame {full} charged; allowance {allowance}",
                payload.len()
            );
            assert!(charged <= allowance, "{shape}: charged {charged} > {allowance}");
            assert!(full <= allowance, "{shape}: full frame {full} > {allowance}");
        }
    }

    /// Every supported ordinary request shape still answers as before,
    /// whichever decoding serves it.
    #[test]
    fn typed_ordinary_decoding_keeps_codes_and_messages() {
        let (code, replies, _) = session(&concat(&[
            hello(),
            json_frame(json!({ "type": "ping", "id": 1, "payload": "p\u{e9}", "ignored": { "deep": [[[{}]]] } })),
            json_frame(json!({ "type": "ping", "id": 2, "payload": 3 })),
            json_frame(json!({ "id": 3 })),
            json_frame(json!({ "type": "hello", "id": 4 })),
            json_frame(json!({ "type": "job_query", "id": 5, "job_id": 1 })),
            frame(br#"{"type":"ping","id":6,"x":"\ud800"}"#),
            frame(b"[1]"),
        ]));
        assert_eq!(code, 0);
        assert_eq!(replies[1], json!({ "type": "pong", "id": 1, "payload": "p\u{e9}" }));
        let codes: Vec<(Value, Value)> = replies[2..].iter().map(|r| (r["id"].clone(), r["code"].clone())).collect();
        assert_eq!(
            codes,
            [
                (json!(2), json!("malformed_message")),
                (json!(3), json!("malformed_message")),
                (json!(4), json!("unsupported_message")),
                (json!(5), json!("unsupported_message")),
                (Value::Null, json!("malformed_message")),
                (Value::Null, json!("malformed_message")),
            ]
        );
        assert_eq!(replies[4]["message"], "the handshake has already completed");
        assert!(replies[6]["message"].as_str().unwrap().starts_with("message is not valid JSON"));
        assert_eq!(replies[7]["message"], "message is not a JSON object");
    }

    /// Request-supplied names are quoted bounded in refusals: the message
    /// and what building it holds stay small whatever the name's size.
    #[test]
    fn refusals_quote_request_supplied_names_bounded() {
        let long = "k".repeat(60_000);
        let payload = serde_json::to_vec(&json!({ "type": long, "id": 1 })).unwrap();
        let session = bare_session(Granted::default());
        let (answer, peak, _) = crate::allocations::measure(|| respond(&payload, &session).map(drop));
        let Err(failure) = answer else { panic!("refused") };
        assert_eq!(failure.code, "unsupported_message");
        assert!(failure.message.len() < 700, "{}", failure.message.len());
        assert!(failure.message.contains("(truncated: the first 512 of 60000 bytes)"), "{}", failure.message);
        assert!(peak < 8 * 1024, "{peak}");
        assert_eq!(
            format!("unsupported message type {:?}", crate::specification::shown("custom")),
            "unsupported message type \"custom\"",
            "a short name reads as before"
        );
    }

    /// The largest supported handshake frames negotiate as before, and the
    /// requested-capability bound holds on the wire.
    #[test]
    fn the_largest_handshake_frames_negotiate() {
        let nested = chained(r#"{"type":"hello","protocol":3,"capabilities":["correlated"],"junk":["#, "]}", 2);
        let (code, replies, _) = session(&concat(&[
            frame(&nested),
            json_frame(json!({ "type": "ping", "id": 1 })),
        ]));
        assert_eq!(code, 0);
        assert_eq!(replies[0]["capabilities"], json!(["correlated"]));
        assert_eq!(replies[1], json!({ "type": "pong", "id": 1 }));
        let names = |count: usize| -> Vec<String> {
            (0..count).map(|n| if n == 0 { "correlated".to_owned() } else { format!("n{n}") }).collect()
        };
        let (code, replies, _) = session(&json_frame(
            json!({ "type": "hello", "protocol": PROTOCOL_VERSION, "capabilities": names(MAX_REQUESTED_CAPABILITIES) }),
        ));
        assert_eq!((code, &replies[0]["capabilities"]), (0, &json!(["correlated"])));
        let (code, replies, _) = session(&json_frame(
            json!({ "type": "hello", "protocol": PROTOCOL_VERSION, "capabilities": names(MAX_REQUESTED_CAPABILITIES + 1) }),
        ));
        assert_eq!((code, &replies[0]["code"]), (1, &json!("malformed_message")));
    }
}
