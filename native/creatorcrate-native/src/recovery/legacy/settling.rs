//! The physical recovery of one adopted legacy operation, or the explicit
//! disposal of one of its copies: what [`Reconciling`] decides from the
//! records and observes on storage, carried out by the continuation
//! [`Settling`] through the session's write owner.
//!
//! **Steps.** The planning write reads the operation, records an interrupted
//! restoration's unknown outcome and names the next staged copy, or
//! concludes. A step on a worker then looks at that copy. What it finds is
//! recorded as it is (a copy that is missing or not the recorded one), or
//! first admits a mutation: the write that records a restoration as possibly
//! issued, admitted against every other operation's pending effects, or that
//! withdraws the length of a stage about to be removed. Only then is the
//! mutation issued, under the job's permit for exactly it, and what it
//! established recorded, before the next copy is planned. So every
//! interruption finds records that say what may have happened, one outcome
//! at most is ever issued and unrecorded, and no worker is held while a write
//! waits for the database.
//!
//! **Authority.** The job acts under its uninterrupted ownership of the one
//! operation. A check recovers its operations under its project's grant
//! ([`Settling::under_grant`]), which keeps every other job of the project
//! that may touch its paths out; a restoration, which recreates an entry of
//! the project, then still waits for the live write claim of that path
//! (`jobs::Wait::Claim`), which a reader bound to the project's storage by
//! another grant excludes. An explicit disposal needs neither: it touches only
//! the recorded copy in the operation's private staging directory, whose
//! identity is checked again at the removal.
//!
//! **Recording.** Every write is an exact transition from the facts the
//! records held (`Write::transition_item`), so an attempt after a lost
//! confirmation finds its own result, and any third state is a contradiction
//! that is never overwritten. The outcomes a mutation can have are made
//! before its permit. One that cannot be recorded ends the job reporting what
//! the mutation established; the records keep the restoration possibly
//! issued and its target protected, or the stage withdrawn, for a later pass.

use std::sync::Arc;

use crate::durable::{RECORDED_ITEM_BYTES, Scope, restoration_conflict};
use crate::filesystem::movement::move_entry_checked;
use crate::filesystem::read::EntryKind;
use crate::filesystem::removal::{self, Outcome as Removed};
use crate::filesystem::workspace::{ContainedRoot, Flow, FsError, FsErrorKind};
use crate::generated::cleanup::{
    ADMITTED_ITEM_BYTES, DIAGNOSTIC_BYTES, Facts, RESTORING_BYTES, Restoring, SUCCESSOR_BYTES, Storage, allocated,
    uncertain, with_facts,
};
use crate::jobs::{
    Authority, CleanupAction, Completion, Continuation, Decision, Execution, Footprint, Identity, IssueAction,
    IssueRefused, IssueScope, Need, Next, Reservation, Resource, Unrecorded, Wait, WriteClass, WriteOutcome, Written,
};
use crate::persistence::PersistenceError;
use crate::persistence::legacy::METADATA_BYTES;
use crate::persistence::records::{
    At, ItemOutcome, ItemRecord, ItemState, Kept, OperationId, OperationRecord, Origin, Phase, Transition, Write,
};
use crate::recovery::{Attempt, decided, not_answering};

use super::{
    Access, Class, Condition, DisposalTarget, DurableError, Granted, Presence, RESOLVED, RESOLVED_WITH_RESIDUE,
    Recorded, awaits_reconciliation, critical, disposal, evidence, facts, group_of, needs_acceptance, recognized,
    reconcilable, recorded_authority, request_for, same_file, spent, stage_cleared, staging_root, targets, unresolved,
    verify,
};

/// The conditions one mutation can add once it is issued.
const ISSUED_CONDITIONS: usize = 1;

// What the continuation holds beside the conditions and the records a
// planning write reads whole (RS-01) fits the execution structure every such
// recovery and explicit disposal reserves for its cleanup.
const _: () = assert!(
    allocated(std::mem::size_of::<Settling>())
        + 2 * (ADMITTED_ITEM_BYTES + allocated(METADATA_BYTES))
        + 4 * RECORDED_ITEM_BYTES
        + 2 * allocated(DIAGNOSTIC_BYTES)
        + RESTORING_BYTES
        <= SUCCESSOR_BYTES
);

/// What the first plan established for the whole recovery.
#[derive(Clone)]
struct Began {
    /// The operation the record's group names, as the catalogue reads it.
    operation: Option<String>,
    private_dir: String,
    /// Whether no public path awaited reconciliation: until they are
    /// reconciled nothing private is disposed of.
    reconciled: bool,
}

/// The recovery of one adopted operation, or, with a target, the disposal of
/// one copy: every decision and observation, but none of the waits.
pub(super) struct Reconciling {
    id: OperationId,
    access: Access,
    target: Option<DisposalTarget>,
    began: Option<Began>,
    /// The first ordinal not looked at yet: every copy is looked at once.
    from: u32,
    /// A stop was decided: nothing further is issued.
    pub(super) stopped: bool,
    /// Storage did not answer: nothing further is concluded from it.
    unavailable: bool,
    /// The staging directory is not the operation's to act in.
    withheld: bool,
    /// Whether storage answered an observation of the staging directory.
    pub(super) observed: bool,
    pub(super) conditions: Vec<Condition>,
}

/// How a recovery ended.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::recovery) enum Ended {
    Settled,
    /// Nothing further is authorized now ([`Recovered::conditions`]).
    Unresolved,
    /// A disposal's one action is over, as its conditions and the records
    /// say.
    Acted,
    /// The records refuse the disposal; nothing was changed.
    Refused(String),
    /// A write did not commit; the conditions say which.
    Unrecorded,
}

pub(super) enum Planned {
    /// The next staged copy to look at.
    Examine(Box<ItemRecord>),
    /// A record of another database generation, which is only observed.
    Observe,
    Ended(Ended),
}

/// A planning write's result, taken over only once it committed.
pub(super) struct Plan {
    planned: Planned,
    began: Option<Began>,
    conditions: Vec<Condition>,
}

impl From<Planned> for Plan {
    fn from(planned: Planned) -> Plan {
        Plan {
            planned,
            began: None,
            conditions: Vec::new(),
        }
    }
}

/// What looking at a staged copy calls for.
pub(super) enum Examined {
    Nothing,
    /// A fact to record; nothing is issued.
    Record(Recording),
    Admit(Admission),
}

/// A recorded change of one item, from exactly `before` to exactly `after`.
pub(super) struct Recording {
    ordinal: u32,
    before: ItemOutcome,
    after: ItemOutcome,
    /// The mutation whose outcome `after` is, once it was issued.
    issued: Option<CleanupAction>,
}

impl Recording {
    pub(super) fn write(&self, w: &Write<'_>, id: &OperationId) -> Result<Transition, PersistenceError> {
        w.transition_item(id, self.ordinal, &self.before, &self.after)
    }
}

/// One mutation of a verified copy, to be admitted, then issued.
pub(super) struct Admission {
    item: ItemRecord,
    action: CleanupAction,
    recorded: Recorded,
    /// The facts recorded before it is issued.
    admitted: ItemOutcome,
    /// What it establishes when it succeeds, and when it is not issued.
    done: ItemOutcome,
    undone: ItemOutcome,
}

impl Admission {
    /// The admitting write: the conflict that refuses a restoration, which
    /// then changes nothing.
    pub(super) fn admit(&self, w: &Write<'_>, scope: &Scope) -> Result<Option<String>, PersistenceError> {
        let (id, ordinal) = (&self.item.operation_id, self.item.ordinal);
        if self.action == CleanupAction::Restore {
            // Found admitted, an earlier attempt of this write committed:
            // nothing is issued before its confirmation, so it is not decided
            // again against what was admitted since.
            let held = w.items_in(id, ordinal, ordinal + 1)?;
            if held.first().is_some_and(|item| facts(item) == self.admitted) {
                return Ok(None);
            }
            if let Some(conflict) = restoration_conflict(w, scope, id, &self.item.path)? {
                return Ok(Some(conflict.to_string()));
            }
        }
        w.transition_item(id, ordinal, &facts(&self.item), &self.admitted)?;
        Ok(None)
    }

    /// Its recording as not issued.
    pub(super) fn withdrawn(self) -> Recording {
        Recording {
            ordinal: self.item.ordinal,
            before: self.admitted,
            after: self.undone,
            issued: None,
        }
    }

    fn scope(&self, ids: &(Arc<str>, Arc<str>)) -> IssueScope {
        IssueScope {
            generation: ids.0.to_string(),
            operation: ids.1.to_string(),
            first: self.item.ordinal as usize,
            count: 1,
            action: IssueAction::Cleanup {
                action: self.action,
                target: self.item.path.clone(),
                evidence: format!(
                    "staged copy {} of {} bytes",
                    self.item.stage_name.as_deref().unwrap_or_default(),
                    self.recorded.size
                ),
            },
        }
    }
}

/// The storage a mutation's outcome is written into, made before it is
/// issued, and the directory it acts in.
pub(super) struct Ready {
    storage: Storage,
    staging: ContainedRoot,
}

/// How a look at the staging directory ended.
enum Staging {
    Present(ContainedRoot),
    /// Absent beneath a project root that answers.
    Absent,
    /// Unobservable or refused: nothing private is concluded or touched.
    Withheld,
}

fn staged(item: &ItemRecord) -> bool {
    item.stage_name.is_some() && item.state == ItemState::NotApplied
}

impl Reconciling {
    pub(super) fn new(id: OperationId, access: Access, target: Option<DisposalTarget>) -> Reconciling {
        Reconciling {
            id,
            access,
            target,
            began: None,
            from: 0,
            stopped: false,
            unavailable: false,
            withheld: false,
            observed: false,
            conditions: Vec::new(),
        }
    }

    fn condition(&mut self, condition: Condition) {
        if !self.conditions.contains(&condition) {
            self.conditions.push(condition);
        }
    }

    fn not_answering(&mut self, why: String) {
        self.unavailable = true;
        self.condition(Condition::Unavailable(why));
    }

    /// The planning write: the next copy to look at, or how the recovery
    /// ends, everything decided from the records `w` reads.
    pub(super) fn plan(&self, w: &Write<'_>, granted: Granted<'_>) -> Result<Plan, PersistenceError> {
        let ended = |ended| Ok(Plan::from(Planned::Ended(ended)));
        if let Some(target) = &self.target {
            if self.began.is_some() {
                return ended(Ended::Acted);
            }
            return match decided(self.directed(w, granted, target))? {
                Ok(plan) => Ok(plan),
                Err(DurableError::Refused(why)) => ended(Ended::Refused(why)),
                Err(error) => ended(Ended::Refused(error.to_string())),
            };
        }
        let record = w
            .operation(&self.id)?
            .filter(|record| record.origin == Origin::Legacy && granted.owns(record));
        let Some(record) = record else {
            return ended(Ended::Refused(format!(
                "{}: not an adopted legacy operation of the granted project root",
                self.id.as_str()
            )));
        };
        if record.phase == Phase::Settled {
            return ended(Ended::Settled);
        }
        match &self.began {
            None => self.begin(w, &record),
            Some(began) => self.go_on(w, &record, began),
        }
    }

    fn begin(&self, w: &Write<'_>, record: &OperationRecord) -> Result<Plan, PersistenceError> {
        let (operation, checkpointed) = group_of(record);
        let mut began = Began {
            operation,
            private_dir: record.private_dir.clone(),
            reconciled: false,
        };
        if record.generation != w.generation() {
            // An older snapshot's records are only observed.
            return Ok(Plan {
                began: Some(began),
                ..Plan::from(Planned::Observe)
            });
        }
        let unresolved = |conditions| {
            Ok(Plan {
                conditions,
                ..Plan::from(Planned::Ended(Ended::Unresolved))
            })
        };
        if record.phase != Phase::Attention {
            return unresolved(vec![Condition::Refused(format!(
                "a legacy record in phase {} is not reconciled here",
                record.phase.as_str()
            ))]);
        }
        let mut items = w.items(&self.id)?;
        if needs_acceptance(record, &items) {
            // Whatever entries it records, none validates an affected path.
            let mut conditions = vec![Condition::AcceptanceRequired];
            conditions.extend(items.into_iter().map(|item| Condition::Unauthorized {
                ordinal: item.ordinal,
                path: item.path,
            }));
            if self.access.archived {
                conditions.push(Condition::Archived);
            }
            return unresolved(conditions);
        }
        if items.is_empty() && !checkpointed {
            w.settle(&self.id, Phase::Attention, RESOLVED)?;
            return Ok(Plan::from(Planned::Ended(Ended::Settled)));
        }
        // A restoration recorded as possibly issued whose outcome was never
        // recorded is never replayed: its outcome is unknown.
        for item in items.iter_mut().filter(|item| item.state == ItemState::Planned) {
            w.check_interrupted()?;
            let detail = "interrupted: the restoration may have been issued, with unknown outcome";
            let unknown = facts(item).uncertain(detail.to_owned());
            w.record_item(&self.id, item.ordinal, &unknown)?;
            with_facts(item, &unknown);
        }
        // The public paths of an unreconciled checkpoint are protected:
        // nothing private is disposed of until they are reconciled.
        began.reconciled = !items
            .iter()
            .any(|item| awaits_reconciliation(item, &evidence(began.operation.as_deref(), item)));
        let mut plan = match items.iter().position(staged) {
            Some(next) => Plan::from(Planned::Examine(Box::new(items.swap_remove(next)))),
            None => self.conclude(w, record, &began, &items)?,
        };
        plan.began = Some(began);
        Ok(plan)
    }

    fn go_on(&self, w: &Write<'_>, record: &OperationRecord, began: &Began) -> Result<Plan, PersistenceError> {
        let mut at = At::From(self.from);
        while !(self.stopped || self.unavailable || self.withheld)
            && let Some(item) = w.planning_item(&self.id, at, Kept::Whole, "", usize::MAX)?
        {
            w.check_interrupted()?;
            if staged(&item)
                && let Some(whole) = w.items_in(&self.id, item.ordinal, item.ordinal + 1)?.pop()
            {
                return Ok(Plan::from(Planned::Examine(Box::new(whole))));
            }
            at = At::After(item.ordinal);
        }
        self.conclude(w, record, began, &w.items(&self.id)?)
    }

    /// Reports what stays unresolved and settles the operation once nothing
    /// does.
    fn conclude(
        &self,
        w: &Write<'_>,
        record: &OperationRecord,
        began: &Began,
        items: &[ItemRecord],
    ) -> Result<Plan, PersistenceError> {
        let mut conditions = Vec::new();
        let (mut open, mut residue, mut due) = (false, false, false);
        for item in items {
            let evidence = evidence(began.operation.as_deref(), item);
            due |= awaits_reconciliation(item, &evidence);
            let (ordinal, path) = (item.ordinal, item.path.clone());
            match &evidence {
                None => conditions.push(Condition::Unauthorized { ordinal, path }),
                Some((Class::Public { .. }, _)) => {}
                Some(_) if matches!(item.state, ItemState::Planned | ItemState::Uncertain) => {
                    conditions.push(Condition::Uncertain { ordinal, path });
                }
                Some(_) => {}
            }
            if spent(item, &evidence) {
                residue = true;
                let stage = item.stage_name.as_deref().unwrap_or_default();
                conditions.push(Condition::Residue(format!("{stage}: not removed")));
            }
            open |= unresolved(item, &evidence);
        }
        if due {
            if self.access.archived {
                conditions.push(Condition::Archived);
            } else if !self.unavailable && !self.stopped {
                conditions.push(Condition::ReconciliationDue(request_for(record, items, &[])));
            }
        }
        let ended = if open || self.unavailable || self.stopped {
            Ended::Unresolved
        } else {
            let outcome = if residue { RESOLVED_WITH_RESIDUE } else { RESOLVED };
            w.settle(&self.id, Phase::Attention, outcome)?;
            Ended::Settled
        };
        Ok(Plan {
            conditions,
            ..Plan::from(Planned::Ended(ended))
        })
    }

    /// The plan of an explicit disposal: the records must still name the
    /// confirmed copy and [`targets`] still list it.
    fn directed(&self, w: &Write<'_>, granted: Granted<'_>, target: &DisposalTarget) -> Result<Plan, DurableError> {
        let id = &self.id;
        let refused = |why: &str| DurableError::Refused(format!("{} item {}: {why}", id.as_str(), target.ordinal));
        let record = reconcilable(w, granted, id, false)?;
        if self.access.archived {
            return Err(refused("mutations are withheld while the project is archived"));
        }
        if !targets(w, id, self.access)?.dispose.contains(&target.ordinal) {
            return Err(refused("the records do not authorize its disposal now"));
        }
        let item = w
            .items_in(id, target.ordinal, target.ordinal.saturating_add(1))?
            .pop()
            .ok_or_else(|| refused("no such item"))?;
        if item.path != target.path || item.stage_name.as_deref() != Some(target.stage.as_str()) {
            return Err(refused("the confirmation names another copy than the records"));
        }
        let (operation, _) = group_of(&record);
        Ok(Plan {
            began: Some(Began {
                operation,
                private_dir: record.private_dir,
                reconciled: true,
            }),
            ..Plan::from(Planned::Examine(Box::new(item)))
        })
    }

    /// Takes over what a committed planning write decided.
    pub(super) fn planned(&mut self, plan: Plan) -> Planned {
        if plan.began.is_some() {
            self.began = plan.began;
        }
        for condition in plan.conditions {
            self.condition(condition);
        }
        plan.planned
    }

    /// Observes the staging directory of a record of another generation.
    pub(super) fn observe(&mut self, scope: &Scope) {
        let private_dir = self.began.as_ref().map_or("", |began| began.private_dir.as_str());
        let presence = match scope.root().open_directory_nofollow(private_dir) {
            Ok(_) => Presence::Present,
            Err(error) if error.kind == FsErrorKind::Missing => Presence::Absent,
            Err(error) => Presence::Unobservable(error.to_string()),
        };
        self.observed |= presence == Presence::Present || presence == Presence::Absent;
        self.condition(Condition::OtherGeneration(presence));
    }

    fn staging(&mut self, scope: &Scope) -> Staging {
        let Some(began) = self.began.clone() else {
            return Staging::Withheld;
        };
        if began.operation.as_deref().and_then(staging_root) != Some(began.private_dir.as_str()) {
            self.withheld = true;
            self.condition(Condition::Refused(format!(
                "{} is not the staging directory of the record's operation",
                began.private_dir
            )));
            return Staging::Withheld;
        }
        match scope.root().open_directory_nofollow(&began.private_dir) {
            Ok(staging) => {
                self.observed = true;
                Staging::Present(staging)
            }
            Err(error) if error.kind == FsErrorKind::Missing => {
                self.observed = true;
                Staging::Absent
            }
            Err(error) if not_answering(error.kind) => {
                self.not_answering(error.to_string());
                Staging::Withheld
            }
            // A link or other entry in its place is not the staging namespace.
            Err(error) => {
                self.withheld = true;
                self.condition(Condition::Refused(error.to_string()));
                Staging::Withheld
            }
        }
    }

    /// Looks at one staged copy still recorded `not_applied`, once.
    pub(super) fn examine(&mut self, scope: &Scope, item: ItemRecord) -> Examined {
        self.from = item.ordinal.saturating_add(1);
        let staging = match self.staging(scope) {
            Staging::Present(staging) => staging,
            Staging::Absent => return self.missing(&item),
            Staging::Withheld => return Examined::Nothing,
        };
        let Some(began) = self.began.clone() else {
            return Examined::Nothing;
        };
        let operation = began.operation.as_deref().unwrap_or_default();
        let stage = item.stage_name.clone().unwrap_or_default();
        let evidence = evidence(Some(operation), &item);
        let critical = critical(&evidence);
        let opened = match staging.open_regular_file_nofollow(&stage) {
            Err(error) if error.kind == FsErrorKind::Missing => return self.missing(&item),
            Err(error) if not_answering(error.kind) => {
                self.not_answering(error.to_string());
                return Examined::Nothing;
            }
            Err(error) => Err(error.to_string()),
            Ok(file) => Ok(file),
        };
        let (ordinal, path) = (item.ordinal, item.path.clone());
        if item.stage_length.is_none() {
            // Never removed by recovery: dispensable data is residue, data
            // that may be unique stays unresolved.
            if critical {
                self.condition(Condition::Unauthorized { ordinal, path });
            }
            return Examined::Nothing;
        }
        let Some((class, meta)) = evidence else {
            return self.unverified(&item, critical, "its historical evidence is not recognized");
        };
        let verified = recorded_authority(&meta, &item)
            .and_then(|recorded| verify(recorded, opened?).map(|()| recorded));
        let recorded = match verified {
            Ok(recorded) => recorded,
            Err(why) => return self.unverified(&item, critical, &why),
        };
        let directed = self.target.is_some();
        if directed || (meta.lifecycle == "dispensable" && disposal(operation, &meta.reason)) {
            if !began.reconciled {
                return Examined::Nothing;
            }
            if self.access.archived {
                self.condition(Condition::Archived);
                return Examined::Nothing;
            }
            let detail = if directed { "disposed of on explicit direction" } else { "removed" };
            return Examined::Admit(removing(item, recorded, detail));
        }
        let restorable = matches!(class, Class::Original(_))
            && meta.lifecycle == "recovery-critical"
            && recognized(operation, &meta.reason);
        if !restorable || self.access.archived {
            if restorable {
                self.condition(Condition::Archived);
            }
            self.condition(Condition::KeptStage { ordinal, path });
            return Examined::Nothing;
        }
        // A restored target awaits the scanner's reconciliation, whatever
        // this attempt then establishes.
        if let Some(began) = self.began.as_mut() {
            began.reconciled = false;
        }
        Examined::Admit(restoring(item, recorded))
    }

    /// A staged copy confirmed absent on storage that answers. Dispensable
    /// data's cleanup obligation is settled, while a public path of a
    /// checkpoint it protects stays protected until it is reconciled; missing
    /// data that may be unique becomes uncertain, keeping its recorded
    /// location and protecting its live target, because where it is now is
    /// not established.
    fn missing(&mut self, item: &ItemRecord) -> Examined {
        let operation = self.began.as_ref().and_then(|began| began.operation.as_deref());
        if !critical(&evidence(operation, item)) {
            return found(item, stage_cleared(item, "copy confirmed absent"));
        }
        self.condition(Condition::PrivateDataMissing);
        let stage = item.stage_name.as_deref().unwrap_or_default();
        let detail = format!("the copy {stage} is missing; where its data is now is not established");
        found(item, facts(item).uncertain(detail))
    }

    /// A present copy that no verified historical authority covers is
    /// preserved and never mutated. Dispensable data's length is withdrawn,
    /// so recovery never removes it and it stays only as reported residue;
    /// data that may be unique stays unresolved.
    fn unverified(&mut self, item: &ItemRecord, critical: bool, why: &str) -> Examined {
        if critical {
            self.condition(Condition::Unauthorized {
                ordinal: item.ordinal,
                path: item.path.clone(),
            });
            return Examined::Nothing;
        }
        let mut withdrawn = facts(item);
        withdrawn.stage_length = None;
        withdrawn.detail = Some(format!("not verified as the recorded copy, so never removed: {why}"));
        found(item, withdrawn)
    }

    /// A restoration another operation's pending effect refused at its
    /// admission: everything is kept, and a later pass tries again.
    pub(super) fn conflicting(&mut self, admission: &Admission, conflict: String) {
        self.condition(Condition::RestorationRefused {
            ordinal: admission.item.ordinal,
            path: admission.item.path.clone(),
            error: FsError::new(FsErrorKind::NotAdmitted, conflict).to_string(),
        });
    }

    /// Makes ready what an admitted mutation needs once it is issued, or
    /// `None` where it cannot be issued now.
    pub(super) fn ready(&mut self, scope: &Scope, admission: &Admission) -> Option<Ready> {
        let storage = Storage::reserve(&admission.item.path);
        if storage.is_none() || self.conditions.try_reserve(ISSUED_CONDITIONS).is_err() {
            self.stopped = true;
            return None;
        }
        match self.staging(scope) {
            Staging::Present(staging) => storage.map(|storage| Ready { storage, staging }),
            Staging::Absent | Staging::Withheld => None,
        }
    }

    /// Issues the admitted mutation, at most once, and returns what it
    /// established, to be recorded.
    pub(super) fn perform(
        &mut self,
        scope: &Scope,
        admission: Admission,
        ready: Ready,
        decide: impl FnMut() -> Flow,
    ) -> Recording {
        let Ready { mut storage, staging } = ready;
        let Admission {
            item,
            action,
            recorded,
            admitted,
            done,
            undone,
        } = admission;
        let stage = item.stage_name.as_deref().unwrap_or_default();
        let check = same_file(recorded, stage);
        let after = if action == CleanupAction::Restore {
            let moved = move_entry_checked(
                &staging,
                stage,
                scope.root(),
                &item.path,
                EntryKind::File,
                check,
                decide,
            );
            self.restored(&item, Attempt::from(moved), (done, undone), &mut storage)
        } else {
            let removal = removal::remove_file_checked(&staging, stage, check, decide);
            self.removed(&item, removal.outcome, (&admitted, done, undone), &mut storage)
        };
        Recording {
            ordinal: item.ordinal,
            before: admitted,
            after,
            issued: Some(action),
        }
    }

    /// What a restoration attempt established: its result, on a stop or a
    /// definite refusal the prior obligation, and otherwise an uncertain
    /// outcome that keeps the copy's recorded location and its target
    /// protected. Neither an absent original nor an occupied destination
    /// shows that a restoration took place.
    fn restored(
        &mut self,
        item: &ItemRecord,
        attempt: Attempt,
        (done, undone): (ItemOutcome, ItemOutcome),
        storage: &mut Storage,
    ) -> ItemOutcome {
        match attempt {
            Attempt::Restored => return done,
            Attempt::Stopped => self.stopped = true,
            Attempt::Refused(error) if error.kind == FsErrorKind::Unavailable => {
                let why = storage.text(format_args!("{error}"));
                self.not_answering(why);
            }
            Attempt::Refused(error) => {
                let (path, error) = (storage.path(&item.path), storage.text(format_args!("{error}")));
                self.condition(Condition::RestorationRefused {
                    ordinal: item.ordinal,
                    path,
                    error,
                });
            }
            Attempt::Absent(error) => {
                let detail = format_args!("the original is not in its recorded slot: {error}");
                return storage.made(Facts::of(&undone), Some(detail), uncertain);
            }
            Attempt::Uncertain(error) => {
                return storage.made(Facts::of(&undone), Some(format_args!("{error}")), uncertain);
            }
        }
        undone
    }

    /// What the one removal of a staged copy established. Its length was
    /// withdrawn before it was issued, so an unknown outcome is never issued
    /// again; a stop or a refusal restores it, and the removal stays due.
    fn removed(
        &mut self,
        item: &ItemRecord,
        outcome: Removed,
        (admitted, done, undone): (&ItemOutcome, ItemOutcome, ItemOutcome),
        storage: &mut Storage,
    ) -> ItemOutcome {
        match outcome {
            Removed::Complete | Removed::Absent(_) => done,
            Removed::Stopped => {
                self.stopped = true;
                undone
            }
            Removed::Failed(error) if error.kind == FsErrorKind::Uncertain => {
                let detail =
                    format_args!("the stage's removal had an unknown outcome and is not issued again: {error}");
                storage.made(Facts::of(admitted), Some(detail), |_| {})
            }
            Removed::Failed(error) if error.kind == FsErrorKind::Unavailable => {
                let why = storage.text(format_args!("{error}"));
                self.not_answering(why);
                undone
            }
            // Nothing was removed: the stage stays recorded, kept and due.
            Removed::Failed(error) => {
                let refused = storage.text(format_args!("{error}"));
                self.condition(Condition::Refused(refused));
                let detail = format_args!("the stage's removal was refused: {error}");
                storage.made(Facts::of_item(item), Some(detail), |outcome| outcome.pending = false)
            }
        }
    }
}

fn found(item: &ItemRecord, after: ItemOutcome) -> Examined {
    Examined::Record(Recording {
        ordinal: item.ordinal,
        before: facts(item),
        after,
        issued: None,
    })
}

/// The one removal of a verified staged copy, its length withdrawn before it
/// is issued.
fn removing(item: ItemRecord, recorded: Recorded, detail: &str) -> Admission {
    let mut admitted = facts(&item).released();
    admitted.stage_length = None;
    admitted.detail = Some("the stage's removal was issued and is not issued again".to_owned());
    Admission {
        action: CleanupAction::Dispose,
        recorded,
        admitted,
        done: stage_cleared(&item, detail),
        undone: facts(&item).released(),
        item,
    }
}

/// The restoration of a recovery-critical original to its live target, never
/// replacing anything there, recorded as possibly issued, protecting its
/// target, before it is attempted.
fn restoring(item: ItemRecord, recorded: Recorded) -> Admission {
    let mut admitted = facts(&item);
    admitted.state = ItemState::Planned;
    admitted.pending = true;
    admitted.detail = Some("its restoration to its live target may have been issued".to_owned());
    let mut done = facts(&item);
    done.state = ItemState::Applied;
    (done.stage_name, done.stage_length) = (None, None);
    done.pending = true;
    done.detail = Some("restored to its live target".to_owned());
    Admission {
        action: CleanupAction::Restore,
        recorded,
        admitted,
        done,
        undone: facts(&item),
        item,
    }
}

/// What the recovery of one adopted operation established, as its job ended.
pub(in crate::recovery) struct Recovered {
    pub operation: OperationId,
    pub ended: Ended,
    pub conditions: Vec<Condition>,
    pub observed: bool,
    /// Handed back for the job's next recovery; `None` where the write owner
    /// did not return the request unit.
    pub capacity: Option<Capacity>,
}

/// Receives the result, the operation no longer owned, and says how the job
/// goes on.
pub(in crate::recovery) type Report = Box<dyn FnOnce(&Execution<'_>, Recovered) -> Next + Send>;

/// The capacity one recovery at a time holds: a database request unit, and
/// beside it the one outcome it can have unrecorded and its execution
/// structure.
pub(in crate::recovery) struct Capacity {
    request: Reservation,
    held: Reservation,
}

impl Capacity {
    /// `reservation`, if it holds a request unit.
    pub(in crate::recovery) fn of(mut reservation: Reservation) -> Option<Capacity> {
        let request = reservation.split(Resource::DatabaseRequests, Need::count(1)).ok()?;
        Some(Capacity {
            request,
            held: reservation,
        })
    }
}

/// The write, or the claim, the continuation waits for.
enum Waiting {
    Nothing,
    Plan,
    Admit(Admission),
    Claim(Admission),
    Record(Recording),
}

/// The continuation that recovers one adopted operation the job owns (see the
/// module documentation).
pub(in crate::recovery) struct Settling {
    recovery: Reconciling,
    scope: Arc<Scope>,
    ids: (Arc<str>, Arc<str>),
    authority: Authority,
    /// The database request unit, except while a write holds it.
    request: Option<Reservation>,
    held: Reservation,
    /// Whether it acts under the project grant of the check it is part of.
    granted: bool,
    waiting: Waiting,
    report: Report,
}

impl Settling {
    /// The recovery of the operation `authority` owns, or, with `target`, the
    /// disposal of that one copy.
    pub(in crate::recovery) fn new(
        authority: Authority,
        scope: Arc<Scope>,
        access: Access,
        target: Option<DisposalTarget>,
        Capacity { request, held }: Capacity,
        report: Report,
    ) -> Settling {
        let id = OperationId::parse(authority.operation()).unwrap_or_else(|| unreachable!("owned by its id"));
        Settling {
            recovery: Reconciling::new(id, access, target),
            scope,
            ids: (Arc::from(authority.generation()), Arc::from(authority.operation())),
            authority,
            request: Some(request),
            held,
            granted: false,
            waiting: Waiting::Nothing,
            report,
        }
    }

    /// The recovery as part of a check, whose project grant it keeps.
    pub(in crate::recovery) fn under_grant(self) -> Settling {
        Settling { granted: true, ..self }
    }

    fn send(mut self: Box<Self>, execution: &Execution<'_>, waiting: Waiting) -> Next {
        let Some(reservation) = self.request.take() else {
            self.recovery
                .condition(Condition::Refused("its recovery holds no database request unit".to_owned()));
            return self.end(execution, Ended::Unresolved);
        };
        self.waiting = waiting;
        Next::Await(
            self,
            Wait::Write {
                class: WriteClass::Settlement,
                reservation,
            },
        )
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let disposition = written.disposition();
        let Written {
            outcome,
            reservation,
            uncertain,
            ..
        } = written;
        self.request = Some(reservation);
        let waiting = std::mem::replace(&mut self.waiting, Waiting::Nothing);
        let decision = match outcome {
            WriteOutcome::Committed(decision) => decision,
            outcome => {
                let unrecorded = Unrecorded::new(outcome, disposition, uncertain);
                return self.unrecorded(execution, waiting, unrecorded);
            }
        };
        match waiting {
            Waiting::Plan => match decision.take::<Plan>() {
                Some(plan) => self.planned(execution, plan),
                None => self.unrecorded(execution, Waiting::Plan, None),
            },
            Waiting::Admit(admission) => match decision.take::<Option<String>>() {
                Some(None) => self.admitted(execution, admission),
                Some(Some(conflict)) => {
                    self.recovery.conflicting(&admission, conflict);
                    self.send(execution, Waiting::Plan)
                }
                None => self.unrecorded(execution, Waiting::Admit(admission), None),
            },
            Waiting::Record(_) => self.send(execution, Waiting::Plan),
            Waiting::Nothing | Waiting::Claim(_) => self.unrecorded(execution, Waiting::Nothing, None),
        }
    }

    fn planned(mut self: Box<Self>, execution: &Execution<'_>, plan: Plan) -> Next {
        let item = match self.recovery.planned(plan) {
            Planned::Examine(item) => item,
            Planned::Observe => {
                self.recovery.observe(&self.scope);
                return self.end(execution, Ended::Unresolved);
            }
            Planned::Ended(ended) => return self.end(execution, ended),
        };
        if execution.stop_requested() {
            self.recovery.stopped = true;
            return self.send(execution, Waiting::Plan);
        }
        match self.recovery.examine(&self.scope, *item) {
            Examined::Nothing => self.send(execution, Waiting::Plan),
            Examined::Record(recording) => self.send(execution, Waiting::Record(recording)),
            Examined::Admit(admission) => self.send(execution, Waiting::Admit(admission)),
        }
    }

    /// An admitted removal is issued at once; a restoration once it holds the
    /// live claim of its target.
    fn admitted(mut self: Box<Self>, execution: &Execution<'_>, admission: Admission) -> Next {
        if admission.action != CleanupAction::Restore {
            return self.act(execution, admission);
        }
        let claim: Arc<dyn Footprint> = Arc::new(Restoring::of(&self.scope, admission.item.path.clone()));
        self.waiting = Waiting::Claim(admission);
        Next::Await(
            self,
            Wait::Claim {
                index: 0,
                footprint: Some(claim),
            },
        )
    }

    fn act(mut self: Box<Self>, execution: &Execution<'_>, admission: Admission) -> Next {
        let Some(ready) = self.recovery.ready(&self.scope, &admission) else {
            execution.release_recovered();
            return self.send(execution, Waiting::Record(admission.withdrawn()));
        };
        let wanted = admission.scope(&self.ids);
        let permit = execution.issue(wanted.clone()).and_then(|issue| {
            if issue.authorizes(&self.authority, &wanted) {
                Ok(issue)
            } else {
                Err(IssueRefused::NotOwned)
            }
        });
        let issue = match permit {
            Ok(issue) => issue,
            Err(refused) => return self.not_issued(execution, admission, refused),
        };
        let scope = Arc::clone(&self.scope);
        let recording = self.recovery.perform(&scope, admission, ready, || {
            if execution.stop_requested() {
                Flow::Stop
            } else {
                Flow::Continue
            }
        });
        drop(issue);
        // The call returned: the recorded protection covers its target until
        // its outcome is recorded.
        execution.release_recovered();
        self.send(execution, Waiting::Record(recording))
    }

    fn not_issued(mut self: Box<Self>, execution: &Execution<'_>, admission: Admission, refused: IssueRefused) -> Next {
        execution.release_recovered();
        self.recovery.stopped = true;
        self.recovery.condition(Condition::Refused(format!(
            "{:?} was not issued: {}",
            admission.action,
            refused.reason()
        )));
        self.send(execution, Waiting::Record(admission.withdrawn()))
    }

    /// A write that did not commit ends the recovery: the records keep what they
    /// held, and an issued mutation's own outcome is reported.
    fn unrecorded(mut self: Box<Self>, execution: &Execution<'_>, waiting: Waiting, unrecorded: Option<Unrecorded>) -> Next {
        let mut detail = unrecorded
            .as_ref()
            .map_or_else(|| "the write decided nothing".to_owned(), |unrecorded| unrecorded.detail.clone());
        if let Waiting::Record(Recording {
            ordinal,
            after,
            issued: Some(action),
            ..
        }) = &waiting
        {
            detail = format!(
                "an issued action's outcome is not recorded: {action:?} of item {ordinal} established {} ({}); {detail}",
                after.state.as_str(),
                after.detail.as_deref().unwrap_or_default()
            );
        }
        let failure = unrecorded.and_then(|unrecorded| unrecorded.failure);
        self.recovery.condition(Condition::DatabaseFailure {
            failure: failure.map_or("unrecorded", |failure| failure.name()),
            recoverable: failure.is_some_and(|failure| failure.recoverable()),
            detail,
        });
        self.end(execution, Ended::Unrecorded)
    }

    fn end(self: Box<Self>, execution: &Execution<'_>, ended: Ended) -> Next {
        let Settling {
            recovery,
            authority,
            request,
            held,
            report,
            ..
        } = *self;
        drop(authority);
        let recovered = Recovered {
            operation: recovery.id,
            ended,
            conditions: recovery.conditions,
            observed: recovery.observed,
            capacity: request.map(|request| Capacity { request, held }),
        };
        report(execution, recovered)
    }
}

impl Continuation for Settling {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        let (phase, item) = match &self.waiting {
            Waiting::Nothing | Waiting::Plan => ("legacy_plan", None),
            Waiting::Admit(admission) | Waiting::Claim(admission) => ("legacy_admit", Some(admission.item.ordinal)),
            Waiting::Record(recording) => ("legacy_record", Some(recording.ordinal)),
        };
        Identity {
            generation: Some(Arc::clone(&self.ids.0)),
            operation: Some(Arc::clone(&self.ids.1)),
            phase,
            item: item.map(u64::from),
        }
    }

    fn keeps_grant(&self) -> bool {
        self.granted
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match (std::mem::replace(&mut self.waiting, Waiting::Nothing), completion) {
            (Waiting::Nothing, Completion::Started | Completion::Resumed) => self.send(execution, Waiting::Plan),
            (Waiting::Claim(admission), Completion::Claimed) => self.act(execution, admission),
            (Waiting::Claim(admission), completion) => {
                let refused = match completion {
                    Completion::Retired => IssueRefused::Retiring,
                    _ => IssueRefused::NotOwned,
                };
                self.not_issued(execution, admission, refused)
            }
            (waiting, Completion::Written(written)) => {
                self.waiting = waiting;
                self.written(execution, written)
            }
            (waiting, _) => self.unrecorded(execution, waiting, None),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        Ok(match &self.waiting {
            Waiting::Admit(admission) => Decision::new(admission.admit(w, &self.scope)?),
            Waiting::Record(recording) => Decision::new(recording.write(w, &self.recovery.id)?),
            Waiting::Nothing | Waiting::Plan | Waiting::Claim(_) => {
                Decision::new(self.recovery.plan(w, Granted::from(&*self.scope))?)
            }
        })
    }

    fn records_outcome(&self) -> bool {
        matches!(&self.waiting, Waiting::Record(recording) if recording.issued.is_some())
    }
}

/// Carries `recovery` out through `store` alone, without an engine, for the
/// records' tests: the same decisions, observations and recordings, with no
/// permit, claim or write owner.
#[cfg(test)]
pub(super) fn alone(
    store: &mut crate::persistence::Store,
    scope: &Scope,
    recovery: &mut Reconciling,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<Ended, PersistenceError> {
    loop {
        let plan = store.write(|w| recovery.plan(w, scope.into()))?;
        let item = match recovery.planned(plan) {
            Planned::Examine(item) => item,
            Planned::Observe => {
                recovery.observe(scope);
                return Ok(Ended::Unresolved);
            }
            Planned::Ended(ended) => return Ok(ended),
        };
        let recording = match recovery.examine(scope, *item) {
            Examined::Nothing => continue,
            Examined::Record(recording) => recording,
            Examined::Admit(admission) => {
                if let Some(conflict) = store.write(|w| admission.admit(w, scope))? {
                    recovery.conflicting(&admission, conflict);
                    continue;
                }
                match recovery.ready(scope, &admission) {
                    Some(ready) => recovery.perform(scope, admission, ready, &mut *decide),
                    None => admission.withdrawn(),
                }
            }
        };
        let id = recovery.id.clone();
        store.write(|w| recording.write(w, &id))?;
    }
}
