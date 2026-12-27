//! What the posting helper asks: reads of its own Social Preparation session
//! ([`READ`]) and changes of it ([`CHANGE`]).
//!
//! **Authority.** Each request is admitted under an authorization of its own
//! (`Purpose::Capability` of `crate::authentication::admission`), bound to
//! what it asks and the session it names, which carries the digest of the
//! capability it presents: a launch intent to redeem a session, a bearer
//! token for everything else. That digest is the only thing here that says
//! who asks, and it is compared in the transaction that answers or decides
//! (`crate::persistence::social_prep`). The session a request names is a
//! claim, and which release that is about is never one at all.
//!
//! **No operator's authority.** These two requests are everything a
//! capability is admitted for, and nothing else is admitted for them. They
//! name no release, no project and no other session.
//!
//! **A change** is one request of one frame, one phased job and one
//! transaction of the write owner. Redeeming a session and confirming a post
//! recognize their own effect, so either is attempted again after a commit
//! whose confirmation was lost; any other uncertainty is told.

use std::fmt;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::authentication::admission::CapabilityDigest;
use crate::jobs::{
    Class, Completion, Continuation, Decision, Disposition, Execution, Identity, Need, Next, Reservation, Resource, Retained, Wait,
    WriteClass, WriteOutcome, Written,
};
use crate::persistence::PersistenceError;
use crate::persistence::creation::{Decided, Refusal};
use crate::persistence::records::Write;
use crate::persistence::releases;
use crate::persistence::social_prep::{self, Asked};
use crate::reads::PagedRead;
use crate::recovery::job::Composition;

pub const READ: &str = "helper_read";
/// The request type, and the job kind and summary key, of a change.
pub const CHANGE: &str = "helper_change";
/// The engine label its jobs are submitted under: a phased job takes no
/// grant, so it excludes nothing.
pub const GRANT: &str = "helper-change";

/// What one holds beside its texts: its record, twice its outcome, and the
/// rows its decision reads, whose texts the application bounds.
const FIXED_BYTES: u64 = (size_of::<Changer>() + 2 * size_of::<Outcome>()) as u64 + 2 * releases::LINK_BYTES as u64 + 24 * 1024;
/// A session's id is shorter; a longer name is no session's.
const SESSION_BYTES: usize = 128;

type Refused = (&'static str, String);

fn malformed(message: impl Into<String>) -> Refused {
    ("malformed_message", message.into())
}

/// The session a read's subject names: `session:<id>`.
fn subject(subject: Option<&str>) -> Result<String, Refused> {
    subject
        .and_then(|subject| subject.strip_prefix("session:"))
        .filter(|id| !id.is_empty() && id.len() <= SESSION_BYTES)
        .map(str::to_owned)
        .ok_or_else(|| malformed("a helper's read is about \"session:<id>\""))
}

/// The read a request asks for, answered to whoever holds `token`.
pub fn read(request: &Map<String, Value>, token: CapabilityDigest) -> Result<PagedRead, Refused> {
    let (name, about) = crate::catalogue::named(request).map_err(malformed)?;
    let session = subject(about)?;
    let empty = Map::new();
    let query = match request.get("query") {
        None => &empty,
        Some(Value::Object(members)) => members,
        Some(_) => return Err(malformed("a helper's \"query\" is an object")),
    };
    let known: &[&str] = match name {
        "posted" => &["platform"],
        "asset" => &["asset"],
        _ => &[],
    };
    if query.keys().any(|member| !known.contains(&member.as_str())) {
        return Err(malformed(format!("the query of {:?} has an unknown member", crate::specification::shown(name))));
    }
    let asked = match name {
        "status" => Asked::Status,
        "prepared" => Asked::Prepared,
        "link" => Asked::Link,
        "posted" => Asked::Posted {
            platform: query.get("platform").and_then(Value::as_str).ok_or_else(|| malformed("\"posted\" names a \"platform\""))?.to_owned(),
        },
        "asset" => Asked::Asset {
            asset: query.get("asset").and_then(Value::as_i64).filter(|id| *id > 0).ok_or_else(|| malformed("\"asset\" names an \"asset\""))?,
        },
        _ => return Err(malformed(format!("\"{READ}\" has no read {:?}", crate::specification::shown(name)))),
    };
    Ok(Box::new(move |store, out| store.browse_session(out, &session, &token, &asked)))
}

/// One change, validated from its request.
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    /// Redeems the session of the intent presented for the bearer token of
    /// this digest.
    Redeem { token_digest: String },
    Report { session: String, platform: String, status: String, detail: Option<String>, message: Option<String> },
    Posted { session: String, platform: String },
    Link { session: String, link: Option<String>, expected: Option<String> },
}

impl Change {
    pub fn parse(request: &Map<String, Value>) -> Result<Change, Refused> {
        let text = |name: &str| {
            request.get(name).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| malformed(format!("\"{CHANGE}\" requires a string {name:?}")))
        };
        let optional = |name: &str| match request.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(malformed(format!("{name:?} is a string or null"))),
        };
        let session = || text("session").and_then(|id| subject(Some(&format!("session:{id}"))));
        Ok(match text("change")?.as_str() {
            "redeem" => {
                let token_digest = text("token_digest")?;
                if token_digest.len() != 64 || !token_digest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                    return Err(malformed("\"token_digest\" is 64 lowercase hexadecimal digits"));
                }
                if request.contains_key("session") {
                    return Err(malformed("an intent alone says which session it redeems"));
                }
                Change::Redeem { token_digest }
            }
            "report" => {
                let status = text("status")?;
                if !social_prep::reportable(&status) {
                    return Err(malformed("\"status\" is not one a helper reports"));
                }
                Change::Report {
                    session: session()?,
                    platform: text("platform")?,
                    status,
                    detail: optional("detail_code")?,
                    message: optional("message")?,
                }
            }
            "posted" => Change::Posted { session: session()?, platform: text("platform")? },
            "link" => Change::Link { session: session()?, link: optional("link")?, expected: optional("expected_link")? },
            _ => return Err(malformed("\"change\" names no change a helper makes")),
        })
    }

    fn name(&self) -> &'static str {
        match self {
            Change::Redeem { .. } => "redeem",
            Change::Report { .. } => "report",
            Change::Posted { .. } => "posted",
            Change::Link { .. } => "link",
        }
    }

    fn held_bytes(&self) -> u64 {
        let texts: [Option<&String>; 5] = match self {
            Change::Redeem { token_digest } => [Some(token_digest), None, None, None, None],
            Change::Report { session, platform, status, detail, message } => {
                [Some(session), Some(platform), Some(status), detail.as_ref(), message.as_ref()]
            }
            Change::Posted { session, platform } => [Some(session), Some(platform), None, None, None],
            Change::Link { session, link, expected } => [Some(session), link.as_ref(), expected.as_ref(), None, None],
        };
        // As submitted, as bound and as stored.
        3 * texts.into_iter().flatten().map(crate::specification::string).sum::<u64>()
    }

    fn apply(&self, w: &Write<'_>, token: &CapabilityDigest) -> Result<Decided<Applied>, PersistenceError> {
        Ok(match self {
            Change::Redeem { token_digest } => w.redeem(token, token_digest)?.map(Applied::Redeemed),
            Change::Report { session, platform, status, detail, message } => {
                w.report_platform(session, token, platform, (status, detail.as_deref(), message.as_deref()))?.map(Applied::Reported)
            }
            Change::Posted { session, platform } => w.confirm_posted(session, token, platform)?.map(Applied::Posted),
            Change::Link { session, link, expected } => {
                w.link_release(session, token, link.as_deref(), expected.as_deref())?.map(|(release, changed)| Applied::Linked {
                    release: release.id,
                    project: release.project,
                    changed,
                })
            }
        })
    }
}

#[derive(Debug)]
enum Applied {
    Redeemed(social_prep::Redeemed),
    Reported(social_prep::Reported),
    Posted(social_prep::Posted),
    Linked { release: i64, project: i64, changed: bool },
}

impl Applied {
    fn json(&self) -> Value {
        match self {
            Applied::Redeemed(session) => json!({ "session_id": session.session, "release_id": session.release }),
            Applied::Reported(told) => json!({
                "release_id": told.release, "project_id": told.project, "attempts": told.attempts, "prepared_at": told.prepared_at,
            }),
            Applied::Posted(told) => json!({ "posted_at": told.posted_at, "posted": told.posted, "total": told.total }),
            Applied::Linked { release, project, changed } => json!({ "release_id": release, "project_id": project, "changed": changed }),
        }
    }
}

/// What a change established. It holds no capability and no digest.
#[derive(Debug)]
pub struct Outcome {
    change: &'static str,
    /// `committed`, `refused`, `failed` (certainly nothing) or `uncertain`.
    outcome: &'static str,
    refusal: Option<Refusal>,
    applied: Option<Applied>,
    /// Attempted again after an attempt whose commit may have applied.
    recovered: bool,
    failure: Option<String>,
}

/// The job's retained result as the job reply reports it, under [`CHANGE`].
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<Outcome>()?;
    let fields: Map<String, Value> = outcome
        .refusal
        .iter()
        .flat_map(|refusal| &refusal.fields)
        .map(|field| (field.field.to_owned(), Value::from(field.message.as_str())))
        .collect();
    Some(json!({ CHANGE: {
        "change": outcome.change,
        "outcome": outcome.outcome,
        "refusal": outcome.refusal.as_ref().map(|refusal| refusal.code),
        "fields": fields,
        "applied": outcome.applied.as_ref().map(Applied::json),
        "recovered": outcome.recovered,
        "failure": outcome.failure,
    }}))
}

/// One change's job.
pub struct Changer {
    composition: Arc<Composition>,
    change: Change,
    token: CapabilityDigest,
    held: Option<Reservation>,
    writing: bool,
}

impl fmt::Debug for Changer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Changer").field("change", &self.change.name()).field("writing", &self.writing).finish_non_exhaustive()
    }
}

impl Changer {
    pub fn new(composition: Arc<Composition>, change: Change, token: CapabilityDigest) -> Changer {
        Changer { composition, change, token, held: None, writing: false }
    }

    fn end(self: Box<Self>, execution: &Execution<'_>, outcome: Outcome) -> Next {
        let settled = execution.settle_processing(
            "helper change",
            matches!(outcome.outcome, "committed" | "refused"),
            outcome.failure.as_deref(),
            || Some(format!("the helper's change ended {}", outcome.outcome)),
        );
        execution.retain_held(Arc::new(outcome));
        Next::Done(settled)
    }

    fn fail(self: Box<Self>, execution: &Execution<'_>, outcome: &'static str, failure: &str) -> Next {
        let failure = Some(failure.chars().take(400).collect());
        let change = self.change.name();
        self.end(execution, Outcome { change, outcome, refusal: None, applied: None, recovered: false, failure })
    }

    fn written(self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let (disposition, recovered) = (written.disposition(), written.uncertain);
        let decision = match written.outcome {
            WriteOutcome::Committed(decision) => decision,
            attempt => {
                let why = match &attempt {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => fault.detail.to_string(),
                    other => format!("not attempted: {other:?}"),
                };
                let outcome = if disposition == Disposition::Uncertain { "uncertain" } else { "failed" };
                return self.fail(execution, outcome, &format!("the change did not commit ({}): {why}", disposition.name()));
            }
        };
        let change = self.change.name();
        match decision.take::<Decided<Applied>>() {
            Some(Ok(applied)) => {
                self.end(execution, Outcome { change, outcome: "committed", refusal: None, applied: Some(applied), recovered, failure: None })
            }
            Some(Err(refusal)) => {
                self.end(execution, Outcome { change, outcome: "refused", refusal: Some(refusal), applied: None, recovered, failure: None })
            }
            None => self.fail(execution, "failed", "the change decided nothing"),
        }
    }
}

impl Continuation for Changer {
    fn kind(&self) -> &'static str {
        CHANGE
    }

    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: None,
            phase: if self.writing { "write" } else { "reserve" },
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => {
                let structure = FIXED_BYTES + self.change.held_bytes();
                Next::Await(
                    self,
                    Wait::Reserve {
                        class: Class::Ordinary,
                        needs: vec![(Resource::DatabaseRequests, Need::count(1)), (Resource::Structures, Need::new(0, structure))],
                    },
                )
            }
            Completion::Reserved(mut reservation) => {
                let Ok(unit) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
                    return self.fail(execution, "failed", "the reservation holds no database request unit");
                };
                self.held = Some(reservation);
                self.writing = true;
                Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation: unit })
            }
            Completion::Written(written) => self.written(execution, written),
            Completion::Unreservable(exhausted) => {
                self.fail(execution, "failed", &format!("its capacity can never be reserved: {exhausted}"))
            }
            Completion::Stopped | Completion::Retired => self.fail(execution, "failed", "stopped before any effect"),
            _ => self.fail(execution, "failed", "a helper's change waits for no specification, claim or settlement"),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        self.change.apply(w, &self.token).map(Decision::new)
    }

    fn retries_uncertain(&self) -> bool {
        matches!(self.change, Change::Redeem { .. } | Change::Posted { .. })
    }
}

#[cfg(test)]
mod tests;
