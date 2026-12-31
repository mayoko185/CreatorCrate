//! What an owner asks of its own keyed creations, all of which the Core completes
//! (`persistence::creation::Kind`): the standing of one (`creation_status`),
//! a page of those of one type and scope (`creation_list`) and the closing of
//! one (`creation_close`).
//!
//! **Owner.** Each request is admitted under its own authorization, bound to
//! the type, scope and operation it names, and acts for the owner that
//! authority derived from the request's own evidence, as an issuance does
//! (`crate::issuance`). No owner is ever named by a client. The first two are
//! reads and need no CSRF evidence; closing is a state change.
//!
//! **Closing** is one phased job and one transaction of the write owner. An
//! operation that can no longer run keeps its receipt, and the job reports
//! what it found, so a closing whose confirmation was lost is attempted again
//! and finds its own.

use std::fmt;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::jobs::{
    Class, Completion, Continuation, Decision, Disposition, Execution, Identity, Need, Next, Reservation, Resource, Retained, Wait,
    WriteClass, WriteOutcome, Written,
};
use crate::persistence::creation::{self, Closing, Kind, Listing, Owned, PAGE_LIMIT, Position, Standing};
use crate::persistence::records::Write;
use crate::persistence::{PersistenceError, Store};
use crate::reads::Read;
use crate::recovery::job::Composition;

/// The request types that read.
pub const READS: [&str; 2] = ["creation_status", "creation_list"];
/// The request type, and the job kind and summary key, of a closing.
pub const CLOSE: &str = "creation_close";
/// What a read is answered with when the database cannot be read.
pub const READ_FAILED: &str = "creations_unavailable";
/// The most bytes of operations one page tells: with its frame it stays
/// within a read's result, and the rest is told by the next page.
const PAGE_BYTES: usize = 56 * 1024;
/// What a closing job holds, its row's texts included.
const FIXED_BYTES: u64 = (size_of::<Closer>() + 2 * size_of::<Outcome>()) as u64 + 8 * 1024;

type Refused = (&'static str, String);

fn malformed(message: &str) -> Refused {
    ("malformed_message", message.to_owned())
}

/// What the request names: a type the Core completes and a scope of it.
fn kind(request: &Map<String, Value>) -> Result<Kind, Refused> {
    let text = |name: &str| request.get(name).and_then(Value::as_str).unwrap_or_default();
    let operation_type = text("operation_type");
    if !Kind::completes(operation_type) {
        return Err(("unsupported_type", "the operation type is not one whose creations this worker completes".to_owned()));
    }
    Kind::of(operation_type, text("scope"))
        .ok_or_else(|| ("invalid_scope", "the scope is not a canonical scope of the operation type".to_owned()))
}

/// The owned operation a request names.
pub fn owned(request: &Map<String, Value>, owner_key: String) -> Result<Owned, Refused> {
    let kind = kind(request)?;
    let operation_id = request
        .get("operation_id")
        .and_then(Value::as_str)
        .filter(|id| creation::operation_id(id))
        .ok_or_else(|| ("input_invalid", "the operation id is not 32 lowercase hex digits".to_owned()))?;
    Ok(Owned { kind, owner_key, operation_id: operation_id.to_owned() })
}

/// The read a request asks for, on behalf of `owner_key`.
pub fn read(kind_of: &str, request: &Map<String, Value>, owner_key: String) -> Result<Read, Refused> {
    let failed = |error: PersistenceError| (READ_FAILED, format!("the database cannot be read: {error}"));
    if kind_of == "creation_status" {
        let owned = owned(request, owner_key)?;
        return Ok(Box::new(move |store: &Store| {
            let standing = store.creation_standing(&owned).map_err(failed)?;
            Ok(json!({ "type": "creation_status", "generation": store.generation(), "standing": standing.as_ref().map(Standing::json) }))
        }));
    }
    let kind = kind(request)?;
    let limit = request
        .get("limit")
        .and_then(Value::as_i64)
        .filter(|limit| (1..=PAGE_LIMIT).contains(limit))
        .ok_or_else(|| malformed(&format!("\"creation_list\" requires a \"limit\" from 1 to {PAGE_LIMIT}")))?;
    let after = match request.get("after") {
        None | Some(Value::Null) => None,
        Some(after) => Some(position(after).ok_or_else(|| malformed("\"after\" is { \"rank\", \"issued_at\", \"operation_id\" }"))?),
    };
    let listing = Listing { kind, owner_key, limit, after };
    Ok(Box::new(move |store: &Store| {
        let page = store.creation_page(&listing).map_err(failed)?;
        let (mut operations, mut bytes, mut more) = (Vec::new(), 0, page.more);
        for (rank, standing) in &page.operations {
            let mut operation = standing.json();
            operation["rank"] = (*rank).into();
            bytes += operation.to_string().len() + 1;
            if bytes > PAGE_BYTES && !operations.is_empty() {
                more = true;
                break;
            }
            operations.push(operation);
        }
        Ok(json!({
            "type": "creation_list",
            "operations": operations,
            "more": more,
            "counts": { "accepted": page.accepted, "unused": page.unused },
        }))
    }))
}

fn position(after: &Value) -> Option<Position> {
    let number = |name: &str| after.get(name).and_then(Value::as_i64).filter(|number| *number >= 0);
    let operation_id = after.get("operation_id").and_then(Value::as_str).filter(|id| creation::operation_id(id))?;
    Some(Position {
        rank: number("rank").filter(|rank| *rank <= 2)?,
        issued_at: number("issued_at")?,
        operation_id: operation_id.to_owned(),
    })
}

/// What a closing established.
#[derive(Debug)]
pub struct Outcome {
    /// `closed`, `unchanged`, `failed` (certainly nothing) or `uncertain`.
    outcome: &'static str,
    /// What was found of an operation that was not closed now.
    standing: Option<Standing>,
    /// Attempted again after an attempt whose commit may have applied.
    recovered: bool,
    failure: Option<String>,
}

/// The job's retained result as the job reply reports it, under [`CLOSE`].
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<Outcome>()?;
    Some(json!({ CLOSE: {
        "outcome": outcome.outcome,
        "standing": outcome.standing.as_ref().map(Standing::json),
        "recovered": outcome.recovered,
        "failure": outcome.failure,
    }}))
}

/// One closing job.
pub struct Closer {
    composition: Arc<Composition>,
    owned: Owned,
    held: Option<Reservation>,
    writing: bool,
}

impl fmt::Debug for Closer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Closer").field("writing", &self.writing).finish_non_exhaustive()
    }
}

impl Closer {
    pub fn new(composition: Arc<Composition>, owned: Owned) -> Closer {
        Closer { composition, owned, held: None, writing: false }
    }

    fn end(self: Box<Self>, execution: &Execution<'_>, outcome: Outcome) -> Next {
        let settled = execution.settle_processing(
            "creation closing",
            matches!(outcome.outcome, "closed" | "unchanged"),
            outcome.failure.as_deref(),
            || Some(format!("the closing ended {}", outcome.outcome)),
        );
        execution.retain_held(Arc::new(outcome));
        Next::Done(settled)
    }

    fn fail(self: Box<Self>, execution: &Execution<'_>, outcome: &'static str, failure: &str) -> Next {
        let failure = Some(failure.chars().take(400).collect());
        self.end(execution, Outcome { outcome, standing: None, recovered: false, failure })
    }

    fn written(self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let disposition = written.disposition();
        let recovered = written.uncertain;
        let decision = match written.outcome {
            WriteOutcome::Committed(decision) => decision,
            attempt => {
                let why = match &attempt {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => fault.detail.to_string(),
                    other => format!("not attempted: {other:?}"),
                };
                let outcome = if disposition == Disposition::Uncertain { "uncertain" } else { "failed" };
                return self.fail(execution, outcome, &format!("the closing did not commit ({}): {why}", disposition.name()));
            }
        };
        match decision.take::<Closing>() {
            Some(Closing::Closed) => self.end(execution, Outcome { outcome: "closed", standing: None, recovered, failure: None }),
            Some(Closing::Unchanged(standing)) => {
                self.end(execution, Outcome { outcome: "unchanged", standing, recovered, failure: None })
            }
            None => self.fail(execution, "failed", "the closing decided nothing"),
        }
    }
}

impl Continuation for Closer {
    fn kind(&self) -> &'static str {
        CLOSE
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
            Completion::Started => Next::Await(
                self,
                Wait::Reserve {
                    class: Class::Ordinary,
                    needs: vec![(Resource::DatabaseRequests, Need::count(1)), (Resource::Structures, Need::new(0, FIXED_BYTES))],
                },
            ),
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
            _ => self.fail(execution, "failed", "a closing waits for no specification, claim or settlement"),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        w.close_creation(&self.owned).map(Decision::new)
    }

    fn retries_uncertain(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests;
