//! Recovery of this database generation's native generated operations
//! (Archive and Watermark) by the recovery job's callers: "Check again"
//! ([`Checking`]), the retry of a refused registration round ([`Retrying`])
//! and the explicit disposal of a retained original ([`Disposing`]). Each
//! acts through the shared recovered registration and cleanup
//! (`crate::generated::registration`, `crate::generated::cleanup`): the same
//! records-only authority, exact permits, writer-owned recording, replay and
//! typed unresolved hand-back as a live operation's cleanup. The synchronous
//! recovery pass never acts on these operations
//! (`super::recover_excluding_generated`), nor does the recovery of the
//! adopted legacy ones (`super::legacy::settling`), which a check completes
//! before this part of it begins.
//!
//! **Handover.** Each caller begins as the recovery job's first step
//! (`super::job::Entering`), which validates the request, takes what it needs
//! of the records and, for Retry and Dispose, the operation's ownership, then
//! hands its job over to the continuation (`jobs`, "Handover"): the job gives
//! up its project grant and its worker, and acts only under the operations it
//! owns.
//!
//! **Retry and Dispose** run in the requesting job itself, under its
//! continuous ownership of the one operation: the retry's write requests the
//! round again only under the complete standing's authority
//! (`super::withholding`, J2), whatever a projection offered, and the round
//! is then registered and its operation cleaned up; the disposal is the
//! shared cleanup restricted to that one action (`Cleanup::targeted`).
//!
//! **Check** coordinates (REC-01, REC-03). Each unsettled generated,
//! category or asset operation of the project is read under its ownership and entered as a
//! child job of its own (`jobs::Execution::enter_child`), only with capacity
//! of the free protected share (`jobs::Class::Entry`), reserved before the
//! ownership is handed over. Every entry needs the same, whatever its
//! operation records (`registration::needs`, `RECOVERED_OUTCOMES`), so none
//! is refused for its number of items or retained captures. An operation
//! another job owns is reported in progress at once. One that does not fit
//! now is deferred holding nothing, not even
//! its ownership, while independent siblings that fit are entered; once
//! nothing else fits and no child is outstanding, the oldest deferred one is
//! waited for with the engine's capacity waiters, oldest first
//! (`Wait::Reserve`), then owned again, read again and entered with what
//! was reserved. A deferred obligation's need is tried first, so one whose
//! capacity is still in use is not read again. A need no protected share
//! could ever hold is reported with its shortfall. No count of its own
//! limits how many children a check has outstanding: what each holds of the
//! protected share does (`Class::Entry`).
//!
//! **Completion storage.** Each child delivers its result into a slot the
//! coordinator made before entering it ([`Delivery`]), so delivering
//! allocates nothing and depends on no terminal job record; a child that
//! ends without delivering (a failure, a panic, an entry whose continuation
//! could not be made, the session's end) delivers that instead. The result
//! was made with the child's continuation, under its started-continuation
//! unit, which the delivery hands on with it (`Execution::deliver_unit`):
//! the unit stays reserved in the slot until the coordinator has taken the
//! result, and is released then, so every result outstanding, or delivered
//! and not yet taken, holds a unit of the protected share, and entries are
//! bounded by what that share has free. A slot is reused once its result is
//! taken: a check keeps no more slots than it had children holding units at
//! once, and one whose slot cannot be allocated is not entered.
//!
//! **Lifetime (REC-02).** While children are outstanding the coordinator
//! waits for them (`Wait::Join`) holding no worker, database request unit or
//! project grant, and only their settlement ends that wait. The check's job
//! is not terminal before every child it entered has settled, whatever ends
//! the coordinator (its report, a failure, a panic): the engine keeps it
//! running until then (`jobs`, "Coordination lifetime"), so a client that
//! sees the job terminal knows every entered operation has settled. Its
//! client holds nothing of the project meanwhile. A stop or the session's
//! retirement enters nothing further and still joins what was entered.
//!
//! **Results (R7).** What each child established is reported on its
//! operation as the synchronous pass reports one: its phase and outcome as
//! the records hold them afterwards, its conditions, the cleanup's end
//! (unavailable storage, withheld authority, a recording handed back
//! unrecorded with the actual outcome), and its registration rounds, counted
//! with the pass's. Nothing is attempted again within one check: storage that
//! does not answer, a contradiction and an unrecorded outcome stay as the
//! records hold them, protected, for a later check, and only capacity in use
//! is waited for. [`Entries`] counts what was entered, settled, deferred and
//! lost.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use crate::durable::Scope;
use crate::filesystem::movement::DisposalMode;
use crate::generated::cleanup::{Cleaned, Cleanup, Disposals, End, Report as CleanupReport};
use crate::generated::registration::{self, Recovering, Register, Settlement};
use crate::generated::{Kind, kind_of};
use crate::jobs::{
    Authority, Class, Completion, Continuation, Decision, Disposition, Execution, Identity, Need, Next,
    OwnershipRefused, Reservation, Resource, Unrecorded, Wait, WriteClass, WriteOutcome, Written,
};
use crate::persistence::records::{OperationId, Phase, Write};
use crate::persistence::registration::Extent;
use crate::persistence::{PersistenceError, Store};

use super::decision::unsettled;
use super::job::{Composition, Outcome, Project, Registrations};
use super::legacy::settling::{Capacity, Ended, Recovered, Settling};
use super::legacy::{Access, DisposalTarget};
use super::{Condition, Report, withholding};

/// What one check entered of the generated operations (see "Check").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entries {
    /// Entered as jobs of their own.
    pub entered: usize,
    /// Of those, settled by the records once their job ended.
    pub settled: usize,
    /// Never entered: their capacity was in use when the check ended (a
    /// stop or the session's end), or could never be reserved.
    pub deferred: usize,
    /// Entered, and ended without delivering a result.
    pub lost: usize,
    /// Physical cleanup actions the delivered results issued under their
    /// permits, and recordings they found already made (replayed).
    pub issued: usize,
    pub replayed: usize,
    /// Conditions the delivered results counted beyond those they kept.
    pub omitted: usize,
}

impl Entries {
    /// Counts what `cleaned` did.
    fn count(&mut self, cleaned: &Cleaned) {
        self.issued += cleaned.issued;
        self.replayed += cleaned.replayed;
        self.omitted += cleaned.more;
    }
}

/// One entered operation's result, as its job delivered it.
enum Delivered {
    Cleaned(Cleaned),
    /// Its job ended without delivering one.
    Lost,
}

/// Where an entered operation's result is delivered, made before the
/// operation is entered, with the unit that keeps a delivered result
/// accounted until it is taken (see "Completion storage").
#[derive(Default)]
struct Slot {
    delivered: Mutex<Option<(Delivered, Option<Reservation>)>>,
}

impl Slot {
    fn put(&self, delivered: Delivered, unit: Option<Reservation>) {
        *self.delivered.lock().unwrap_or_else(PoisonError::into_inner) = Some((delivered, unit));
    }

    fn take(&self) -> Option<(Delivered, Option<Reservation>)> {
        self.delivered.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// The delivery of one entered operation's result into its slot, held by
/// the report of its cleanup: dropped undelivered, however its job ended, it
/// delivers that it ended without a result, and the job's unit is released
/// with the job.
struct Delivery {
    slot: Arc<Slot>,
    delivered: bool,
}

impl Delivery {
    fn deliver(mut self, cleaned: Cleaned, unit: Option<Reservation>) {
        self.slot.put(Delivered::Cleaned(cleaned), unit);
        self.delivered = true;
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        if !self.delivered {
            self.slot.put(Delivered::Lost, None);
        }
    }
}

/// An outstanding entered operation's slot.
struct Entered {
    slot: Arc<Slot>,
    operation: Option<OperationId>,
}

/// An obligation not entered yet, and what it needs.
struct Deferred {
    operation: OperationId,
    needs: Vec<(Resource, Need)>,
}

/// What one attempt to enter an obligation established.
enum Tried {
    Entered,
    /// Nothing further to do about it now: reported, settled or gone.
    Done,
    /// Its capacity is in use: it holds nothing and waits.
    Deferred(Vec<(Resource, Need)>),
    /// The session is retiring: nothing new enters.
    Retiring,
}

/// What the coordinator waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Awaiting {
    Join,
    /// The capacity of the oldest deferred obligation.
    Entry,
}

/// Whether `reservation` holds every need of `needs`.
fn covers(reservation: &Reservation, needs: &[(Resource, Need)]) -> bool {
    Resource::ALL.into_iter().all(|resource| {
        let wanted = needs
            .iter()
            .filter(|(needed, _)| *needed == resource)
            .fold(Need::default(), |sum, (_, need)| Need::new(sum.count + need.count, sum.bytes + need.bytes));
        let held = reservation.holds(resource);
        held.count >= wanted.count && held.bytes >= wanted.bytes
    })
}

/// The recovered registration of `operation` followed by its cleanup, made
/// as the first step of the job it is entered or handed over as.
pub(crate) fn recovering(
    kind: &'static Kind,
    operation: OperationId,
    authority: Authority,
    (request, retained): (Reservation, Reservation),
    extent: Option<Extent>,
    (scope, dispositions): (Arc<Scope>, Disposals),
    report: CleanupReport,
) -> Box<dyn Continuation> {
    let recovering = Recovering {
        kind,
        operation,
        authority,
        request,
        retained,
        extent,
        structure: None,
    };
    let successor: registration::RecoveredSuccessor = Box::new(move |recovered| {
        Box::new(Cleanup::recovered(recovered, scope, RECOVERY_WORKSPACE_BYTES, dispositions, report))
    });
    Box::new(Register::recovered(recovering, successor))
}

/// Recovery reopens recorded directories and stages nothing.
const RECOVERY_WORKSPACE_BYTES: u64 = 0;

/// What a cleanup's end and its registration add to the conditions of its
/// operation's report, and how its rounds count.
fn conditions_of(cleaned: &mut Cleaned, round: u32) -> Vec<Condition> {
    let mut conditions = std::mem::take(&mut cleaned.conditions);
    let mut add = |condition: Condition| {
        if !conditions.contains(&condition) {
            conditions.push(condition);
        }
    };
    let failure = |recording: &Unrecorded| Condition::DatabaseFailure {
        failure: recording.failure.map_or("unrecorded", |failure| failure.name()),
        recoverable: recording.failure.is_some_and(|failure| failure.recoverable()),
        detail: recording.detail.clone(),
    };
    match &cleaned.end {
        End::Settled { .. } | End::AlreadySettled(_) | End::Unresolved | End::Stopped | End::Acted => {}
        End::Unavailable(why) => add(Condition::Unavailable(why.clone())),
        // The registration's own condition (below) already explains a
        // withholding its contradiction or missing authority caused.
        End::Withheld(_) if matches!(cleaned.registration, Settlement::Contradicted(_) | Settlement::Unauthorized { .. }) => {}
        End::Withheld(why) => add(Condition::Refused(why.clone())),
        End::Unreserved(_) => add(Condition::Deferred {
            detail: cleaned.end.detail(),
            never: true,
        }),
        End::NotIssued {
            action,
            refused,
            recording,
        } => {
            add(Condition::Refused(format!("{action:?} was not issued: {}", refused.reason())));
            if let Some(recording) = recording {
                add(failure(recording));
            }
        }
        End::PlanUnrecorded(recording) => add(failure(recording)),
        End::Unrecorded { recording, .. } => add(Condition::DatabaseFailure {
            failure: recording.failure.map_or("unrecorded", |failure| failure.name()),
            recoverable: recording.failure.is_some_and(|failure| failure.recoverable()),
            detail: format!("an issued action's outcome is not recorded: {}", cleaned.end.detail()),
        }),
    }
    match &cleaned.registration {
        Settlement::Refused { .. } => add(Condition::RegistrationRefused { round }),
        Settlement::Unresolved { failure, detail } => add(Condition::RegistrationUnresolved {
            round,
            failure: failure.map_or("unresolved", |failure| failure.name()),
            recoverable: failure.is_none_or(|failure| failure.recoverable()),
            uncertain: false,
            detail: detail.clone(),
        }),
        Settlement::Uncertain { failure, detail, .. } => add(Condition::RegistrationUnresolved {
            round,
            failure: failure.map_or("uncertain", |failure| failure.name()),
            recoverable: failure.is_none_or(|failure| failure.recoverable()),
            uncertain: true,
            detail: detail.clone(),
        }),
        Settlement::Persistent { failure, detail, .. } => add(Condition::RegistrationUnresolved {
            round,
            failure: failure.map_or("persistent", |failure| failure.name()),
            recoverable: false,
            uncertain: false,
            detail: detail.clone(),
        }),
        // A conflict the round's own transaction met leaves the round
        // unresolved; one the records already held is a database fault the
        // registration could not get past. Both withhold every protection.
        Settlement::Contradicted(why) if cleaned.submitted => add(Condition::RegistrationUnresolved {
            round,
            failure: "conflict",
            recoverable: false,
            uncertain: false,
            detail: why.clone(),
        }),
        Settlement::Contradicted(why) => add(Condition::DatabaseFailure {
            failure: "conflict",
            recoverable: false,
            detail: why.clone(),
        }),
        Settlement::Unauthorized { detail, .. } => add(Condition::Refused(detail.clone())),
        Settlement::NotRequired
        | Settlement::Committed { .. }
        | Settlement::Unconfirmed
        | Settlement::Ineligible(_)
        | Settlement::Unreserved(_) => {}
    }
    conditions
}

/// The report of the operation `cleaned` is about, as its records hold it
/// once its job ended (`store`, where one could be opened).
fn report_of(store: Option<&Store>, mut cleaned: Cleaned) -> Report {
    let record = store.and_then(|store| store.operation(&cleaned.operation).ok().flatten());
    let (phase, outcome, round) = match (&record, &cleaned.end) {
        (Some(record), _) => (record.phase, record.outcome.clone(), record.registration_round),
        (None, End::Settled { outcome, .. }) => (Phase::Settled, Some((*outcome).to_owned()), 0),
        (None, _) => (Phase::Attention, None, 0),
    };
    let conditions = conditions_of(&mut cleaned, round);
    Report {
        operation_id: cleaned.operation,
        phase,
        outcome,
        conditions,
        observed: cleaned.observed,
    }
}

/// "Check again" over this generation's generated and category operations,
/// after everything the check does under its project's grant (see "Check" in
/// the module documentation).
pub struct Checking {
    composition: Arc<Composition>,
    project: Project,
    generation: Arc<str>,
    scope: Arc<Scope>,
    dispositions: Disposals,
    /// Enumerated by the first step, in creation order.
    candidates: VecDeque<OperationId>,
    deferred: VecDeque<Deferred>,
    slots: Vec<Entered>,
    reports: Vec<Report>,
    registrations: Registrations,
    unfinished: Option<String>,
    entries: Entries,
    waiting: Option<Awaiting>,
    /// A stop or the session's retirement: nothing further is entered.
    stopping: bool,
}

impl Checking {
    /// The check of `project`'s operations `candidates`, after what precedes it
    /// reported `reports`, `registrations` and `unfinished`.
    pub(super) fn new(
        composition: Arc<Composition>,
        project: Project,
        scope: Arc<Scope>,
        candidates: Vec<OperationId>,
        (reports, registrations, unfinished): (Vec<Report>, Registrations, Option<String>),
    ) -> Checking {
        let generation = Arc::from(composition.generation());
        let dispositions = composition.disposals();
        Checking {
            composition,
            project,
            generation,
            scope,
            dispositions,
            candidates: candidates.into(),
            deferred: VecDeque::new(),
            slots: Vec::new(),
            reports,
            registrations,
            unfinished,
            entries: Entries::default(),
            waiting: None,
            stopping: false,
        }
    }

    /// A slot no outstanding entry uses, made if none is free; `None` where
    /// its storage cannot be allocated.
    fn free_slot(&mut self) -> Option<usize> {
        if let Some(index) = self.slots.iter().position(|entered| entered.operation.is_none()) {
            return Some(index);
        }
        self.slots.try_reserve(1).ok()?;
        self.slots.push(Entered {
            slot: Arc::new(Slot::default()),
            operation: None,
        });
        Some(self.slots.len() - 1)
    }

    fn outstanding(&self) -> bool {
        self.slots.iter().any(|entered| entered.operation.is_some())
    }

    /// Reports every result delivered since the last look and frees its
    /// slot, releasing the unit the result was held under.
    fn collect(&mut self, store: Option<&Store>) {
        for index in 0..self.slots.len() {
            if self.slots[index].operation.is_none() {
                continue;
            }
            let Some((delivered, unit)) = self.slots[index].slot.take() else {
                continue;
            };
            let _unit = unit;
            let Some(operation) = self.slots[index].operation.take() else {
                continue;
            };
            let report = match delivered {
                Delivered::Cleaned(cleaned) => {
                    self.registrations.delivered += cleaned.rounds.delivered;
                    self.registrations.committed += cleaned.rounds.committed;
                    self.entries.count(&cleaned);
                    let report = report_of(store, cleaned);
                    if report.phase == Phase::Settled {
                        self.entries.settled += 1;
                    }
                    report
                }
                Delivered::Lost => {
                    self.entries.lost += 1;
                    let record = store.and_then(|store| store.operation(&operation).ok().flatten());
                    Report {
                        phase: record.as_ref().map_or(Phase::Attention, |record| record.phase),
                        outcome: record.and_then(|record| record.outcome),
                        operation_id: operation,
                        conditions: vec![Condition::Refused(
                            "its recovery ended without a result; its records stand as they were left".to_owned(),
                        )],
                        observed: false,
                    }
                }
            };
            self.reports.push(report);
        }
    }

    /// Reports `deferred` as never entered: its need exceeds what the
    /// protected share of `resource` could ever hold.
    fn never(&mut self, store: &Store, deferred: &Deferred, resource: Resource) {
        self.entries.deferred += 1;
        let detail = format!(
            "its recovery needs more {} capacity than the protected share holds ({:?}); it is not entered",
            resource.name(),
            deferred.needs
        );
        self.report(store, &deferred.operation, Condition::Deferred { detail, never: true });
    }

    /// The report of an operation reported without being entered.
    fn report(&mut self, store: &Store, operation: &OperationId, condition: Condition) {
        let record = store.operation(operation).ok().flatten();
        self.reports.push(Report {
            operation_id: operation.clone(),
            phase: record.as_ref().map_or(Phase::Attention, |record| record.phase),
            outcome: record.and_then(|record| record.outcome),
            conditions: vec![condition],
            observed: false,
        });
    }

    /// Tries to enter `operation` now, with `reserved` where its capacity
    /// was already reserved: owned, read under that ownership and entered
    /// with what it needs, or deferred holding nothing (see "Check").
    fn try_enter(
        &mut self,
        execution: &Execution<'_>,
        store: &Store,
        operation: &OperationId,
        reserved: Option<Reservation>,
    ) -> Tried {
        let Some(index) = self.free_slot() else {
            self.entries.deferred += 1;
            let detail = "its result's storage could not be allocated; a later check enters it".to_owned();
            self.report(store, operation, Condition::Deferred { detail, never: false });
            return Tried::Done;
        };
        let ownership = match execution.own(&self.generation, operation.as_str()) {
            Ok(ownership) => ownership,
            Err(OwnershipRefused::Held { job, .. }) => {
                match store.operation(operation) {
                    Ok(Some(record)) => self.reports.push(super::in_progress(&record, job)),
                    _ => self.report(store, operation, Condition::InProgress { job }),
                }
                return Tried::Done;
            }
            Err(OwnershipRefused::Retired) => return Tried::Retiring,
        };
        let extent = match store.extent(operation) {
            Ok(Some(extent)) => extent,
            Ok(None) => return Tried::Done,
            Err(error) => {
                drop(ownership);
                let condition = Condition::DatabaseFailure {
                    failure: error.class().name(),
                    recoverable: error.class().recoverable(),
                    detail: error.to_string(),
                };
                self.report(store, operation, condition);
                return Tried::Done;
            }
        };
        // A category deletion is settled by its own writer-owned settlement
        // (`crate::category::Settling`), which ends in the same shared
        // cleanup and delivers the same result.
        let category = extent.label == crate::category::LABEL;
        // A category creation likewise (`crate::category::creation::CreationSettling`).
        let creation = extent.label == crate::category::creation::LABEL;
        // A change of an asset's file is resolved by its own recovery, which
        // delivers the same result.
        let asset = extent.label == crate::persistence::assets::LABEL;
        // A conversion or prompt edit is taken back unless it is registered, and
        // only then cleaned up as the others are.
        let conversion = crate::persistence::conversions::rewrites(&extent.label);
        let kind = match kind_of(&extent.label)
            .or(category.then_some(&crate::category::KIND))
            .or(creation.then_some(&crate::category::creation::KIND))
            .or(asset.then_some(&crate::assets::recovery::KIND))
        {
            Some(kind) if extent.native && extent.current_generation && extent.phase != Phase::Settled.as_str() => kind,
            _ => return Tried::Done,
        };
        let needs = registration::needs();
        let reservation = match reserved {
            Some(reservation) if covers(&reservation, &needs) => reservation,
            // Never entered with less than it needs: waited for again.
            Some(_) => return Tried::Deferred(needs),
            None => match execution.reserve(Class::Entry, &needs) {
                Ok(reservation) => reservation,
                Err(exhausted) if exhausted.never => {
                    drop(ownership);
                    self.entries.deferred += 1;
                    let detail = format!(
                        "its recovery needs more {} capacity than the protected share holds ({:?}); it is not entered",
                        exhausted.resource.name(),
                        needs
                    );
                    self.report(store, operation, Condition::Deferred { detail, never: true });
                    return Tried::Done;
                }
                Err(_) => return Tried::Deferred(needs),
            },
        };
        let delivery = Delivery {
            slot: Arc::clone(&self.slots[index].slot),
            delivered: false,
        };
        let report: CleanupReport = Box::new(move |execution, cleaned| {
            delivery.deliver(cleaned, execution.deliver_unit());
            Ok(())
        });
        let (scope, dispositions) = (Arc::clone(&self.scope), Arc::clone(&self.dispositions));
        let entered_operation = operation.clone();
        let start = move |authority: Authority, mut reservation: Reservation| {
            let Ok(request) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
                unreachable!("an entry is reserved with its request unit");
            };
            if category {
                let settling: Box<dyn Continuation> = Box::new(crate::category::Settling::recovered(
                    entered_operation,
                    authority,
                    scope,
                    dispositions,
                    (request, reservation),
                    report,
                ));
                return settling;
            }
            if creation {
                let settling: Box<dyn Continuation> = Box::new(crate::category::creation::CreationSettling::recovered(
                    entered_operation,
                    authority,
                    scope,
                    (request, reservation),
                    report,
                ));
                return settling;
            }
            if asset {
                let settling: Box<dyn Continuation> = Box::new(crate::assets::recovery::Settling::recovered(
                    entered_operation,
                    authority,
                    scope,
                    (request, reservation),
                    report,
                ));
                return settling;
            }
            if conversion {
                let settling: Box<dyn Continuation> = Box::new(crate::convert::recovery::Settling::recovered(
                    kind,
                    entered_operation,
                    authority,
                    (scope, dispositions),
                    (request, reservation),
                    extent,
                    report,
                ));
                return settling;
            }
            recovering(
                kind,
                entered_operation,
                authority,
                (request, reservation),
                Some(extent),
                (scope, dispositions),
                report,
            )
        };
        match execution.enter_child(ownership.into_authority(), reservation, start) {
            Ok(_) => {
                self.slots[index].operation = Some(operation.clone());
                self.entries.entered += 1;
                Tried::Entered
            }
            Err(refused) => {
                // Its report was dropped undelivered: nothing was entered.
                drop(refused);
                drop(self.slots[index].slot.take());
                Tried::Retiring
            }
        }
    }

    /// Enters what fits now, the older deferred obligations first, then the
    /// remaining candidates. A deferred obligation is tried with its known
    /// need reserved first: one that still does not fit is left as it is,
    /// unread.
    fn enter_fitting(&mut self, execution: &Execution<'_>, store: &Store) {
        let mut waiting = VecDeque::with_capacity(self.deferred.len());
        while let Some(deferred) = self.deferred.pop_front() {
            if self.stopping {
                waiting.push_back(deferred);
                continue;
            }
            let reservation = match execution.reserve(Class::Entry, &deferred.needs) {
                Ok(reservation) => reservation,
                Err(exhausted) if exhausted.never => {
                    self.never(store, &deferred, exhausted.resource);
                    continue;
                }
                Err(_) => {
                    waiting.push_back(deferred);
                    continue;
                }
            };
            match self.try_enter(execution, store, &deferred.operation, Some(reservation)) {
                Tried::Entered | Tried::Done => {}
                Tried::Deferred(needs) => waiting.push_back(Deferred {
                    operation: deferred.operation,
                    needs,
                }),
                Tried::Retiring => {
                    self.stopping = true;
                    waiting.push_back(deferred);
                }
            }
        }
        self.deferred = waiting;
        while !self.stopping {
            let Some(operation) = self.candidates.pop_front() else {
                break;
            };
            match self.try_enter(execution, store, &operation, None) {
                Tried::Entered | Tried::Done => {}
                Tried::Deferred(needs) => self.deferred.push_back(Deferred { operation, needs }),
                Tried::Retiring => {
                    self.stopping = true;
                    self.candidates.push_front(operation);
                }
            }
        }
    }

    /// Reports what was delivered, enters what fits, then waits for its
    /// children, for the oldest deferred obligation's capacity, or ends.
    fn advance(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        if execution.stop_requested() {
            self.stopping = true;
        }
        let store = match self.composition.store() {
            Ok(store) => Some(store),
            Err(error) => {
                // Nothing further is entered without its records; what was
                // entered still delivers.
                self.unfinished.get_or_insert(error);
                self.stopping = true;
                None
            }
        };
        self.collect(store.as_ref());
        if let Some(store) = store.as_ref()
            && !self.stopping
        {
            self.enter_fitting(execution, store);
        }
        if let Some(store) = store {
            let _ = store.close();
        }
        if self.outstanding() {
            self.waiting = Some(Awaiting::Join);
            return Next::Await(self, Wait::Join);
        }
        if !self.stopping
            && let Some(front) = self.deferred.front()
        {
            let needs = front.needs.clone();
            self.waiting = Some(Awaiting::Entry);
            return Next::Await(self, Wait::Reserve { class: Class::Entry, needs });
        }
        self.finish(execution)
    }

    /// The oldest deferred obligation's capacity was reserved: it is owned,
    /// read again and entered with it, or deferred again.
    fn reserved(mut self: Box<Self>, execution: &Execution<'_>, reservation: Reservation) -> Next {
        let Some(front) = self.deferred.pop_front() else {
            drop(reservation);
            return self.advance(execution);
        };
        match self.composition.store() {
            Ok(store) => {
                match self.try_enter(execution, &store, &front.operation, Some(reservation)) {
                    Tried::Entered | Tried::Done => {}
                    Tried::Deferred(needs) => self.deferred.push_front(Deferred {
                        operation: front.operation,
                        needs,
                    }),
                    Tried::Retiring => {
                        self.stopping = true;
                        self.deferred.push_front(front);
                    }
                }
                let _ = store.close();
            }
            Err(error) => {
                self.unfinished.get_or_insert(error);
                self.stopping = true;
                self.deferred.push_front(front);
            }
        }
        self.advance(execution)
    }

    /// Retains the check's outcome and ends the job: every obligation left
    /// deferred is reported so.
    fn finish(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let deferred = std::mem::take(&mut self.deferred);
        if !deferred.is_empty() {
            match self.composition.store() {
                Ok(store) => {
                    for deferred in deferred {
                        self.entries.deferred += 1;
                        let detail = format!(
                            "its recovery's capacity ({:?}) was in use when the check ended; a later check enters it",
                            deferred.needs
                        );
                        self.report(&store, &deferred.operation, Condition::Deferred { detail, never: false });
                    }
                    let _ = store.close();
                }
                Err(_) => self.entries.deferred += deferred.len(),
            }
        }
        let failure = self.unfinished.clone();
        execution.retain(Arc::new(Outcome::Checked {
            project: self.project.id,
            reports: std::mem::take(&mut self.reports),
            native: !self.project.archived,
            registrations: self.registrations,
            unfinished: self.unfinished.take(),
            entries: self.entries,
        }));
        Next::Done(failure.map_or(Ok(()), Err))
    }
}

impl Continuation for Checking {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        Identity {
            phase: "check",
            ..Identity::default()
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match (self.waiting.take(), completion) {
            (None, Completion::Resumed) | (Some(Awaiting::Join), Completion::Joined) => {
                self.advance(execution)
            }
            (Some(Awaiting::Entry), Completion::Reserved(reservation)) => self.reserved(execution, reservation),
            (Some(Awaiting::Entry), Completion::Unreservable(exhausted)) => {
                if let Some(front) = self.deferred.pop_front() {
                    match self.composition.store() {
                        Ok(store) => {
                            self.never(&store, &front, exhausted.resource);
                            let _ = store.close();
                        }
                        Err(_) => self.entries.deferred += 1,
                    }
                }
                self.advance(execution)
            }
            (Some(Awaiting::Entry), Completion::Stopped | Completion::Retired) => {
                self.stopping = true;
                self.advance(execution)
            }
            (waiting, completion) => {
                self.unfinished
                    .get_or_insert(format!("the check waited for {waiting:?} and resumed with {completion:?}"));
                self.stopping = true;
                if self.outstanding() {
                    self.waiting = Some(Awaiting::Join);
                    return Next::Await(self, Wait::Join);
                }
                self.finish(execution)
            }
        }
    }
}

/// The part of "Check again" that recovers the project's adopted legacy
/// operations, one after another, in the check's own job
/// (`super::legacy::settling`), and then goes on as [`Checking`].
///
/// It keeps the project grant the check was selected with, although it holds
/// no worker while it waits: a restoration recreates an entry of the project,
/// and its claim is excluded by any other job of the project that holds the
/// grant, one still waiting at its gate for its client included. Kept, the
/// grant is what separates the adopted recovery from those jobs, since its
/// client takes no coordination of its own. Records-only
/// decisions, which take no grant, and other projects go on beside it.
///
/// The session's automatic recovery (`super::automatic`) enters it without any
/// grant, only while no job holds the project's. A job of the project granted
/// since excludes the claim of a restoration, which then waits for it holding
/// only its own operation.
pub(super) struct Adopting {
    composition: Arc<Composition>,
    project: Project,
    scope: Arc<Scope>,
    adopted: VecDeque<OperationId>,
    /// This generation's generated and category operations.
    others: Vec<OperationId>,
    capacity: Option<Capacity>,
    reports: Vec<Report>,
    registrations: Registrations,
    unfinished: Option<String>,
}

impl Adopting {
    pub(super) fn new(
        composition: Arc<Composition>,
        project: Project,
        scope: Arc<Scope>,
        (adopted, others): (Vec<OperationId>, Vec<OperationId>),
        (reports, registrations): (Vec<Report>, Registrations),
    ) -> Adopting {
        Adopting {
            composition,
            project,
            scope,
            adopted: adopted.into(),
            others,
            capacity: None,
            reports,
            registrations,
            unfinished: None,
        }
    }

    /// Recovers the next adopted operation this job can own, or goes on.
    fn advance(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        while !execution.stop_requested()
            && let Some(operation) = self.adopted.pop_front()
        {
            let owned = match execution.own(&self.composition.generation(), operation.as_str()) {
                Ok(owned) => owned,
                Err(OwnershipRefused::Held { job, .. }) => {
                    self.report(operation, vec![Condition::InProgress { job }], false);
                    continue;
                }
                Err(OwnershipRefused::Retired) => break,
            };
            let Some(capacity) = self.capacity.take() else {
                return Next::Done(Err("the check holds no capacity to recover with".to_owned()));
            };
            let (scope, access) = (Arc::clone(&self.scope), self.project.access());
            let recovered = move |_: &Execution<'_>, recovered: Recovered| self.recovered(recovered);
            let settling = Settling::new(owned.into_authority(), scope, access, None, capacity, Box::new(recovered));
            return Next::Await(Box::new(settling.under_grant()), Wait::Yield);
        }
        let Adopting {
            composition,
            project,
            scope,
            others,
            reports,
            registrations,
            unfinished,
            ..
        } = *self;
        let checking = Checking::new(composition, project, scope, others, (reports, registrations, unfinished));
        Next::Await(Box::new(checking), Wait::Yield)
    }

    fn recovered(mut self: Box<Self>, recovered: Recovered) -> Next {
        let Recovered {
            operation,
            ended,
            conditions,
            observed,
            capacity,
        } = recovered;
        // What could not be recorded fails the check; the operations after it
        // are independent of it and are still recovered.
        if ended == Ended::Unrecorded {
            self.unfinished
                .get_or_insert(format!("the recovery of {} was not recorded whole", operation.as_str()));
        }
        self.capacity = capacity;
        self.report(operation, conditions, observed);
        Next::Await(self, Wait::Yield)
    }

    /// Reports `operation` as its records hold it now.
    fn report(&mut self, operation: OperationId, conditions: Vec<Condition>, observed: bool) {
        let record = self.composition.reader().ok().and_then(|store| {
            let record = store.operation(&operation).ok().flatten();
            let _ = store.close();
            record
        });
        self.reports.push(Report {
            operation_id: operation,
            phase: record.as_ref().map_or(Phase::Attention, |record| record.phase),
            outcome: record.and_then(|record| record.outcome),
            conditions,
            observed,
        });
    }
}

impl Continuation for Adopting {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        Identity {
            phase: "check_adopted",
            ..Identity::default()
        }
    }

    fn keeps_grant(&self) -> bool {
        true
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Resumed if self.capacity.is_some() || self.adopted.is_empty() => self.advance(execution),
            // One recovery at a time, so one capacity for all of them.
            Completion::Resumed if !execution.stop_requested() => {
                let needs = one_action_needs();
                Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs })
            }
            Completion::Reserved(reservation) => match Capacity::of(reservation) {
                Some(capacity) => {
                    self.capacity = Some(capacity);
                    self.advance(execution)
                }
                None => Next::Done(Err("the check's reservation holds no request unit".to_owned())),
            },
            Completion::Resumed | Completion::Stopped | Completion::Retired => {
                self.adopted.clear();
                self.advance(execution)
            }
            other => {
                self.unfinished
                    .get_or_insert(format!("the adopted operations' recovery resumed with {other:?}"));
                self.adopted.clear();
                self.advance(execution)
            }
        }
    }
}

/// What a retry's write decided.
enum Retried {
    /// The round was requested again (or found so after this write's own
    /// earlier attempt committed): the operation's extent now.
    Requested(Option<Extent>),
    /// Withheld or refused by the records: nothing changed.
    Refused(String),
}

/// The retry of a refused registration round of one generated operation the
/// job owns (see "Retry and Dispose").
pub struct Retrying {
    composition: Arc<Composition>,
    project: i64,
    kind: &'static Kind,
    operation: OperationId,
    ids: (Arc<str>, Arc<str>),
    authority: Option<Authority>,
    scope: Arc<Scope>,
    /// What the records held when the job sized it under its ownership.
    sized: Extent,
    retained: Option<Reservation>,
    writing: bool,
}

impl Retrying {
    pub(super) fn new(
        composition: Arc<Composition>,
        project: i64,
        kind: &'static Kind,
        authority: Authority,
        scope: Arc<Scope>,
        sized: Extent,
    ) -> Retrying {
        let operation = OperationId::parse(authority.operation()).unwrap_or_else(|| unreachable!("owned by its id"));
        Retrying {
            ids: (Arc::from(authority.generation()), Arc::from(authority.operation())),
            composition,
            project,
            kind,
            operation,
            authority: Some(authority),
            scope,
            sized,
            retained: None,
            writing: false,
        }
    }

    /// Retains `outcome` and ends the job: failed for a refusal, as every
    /// recovery job's refusal fails it.
    fn end(execution: &Execution<'_>, outcome: Outcome) -> Next {
        let failure = match &outcome {
            Outcome::Refused(why) => Some(format!("refused: {why}")),
            Outcome::Unsettled { disposition, .. } => Some(format!("the retry was not recorded ({disposition})")),
            _ => None,
        };
        execution.retain(Arc::new(outcome));
        Next::Done(failure.map_or(Ok(()), Err))
    }

    /// The registration and cleanup of the round requested again, in this
    /// job, whose report retains the check of this one operation.
    fn register(mut self: Box<Self>, request: Reservation, extent: Option<Extent>) -> Next {
        let (Some(authority), Some(retained)) = (self.authority.take(), self.retained.take()) else {
            return Next::Done(Err("the retry holds no ownership or capacity".to_owned()));
        };
        let (composition, project) = (Arc::clone(&self.composition), self.project);
        let report: CleanupReport = Box::new(move |execution, cleaned| {
            let store = composition.store().ok();
            let registrations = Registrations {
                delivered: cleaned.rounds.delivered,
                committed: cleaned.rounds.committed,
            };
            let settled = matches!(cleaned.end, End::Settled { .. } | End::AlreadySettled(_));
            let mut entries = Entries {
                settled: usize::from(settled),
                ..Entries::default()
            };
            entries.count(&cleaned);
            let report = report_of(store.as_ref(), cleaned);
            if let Some(store) = store {
                let _ = store.close();
            }
            execution.retain(Arc::new(Outcome::Checked {
                project,
                reports: vec![report],
                native: true,
                registrations,
                unfinished: None,
                entries,
            }));
            Ok(())
        });
        let dispositions = self.composition.disposals();
        let registration = recovering(
            self.kind,
            self.operation.clone(),
            authority,
            (request, retained),
            extent,
            (Arc::clone(&self.scope), dispositions),
            report,
        );
        Next::Await(registration, Wait::Yield)
    }
}

impl Continuation for Retrying {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(Arc::clone(&self.ids.0)),
            operation: Some(Arc::clone(&self.ids.1)),
            phase: "retry_registration",
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Resumed if !self.writing => {
                // The registration and cleanup it hands over to settle the
                // operation as an entry's do: with the same outcomes,
                // whatever it retains, and the same execution structure
                // (D2-RES03).
                let mut needs = crate::durable::resumable::needs(registration::RECOVERED_OUTCOMES);
                needs.push((Resource::Structures, Need::new(0, registration::RECOVERED_STRUCTURE_BYTES)));
                Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs })
            }
            Completion::Reserved(mut reservation) => {
                let Ok(request) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
                    return Next::Done(Err("the retry's reservation holds no request unit".to_owned()));
                };
                self.retained = Some(reservation);
                self.writing = true;
                Next::Await(
                    self,
                    Wait::Write {
                        class: WriteClass::Ordinary,
                        reservation: request,
                    },
                )
            }
            Completion::Stopped | Completion::Retired => {
                execution.retain(Arc::new(unsettled(Disposition::NotApplied(None))));
                Next::Done(Ok(()))
            }
            Completion::Unreservable(_) => Retrying::end(execution, unsettled(Disposition::NotApplied(None))),
            Completion::Written(written) => {
                let disposition = written.disposition();
                let Written {
                    outcome, reservation, ..
                } = written;
                match outcome {
                    WriteOutcome::Committed(decision) => match decision.take::<Retried>() {
                        Some(Retried::Requested(extent)) => self.register(reservation, extent),
                        Some(Retried::Refused(why)) => Retrying::end(execution, Outcome::Refused(why)),
                        None => Next::Done(Err("the retry decided nothing".to_owned())),
                    },
                    _ => Retrying::end(execution, unsettled(disposition)),
                }
            }
            other => Next::Done(Err(format!("the retry resumed with {other:?}"))),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let id = &self.operation;
        let refused = |why: String| Ok(Decision::new(Retried::Refused(why)));
        // The complete standing's authority, whatever a projection offered
        // (J2): contradicted evidence requests nothing.
        if let Some(why) = withholding(&w.standings(id)?) {
            return refused(format!("{}: {why}", id.as_str()));
        }
        // Under the job's continuous ownership only this write moves the
        // round from `attention` back to `registering`: found so, an
        // earlier attempt of it committed.
        if let Some(record) = w.operation(id)?
            && record.phase == Phase::Registering
            && self.sized.phase == Phase::Attention.as_str()
            && record.registration_round == self.sized.round
        {
            return Ok(Decision::new(Retried::Requested(w.extent(id)?)));
        }
        match w.retry_registration(id) {
            Ok(_) => Ok(Decision::new(Retried::Requested(w.extent(id)?))),
            // Refused before anything was changed.
            Err(PersistenceError::Conflict(why)) => refused(why),
            Err(error) => Err(error),
        }
    }
}

/// Starts the session's write owner for `database`, unless it started
/// already: a production session always has one, which the generated
/// recovery records through.
#[cfg(test)]
pub(crate) fn writing(engine: &crate::jobs::Engine, database: &std::path::Path) {
    match engine.start_writer(database, crate::persistence::tests::GENERATION) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => panic!("the write owner did not start: {error}"),
    }
}

/// A retry or disposal request about a category deletion that is refused
/// before anything is acted on (malformed or unbound category evidence, or
/// a category round, which is never requested again): its job is handed
/// over all the same, so a recognized category operation never reaches the
/// synchronous mutation path, and ends refused.
pub struct Refusing {
    why: String,
}

impl Refusing {
    pub(super) fn new(why: String) -> Refusing {
        Refusing { why }
    }
}

impl Continuation for Refusing {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        Identity {
            phase: "refuse",
            ..Identity::default()
        }
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, _: Completion) -> Next {
        let failure = format!("refused: {}", self.why);
        execution.retain(Arc::new(Outcome::Refused(self.why)));
        Next::Done(Err(failure))
    }
}

/// The capacity of a cleanup that acts on one item at a time in its own job,
/// reserved before it begins: its request unit, the one outcome it can have
/// unrecorded and the cleanup's own storage (D2-RES03).
fn one_action_needs() -> Vec<(Resource, Need)> {
    let mut needs = crate::durable::resumable::needs(1);
    needs.push((Resource::Structures, Need::new(0, crate::generated::cleanup::SUCCESSOR_BYTES)));
    needs
}

/// The outcome of a disposal whose capacity wait ended with `completion`
/// instead of a reservation: nothing was attempted.
fn undisposed(execution: &Execution<'_>, completion: Completion) -> Next {
    let ended = match completion {
        Completion::Stopped | Completion::Retired => Ok(()),
        Completion::Unreservable(_) => Err("the disposal's capacity could never be reserved".to_owned()),
        other => return Next::Done(Err(format!("the disposal resumed with {other:?}"))),
    };
    execution.retain(Arc::new(unsettled(Disposition::NotApplied(None))));
    Next::Done(ended)
}

/// The explicit disposal of one staged copy of an adopted legacy operation
/// the job owns: its recovery restricted to that copy
/// (`super::legacy::settling`).
struct DisposingCopy {
    authority: Authority,
    scope: Arc<Scope>,
    access: Access,
    target: DisposalTarget,
}

pub(super) fn disposing_copy(
    authority: Authority,
    scope: Arc<Scope>,
    access: Access,
    target: DisposalTarget,
) -> Box<dyn Continuation> {
    Box::new(DisposingCopy {
        authority,
        scope,
        access,
        target,
    })
}

impl Continuation for DisposingCopy {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        Identity {
            phase: "dispose",
            ..Identity::default()
        }
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        let reservation = match completion {
            Completion::Resumed => {
                let needs = one_action_needs();
                return Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs });
            }
            Completion::Reserved(reservation) => reservation,
            other => return undisposed(execution, other),
        };
        let Some(capacity) = Capacity::of(reservation) else {
            return Next::Done(Err("the disposal's reservation holds no request unit".to_owned()));
        };
        let DisposingCopy {
            authority,
            scope,
            access,
            target,
        } = *self;
        let report = Box::new(|execution: &Execution<'_>, recovered: Recovered| {
            let conditions = recovered.conditions;
            let (failure, outcome) = match recovered.ended {
                Ended::Refused(why) => (Some(format!("refused: {why}")), Outcome::Refused(why)),
                Ended::Unrecorded => (
                    Some(format!("the disposal of {} was not recorded whole", recovered.operation.as_str())),
                    Outcome::Disposal { conditions },
                ),
                _ => (None, Outcome::Disposal { conditions }),
            };
            execution.retain(Arc::new(outcome));
            Next::Done(failure.map_or(Ok(()), Err))
        });
        let settling = Settling::new(authority, scope, access, Some(target), capacity, report);
        Next::Await(Box::new(settling), Wait::Yield)
    }
}

/// The explicit disposal of one retained original of a generated operation
/// or a category deletion the job owns (see "Retry and Dispose").
pub struct Disposing {
    composition: Arc<Composition>,
    kind: &'static Kind,
    operation: OperationId,
    authority: Option<Authority>,
    scope: Arc<Scope>,
    target: (u32, DisposalMode),
}

impl Disposing {
    pub(super) fn new(
        composition: Arc<Composition>,
        kind: &'static Kind,
        authority: Authority,
        scope: Arc<Scope>,
        target: (u32, DisposalMode),
    ) -> Disposing {
        let operation = OperationId::parse(authority.operation()).unwrap_or_else(|| unreachable!("owned by its id"));
        Disposing {
            composition,
            kind,
            operation,
            authority: Some(authority),
            scope,
            target,
        }
    }
}

impl Continuation for Disposing {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        Identity {
            phase: "dispose",
            ..Identity::default()
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Resumed => Next::Await(
                self,
                Wait::Reserve {
                    class: Class::Ordinary,
                    needs: one_action_needs(),
                },
            ),
            Completion::Reserved(mut reservation) => {
                let (Ok(request), Some(authority)) =
                    (reservation.split(Resource::DatabaseRequests, Need::count(1)), self.authority.take())
                else {
                    return Next::Done(Err("the disposal holds no ownership or request unit".to_owned()));
                };
                let report: CleanupReport = Box::new(move |execution, mut cleaned| {
                    let (failure, outcome) = match &cleaned.end {
                        End::Withheld(why) => (Some(format!("refused: {why}")), Outcome::Refused(why.clone())),
                        End::AlreadySettled(_) => {
                            let why = format!("{}: the operation is already settled", cleaned.operation.as_str());
                            (Some(format!("refused: {why}")), Outcome::Refused(why))
                        }
                        _ => {
                            let conditions = conditions_of(&mut cleaned, 0);
                            (None, Outcome::Disposal { conditions })
                        }
                    };
                    execution.retain(Arc::new(outcome));
                    failure.map_or(Ok(()), Err)
                });
                let dispositions = self.composition.disposals();
                let cleanup = Cleanup::targeted(
                    self.kind,
                    self.operation.clone(),
                    authority,
                    Arc::clone(&self.scope),
                    RECOVERY_WORKSPACE_BYTES,
                    self.target,
                    (request, reservation),
                    dispositions,
                    report,
                );
                Next::Await(Box::new(cleanup), Wait::Yield)
            }
            other => undisposed(execution, other),
        }
    }
}
