//! Native creation-ticket issuance (NAA-WP5-C-C2; NAA-TKT-D01 to D06): the
//! accepted original or recovery issuance of one request, as one phased
//! continuation job of kind [`KIND`].
//!
//! **Acceptance.** The protocol admits the request under its own
//! request-bound authorization (`creation_issue`, `creation_prepare`,
//! `creation_recover`, `creation_resume`), bound to its exact submission,
//! operation type, scope, ordinary or exclusive issuance and, for a
//! recovery, operation; the authority derived the owner from the request's
//! own evidence ([`IssuanceOwner`]). The engine's admission of this job, under
//! that admission, is the issuance's acceptance: a revoking transition that
//! came first refuses it; one that comes later does not undo it (NAA-ARCH-01,
//! WP5-R1, WP5-R2). The request's type, scope and operation id are checked
//! before acceptance; nothing of the client decides an owner key,
//! generation, deadline or eligibility.
//!
//! **Steps.** The signing's complete Authentication reservation (its unit,
//! request, answer and whole working allocation, `Sizing::ticket`) is made
//! before the job is accepted and held until the job ends, so an accepted
//! issuance never depends on ordinary Authentication capacity: a shortfall
//! refuses the request before acceptance, retryably. The job then reserves
//! its database request unit and structure. Then the
//! write owner attempts one transaction (`persistence::issuance`): an
//! original issuance's eligibility and insertion, the exclusive check in
//! the same transaction, or a recovery's read-only eligibility. Only a
//! committed decision continues: the authentication owner signs the ticket
//! of exactly the committed (or eligible) row for the derived owner
//! ([`Wait::Authenticate`]); neither owner waits for the other, and no
//! authentication transaction spans the database transaction.
//!
//! **Failure and delivery.** The operation id, issue time and deadline are
//! fixed before the first attempt: the write owner attempts again after a
//! lost confirmation and the ledger recognizes the committed row by exact
//! identity, never inserting another, re-dating or replacing it. The
//! retained result tells apart a refusal before any effect, a withheld
//! exclusive issuance, a definite failure before commitment, an uncertain
//! commitment (`outcome-unknown`, with its operation id), a committed
//! issuance whose ticket could not be signed (`committed-unsigned`, its row
//! preserved for recovery) and a delivered ticket. It is held until the
//! client releases it (`job_release`) or the session retires, and only the
//! job's delivery owner reads it. The ticket is a bearer credential: it moves
//! from the signing's answer into the retained outcome without a copy, and
//! every copy this process controls is cleared once dropped.

use std::fmt;
use std::sync::Arc;

use serde_json::{Value, json};
use zeroize::{Zeroize, Zeroizing};

use crate::authentication::owner::{Admitted, Command, Reply, Sizing};
use crate::authentication::security::{self, IssuanceOwner};
use crate::authentication::service::ticket::TicketRequest;
use crate::jobs::{
    Authenticated, Class, Completion, Continuation, Decision, Disposition, Execution, Identity, Need, Next, Reservation, Resource,
    Retained, Wait, WriteClass, WriteOutcome, Written,
};
use crate::persistence::PersistenceError;
use crate::persistence::issuance::{
    self, ADMISSION_WINDOW_MS, Issuance, Issued, Policy, Recovered, Recoverable, Recovery, Registered, Standing,
};
use crate::persistence::records::Write;
use crate::recovery::job::Composition;

/// The job kind, and the key of its retained result's summary.
pub const KIND: &str = "creation_ticket";
/// The engine label of every issuance job: a phased job takes no grant, so
/// it holds up no other job.
pub const PROJECT: &str = "creation-ticket";
/// The request types that issue a creation ticket.
pub const REQUESTS: [&str; 4] = ["creation_issue", "creation_prepare", "creation_recover", "creation_resume"];

/// What the job holds beside its request's texts: itself, its retained
/// outcome and the texts a decision and a ticket bring, each bounded by
/// the ledger's and the ticket format's own forms.
const FIXED_BYTES: u64 = (size_of::<Issuing>() + size_of::<Outcome>()) as u64
    + issuance::RECOVERED_TEXT_BYTES
    + 2 * security::TICKET_TEXT_BYTES as u64
    + 8 * crate::specification::ALLOCATION_OVERHEAD;

/// Which issuance a request asks.
#[derive(Debug)]
pub enum Request {
    /// An original ticket (`creation_issue`, `creation_prepare`).
    Issue(Issuance),
    /// A recovery ticket (`creation_recover`); with `resume`
    /// (`creation_resume`) only for an accepted operation.
    Recover { recovery: Recovery, resume: bool },
}

impl Request {
    /// Validates what the request names before its acceptance: a
    /// registered type, its canonical scope and, for a recovery, an
    /// operation id. Refused with the outgoing disposition's code.
    pub fn new(
        kind: &str,
        owner: &IssuanceOwner,
        operation_type: &str,
        scope: &str,
        exclusive: bool,
        operation_id: Option<&str>,
    ) -> Result<Request, (&'static str, String)> {
        let registered: &'static Registered = issuance::registered(operation_type)
            .ok_or_else(|| ("unsupported_type", "the operation type is not a registered creation operation".to_owned()))?;
        if !registered.accepts(scope) {
            return Err(("invalid_scope", "the scope is not a canonical scope of the operation type".to_owned()));
        }
        match kind {
            "creation_issue" | "creation_prepare" => {
                let operation_id = security::creation_operation_id()
                    .ok_or_else(|| ("issuance_unavailable", "no operation identity could be generated".to_owned()))?;
                let issued_at = crate::persistence::now_ms();
                Ok(Request::Issue(Issuance {
                    registered,
                    operation_id,
                    owner_key: owner.hex(),
                    target_scope: scope.to_owned(),
                    issued_at,
                    admission_deadline: issued_at + ADMISSION_WINDOW_MS,
                    exclusive: exclusive || registered.policy() == Policy::Exclusive,
                }))
            }
            "creation_recover" | "creation_resume" => {
                let operation_id = operation_id
                    .filter(|id| id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
                    .ok_or_else(|| ("input_invalid", "the operation id is not 32 lowercase hex digits".to_owned()))?;
                Ok(Request::Recover {
                    recovery: Recovery {
                        registered,
                        operation_id: operation_id.to_owned(),
                        owner_key: owner.hex(),
                        target_scope: scope.to_owned(),
                    },
                    resume: kind == "creation_resume",
                })
            }
            _ => Err(("unsupported_message", "not an issuance request".to_owned())),
        }
    }

    fn held_bytes(&self) -> u64 {
        match self {
            Request::Issue(issuance) => issuance.held_bytes(),
            Request::Recover { recovery, .. } => recovery.held_bytes(),
        }
    }

    fn scope(&self) -> &str {
        match self {
            Request::Issue(issuance) => &issuance.target_scope,
            Request::Recover { recovery, .. } => &recovery.target_scope,
        }
    }

    /// The signing's complete Authentication reservation, which the request
    /// reserves before its acceptance and its job holds until it ends.
    pub(crate) fn signing(&self) -> Sizing {
        Sizing::ticket(TicketRequest::declared_bytes(self.scope()))
    }
}

/// What the job established, retained as its result.
pub struct Outcome {
    request: &'static str,
    operation_type: &'static str,
    /// The outgoing disposition: `issued`, `unresolved`, `scope-not-found`,
    /// `not-found`, a recovery status (`accepted`, `expired`, `committed`,
    /// `rejected`, `closed`, `historical`), `refused`, `issue-failed`,
    /// `outcome-unknown`, `committed-unsigned`, `failed` or `stopped`.
    disposition: &'static str,
    operation_id: Option<String>,
    generation: Option<String>,
    issued_at: Option<i64>,
    admission_deadline: Option<i64>,
    counts: Option<(i64, i64)>,
    standing: Option<Standing>,
    /// A recovery's issued operation, which `creation_resume` does not
    /// resume: its original request may still bind it.
    unverifiable: bool,
    /// A committed issuance found by reconciliation.
    reconciled: bool,
    /// The signed ticket, moved from the signing's answer; cleared once
    /// dropped (its release, the session's retirement or the engine's end).
    ticket: Option<Zeroizing<String>>,
    capability: Option<&'static str>,
    failure: Option<String>,
}

impl fmt::Debug for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Outcome")
            .field("request", &self.request)
            .field("operation_type", &self.operation_type)
            .field("disposition", &self.disposition)
            .field("ticket", &self.ticket.as_ref().map(|_| ".."))
            .finish_non_exhaustive()
    }
}

impl Outcome {
    fn new(request: &'static str, operation_type: &'static str) -> Outcome {
        Outcome {
            request,
            operation_type,
            disposition: "failed",
            operation_id: None,
            generation: None,
            issued_at: None,
            admission_deadline: None,
            counts: None,
            standing: None,
            unverifiable: false,
            reconciled: false,
            ticket: None,
            capability: None,
            failure: None,
        }
    }
}

/// Where the job is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Reserving,
    Writing,
    Signing,
}

/// One issuance job (see the module documentation).
pub struct Issuing {
    composition: Arc<Composition>,
    owner: IssuanceOwner,
    request: Request,
    outcome: Option<Outcome>,
    step: Step,
    /// The database request unit, between its reservation and its write.
    unit: Option<Reservation>,
    /// The structure capacity, held until the job ends.
    held: Option<Reservation>,
    /// The signing command's complete reservation ([`Request::signing`]),
    /// made before the job was accepted; handed to the signing, or returned
    /// when the job ends without one.
    signing: Option<Admitted>,
}

impl fmt::Debug for Issuing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Issuing").field("step", &self.step).finish_non_exhaustive()
    }
}

impl Issuing {
    pub(crate) fn new(composition: Arc<Composition>, signing: Admitted, owner: IssuanceOwner, request: Request) -> Issuing {
        let (name, operation_type) = match &request {
            Request::Issue(issuance) => ("issue", issuance.registered.operation_type()),
            Request::Recover { recovery, resume } => (if *resume { "resume" } else { "recover" }, recovery.registered.operation_type()),
        };
        let mut outcome = Outcome::new(name, operation_type);
        if let Request::Issue(issuance) = &request {
            outcome.operation_id = Some(issuance.operation_id.clone());
        }
        Issuing {
            composition,
            owner,
            request,
            outcome: Some(outcome),
            step: Step::Reserving,
            unit: None,
            held: None,
            signing: Some(signing),
        }
    }

    fn outcome(&mut self) -> &mut Outcome {
        self.outcome.get_or_insert_with(|| Outcome::new("unknown", ""))
    }

    fn start(self: Box<Self>) -> Next {
        let structure = FIXED_BYTES + self.request.held_bytes();
        Next::Await(
            self,
            Wait::Reserve {
                class: Class::Ordinary,
                needs: vec![(Resource::DatabaseRequests, Need::count(1)), (Resource::Structures, Need::new(0, structure))],
            },
        )
    }

    fn reserved(mut self: Box<Self>, execution: &Execution<'_>, mut reservation: Reservation) -> Next {
        let Ok(unit) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
            return self.fail(execution, "refused", "the reservation holds no database request unit");
        };
        self.unit = Some(unit);
        self.held = Some(reservation);
        let Some(unit) = self.unit.take() else { return self.fail(execution, "refused", "no database request unit") };
        self.step = Step::Writing;
        Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation: unit })
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let disposition = written.disposition();
        let recovered = written.uncertain;
        let Written { outcome, reservation, .. } = written;
        drop(reservation);
        let decision = match outcome {
            WriteOutcome::Committed(decision) => decision,
            not_committed => {
                let uncertain = disposition == Disposition::Uncertain;
                let detail = match &not_committed {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => fault.detail.to_string(),
                    WriteOutcome::NotAttempted(refusal) => format!("not attempted: {refusal:?}"),
                    WriteOutcome::Committed(_) => String::new(),
                };
                let issuing = matches!(self.request, Request::Issue(_));
                let name = match (issuing, uncertain) {
                    (true, true) => "outcome-unknown",
                    (true, false) => "issue-failed",
                    (false, _) => "failed",
                };
                return self.fail(execution, name, &format!("the transaction did not commit ({}): {detail}", disposition.name()));
            }
        };
        let resume = match &self.request {
            Request::Issue(_) => None,
            Request::Recover { resume, .. } => Some(*resume),
        };
        match resume {
            None => match decision.take::<Issued>() {
                Some(Issued::Committed(committed)) => {
                    let outcome = self.outcome();
                    outcome.reconciled = committed.reconciled() || recovered;
                    outcome.generation = Some(committed.generation().to_owned());
                    outcome.issued_at = Some(committed.issued_at());
                    outcome.admission_deadline = Some(committed.admission_deadline());
                    outcome.disposition = "committed-unsigned";
                    let request = TicketRequest::original(self.owner, &committed);
                    drop(committed);
                    self.sign(execution, request)
                }
                Some(Issued::Unresolved { accepted, unused }) => {
                    let outcome = self.outcome();
                    outcome.disposition = "unresolved";
                    outcome.operation_id = None;
                    outcome.counts = Some((accepted, unused));
                    self.end(execution)
                }
                Some(Issued::ScopeNotFound) => {
                    let outcome = self.outcome();
                    outcome.disposition = "scope-not-found";
                    outcome.operation_id = None;
                    self.end(execution)
                }
                None => self.fail(execution, "failed", "the issuance decided nothing"),
            },
            Some(resume) => {
                match decision.take::<Recovered>() {
                    Some(Recovered::Eligible(standing, recoverable)) => self.eligible(execution, standing, recoverable, resume),
                    Some(Recovered::Status(standing)) => {
                        let operation_id = self.recovered_id();
                        let outcome = self.outcome();
                        outcome.disposition = standing.disposition;
                        outcome.operation_id = operation_id;
                        outcome.admission_deadline = Some(standing.admission_deadline);
                        outcome.standing = Some(standing);
                        self.end(execution)
                    }
                    Some(Recovered::NotFound) => {
                        self.outcome().disposition = "not-found";
                        self.end(execution)
                    }
                    Some(Recovered::ScopeNotFound) => {
                        self.outcome().disposition = "scope-not-found";
                        self.end(execution)
                    }
                    None => self.fail(execution, "failed", "the recovery decided nothing"),
                }
            }
        }
    }

    fn recovered_id(&self) -> Option<String> {
        match &self.request {
            Request::Recover { recovery, .. } => Some(recovery.operation_id.clone()),
            Request::Issue(issuance) => Some(issuance.operation_id.clone()),
        }
    }

    fn eligible(mut self: Box<Self>, execution: &Execution<'_>, standing: Standing, recoverable: Recoverable, resume: bool) -> Next {
        let operation_id = self.recovered_id();
        let outcome = self.outcome();
        outcome.disposition = standing.disposition;
        outcome.operation_id = operation_id;
        outcome.generation = Some(recoverable.generation().to_owned());
        outcome.admission_deadline = Some(recoverable.admission_deadline());
        outcome.standing = Some(standing);
        // A resumed native form verifies re-entered content against a bound
        // fingerprint; an issued operation has none, and its original
        // request may still bind it, so it is not resumed.
        if resume && !recoverable.bound() {
            outcome.unverifiable = true;
            return self.end(execution);
        }
        let request = TicketRequest::recovery(self.owner, &recoverable);
        drop(recoverable);
        self.sign(execution, request)
    }

    fn sign(mut self: Box<Self>, execution: &Execution<'_>, request: TicketRequest) -> Next {
        let Some(reservation) = self.signing.take() else {
            let disposition = self.outcome().disposition;
            return self.fail(execution, disposition, "no signing reservation is held");
        };
        self.step = Step::Signing;
        Next::Await(self, Wait::Authenticate { command: Command::Ticket(Box::new(request)), reservation })
    }

    fn signed(mut self: Box<Self>, execution: &Execution<'_>, authenticated: Authenticated) -> Next {
        let original = matches!(self.request, Request::Issue(_));
        match authenticated {
            Authenticated::Answered(answer) => match answer.reply {
                Reply::Ticket(Some(ticket)) => {
                    let capability = match original {
                        true => "deliver",
                        false => "verify",
                    };
                    let outcome = self.outcome();
                    if original {
                        outcome.disposition = "issued";
                    }
                    outcome.ticket = Some((*ticket).into_text());
                    outcome.capability = Some(capability);
                    // The answer's reservations, which counted the ticket
                    // in transit, return as it is dropped here.
                    self.end(execution)
                }
                Reply::Failed(error) => self.unsigned(execution, &format!("signing failed: {error:?}")),
                Reply::Interrupted => self.unsigned(execution, "signing was interrupted by the session's retirement"),
                _ => self.unsigned(execution, "signing produced no ticket"),
            },
            Authenticated::Refused { rejection, .. } => self.unsigned(execution, &format!("signing was refused: {rejection:?}")),
        }
    }

    /// The row stays committed (or eligible) and is reported so; recovery
    /// and status still find it.
    fn unsigned(mut self: Box<Self>, execution: &Execution<'_>, failure: &str) -> Next {
        let original = matches!(self.request, Request::Issue(_));
        let outcome = self.outcome();
        if original {
            outcome.disposition = "committed-unsigned";
        }
        outcome.ticket = None;
        outcome.failure = Some(failure.chars().take(400).collect());
        self.end(execution)
    }

    fn fail(mut self: Box<Self>, execution: &Execution<'_>, disposition: &'static str, failure: &str) -> Next {
        let outcome = self.outcome();
        outcome.disposition = disposition;
        outcome.failure = Some(failure.chars().take(400).collect());
        self.end(execution)
    }

    fn end(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let outcome = self.outcome.take().unwrap_or_else(|| Outcome::new("unknown", ""));
        drop(self.signing.take());
        let definite = !matches!(outcome.disposition, "outcome-unknown");
        let settled = execution.settle_processing(
            &format!("creation ticket {} of {}", outcome.request, outcome.operation_type),
            definite,
            outcome.failure.as_deref().filter(|_| outcome.disposition == "committed-unsigned"),
            || Some(format!("the creation ticket {} ended {}", outcome.request, outcome.disposition)),
        );
        execution.retain_held(Arc::new(outcome));
        Next::Done(settled)
    }
}

impl Continuation for Issuing {
    fn kind(&self) -> &'static str {
        KIND
    }

    /// Database-only: no grant and no footprint, so it holds up no other
    /// job, and no physical call is ever authorized.
    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: None,
            phase: match self.step {
                Step::Reserving => "reserve",
                Step::Writing => "write",
                Step::Signing => "sign",
            },
            item: None,
        }
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started => self.start(),
            Completion::Reserved(reservation) => self.reserved(execution, reservation),
            Completion::Unreservable(exhausted) => self.fail(execution, "refused", &format!("its capacity can never be reserved: {exhausted}")),
            Completion::Stopped | Completion::Retired => self.fail(execution, "stopped", "stopped before any effect"),
            Completion::Written(written) => self.written(execution, written),
            Completion::Authenticated(authenticated) => self.signed(execution, authenticated),
            _ => self.fail(execution, "failed", "an issuance job waits for no specification, claim or settlement"),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        match &self.request {
            Request::Issue(issuance) => w.issue_creation_operation(issuance).map(Decision::new),
            Request::Recover { recovery, .. } => w.creation_recovery(recovery).map(Decision::new),
        }
    }

    /// The issuance recognizes its own committed row by exact identity and
    /// a recovery writes nothing, so both are attempted again after an
    /// uncertain attempt.
    fn retries_uncertain(&self) -> bool {
        true
    }
}

fn standing_json(standing: &Standing) -> Value {
    json!({
        "state": standing.state,
        "current_timeline": standing.current_timeline,
        "issued_at": standing.issued_at,
        "admission_deadline": standing.admission_deadline,
        "accepted_at": standing.accepted_at,
        "resolved_at": standing.resolved_at,
        "outcome_code": standing.outcome_code,
    })
}

/// The job's retained result as the job reply reports it, under [`KIND`].
/// Owner keys and fingerprints are never reported.
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<Outcome>()?;
    Some(json!({ KIND: {
        "request": outcome.request,
        "operation_type": outcome.operation_type,
        "disposition": outcome.disposition,
        "operation_id": outcome.operation_id,
        "generation": outcome.generation,
        "issued_at": outcome.issued_at,
        "admission_deadline": outcome.admission_deadline,
        "counts": outcome.counts.map(|(accepted, unused)| json!({ "accepted": accepted, "unused": unused })),
        "standing": outcome.standing.as_ref().map(standing_json),
        "unverifiable": outcome.unverifiable,
        "reconciled": outcome.reconciled,
        "ticket": outcome.ticket.as_deref().map(String::as_str),
        "capability": outcome.capability,
        "failure": outcome.failure,
    }}))
}

/// Clears the ticket text a reply's [`summary`] copied into its tree, once
/// the reply is encoded: the tree holds it as an ordinary `String`.
pub fn clear_summary(reply: &mut Value) {
    if let Some(Value::String(ticket)) = reply.pointer_mut(&format!("/result/{KIND}/ticket")) {
        ticket.zeroize();
    }
}

#[cfg(test)]
mod tests;
