//! What the application observes about itself: the records it appends to its
//! log, and the keeping of that log within its fixed bounds.
//!
//! **A class of its own.** This work has no request behind it, so, like the
//! application's work on notifications (`crate::notifications`) and apart from
//! it, it has no authorization, no principal and no purpose. It is asked for
//! with two request types that are no
//! [`Action`](crate::authentication::admission::Action), [`APPEND`] and
//! [`PRUNE`]; there is no third operation, and neither names a statement, a
//! table, a bound or what is read. A request of any other type never becomes
//! one of these for want of an authority, and one of these that carries an
//! authority is refused. What an operator reads, exports and clears of the log
//! is asked for with that request's own authority (`crate::catalogue`,
//! `crate::changes`); an appended record is only ever a record, whatever event
//! it names.
//!
//! **Append.** One frame is one record. It is decoded where it was received,
//! by its tokens and never as a tree, checked and redacted here
//! (`crate::persistence::logs`), whatever its sender did of that. A record of
//! the level `debug` is accepted only where the deployment keeps them
//! (`PERSIST_DEBUG_LOGS`), which no request can say.
//!
//! **Prune.** Removes what is kept too long or too many, in as many short
//! transactions as that takes, each of a bounded number of records, between
//! which every other write goes on.
//!
//! **Generation.** Either names the database generation its caller serves and
//! is refused in another, inside the transaction that would write.
//!
//! **Nothing waits for it.** Everything it holds, its database request
//! included, is reserved before it is accepted, or it is refused at once: an
//! observation is dropped rather than waited for, and none waits here for what
//! another holds.

use std::fmt;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::jobs::{
    Class, Completion, Continuation, Decision, Disposition, Execution, Identity, Ledger, Need, Next, Reservation, Resource, Retained, Wait,
    WriteClass, WriteOutcome, Written,
};
use crate::persistence::creation::{Decided, Refusal, operation_id};
use crate::persistence::logs::safe::Redactor;
use crate::persistence::logs::{self, Record};
use crate::persistence::records::Write;
use crate::persistence::{PersistenceError, now_ms};
use crate::recovery::job::Composition;
use crate::specification::json::Node;

/// Appends one record.
pub const APPEND: &str = "observation_append";
/// Removes what the fixed retention no longer keeps.
pub const PRUNE: &str = "observation_prune";
pub const REQUESTS: [&str; 2] = [APPEND, PRUNE];
/// The job kind, and the key of its retained result's summary.
pub const KIND: &str = "observation";
/// The engine label its jobs are submitted under: a phased job takes no
/// grant, so it excludes nothing.
pub const GRANT: &str = "observation";

const DETAIL_BYTES: usize = 400;
/// What a job holds beside its record: itself, its outcome twice and its
/// statements.
const FIXED_BYTES: u64 = (size_of::<Observing>() + 2 * size_of::<Outcome>() + 2 * DETAIL_BYTES) as u64 + 8 * 1024;
/// What a job holds: its record, once more as it is bound.
const JOB_BYTES: u64 = FIXED_BYTES + 2 * logs::RECORD_BYTES;
/// What an append reserves before it is decoded.
pub const APPEND_BYTES: u64 = logs::PARSING_BYTES + FIXED_BYTES;
const _: () = assert!(APPEND_BYTES <= 131_072 && JOB_BYTES <= APPEND_BYTES);

/// Why a request was not accepted: a code and what it says.
pub type Refused = (&'static str, String);

fn malformed(message: impl Into<String>) -> Refused {
    ("malformed_message", message.into())
}

#[derive(Debug, PartialEq, Eq)]
enum Operation {
    Append(Box<Record>),
    /// As of when, decided once for all its transactions.
    Prune(i64),
}

/// The members of either request that are no record's.
const COMMON: [&str; 4] = ["type", "id", "submission", "generation"];

impl Observing {
    /// The job the request `kind` of the accepted JSON `payload` asks for, all
    /// it needs reserved from `ledger` first.
    pub fn accept(kind: &str, payload: &[u8], composition: &Arc<Composition>, ledger: &Arc<Ledger>) -> Result<Observing, Refused> {
        let append = kind == APPEND;
        if payload.len() > logs::REQUEST_BYTES {
            return Err(malformed(format!("\"{kind}\" is at most {} bytes", logs::REQUEST_BYTES)));
        }
        let needs =
            [(Resource::DatabaseRequests, Need::count(1)), (Resource::Structures, Need::new(0, if append { APPEND_BYTES } else { JOB_BYTES }))];
        let mut reserved = ledger
            .reserve(Class::Ordinary, &needs)
            .map_err(|_| ("capacity_reached", "what an observation holds is not available now".to_owned()))?;
        let root = Node::root(payload);
        for name in root.members().filter_map(|member| member.key.text()) {
            if !COMMON.contains(&name.as_ref()) && !(append && logs::MEMBERS.contains(&name.as_ref())) {
                return Err(malformed(format!("\"{kind}\" takes no {:?}", crate::specification::shown(&name))));
            }
        }
        let [generation, level] = root.fields(["generation", "level"]);
        let generation = generation
            .and_then(|node| node.string())
            .filter(|generation| operation_id(generation))
            .ok_or_else(|| malformed("\"generation\" must be 32 lowercase hexadecimal digits"))?;
        let operation = if append {
            if level.and_then(|level| level.text()).as_deref() == Some("debug") && !composition.keeps_debug_logs() {
                return Err(("debug_disabled", "this deployment keeps no record of the level \"debug\"".to_owned()));
            }
            let mut redactor = Redactor::new().ok_or_else(|| ("capacity_reached", "no memory for an observation".to_owned()))?;
            Operation::Append(Box::new(Record::parse(root, &mut redactor).map_err(malformed)?))
        } else {
            Operation::Prune(now_ms())
        };
        let split = |reserved: &mut Reservation, resource, need| {
            reserved.split(resource, need).map_err(|_| ("capacity_reached", "the reservation is not as it was made".to_owned()))
        };
        let unit = split(&mut reserved, Resource::DatabaseRequests, Need::count(1))?;
        // The rest was for decoding the request, which is over.
        let held = split(&mut reserved, Resource::Structures, Need::new(0, JOB_BYTES))?;
        Ok(Observing { composition: Arc::clone(composition), generation, operation, removed: 0, unit: Some(unit), _held: held })
    }
}

/// What an operation established.
#[derive(Debug)]
pub struct Outcome {
    operation: &'static str,
    /// `committed`, `refused`, `failed` (certainly nothing of its last
    /// transaction) or `uncertain`.
    outcome: &'static str,
    refusal: Option<Refusal>,
    removed: Option<i64>,
    failure: Option<String>,
}

/// The job's retained result as the job reply reports it, under [`KIND`].
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<Outcome>()?;
    Some(json!({ KIND: {
        "operation": outcome.operation,
        "outcome": outcome.outcome,
        "refusal": outcome.refusal.as_ref().map(|refusal| refusal.code),
        "removed": outcome.removed,
        "failure": outcome.failure,
    }}))
}

/// What one transaction did: how many records it removed, and whether there
/// may be more to remove.
type Applied = (i64, bool);

/// One operation's job.
pub struct Observing {
    composition: Arc<Composition>,
    generation: String,
    operation: Operation,
    /// How many records its transactions removed so far.
    removed: i64,
    unit: Option<Reservation>,
    /// Held for its release alone.
    _held: Reservation,
}

impl fmt::Debug for Observing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Observing").field("operation", &self.name()).finish_non_exhaustive()
    }
}

impl Observing {
    fn name(&self) -> &'static str {
        match self.operation {
            Operation::Append(_) => "append",
            Operation::Prune(_) => "prune",
        }
    }

    fn end(self: Box<Self>, execution: &Execution<'_>, outcome: &'static str, refusal: Option<Refusal>, failure: Option<&str>) -> Next {
        let operation = self.name();
        let failure: Option<String> = failure.map(|failure| failure.chars().take(DETAIL_BYTES).collect());
        let settled = execution.settle_processing(
            &format!("log {operation}"),
            matches!(outcome, "committed" | "refused"),
            failure.as_deref(),
            || Some(format!("the log's {operation} ended {outcome}")),
        );
        let removed = matches!(self.operation, Operation::Prune(_)).then_some(self.removed);
        execution.retain_held(Arc::new(Outcome { operation, outcome, refusal, removed, failure }));
        Next::Done(settled)
    }

    fn send(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        match self.unit.take() {
            Some(reservation) => Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation }),
            None => self.end(execution, "failed", None, Some("the job holds no database request unit")),
        }
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let disposition = written.disposition();
        let Written { outcome: attempt, reservation, .. } = written;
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
        match decision.take::<Decided<Applied>>() {
            Some(Ok((removed, more))) => {
                self.removed += removed;
                if more && !execution.stop_requested() {
                    self.unit = Some(reservation);
                    return self.send(execution);
                }
                self.end(execution, "committed", None, None)
            }
            Some(Err(refusal)) => self.end(execution, "refused", Some(refusal), None),
            None => self.end(execution, "failed", None, Some("the operation decided nothing")),
        }
    }
}

impl Continuation for Observing {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity { generation: Some(self.composition.generation().into()), operation: None, phase: self.name(), item: None }
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => self.send(execution),
            Completion::Written(written) => self.written(execution, written),
            Completion::Stopped | Completion::Retired => self.end(execution, "failed", None, Some("stopped before any effect")),
            _ => self.end(execution, "failed", None, Some("an observation waits for no specification, capacity, claim or settlement")),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        if let Some(refusal) = w.of_generation(&self.generation) {
            return Ok(Decision::new(Decided::<Applied>::Err(refusal)));
        }
        let applied: Applied = match &self.operation {
            Operation::Append(record) => {
                w.append_log(record)?;
                (0, false)
            }
            Operation::Prune(now) => w.prune_logs(*now)?,
        };
        Ok(Decision::new(Decided::<Applied>::Ok(applied)))
    }

    /// A record whose commit is not known is not appended again, which could
    /// tell one event twice; removing again removes what is still too many.
    fn retries_uncertain(&self) -> bool {
        matches!(self.operation, Operation::Prune(_))
    }
}

#[cfg(test)]
mod tests;
