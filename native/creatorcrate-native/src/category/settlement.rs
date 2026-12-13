//! The settlement of a category deletion's operation, shared by its live
//! execution and by every recovered entry (L2): one continuation that
//! completes what the operation's records leave due, through the session's
//! write owner, then hands the operation to the shared resumable cleanup
//! (`crate::generated::cleanup::Cleanup`) for its restoration, empty-only
//! disposal, protection release, directory removal and settlement.
//!
//! **Entries.** The live execution ([`Settling::live`]) hands over, with the
//! job's ownership of the operation, the round its eligibility transition
//! issued, or what that transition decided instead. A recovered entry
//! ([`Settling::recovered`]: a child of "Check again", or the explicit
//! disposal of the retained directory) hands over only the job's ownership;
//! the operation is examined from its records first.
//!
//! **Examination** (recovered only), in one write-owner transaction under
//! the job's ownership: the operation must be a native operation of this
//! database generation positively identified as a category deletion
//! (`persistence::category::identify`); malformed category evidence, or a
//! generic operation, is withheld unchanged. Its storage binding must be the
//! scope's: the project is the scope's, and a versioned deletion (L2-D2)
//! acts only while the scope's project directory is the one it recorded and
//! the project's ownership row still names the recorded owner. Before
//! anything further, the bound directory's contained ownership marker is
//! read through the scope's directory capability, outside every
//! transaction, and must name that owner too. The examination itself
//! changes nothing: an operation interrupted in `executing` is only
//! classified (`recovery::classify_items`) by a second examination, which
//! reads and revalidates the records again once the marker named its owner,
//! so a marker naming another owner leaves the interrupted operation exactly
//! as it was, still protected. A historical deletion recorded no original
//! binding, so nothing proves
//! that the project's current directory is the one it acted in: only what a
//! committed receipt authorizes (the empty-only disposal of its retained
//! directory, which lies in the native workspace area, and the release of
//! its protection) is carried out, and anything that would register or
//! restore it stays unresolved.
//!
//! **Eligibility** (L2-D1). A versioned deletion whose round is not issued
//! yet (interrupted in `executing`, its items then classified without
//! issuing, or left in `attention`) is completed through the same writer-
//! owned transition as a live one (`Write::complete_category`), from its
//! capture's recorded absence or from the retained directory inspected in
//! its slot, outside every transaction. An inspection that does not answer
//! establishes nothing, and the round stays unissued.
//!
//! **Registration** (AR-03, REG-01..04). The issued round is registered by
//! `Write::register_category` as one settlement-class write of the write
//! owner, which waits out recoverable failures while the job holds no worker;
//! a definitive business refusal closes the round in the same transaction.
//! The write's outcome is classified by the shared registration's
//! classification (`registration::settle`), and an attempt whose commit may
//! have applied is reconciled by reading the round's records again
//! (`Write::category_standing`, `registration::reconcile`): a failed reading
//! keeps the uncertainty with its own current failure. Nothing physical is
//! repeated for a database retry.

use std::sync::Arc;

use crate::durable::{self, Scope};
use crate::filesystem::workspace::FsErrorKind;
use crate::generated::cleanup::{Cleaned, Cleanup, Compensation, Disposals, End, Report, Rounds};
use crate::generated::registration::{
    self, Decided, Establishment, RECOVERED_AFTER_REGISTRATION, Reattempted, Reconciling, Recovered, Round, Settled,
    Settlement,
};
use crate::jobs::{
    Authority, Completion, Continuation, Decision, Execution, Identity, Next, Reservation, Resource, Wait, WriteClass, Written,
};
use crate::persistence::PersistenceError;
use crate::persistence::category::{Completion as Completed, Eligibility, Identified, RoundRecord};
use crate::persistence::generated::Standing;
use crate::persistence::records::{ItemRecord, ItemState, OperationId, OperationRecord, Origin, Phase, Write};
use crate::persistence::registration::RegistrationRequest;
use crate::recovery::Condition;

use super::{KIND, bound_scope, inspect};

/// Recovery reopens recorded directories and stages nothing.
const WORKSPACE_BYTES: u64 = 0;

/// What examining a recovered operation's records decided (see
/// "Examination"); `owner` is the ownership token a versioned deletion's
/// marker must name before it is acted on.
enum Examined {
    /// Nothing of it is acted on.
    Withheld(String),
    /// Interrupted in `executing`: examined again, to be classified, once
    /// the marker names `owner`.
    Authorize { owner: String },
    /// Its applied capture is inspected in its slot, then its eligibility
    /// completed.
    Inspect {
        record: Box<OperationRecord>,
        item: Box<ItemRecord>,
        owner: String,
    },
    /// Its eligibility is completed with what the records establish.
    Complete { observed: Eligibility, owner: String },
    /// Its issued round is registered, or, for a historical deletion, its
    /// committed receipt is settled (no owner to verify).
    Register {
        request: RegistrationRequest,
        owner: Option<String>,
    },
    /// Handed to the shared cleanup as its records stand.
    Clean { owner: Option<String> },
}

/// The write a [`Settling`] waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Examine,
    Complete(Eligibility),
    Register,
    Reconcile,
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Step::Examine => "category_examine",
            Step::Complete(_) => "category_eligibility",
            Step::Register => "category_register",
            Step::Reconcile => "category_reconcile",
        }
    }
}

/// See the module documentation.
pub struct Settling {
    operation: OperationId,
    generation: Arc<str>,
    authority: Option<Authority>,
    scope: Arc<Scope>,
    dispositions: Disposals,
    request: Option<Reservation>,
    /// The outcome capacity, and the execution structure where it was
    /// reserved with it.
    retained: Option<Reservation>,
    /// A registration's or the examination's write being waited for.
    step: Option<Step>,
    /// Whether a first step is still to be taken.
    started: bool,
    /// The bound directory's marker was read and named the deletion's
    /// owner: read once, before the first change it authorizes.
    marked: bool,
    /// The issued round.
    round: Option<RegistrationRequest>,
    /// What the registration established so far.
    settlement: Option<Settlement>,
    /// Whether the round's registration transaction was submitted.
    attempted: bool,
    reconciling: Option<Reconciling>,
    report: Option<Report>,
    /// A failure a test makes a write end with, by its step's name.
    #[cfg(test)]
    inject: Option<Inject>,
}

/// A test's injected write failure, decided by the step's name before the
/// write's own body.
#[cfg(test)]
pub(crate) type Inject = Arc<dyn Fn(&'static str) -> Option<PersistenceError> + Send + Sync>;

impl Settling {
    #[cfg(test)]
    pub(crate) fn injecting(mut self, inject: Inject) -> Settling {
        self.inject = Some(inject);
        self
    }

    fn new(
        operation: OperationId,
        authority: Authority,
        scope: Arc<Scope>,
        dispositions: Disposals,
        (request, retained): (Reservation, Reservation),
        report: Report,
    ) -> Settling {
        Settling {
            generation: Arc::from(authority.generation()),
            operation,
            authority: Some(authority),
            scope,
            dispositions,
            request: Some(request),
            retained: Some(retained),
            step: None,
            started: false,
            marked: false,
            round: None,
            settlement: None,
            attempted: false,
            reconciling: None,
            report: Some(report),
            #[cfg(test)]
            inject: None,
        }
    }

    /// The live entry: the operation's round as its eligibility transition
    /// issued it (`round`), or, with none, what that transition established
    /// instead (`settlement`), under the job's continuing ownership.
    pub(crate) fn live(
        operation: OperationId,
        authority: Authority,
        scope: Arc<Scope>,
        dispositions: Disposals,
        reservations: (Reservation, Reservation),
        (round, settlement): (Option<RegistrationRequest>, Settlement),
        report: Report,
    ) -> Settling {
        let mut settling = Settling::new(operation, authority, scope, dispositions, reservations, report);
        settling.started = true;
        settling.round = round;
        settling.settlement = Some(settlement);
        settling
    }

    /// A recovered entry (see "Entries").
    pub(crate) fn recovered(
        operation: OperationId,
        authority: Authority,
        scope: Arc<Scope>,
        dispositions: Disposals,
        reservations: (Reservation, Reservation),
        report: Report,
    ) -> Settling {
        Settling::new(operation, authority, scope, dispositions, reservations, report)
    }

    /// The live entry's first step: registers its round, or hands the
    /// operation to its cleanup.
    pub(crate) fn begin(self: Box<Self>) -> Next {
        if self.round.is_some() {
            return self.send(Step::Register);
        }
        self.clean()
    }

    fn send(mut self: Box<Self>, step: Step) -> Next {
        let Some(reservation) = self.request.take() else {
            return self.withheld("the settlement holds no database request unit".to_owned());
        };
        self.step = Some(step);
        Next::Await(
            self,
            Wait::Write {
                class: WriteClass::Settlement,
                reservation,
            },
        )
    }

    /// Ends without acting, the records unchanged: the result is delivered
    /// as the shared cleanup's withholding is.
    fn withheld(self: Box<Self>, why: String) -> Next {
        self.unacted(End::Withheld(why.clone()), Some(Condition::Refused(why)))
    }

    /// Ends with what is established so far and nothing further authorized:
    /// the operation stays as its records hold it, protected.
    fn unresolved(self: Box<Self>, why: String) -> Next {
        self.unacted(End::Unresolved, Some(Condition::Refused(why)))
    }

    fn unacted(mut self: Box<Self>, end: End, condition: Option<Condition>) -> Next {
        let Some(report) = self.report.take() else {
            return Next::Done(Err("the category settlement's result was already delivered".to_owned()));
        };
        let settlement = self.settlement.take().unwrap_or(Settlement::NotRequired);
        let rounds = Rounds::default();
        let rounds = if self.attempted {
            Rounds {
                delivered: rounds.delivered + 1,
                committed: usize::from(matches!(settlement, Settlement::Committed { .. })),
            }
        } else {
            rounds
        };
        // The operation's ownership ends with this continuation, before its
        // result is delivered.
        drop(self.authority.take());
        // The execution structure goes with the result to its report, which
        // releases it, as the shared cleanup's does: it covers the delivering
        // step until then. The outcome capacity is not needed any more.
        let structure = self.retained.take().and_then(|mut retained| {
            let held = retained.holds(Resource::Structures);
            (!held.is_zero()).then(|| retained.split(Resource::Structures, held).ok()).flatten()
        });
        let cleaned = Cleaned {
            kind: &KIND,
            operation: self.operation.clone(),
            registration: settlement,
            outputs: None,
            end,
            issued: 0,
            replayed: 0,
            conditions: condition.into_iter().collect(),
            more: 0,
            observed: false,
            submitted: self.attempted,
            rounds,
            compensation: Compensation::NotIssued,
            phase: None,
            structure,
        };
        // Delivered in a step of its own, which has the execution the report
        // retains the result with.
        Next::Await(
            Box::new(Delivering {
                report: Some(report),
                cleaned: Some(cleaned),
            }),
            Wait::Yield,
        )
    }

    /// Hands the operation to the shared cleanup with what the registration
    /// established.
    fn clean(mut self: Box<Self>) -> Next {
        let (Some(authority), Some(request), Some(retained), Some(report)) =
            (self.authority.take(), self.request.take(), self.retained.take(), self.report.take())
        else {
            return Next::Done(Err("the category settlement holds no ownership or capacity".to_owned()));
        };
        let dispositions = Arc::clone(&self.dispositions);
        let scope = Arc::clone(&self.scope);
        let settlement = self.settlement.take().unwrap_or(Settlement::NotRequired);
        let recovered = Recovered {
            kind: &KIND,
            operation: self.operation.clone(),
            authority,
            round: self.round.take().map(|request| Round {
                request,
                reattempted: Reattempted::No,
            }),
            after_registration: RECOVERED_AFTER_REGISTRATION,
            settlement,
            establishment: Establishment::Committed,
            standings: None,
            attempted: self.attempted,
            request,
            retained,
            structure: None,
        };
        let cleanup = Cleanup::recovered(recovered, scope, WORKSPACE_BYTES, dispositions, report);
        Next::Await(Box::new(cleanup), Wait::Yield)
    }

    /// The bound directory's contained ownership marker must name `owner`
    /// (L2-D2), read through the scope's directory capability outside every
    /// transaction.
    fn marked(&mut self, owner: &str) -> Result<(), String> {
        if self.marked {
            return Ok(());
        }
        match crate::recovery::job::project_marker(self.scope.root()) {
            Ok(Ok(marker)) if marker == owner => {
                self.marked = true;
                Ok(())
            }
            Ok(Ok(_)) => Err("the project directory's ownership marker names another owner than the deletion's".to_owned()),
            Ok(Err(why)) => Err(format!("the project directory's ownership marker {why}")),
            Err(error) => Err(format!("the project directory's ownership marker cannot be read: {error}")),
        }
    }

    fn examined(mut self: Box<Self>, examined: Examined) -> Next {
        match examined {
            Examined::Withheld(why) => self.withheld(why),
            Examined::Authorize { owner } => {
                if let Err(why) = self.marked(&owner) {
                    return self.withheld(why);
                }
                self.send(Step::Examine)
            }
            Examined::Clean { owner } => {
                if let Some(Err(why)) = owner.as_deref().map(|owner| self.marked(owner)) {
                    return self.withheld(why);
                }
                self.clean()
            }
            Examined::Register { request, owner } => {
                if let Some(Err(why)) = owner.as_deref().map(|owner| self.marked(owner)) {
                    return self.withheld(why);
                }
                let mut this = self;
                this.round = Some(request);
                this.send(Step::Register)
            }
            Examined::Complete { observed, owner } => {
                if let Err(why) = self.marked(&owner) {
                    return self.withheld(why);
                }
                self.send(Step::Complete(observed))
            }
            Examined::Inspect { record, item, owner } => {
                if let Err(why) = self.marked(&owner) {
                    return self.withheld(why);
                }
                // Outside every transaction; an inspection that does not
                // answer establishes nothing (L2-D1): storage that does not
                // answer changes nothing at all, and a retained entry found
                // missing leaves the round unissued.
                let inspected = durable::reopen_operation(&self.scope, &self.generation, &record, WORKSPACE_BYTES)
                    .and_then(|dir| inspect(&dir, &item));
                drop((record, item));
                let observed = match inspected {
                    Ok(observed) => observed,
                    Err(durable::DurableError::Filesystem(error)) if error.kind == FsErrorKind::Unavailable => {
                        return self.unacted(End::Unavailable(error.to_string()), None);
                    }
                    Err(_) => Eligibility::Unobserved,
                };
                self.send(Step::Complete(observed))
            }
        }
    }

    fn written(mut self: Box<Self>, written: Written) -> Next {
        let disposition = written.disposition();
        self.request = Some(written.reservation);
        let Some(step) = self.step.take() else {
            return Next::Done(Err("a write completed that the category settlement did not wait for".to_owned()));
        };
        match step {
            Step::Examine => match written.outcome {
                crate::jobs::WriteOutcome::Committed(decision) => match decision.take::<Examined>() {
                    Some(examined) => self.examined(examined),
                    None => self.withheld("the examination decided nothing".to_owned()),
                },
                other => self.unresolved(format!("the operation's records could not be examined: {other:?}")),
            },
            Step::Complete(_) => match written.outcome {
                crate::jobs::WriteOutcome::Committed(decision) => match decision.take::<Completed>() {
                    Some(Completed::Registering(request)) => {
                        self.round = Some(request);
                        self.send(Step::Register)
                    }
                    Some(Completed::Closed) => {
                        self.settlement = Some(Settlement::Ineligible(registration::Ineligible::Closed));
                        self.clean()
                    }
                    Some(Completed::Unregistered(Phase::Cleanup)) => self.clean(),
                    Some(Completed::Unregistered(phase)) => self.unresolved(format!(
                        "its eligibility could not be established, so no round is issued and it stays {}",
                        phase.as_str()
                    )),
                    None => self.withheld("the eligibility transition decided nothing".to_owned()),
                },
                other => self.unresolved(format!("its eligibility transition was not recorded: {other:?}")),
            },
            Step::Register => {
                self.attempted = true;
                match registration::settle(written.outcome, disposition) {
                    Settled::Settled(settlement) => {
                        self.settlement = Some(settlement);
                        self.clean()
                    }
                    Settled::Uncertain(reconciling) => {
                        self.reconciling = Some(reconciling);
                        self.send(Step::Reconcile)
                    }
                }
            }
            Step::Reconcile => {
                let Some(reconciling) = self.reconciling.take() else {
                    return Next::Done(Err("no registration was being reconciled".to_owned()));
                };
                self.settlement = Some(registration::reconcile(written.outcome, disposition, reconciling));
                self.clean()
            }
        }
    }

    /// The examination (see the module documentation), in the write owner's
    /// transaction under the job's ownership.
    fn examine(&self, w: &Write<'_>) -> Result<Examined, PersistenceError> {
        let id = &self.operation;
        let withheld = |why: String| Ok(Examined::Withheld(format!("{}: {why}", id.as_str())));
        let Some(identified) = w.identified(id)? else {
            return withheld("no such operation".to_owned());
        };
        let binding = match identified {
            Identified::Category(binding) => binding,
            Identified::Malformed(why) => return withheld(why),
            Identified::Generic | Identified::Creation(_) => return withheld("not a category deletion".to_owned()),
        };
        let Some(record) = w.operation(id)? else {
            return withheld("no such operation".to_owned());
        };
        if record.origin != Origin::Native || *record.generation != *self.generation {
            return withheld("not a native operation of this database generation".to_owned());
        }
        if record.phase == Phase::Settled {
            return Ok(Examined::Clean { owner: None });
        }
        if let Err(why) = bound_scope(&self.scope, &binding) {
            return withheld(why);
        }
        let Some(original) = binding.original else {
            return self.historical(w, &record);
        };
        match w.project_ownership(binding.project_id)? {
            Some((token, true)) if token == original.owner => {}
            _ => {
                return withheld(
                    "the project's directory ownership is no longer the one the deletion was admitted under, so nothing of it is acted on"
                        .to_owned(),
                );
            }
        }
        let owner = original.owner;
        let pending = match record.phase {
            Phase::Preparing => return Ok(Examined::Clean { owner: Some(owner) }),
            // Nothing is changed before the marker names the owner.
            Phase::Executing if !self.marked => return Ok(Examined::Authorize { owner }),
            Phase::Executing => {
                // As the synchronous pass classifies an interrupted
                // operation, never issuing: the call that may have been in
                // flight becomes uncertain and stays protected.
                crate::recovery::classify_items(w, id)?;
                true
            }
            _ => w.category_eligibility_pending(id)?,
        };
        if pending || record.phase == Phase::Executing {
            // Identification read exactly one member.
            let Some(item) = w.items(id)?.into_iter().next() else {
                return withheld("its member is gone".to_owned());
            };
            let captured = item.state == ItemState::Applied && item.retained_slot.is_some();
            let absent = item.state == ItemState::NotApplied && item.pending;
            return Ok(if captured {
                Examined::Inspect {
                    record: Box::new(record),
                    item: Box::new(item),
                    owner,
                }
            } else {
                Examined::Complete {
                    observed: if absent { Eligibility::Absent } else { Eligibility::Unobserved },
                    owner,
                }
            });
        }
        if record.phase == Phase::Registering {
            return Ok(Examined::Register {
                request: self.current_round(&record),
                owner: Some(owner),
            });
        }
        Ok(Examined::Clean { owner: Some(owner) })
    }

    /// The round `record` holds under its current permit.
    fn current_round(&self, record: &OperationRecord) -> RegistrationRequest {
        RegistrationRequest {
            operation_id: self.operation.clone(),
            generation: self.generation.to_string(),
            round: record.registration_round,
            permit_token: record.permit_token.clone().unwrap_or_default(),
        }
    }

    /// A historical deletion (see "Examination"): only a committed round, or
    /// nothing left pending, is handed to its cleanup.
    fn historical(&self, w: &Write<'_>, record: &OperationRecord) -> Result<Examined, PersistenceError> {
        let id = &self.operation;
        if record.phase == Phase::Executing {
            crate::recovery::classify_items(w, id)?;
            w.advance(id, Phase::Executing, Phase::Attention)?;
        }
        let round = record.registration_round;
        let committed = round > 0 && w.standings(id)?.committed(round);
        if committed && record.phase == Phase::Registering {
            // Its receipt is settled from the records alone; nothing is
            // registered (`Write::register_category`).
            return Ok(Examined::Register {
                request: self.current_round(record),
                owner: None,
            });
        }
        let settled_free = record.phase == Phase::Cleanup
            && round == 0
            && w.items(id)?.into_iter().next().is_some_and(|item| !item.pending);
        if committed || settled_free || record.phase == Phase::Preparing {
            return Ok(Examined::Clean { owner: None });
        }
        Ok(Examined::Withheld(format!(
            "{}: a historical category deletion recorded no original storage binding, so it is neither registered nor restored; its retained directory and protection are kept",
            id.as_str()
        )))
    }
}

/// Delivers an unacted settlement's result in a step of its own, with the
/// execution its report needs.
struct Delivering {
    report: Option<Report>,
    cleaned: Option<Cleaned>,
}

impl Continuation for Delivering {
    fn kind(&self) -> &'static str {
        KIND.operation
    }

    fn identity(&self) -> Identity {
        Identity {
            phase: "category_settled",
            ..Identity::default()
        }
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, _: Completion) -> Next {
        // Taken apart in its own scope, which frees this step's box before
        // the report releases the structure that covered it.
        let (report, cleaned) = {
            let this = self;
            let Delivering { report, cleaned } = *this;
            (report, cleaned)
        };
        match (report, cleaned) {
            (Some(report), Some(cleaned)) => Next::Done(report(execution, cleaned)),
            _ => Next::Done(Err("the category settlement's result was already delivered".to_owned())),
        }
    }
}

impl Continuation for Settling {
    fn kind(&self) -> &'static str {
        KIND.operation
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(Arc::clone(&self.generation)),
            operation: Some(self.operation.as_str().into()),
            phase: self.step.map_or("category_settle", Step::name),
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, _: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started | Completion::Resumed if !self.started => {
                self.started = true;
                self.send(Step::Examine)
            }
            Completion::Started | Completion::Resumed => self.begin(),
            Completion::Written(written) => self.written(written),
            other => Next::Done(Err(format!("the category settlement resumed with {other:?}"))),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let not_pending = || PersistenceError::Conflict("the category settlement has no pending write".to_owned());
        #[cfg(test)]
        if let (Some(inject), Some(step)) = (&self.inject, self.step)
            && let Some(error) = inject(step.name())
        {
            return Err(error);
        }
        match self.step.ok_or_else(not_pending)? {
            Step::Examine => self.examine(w).map(Decision::new),
            Step::Complete(observed) => w.complete_category(&self.operation, observed).map(Decision::new),
            Step::Register => {
                let request = self.round.as_ref().ok_or_else(not_pending)?;
                Ok(Decision::new(Decided::Registered(w.register_category(request, Phase::Cleanup)?)))
            }
            Step::Reconcile => {
                let request = self.round.as_ref().ok_or_else(not_pending)?;
                let standing = match w.category_standing(request)? {
                    RoundRecord::Committed(reply) => Standing::Committed(reply),
                    RoundRecord::Registering => Standing::Registering,
                    // Closed in the refusing transaction, or never eligible:
                    // what a refusal establishes, never a commit.
                    RoundRecord::Closed => Standing::Refused(
                        "not_registered: its round was closed without a receipt; the directory is restored".to_owned(),
                    ),
                    RoundRecord::Contradicted(why) => Standing::Contradicted(why),
                };
                Ok(Decision::new(Decided::Standing(standing)))
            }
        }
    }
}
