//! The application's own work on release notifications: what its scheduler and
//! its transports ask while no one's request is behind it.
//!
//! **A class of its own.** Everything a browser or a posting helper causes is
//! admitted under an authorization of its own request
//! (`crate::authentication::admission`). This work has no request, so it has no
//! authorization, no principal and no purpose, and it is no exemption from
//! them either: it is asked for with three request types of its own
//! ([`READ`], [`SUBMIT`], [`PROCEED`]) that are no
//! [`Action`](crate::authentication::admission::Action). A request of any other
//! type never becomes one of these for want of an authority, and one of these
//! that carries an authority is refused.
//!
//! **Nine operations.** They are all there is: the configuration read
//! (`configuration`; the read `payload` belongs to a claim), `reconcile`,
//! `materialize_urgent`, `materialize_page`, `claim`, `check`, `relinquish`,
//! `complete` and `record_result` ([`Request`]). None names a statement, a
//! table, a setting, a release or what a notification says: Core selects the
//! releases, writes the payloads and decides what is due.
//!
//! **Generation.** Every operation names the database generation its caller
//! learned from the configuration or its claim, and is refused in another
//! (`crate::persistence::notifications`).
//!
//! **Delivery.** An operation is one gated, phased job: it holds up no other
//! job, reserves what it holds before it reads a stored value, and is over
//! before anything is sent. What it tells goes to its delivery owner alone,
//! because it may hold a claim's token.

use std::fmt;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::jobs::{
    Class, Completion, Continuation, Decision, Declared, Disposition, Execution, Identity, Need, Next, Reservation, Resource, Retained,
    Wait, WriteClass, WriteOutcome, Written,
};
use crate::persistence::creation::{Decided, Refusal, operation_id};
use crate::persistence::notes::undo::Attempt;
use crate::persistence::notifications::schedule::{Destination, Destinations, valid_zone};
use crate::persistence::notifications::settings::{CHANNELS, channel};
use crate::persistence::notifications::{Checked, Claims, Completed, INLINE_BYTES, Latest, Materialized, Measured, Reconciled, Runtime, Sent};
use crate::persistence::records::Write;
use crate::persistence::{PersistenceError, now_ms};
use crate::reads::PagedRead;
use crate::recovery::job::Composition;
use crate::specification::json::{self as spec, Node};

/// A read: `{ "read", "query" }`.
pub const READ: &str = "notification_read";
/// Submits an operation, whose specification is delivered at its gate.
pub const SUBMIT: &str = "notification_submit";
/// A page of that specification.
pub const PROCEED: &str = "notification_proceed";
/// The job kind, and the key of its retained result's summary.
pub const KIND: &str = "notification_change";
/// The engine label its jobs are submitted under: a phased job takes no
/// grant, so it excludes nothing.
pub const GRANT: &str = "notification-change";

/// The most times what an operation reads is measured before it, having grown
/// each time.
const MEASURES: u8 = 8;
/// By how much a document may grow after it was measured.
const SLACK: u64 = 4 * 1024;
/// A delivery's id or a claim's token: a UUID is shorter.
const NAME_BYTES: usize = 64;
const DETAIL_BYTES: usize = 400;
/// What an operation holds beside its texts, the stored values and the payloads
/// it reads or makes: its record and outcome, the releases it ranks, one page of
/// claims and its statements.
const FIXED_BYTES: u64 = (size_of::<Notifying>() + 2 * size_of::<Outcome>()) as u64 + 128 * 1024;
/// What telling an outcome holds: a page of claims, or a payload that comes
/// with its check, in the reply's own form.
const TOLD_BYTES: u64 = 4 * INLINE_BYTES;

type Refused = (&'static str, String);

fn malformed(message: impl Into<String>) -> Refused {
    ("malformed_message", message.into())
}

/// The read a request asks for.
pub fn read(request: &Map<String, Value>) -> Result<PagedRead, Refused> {
    let (name, subject) = crate::catalogue::named(request).map_err(malformed)?;
    if subject.is_some() {
        return Err(malformed(format!("\"{READ}\" names no \"subject\"")));
    }
    let Some(Value::Object(query)) = request.get("query") else {
        return Err(malformed(format!("\"{READ}\" has a \"query\" object")));
    };
    let known: &[&str] = match name {
        "configuration" => &["time_zone"],
        "payload" => &["generation", "delivery", "claim"],
        _ => return Err(malformed(format!("\"{READ}\" has no read {:?}", crate::specification::shown(name)))),
    };
    if query.keys().any(|member| !known.contains(&member.as_str())) {
        return Err(malformed(format!("the query of {name:?} has an unknown member")));
    }
    let text = |member: &str| {
        query.get(member).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| malformed(format!("the query of {name:?} requires a string {member:?}")))
    };
    if name == "configuration" {
        let zone = text("time_zone")?;
        if !valid_zone(&zone) {
            return Err(malformed("\"time_zone\" must be 1 to 128 bytes"));
        }
        return Ok(Box::new(move |store, out| store.browse_notification_configuration(out, &zone)));
    }
    let (generation, delivery, claim) = (text("generation")?, text("delivery")?, text("claim")?);
    Ok(Box::new(move |store, out| store.browse_notification_payload(out, &generation, &delivery, &claim)))
}

/// One operation, validated from its specification.
#[derive(Debug, PartialEq)]
pub enum Operation {
    /// Cancels what is unsent for destinations that changed, and gives back
    /// what an earlier application claimed and never sent.
    Reconcile { destinations: Box<Destinations> },
    /// Makes the notices a later one would soon supersede.
    MaterializeUrgent(Making),
    /// Makes the notices due of the next releases after one.
    MaterializePage(Making, i64),
    /// Claims what is due for one channel.
    Claim { channel: usize, zone: String, destinations: Box<Destinations> },
    /// The last check of a claim, before it is sent.
    Check { claimed: Claimed, zone: String, destinations: Box<Destinations> },
    Relinquish { claimed: Claimed },
    Complete { claimed: Claimed, sent: Sent, code: Option<String> },
    /// Tells the Settings page how a channel's last attempt ended.
    RecordResult { channel: usize, sent: Sent, code: Option<String>, next_attempt_at: Option<String> },
}

/// What notices are made with.
#[derive(Debug, PartialEq)]
pub struct Making {
    zone: String,
    destinations: Box<Destinations>,
    base: Option<String>,
}

impl Making {
    fn runtime(&self) -> Runtime<'_> {
        Runtime { zone: &self.zone, destinations: &self.destinations, base: self.base.as_deref() }
    }
}

/// A claim of a delivery, as its holder names it.
#[derive(Debug, PartialEq, Eq)]
pub struct Claimed {
    delivery: String,
    token: String,
}

/// An operation and the database generation it is about.
#[derive(Debug, PartialEq)]
pub struct Request {
    generation: String,
    operation: Operation,
}

/// A link's base as the application's configuration has it: an http(s) URL
/// without a query or a fragment.
fn valid_base(base: &str) -> bool {
    (base.starts_with("http://") || base.starts_with("https://")) && !base.bytes().any(|b| b <= b' ' || b >= 0x7f || matches!(b, b'?' | b'#' | b'"' | b'\\'))
}

impl Request {
    fn parse(bytes: &[u8]) -> Result<Request, String> {
        match spec::validate(bytes, &|| false) {
            Ok(()) => {}
            Err(spec::Invalid::Syntax(e)) => return Err(format!("the specification is not JSON: {e}")),
            Err(spec::Invalid::TooLong | spec::Invalid::Stopped) => return Err("the specification cannot be decoded".to_owned()),
        }
        let root = Node::root(bytes);
        if !root.is_object() {
            return Err("the specification must be an object".to_owned());
        }
        let member = |name: &'static str| root.fields([name])[0];
        let text = |name: &'static str| member(name).and_then(|node| node.string()).ok_or_else(|| format!("{name:?} must be a string"));
        let optional = |name: &'static str| match member(name) {
            None => Ok(None),
            Some(node) if node.raw() == b"null" => Ok(None),
            Some(node) => node.string().map(Some).ok_or_else(|| format!("{name:?} must be a string or null")),
        };
        let integer = |name: &'static str| match member(name) {
            None => Ok(None),
            Some(node) if node.raw() == b"null" => Ok(None),
            Some(node) => node.value().as_i64().map(Some).ok_or_else(|| format!("{name:?} must be an integer or null")),
        };
        let operation = text("operation")?;
        let known: &[&str] = match operation.as_str() {
            "reconcile" => &["destinations"],
            "materialize_urgent" => &["time_zone", "destinations", "base_url"],
            "materialize_page" => &["time_zone", "destinations", "base_url", "after"],
            "claim" => &["time_zone", "destinations", "channel"],
            "check" => &["time_zone", "destinations", "delivery", "claim"],
            "relinquish" => &["delivery", "claim"],
            "complete" => &["delivery", "claim", "outcome", "failure_code", "retry_after_ms"],
            "record_result" => &["channel", "outcome", "failure_code", "next_attempt_at"],
            _ => return Err(format!("there is no operation {:?}", crate::specification::shown(&operation))),
        };
        // An operation takes nothing it does not name, so that a caller and
        // this worker never disagree about what was asked.
        for name in root.members().filter_map(|member| member.key.text()) {
            if !["operation", "generation"].contains(&name.as_ref()) && !known.contains(&name.as_ref()) {
                return Err(format!("{operation:?} takes no {:?}", crate::specification::shown(&name)));
            }
        }
        let generation = text("generation")?;
        if !operation_id(&generation) {
            return Err("\"generation\" must be 32 lowercase hexadecimal digits".to_owned());
        }
        let zone = || text("time_zone").and_then(|zone| if valid_zone(&zone) { Ok(zone) } else { Err("\"time_zone\" must be 1 to 128 bytes".to_owned()) });
        let destinations = || {
            let listed = member("destinations").filter(Node::is_object).ok_or("\"destinations\" must be an object")?;
            let mut destinations = Destinations::default();
            for listed in listed.members() {
                let at = listed.key.text().and_then(|name| channel(&name)).ok_or("\"destinations\" names an unknown channel")?;
                let identity = listed.value.text().filter(|text| crate::persistence::notes::undo::identity(text));
                let identity: Destination =
                    identity.and_then(|text| text.as_bytes().try_into().ok()).ok_or("a destination is 64 lowercase hexadecimal digits")?;
                destinations[at] = Some(identity);
            }
            Ok::<_, String>(Box::new(destinations))
        };
        let named = || text("channel").and_then(|name| channel(&name).ok_or_else(|| "\"channel\" names no channel".to_owned()));
        let making = || {
            let base = optional("base_url")?;
            if base.as_deref().is_some_and(|base| !valid_base(base)) {
                return Err("\"base_url\" is not an http(s) URL without a query or a fragment".to_owned());
            }
            Ok(Making { zone: zone()?, destinations: destinations()?, base })
        };
        let claimed = || {
            let (delivery, token) = (text("delivery")?, text("claim")?);
            if delivery.len() > NAME_BYTES || token.len() > NAME_BYTES {
                return Err("\"delivery\" and \"claim\" are at most 64 bytes".to_owned());
            }
            Ok(Claimed { delivery, token })
        };
        let sent = || {
            let retry_after = if operation == "complete" { integer("retry_after_ms")? } else { None };
            Sent::parse(&text("outcome")?, retry_after).ok_or_else(|| "\"outcome\" is not how a transport ends".to_owned())
        };
        Ok(Request {
            generation,
            operation: match operation.as_str() {
                "reconcile" => Operation::Reconcile { destinations: destinations()? },
                "materialize_urgent" => Operation::MaterializeUrgent(making()?),
                "materialize_page" => {
                    let after = integer("after")?.filter(|after| *after >= 0).ok_or("\"after\" must be a non-negative integer")?;
                    Operation::MaterializePage(making()?, after)
                }
                "claim" => {
                    let (channel, destinations) = (named()?, destinations()?);
                    // One channel at a time, and only one that can send.
                    if destinations.iter().enumerate().any(|(at, ready)| ready.is_some() != (at == channel)) {
                        return Err("a claim names the destination of its channel alone".to_owned());
                    }
                    Operation::Claim { channel, zone: zone()?, destinations }
                }
                "check" => Operation::Check { claimed: claimed()?, zone: zone()?, destinations: destinations()? },
                "relinquish" => Operation::Relinquish { claimed: claimed()? },
                "complete" => Operation::Complete { claimed: claimed()?, sent: sent()?, code: optional("failure_code")? },
                _ => Operation::RecordResult {
                    channel: named()?,
                    sent: sent()?,
                    code: optional("failure_code")?,
                    next_attempt_at: optional("next_attempt_at")?,
                },
            },
        })
    }

    fn name(&self) -> &'static str {
        match self.operation {
            Operation::Reconcile { .. } => "reconcile",
            Operation::MaterializeUrgent(_) => "materialize_urgent",
            Operation::MaterializePage(..) => "materialize_page",
            Operation::Claim { .. } => "claim",
            Operation::Check { .. } => "check",
            Operation::Relinquish { .. } => "relinquish",
            Operation::Complete { .. } => "complete",
            Operation::RecordResult { .. } => "record_result",
        }
    }

    /// The heap its texts hold, and each once more as it is bound.
    fn held_bytes(&self) -> u64 {
        use crate::specification::string;
        let one = |text: &Option<String>| text.as_ref().map_or(0, string);
        let claim = |claimed: &Claimed| string(&claimed.delivery) + string(&claimed.token);
        let own = match &self.operation {
            Operation::Reconcile { .. } => 0,
            Operation::MaterializeUrgent(making) | Operation::MaterializePage(making, _) => string(&making.zone) + one(&making.base),
            Operation::Claim { zone, .. } => string(zone),
            Operation::Check { claimed, zone, .. } => claim(claimed) + string(zone),
            Operation::Relinquish { claimed } => claim(claimed),
            Operation::Complete { claimed, code, .. } => claim(claimed) + one(code),
            Operation::RecordResult { code, next_attempt_at, .. } => one(code) + one(next_attempt_at),
        };
        2 * (own + string(&self.generation) + size_of::<Destinations>() as u64)
    }

    fn base_bytes(&self) -> u64 {
        match &self.operation {
            Operation::MaterializeUrgent(making) | Operation::MaterializePage(making, _) => making.base.as_ref().map_or(0, |base| base.len() as u64),
            _ => 0,
        }
    }

    /// Whether what it reads has to be measured before.
    fn reads_documents(&self) -> bool {
        !matches!(self.operation, Operation::Relinquish { .. } | Operation::Complete { .. })
    }

    fn measure(&self, w: &Write<'_>) -> Result<Measured, PersistenceError> {
        let measured = match &self.operation {
            Operation::Reconcile { .. } | Operation::Check { .. } => w.notification_settings_bytes()?,
            Operation::MaterializeUrgent(_) | Operation::MaterializePage(..) => w.notification_titles_bytes()?,
            Operation::Claim { channel, .. } => w.notification_claims_bytes(*channel, now_ms())?,
            Operation::RecordResult { .. } => w.notification_results_bytes()?,
            Operation::Relinquish { .. } | Operation::Complete { .. } => return Ok(Measured::default()),
        };
        Ok(Measured { document: measured.document + SLACK, ..measured })
    }

    fn apply(&self, w: &Write<'_>, measured: Measured) -> Result<Attempt<Decided<Applied>>, PersistenceError> {
        if let Some(refusal) = w.of_generation(&self.generation) {
            return Ok(Attempt::Decided(Err(refusal)));
        }
        fn told<T>(attempt: Attempt<T>, applied: impl FnOnce(T) -> Applied) -> Attempt<Decided<Applied>> {
            match attempt {
                Attempt::Decided(done) => Attempt::Decided(Ok(applied(done))),
                Attempt::Outgrown => Attempt::Outgrown,
            }
        }
        let now = now_ms();
        Ok(match &self.operation {
            Operation::Reconcile { destinations } => told(w.reconcile_destinations(destinations, measured, now)?, Applied::Reconciled),
            Operation::MaterializeUrgent(making) => told(w.make_urgent_notices(&making.runtime(), measured, now)?, Applied::Materialized),
            Operation::MaterializePage(making, after) => told(w.make_notices(*after, &making.runtime(), measured, now)?, Applied::Materialized),
            Operation::Claim { channel, zone, destinations } => {
                told(w.claim_notices(*channel, &Runtime { zone, destinations, base: None }, measured, now)?, Applied::Claimed)
            }
            Operation::Check { claimed, zone, destinations } => {
                let runtime = Runtime { zone, destinations, base: None };
                told(w.check_notice(&claimed.delivery, &claimed.token, &runtime, measured, now)?, Applied::Checked)
            }
            Operation::Relinquish { claimed } => {
                Attempt::Decided(Ok(Applied::Relinquished(w.relinquish_notice(&claimed.delivery, &claimed.token, now)?)))
            }
            Operation::Complete { claimed, sent, code } => {
                Attempt::Decided(Ok(Applied::Completed(w.complete_notice(&claimed.delivery, &claimed.token, *sent, code.as_deref(), now)?)))
            }
            Operation::RecordResult { channel, sent, code, next_attempt_at } => {
                let at = crate::authentication::service::iso_timestamp(now).unwrap_or_default();
                let latest = Latest::of("release", *sent, code.as_deref(), at, next_attempt_at.as_deref());
                told(w.record_notification_result(*channel, &latest, measured)?, |()| Applied::Recorded)
            }
        })
    }

    /// Whether another attempt after a lost confirmation does no harm: it
    /// finds what the first one did. A second claim would take others, and a
    /// second completion could not tell its own first one from another's.
    fn repeatable(&self) -> bool {
        !matches!(self.operation, Operation::Claim { .. } | Operation::Complete { .. })
    }
}

/// What an operation did.
#[derive(Debug)]
enum Applied {
    Reconciled(Reconciled),
    Materialized(Materialized),
    Claimed(Claims),
    Checked(Checked),
    Relinquished(bool),
    Completed(Completed),
    Recorded,
}

impl Applied {
    fn json(&self) -> Value {
        match self {
            Applied::Reconciled(done) => {
                let cancelled: Map<String, Value> = CHANNELS.into_iter().zip(done.cancelled).map(|(channel, count)| (channel.to_owned(), json!(count))).collect();
                json!({ "cancelled": cancelled, "returned": done.returned })
            }
            Applied::Materialized(done) => json!({
                "created": done.created, "scanned": done.scanned, "more": done.more, "next": done.next, "undeliverable": done.undeliverable,
            }),
            Applied::Claimed(page) => json!({
                "claims": page.claims.iter().map(|claim| json!({
                    "delivery": claim.delivery, "claim": claim.token, "attempt": claim.attempt, "inline": claim.inline,
                })).collect::<Vec<_>>(),
                "cleared": page.cleared, "more": page.more, "undeliverable": page.undeliverable,
            }),
            Applied::Checked(Checked::Valid(payload)) => {
                let mut told = json!({ "valid": true, "payload": null });
                if let Some(payload) = payload {
                    told["payload"] = payload.as_str().into();
                }
                told
            }
            Applied::Checked(Checked::Refused(code, cancelled)) => json!({ "valid": false, "code": code, "cancelled": cancelled }),
            Applied::Relinquished(applied) => json!({ "applied": applied }),
            Applied::Completed(done) => json!({ "applied": done.applied, "state": done.state, "next_attempt_at": done.next_attempt_at }),
            Applied::Recorded => json!({}),
        }
    }
}

/// What an operation established, with what the job reserved for telling it.
#[derive(Debug)]
pub struct Outcome {
    operation: &'static str,
    /// `committed`, `refused`, `failed` (certainly nothing) or `uncertain`.
    outcome: &'static str,
    refusal: Option<Refusal>,
    applied: Option<Applied>,
    failure: Option<String>,
    /// Held for its release alone, so it is the last to go.
    _told: Option<Box<Reservation>>,
}

/// The job's retained result as the job reply reports it, under [`KIND`].
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<Outcome>()?;
    Some(json!({ KIND: {
        "operation": outcome.operation,
        "outcome": outcome.outcome,
        "refusal": outcome.refusal.as_ref().map(|refusal| refusal.code),
        "applied": outcome.applied.as_ref().map(Applied::json),
        "failure": outcome.failure,
    }}))
}

/// The command a job waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    Measure,
    Apply,
}

/// One operation's job.
pub struct Notifying {
    composition: Arc<Composition>,
    request: Option<Request>,
    unit: Option<Reservation>,
    held: Option<Reservation>,
    measured: Option<Measured>,
    measures: u8,
    pending: Option<Pending>,
    /// The specification claim, held until the structure capacity is.
    decoded: Option<Reservation>,
}

impl fmt::Debug for Notifying {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = self.request.as_ref().map(Request::name);
        f.debug_struct("Notifying").field("operation", &name).field("pending", &self.pending).finish_non_exhaustive()
    }
}

fn detail(text: &str) -> String {
    text.chars().take(DETAIL_BYTES).collect()
}

impl Notifying {
    pub fn new(composition: Arc<Composition>) -> Notifying {
        Notifying { composition, request: None, unit: None, held: None, measured: None, measures: 0, pending: None, decoded: None }
    }

    fn end(mut self: Box<Self>, execution: &Execution<'_>, outcome: &'static str, decided: Option<Decided<Applied>>, failure: Option<&str>) -> Next {
        let operation = self.request.as_ref().map_or("unknown", Request::name);
        let (applied, refusal) = match decided {
            Some(Ok(applied)) => (Some(applied), None),
            Some(Err(refusal)) => (None, Some(refusal)),
            None => (None, None),
        };
        let told = self.held.as_mut().and_then(|held| held.split(Resource::Structures, Need::new(0, TOLD_BYTES)).ok()).map(Box::new);
        let failure = failure.map(detail);
        let settled = execution.settle_processing(
            &format!("release notification operation {operation}"),
            matches!(outcome, "committed" | "refused"),
            failure.as_deref(),
            || Some(format!("the release notification operation {operation} ended {outcome}")),
        );
        execution.retain_held(Arc::new(Outcome { operation, outcome, refusal, applied, failure, _told: told }));
        Next::Done(settled)
    }

    /// Waits for everything the operation holds, for what was measured.
    fn reserve(self: Box<Self>) -> Next {
        let base = self.request.as_ref().map_or(0, Request::base_bytes);
        let structure = FIXED_BYTES
            + TOLD_BYTES
            + self.request.as_ref().map_or(0, Request::held_bytes)
            + self.measured.map_or(0, |measured| measured.bytes(base));
        Next::Await(
            self,
            Wait::Reserve {
                class: Class::Ordinary,
                needs: vec![(Resource::DatabaseRequests, Need::count(1)), (Resource::Structures, Need::new(0, structure))],
            },
        )
    }

    fn send(mut self: Box<Self>, execution: &Execution<'_>, pending: Pending) -> Next {
        let Some(reservation) = self.unit.take() else {
            return self.end(execution, "failed", None, Some("the job holds no database request unit"));
        };
        self.pending = Some(pending);
        Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation })
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let pending = self.pending.take();
        let disposition = written.disposition();
        let Written { outcome: attempt, reservation, .. } = written;
        self.unit = Some(reservation);
        let decision = match attempt {
            WriteOutcome::Committed(decision) => decision,
            attempt => {
                let why = match &attempt {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => fault.detail.to_string(),
                    other => format!("not attempted: {other:?}"),
                };
                let outcome = if disposition == Disposition::Uncertain { "uncertain" } else { "failed" };
                return self.end(execution, outcome, None, Some(&format!("the transaction did not commit ({}): {why}", disposition.name())));
            }
        };
        match pending {
            Some(Pending::Measure) => match decision.take::<Measured>() {
                Some(measured) => {
                    // Given back first: two operations never wait for what
                    // each other hold.
                    self.measured = Some(measured);
                    self.unit = None;
                    self.held = None;
                    self.reserve()
                }
                None => self.end(execution, "failed", None, Some("nothing was measured")),
            },
            Some(Pending::Apply) => match decision.take::<Attempt<Decided<Applied>>>() {
                Some(Attempt::Decided(decided)) => {
                    let outcome = if decided.is_ok() { "committed" } else { "refused" };
                    self.end(execution, outcome, Some(decided), None)
                }
                Some(Attempt::Outgrown) => {
                    self.measured = None;
                    self.measures += 1;
                    if self.measures < MEASURES {
                        return self.send(execution, Pending::Measure);
                    }
                    self.end(execution, "failed", None, Some("what the operation reads kept growing while it was prepared; nothing was changed"))
                }
                None => self.end(execution, "failed", None, Some("the operation decided nothing")),
            },
            None => self.end(execution, "failed", None, Some("a write completed that the job did not wait for")),
        }
    }
}

impl Continuation for Notifying {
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
            generation: Some(self.composition.generation().into()),
            operation: None,
            phase: match self.pending {
                Some(Pending::Measure) => "measure",
                Some(Pending::Apply) => "apply",
                None => "between",
            },
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Authorized(specification) => {
                let crate::jobs::Specification { reservation, bytes, .. } = specification;
                match Request::parse(&bytes) {
                    Ok(request) => self.request = Some(request),
                    Err(error) => return Next::Done(Err(detail(&error))),
                }
                self.decoded = reservation;
                self.reserve()
            }
            Completion::Reserved(mut reservation) => {
                drop(self.decoded.take());
                let Ok(unit) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
                    return self.end(execution, "failed", None, Some("the reservation holds no database request unit"));
                };
                self.unit = Some(unit);
                self.held = Some(reservation);
                let unmeasured = self.measured.is_none() && self.request.as_ref().is_some_and(Request::reads_documents);
                self.send(execution, if unmeasured { Pending::Measure } else { Pending::Apply })
            }
            Completion::Written(written) => self.written(execution, written),
            Completion::Unreservable(exhausted) => {
                self.end(execution, "failed", None, Some(&format!("its capacity can never be reserved: {exhausted}")))
            }
            Completion::Stopped | Completion::Retired => self.end(execution, "failed", None, Some("stopped before any effect")),
            _ => self.end(execution, "failed", None, Some("a notification operation waits for no claim or settlement")),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let none = || PersistenceError::Conflict("the operation has no pending command".to_owned());
        let request = self.request.as_ref().ok_or_else(none)?;
        match self.pending.ok_or_else(none)? {
            Pending::Measure => request.measure(w).map(Decision::new),
            Pending::Apply => request.apply(w, self.measured.unwrap_or_default()).map(Decision::new),
        }
    }

    fn retries_uncertain(&self) -> bool {
        self.pending == Some(Pending::Measure) || self.request.as_ref().is_some_and(Request::repeatable)
    }
}

#[cfg(test)]
mod tests;
