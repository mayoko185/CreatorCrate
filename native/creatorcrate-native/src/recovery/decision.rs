//! The recovery decisions made on the durable records alone: Keep, the
//! acknowledgement of a resolved notice, the reconciliation requests
//! ("Rescan affected files", "Accept current files", "Accept current
//! situation") and the settlement of what a requested scan covered. One
//! continuation ([`Deciding`]) carries each of them out; none opens project
//! storage or issues anything physical.
//!
//! **Authority.** The first step takes the ownership of the one operation
//! the decision concerns, or answers at once with the job that owns it. That
//! ownership is all a decision acts under: it declares the exact operation
//! authority (`jobs::Continuation::phased`), so in a gated session it is
//! selected without its project's grant, and neither waits for the project's
//! running job nor holds up its later ones, while the decision itself is made
//! against everything else in the database. An ungated session keeps the
//! grant, as it does for every job it runs.
//!
//! **Recording decisions** (Keep, acknowledgement, settlement) wait, holding
//! no worker, for a database request unit and then for the session's write
//! owner, which attempts [`Deciding::write`]. Everything a decision depends on
//! is read and compared in that transaction, whatever was presented or read
//! before, so only the committed attempt's decision is the outcome and a
//! rolled-back attempt decides nothing. An attempt after one whose commit was
//! uncertain recognizes that commit from the records, under the job's
//! uninterrupted ownership. A decision that did not commit is reported with
//! its write's disposition ([`Outcome::Unsettled`]), never as a business
//! refusal, and the records then hold what they held.
//!
//! **Requests** record nothing, so they never wait for the writer: the
//! records are read in one snapshot on a connection that cannot write, and
//! the request is retained held with the operation's ownership
//! (`jobs::Execution::retain_request`) until it is settled or released.
//! Whatever changes meanwhile is found by the settlement, which compares the
//! request with the records again in its own transaction.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use crate::durable::DurableError;
use crate::jobs::{
    Authority, Class, Completion, Continuation, Decision as WriteDecision, Declared, Disposition, Execution, Identity,
    Need, Next, OwnershipRefused, Refusal, Resource, Wait, WriteClass, WriteOutcome,
};
use crate::persistence::records::{OperationId, OperationRecord, Origin, Phase, Write};
use crate::persistence::{PersistenceError, Store};

use super::job::{
    ARCHIVED_SCAN, Composition, Decision, NOT_OWNED, Outcome, Project, STALE, given_way, in_progress_reason,
    obligations_digest, reconciliation,
};
use super::legacy::{self, Coverage, Granted, ProjectCoverage, ReconciliationRequest, Settlement};

/// What is decided about one operation.
pub(super) enum Requested {
    /// A legacy Keep names the digest of the obligations it relinquishes.
    Keep { obligations: Option<String> },
    Acknowledge,
    /// The scan request of a plain reconciliation, or of "Accept current
    /// files" when `accept_files`: the records say which it is, and this
    /// only refuses the other.
    Reconcile { accept_files: bool },
    AcceptSituation { obligations: String },
    Settle {
        /// The job whose held record carries the request.
        request_job: u64,
        request: Arc<ReconciliationRequest>,
        /// One entry per path of `request`, in its order: the paths stay in
        /// the shared request alone.
        coverage: Vec<Coverage>,
        project: ProjectCoverage,
    },
}

/// What a committed attempt decided.
enum Decided {
    /// It is recorded: kept or acknowledged, as was asked for.
    Recorded,
    Settled(Arc<Settlement>),
    /// `done`: the records already hold what was asked for. That is this
    /// job's own earlier attempt if its commit was uncertain, since nothing
    /// else acts on an owned operation, and otherwise a refusal.
    Refused { why: String, done: bool },
}

/// One records-only decision about one operation (see the module
/// documentation).
pub struct Deciding {
    composition: Arc<Composition>,
    project: Project,
    id: OperationId,
    ids: (Arc<str>, Arc<str>),
    requested: Requested,
    /// The ownership of the operation, taken by the first step and held, not
    /// read, until the job settles: the write owner attempts the write only
    /// for the job that owns it.
    authority: Option<Authority>,
    /// What the latest attempt of a settlement decided, by which a further
    /// attempt recognizes that it committed ([`legacy::settled_as`]).
    attempted: Mutex<Option<Arc<Settlement>>>,
    /// Until when the session's own recovery of the operation is waited for,
    /// once it was found owning it ([`given_way`]).
    until: Option<Instant>,
}

impl Deciding {
    pub(super) fn new(composition: &Arc<Composition>, project: Project, id: OperationId, requested: Requested) -> Deciding {
        let requested = match requested {
            Requested::Settle {
                request_job,
                request,
                mut coverage,
                project,
            } => {
                legacy::share_repeated(&request, &mut coverage);
                Requested::Settle {
                    request_job,
                    request,
                    coverage,
                    project,
                }
            }
            requested => requested,
        };
        Deciding {
            composition: Arc::clone(composition),
            project,
            ids: (Arc::from(composition.generation()), Arc::from(id.as_str())),
            id,
            requested,
            authority: None,
            attempted: Mutex::new(None),
            until: None,
        }
    }

    /// The durable phase its writes and any report of them name.
    fn phase(&self) -> &'static str {
        match self.requested {
            Requested::Keep { .. } => "keep",
            Requested::Acknowledge => "acknowledge",
            Requested::Reconcile { .. } | Requested::AcceptSituation { .. } => "request",
            Requested::Settle { .. } => "settle",
        }
    }

    /// The decision, as a failure names it.
    fn subject(&self) -> &'static str {
        match self.requested {
            Requested::Keep { .. } => "the decision to keep it",
            Requested::Acknowledge => "the acknowledgement",
            Requested::Reconcile { .. } | Requested::AcceptSituation { .. } => "the reconciliation request",
            Requested::Settle { .. } => "the reconciliation's settlement",
        }
    }

    /// The identity of a request whose ownership outlives its job once
    /// handed to its held record, so the same request made again is told
    /// apart from a different decision about the same operation: the action,
    /// its arguments and the access it was granted.
    fn request_identity(&self) -> Option<String> {
        let Project { id, archived, .. } = &self.project;
        let operation = self.id.as_str();
        match &self.requested {
            Requested::Reconcile { accept_files } => Some(format!(
                "{} project={id} operation={operation} archived={archived}",
                if *accept_files { "accept_current_files" } else { "reconcile" },
            )),
            Requested::AcceptSituation { obligations } => Some(format!(
                "accept_current_situation project={id} operation={operation} obligations={obligations} archived={archived}"
            )),
            _ => None,
        }
    }

    fn mine(&self, record: &OperationRecord) -> bool {
        record.project_id == Some(self.project.id) && record.root_label == self.composition.root_label()
    }

    /// Takes the operation's ownership, or a settlement's from the held
    /// record that carries its request; the outcome where it is refused.
    fn own(&mut self, execution: &Execution<'_>) -> Result<(), Outcome> {
        let (generation, operation) = (&*self.ids.0, &*self.ids.1);
        let acquired = match self.requested {
            Requested::Settle { request_job, .. } => execution.take_over(generation, operation, request_job),
            _ => execution.own(generation, operation),
        };
        match acquired {
            Ok(owned) => {
                self.authority = Some(owned.into_authority());
                Ok(())
            }
            Err(OwnershipRefused::Held { job, request }) => Err(Outcome::InProgress {
                operation_id: self.id.clone(),
                job,
                same_request: request.is_some() && request == self.request_identity(),
            }),
            Err(OwnershipRefused::Retired) => Err(Outcome::Refused(
                "the worker session is ending; no recovery decision is taken".to_owned(),
            )),
        }
    }

    /// Derives the reconciliation request from one snapshot of the records,
    /// `None` for a decision that records.
    fn request(&self) -> Option<Result<Outcome, String>> {
        let derived = |derive: &dyn Fn(&Store) -> Result<Outcome, DurableError>| -> Result<Outcome, String> {
            if self.project.archived {
                return Ok(Outcome::Refused(ARCHIVED_SCAN.to_owned()));
            }
            let read = |error: PersistenceError| error.to_string();
            let store = self.composition.reader()?;
            let outcome = store
                .read(|store| {
                    if store.operation(&self.id)?.is_none_or(|record| !self.mine(&record)) {
                        return Ok(Outcome::Refused(NOT_OWNED.to_owned()));
                    }
                    derive(store)
                })
                .map_err(read)?;
            store.close().map_err(read)?;
            match outcome {
                Err(DurableError::Refused(why)) => Ok(Outcome::Refused(why)),
                outcome => outcome.map_err(|error| error.to_string()),
            }
        };
        let granted = Granted {
            project_id: Some(self.project.id),
            root_label: self.composition.root_label(),
        };
        let (id, access) = (&self.id, self.project.access());
        match &self.requested {
            Requested::Reconcile { accept_files } => Some(derived(&|store| {
                let request = legacy::reconciliation_request(store, granted, id, access)?;
                if request.acceptance != *accept_files {
                    return Ok(Outcome::Refused(
                        if *accept_files {
                            "only a checkpoint with no validated affected path is settled by accepting the current files"
                        } else {
                            "this checkpoint is settled only by accepting the current files"
                        }
                        .to_owned(),
                    ));
                }
                Ok(reconciliation(self.project.id, request))
            })),
            Requested::AcceptSituation { obligations } => Some(derived(&|store| {
                let current = legacy::acceptable(store, id, access)?;
                let record = store.operation(id)?;
                if !record.is_some_and(|record| {
                    obligations_digest(store.generation(), &record, Decision::Accept, &current) == *obligations
                }) {
                    return Ok(Outcome::Refused(STALE.to_owned()));
                }
                let request = legacy::accept_current_situation(store, granted, id, &current, access)?;
                Ok(reconciliation(self.project.id, request))
            })),
            _ => None,
        }
    }

    /// Retains the request held with the operation's ownership, or, once a
    /// stop was accepted, nothing.
    fn hold(mut self: Box<Self>, execution: &Execution<'_>, outcome: Outcome) -> Next {
        let (Some(authority), Some(identity)) = (self.authority.take(), self.request_identity()) else {
            return Next::Done(Err("the reconciliation request holds no ownership".to_owned()));
        };
        if !execution.retain_request(Arc::new(outcome), authority, identity) {
            execution.retain(Arc::new(unsettled(Disposition::NotApplied(None))));
        }
        Next::Done(Ok(()))
    }

    /// Retains `outcome` and ends the job, failed unless the decision was
    /// recorded. A committed decision is the job's whole work, so it is
    /// declared complete: a stop or retirement accepted while its write
    /// waited, which interrupted nothing of it, never turns it into
    /// `cancelled`.
    fn end(&self, execution: &Execution<'_>, outcome: Outcome) -> Next {
        let subject = self.subject();
        let failure = match &outcome {
            Outcome::Refused(why) => Some(format!("refused: {why}")),
            Outcome::InProgress { .. } => Some(format!("refused: {}", in_progress_reason(&outcome))),
            Outcome::Unsettled { disposition, reason } => Some(match (*disposition, reason) {
                ("uncertain", _) => format!("{subject} may have been recorded; the records show whether it was"),
                ("unauthorized", _) => format!("the authority of {subject} is no longer valid; nothing was recorded"),
                (_, Some(reason)) => format!("{subject} was not recorded ({reason})"),
                (_, None) => format!("{subject} was not attempted"),
            }),
            _ => {
                execution.complete();
                None
            }
        };
        execution.retain(Arc::new(outcome));
        Next::Done(failure.map_or(Ok(()), Err))
    }

    /// What the committed attempt's decision makes the outcome, `uncertain`
    /// where an earlier attempt of this write may have committed.
    fn outcome(&self, decided: Decided, uncertain: bool) -> Outcome {
        match (decided, &self.requested) {
            (Decided::Refused { why, done }, _) if !(done && uncertain) => Outcome::Refused(why),
            (Decided::Settled(settlement), Requested::Settle { request, .. }) => Outcome::Settled {
                settlement,
                requested: request.items.len(),
            },
            (_, Requested::Acknowledge) => Outcome::Acknowledged,
            _ => Outcome::Kept,
        }
    }

    /// The settlement of `request`, recognized where an earlier attempt of
    /// this write committed it.
    fn settle(
        &self,
        w: &Write<'_>,
        request: &ReconciliationRequest,
        coverage: &[Coverage],
        project: ProjectCoverage,
    ) -> Result<Decided, DurableError> {
        if self.project.archived {
            return Ok(refused(ARCHIVED_SCAN));
        }
        let mut attempted = self.attempted.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(settlement) = attempted.as_ref()
            && legacy::settled_as(w, request, settlement)?
        {
            return Ok(Decided::Settled(Arc::clone(settlement)));
        }
        let granted = Granted {
            project_id: Some(self.project.id),
            root_label: self.composition.root_label(),
        };
        let settlement = Arc::new(legacy::settle_reconciled_in(w, granted, request, coverage, project)?);
        *attempted = Some(Arc::clone(&settlement));
        Ok(Decided::Settled(settlement))
    }

    /// Keep, from the records `w` reads: a native record by its own rule, an
    /// adopted one only for exactly the obligations whose digest was
    /// confirmed.
    fn keep(&self, w: &Write<'_>, record: &OperationRecord, obligations: Option<&str>) -> Result<Decided, DurableError> {
        let done = record.phase == Phase::Settled && record.outcome.as_deref() == Some(super::KEPT);
        let kept = match (record.origin, obligations) {
            (Origin::Native, None) => super::keep_in(w, &self.id)?,
            (Origin::Native, Some(_)) => {
                return Ok(refused("keeping a native operation relinquishes no listed obligations"));
            }
            (Origin::Legacy, None) => {
                return Ok(refused(
                    "keeping an adopted legacy operation confirms the obligations it relinquishes",
                ));
            }
            (Origin::Legacy, Some(digest)) => legacy::keep_in(w, &self.id, |current| {
                if obligations_digest(w.generation(), record, Decision::Keep, current) == digest {
                    return Ok(());
                }
                Err(DurableError::Refused(STALE.to_owned()))
            }),
        };
        match kept {
            Ok(()) => Ok(Decided::Recorded),
            Err(DurableError::Refused(why)) => Ok(Decided::Refused { why, done }),
            Err(error) => Err(error),
        }
    }

    fn decide(&self, w: &Write<'_>) -> Result<Decided, DurableError> {
        // A settlement's request names its operation's project root, which
        // the records must still show (`legacy::reconcilable`).
        if let Requested::Settle {
            request,
            coverage,
            project,
            ..
        } = &self.requested
        {
            return self.settle(w, request, coverage, *project);
        }
        let Some(record) = w.operation(&self.id)?.filter(|record| self.mine(record)) else {
            return Ok(refused(NOT_OWNED));
        };
        match &self.requested {
            Requested::Keep { obligations } => self.keep(w, &record, obligations.as_deref()),
            Requested::Acknowledge => {
                let done = record.acknowledged_at.is_some();
                match super::acknowledge_in(w, Some(self.project.id), self.composition.root_label(), &self.id)? {
                    Ok(()) => Ok(Decided::Recorded),
                    Err(DurableError::Refused(why)) => Ok(Decided::Refused { why, done }),
                    Err(error) => Err(error),
                }
            }
            _ => Ok(refused("a reconciliation request records nothing")),
        }
    }
}

fn refused(why: &str) -> Decided {
    Decided::Refused {
        why: why.to_owned(),
        done: false,
    }
}

/// A recovery decision that did not commit, with its write's disposition.
pub(super) fn unsettled(disposition: Disposition) -> Outcome {
    Outcome::Unsettled {
        disposition: disposition.name(),
        reason: match disposition {
            Disposition::NotApplied(class) => class.map(|class| class.name()),
            _ => None,
        },
    }
}

impl Continuation for Deciding {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(Arc::clone(&self.ids.0)),
            operation: Some(Arc::clone(&self.ids.1)),
            phase: self.phase(),
            item: None,
        }
    }

    /// Its client authorizes it with no specification.
    fn specification_claim(&self, _: Declared) -> u64 {
        0
    }

    fn phased(&self) -> bool {
        true
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started | Completion::Authorized(_) | Completion::Resumed => {
                if execution.stop_requested() {
                    return Next::Done(Ok(()));
                }
                if !given_way(execution, &self.ids.0, &self.id, &mut self.until) {
                    return Next::Await(self, Wait::Yield);
                }
                if let Err(outcome) = self.own(execution) {
                    return self.end(execution, outcome);
                }
                match self.request() {
                    Some(Ok(outcome @ Outcome::Reconciliation { .. })) => return self.hold(execution, outcome),
                    Some(Ok(outcome)) => return self.end(execution, outcome),
                    Some(Err(error)) => return Next::Done(Err(error)),
                    None => {}
                }
                let needs = vec![(Resource::DatabaseRequests, Need::count(1))];
                Next::Await(
                    self,
                    Wait::Reserve {
                        class: Class::Ordinary,
                        needs,
                    },
                )
            }
            Completion::Reserved(reservation) => Next::Await(
                self,
                Wait::Write {
                    class: WriteClass::Ordinary,
                    reservation,
                },
            ),
            // Nothing was attempted: a stop, or the session's retirement,
            // ended the wait for a request unit, so it is known not applied
            // and the job settles cancelled.
            Completion::Stopped | Completion::Retired => {
                execution.retain(Arc::new(unsettled(Disposition::NotApplied(None))));
                Next::Done(Ok(()))
            }
            // Retirement refused the write before any attempt, or ended it
            // unattempted at the drain deadline: known not applied, as when
            // it ended the wait for a request unit.
            Completion::Written(written)
                if !written.uncertain
                    && matches!(written.outcome, WriteOutcome::NotAttempted(Refusal::Retired)) =>
            {
                execution.retain(Arc::new(unsettled(Disposition::NotApplied(None))));
                Next::Done(Ok(()))
            }
            Completion::Written(written) => {
                let (disposition, uncertain) = (written.disposition(), written.uncertain);
                let outcome = match written.outcome {
                    WriteOutcome::Committed(decision) => match decision.take::<Decided>() {
                        Some(decided) => self.outcome(decided, uncertain),
                        None => return Next::Done(Err(format!("{} decided nothing", self.subject()))),
                    },
                    _ => unsettled(disposition),
                };
                self.end(execution, outcome)
            }
            Completion::Unreservable(_)
            | Completion::Unauthorized
            | Completion::Claimed
            | Completion::Settled
            | Completion::Unowned
            | Completion::Authenticated(_) => self.end(execution, unsettled(Disposition::NotApplied(None))),
            Completion::Joined => {
                Next::Done(Err(format!("{} resumed unexpectedly", self.subject())))
            }
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<WriteDecision, PersistenceError> {
        Ok(WriteDecision::new(match super::decided(self.decide(w))? {
            Ok(decided) => decided,
            Err(DurableError::Refused(why)) => Decided::Refused { why, done: false },
            Err(error) => Decided::Refused {
                why: error.to_string(),
                done: false,
            },
        }))
    }
}
