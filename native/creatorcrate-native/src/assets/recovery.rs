//! What an interruption left of a change of an asset's file.
//!
//! The record says what was about to be done, by which facts the file is
//! recognized, and everything its registration depends on. Where the file is
//! says whether it was done:
//!
//! - It has its new name. The change is registered as its job would have, or,
//!   where what it was decided from holds no more, the file goes back.
//! - It has its old name, or both of them: nothing was done, or not all of it,
//!   and the file has its old name alone afterwards.
//! - It has neither. Nothing can be put back, and a scan tells what is there.
//!
//! Each ends the operation and with it the protection of both names. Storage
//! that does not tell ends nothing: the names stay protected, and the operation
//! is looked at again.
//!
//! What is left of work on several files is [`batch`]'s.
//!
//! **Who does it.** The check of a project's operations
//! (`crate::recovery::generated`), which the session enters by itself
//! (`crate::recovery::automatic`) or a client asks for. It enters each operation
//! as a job of its own, which owns it, so a live one is never touched. Both
//! names are claimed as the change claimed them.

pub(crate) mod batch;

use std::sync::Arc;

use super::storage::{self, Moved, Returned};
use super::{Both, detail};
use crate::durable::Scope;
use crate::generated::Kind;
use crate::generated::cleanup::{Cleaned, Compensation, End, Report, Rounds};
use crate::generated::registration::Settlement;
use crate::jobs::{
    Authority, Completion, Continuation, Decision, Execution, Identity, IssueAction, IssueScope, Next, Reservation, Resource, Wait, WriteClass,
    WriteOutcome, Written,
};
use crate::persistence::PersistenceError;
use crate::persistence::assets::{Ending, Facts, Interrupted, LABEL, Moving};
use crate::persistence::creation::Decided;
use crate::persistence::projects::{COMPENSATED, COMPLETED, KEPT};
use crate::persistence::records::{OperationId, Phase, Write};
use crate::recovery::Condition;

pub(crate) const KIND: Kind = Kind {
    label: LABEL,
    operation: super::KIND,
    output: "file",
    outputs: "files",
    single_round: true,
};

/// The write a [`Settling`] waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Examine,
    Register,
    End(Ending),
}

/// The recovery of one change, as a job.
pub(crate) struct Settling {
    operation: OperationId,
    generation: Arc<str>,
    authority: Option<Authority>,
    scope: Arc<Scope>,
    request: Option<Reservation>,
    retained: Option<Reservation>,
    step: Option<Step>,
    /// The one change, with its file as it was seen last.
    changes: Vec<(Moving, Facts)>,
    report: Option<Report>,
}

/// Why `outcome`, a write that did not commit, leaves its operation unresolved.
fn not_recorded(outcome: WriteOutcome) -> Condition {
    let (recoverable, why) = match outcome {
        WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => (fault.class.recoverable(), fault.detail),
        // Nothing was attempted, so nothing tells that it cannot be recorded.
        other => (true, format!("{other:?}")),
    };
    Condition::DatabaseFailure { failure: "unrecorded", recoverable, detail: detail(&why) }
}

impl Settling {
    pub(crate) fn recovered(
        operation: OperationId,
        authority: Authority,
        scope: Arc<Scope>,
        (request, retained): (Reservation, Reservation),
        report: Report,
    ) -> Settling {
        Settling {
            generation: Arc::from(authority.generation()),
            operation,
            authority: Some(authority),
            scope,
            request: Some(request),
            retained: Some(retained),
            step: None,
            changes: Vec::new(),
            report: Some(report),
        }
    }

    fn send(mut self: Box<Self>, execution: &Execution<'_>, step: Step) -> Next {
        let Some(reservation) = self.request.take() else {
            return self.end(execution, End::Withheld("the recovery holds no database request unit".to_owned()), None);
        };
        self.step = Some(step);
        Next::Await(self, Wait::Write { class: WriteClass::Settlement, reservation })
    }

    fn withheld(self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        self.end(execution, End::Withheld(format!("{LABEL}: {why}")), None)
    }

    fn unavailable(self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        self.end(execution, End::Unavailable(why.to_owned()), None)
    }

    /// Ends with what is established, and tells it.
    fn end(mut self: Box<Self>, execution: &Execution<'_>, end: End, condition: Option<Condition>) -> Next {
        execution.release_footprint();
        let Some(report) = self.report.take() else { return Next::Done(Err("the recovery's result was already delivered".to_owned())) };
        drop(self.authority.take());
        let structure = self.retained.take().and_then(|mut retained| {
            let held = retained.holds(Resource::Structures);
            (!held.is_zero()).then(|| retained.split(Resource::Structures, held).ok()).flatten()
        });
        let settled = matches!(end, End::Settled { .. } | End::AlreadySettled(_));
        let cleaned = Cleaned {
            kind: &KIND,
            operation: self.operation.clone(),
            registration: Settlement::NotRequired,
            outputs: None,
            end,
            issued: 0,
            replayed: 0,
            conditions: condition.into_iter().collect(),
            more: 0,
            observed: false,
            submitted: false,
            rounds: Rounds::default(),
            compensation: Compensation::NotIssued,
            phase: settled.then_some(Phase::Settled),
            structure,
        };
        Next::Done(report(execution, cleaned))
    }

    /// Whether the physical call `call` for item `ordinal` of the operation may be
    /// made now.
    fn issued<T>(&self, execution: &Execution<'_>, ordinal: u32, call: impl FnOnce() -> T) -> Option<T> {
        let scope = IssueScope {
            generation: self.generation.to_string(),
            operation: self.operation.as_str().to_owned(),
            first: ordinal as usize,
            count: 1,
            action: IssueAction::Effect,
        };
        let _issue = execution.issue(scope).ok()?;
        Some(call())
    }

    /// Ends the recovery unless the project's directory is the one its files were
    /// changed in.
    fn proven(self: Box<Self>, execution: &Execution<'_>, (project, directory, owner): (i64, &str, &str)) -> Result<Box<Self>, Next> {
        if self.scope.project_id() != Some(project) || self.scope.directory() != Some(directory) {
            return Err(self.withheld(execution, "the project's directory is not the one the change was made in"));
        }
        match crate::recovery::job::project_marker(self.scope.root()) {
            Ok(Ok(token)) if token == owner => Ok(self),
            Ok(_) => Err(self.withheld(execution, "the project's directory is not proven the one the change was made in")),
            Err(_) => Err(self.unavailable(execution, "the project's directory does not answer")),
        }
    }

    /// Finds the file, once the project's directory is the one it was in.
    fn observe(self: Box<Self>, execution: &Execution<'_>, moving: Moving, file: Facts) -> Next {
        let mut this = match self.proven(execution, (moving.project, &moving.directory, &moving.owner)) {
            Ok(this) => this,
            Err(ended) => return ended,
        };
        if !Both::engage(execution, this.scope.root_label(), this.scope.names(), &moving) {
            return this.deferred(execution);
        }
        let moved = storage::settled(this.scope.root(), &moving.from, &moving.to, &file);
        this.changes = vec![(moving, file)];
        match moved {
            Moved::There(now) => {
                this.changes[0].1 = now;
                this.send(execution, Step::Register)
            }
            Moved::Here { .. } => this.send(execution, Step::End(Ending::Undone)),
            Moved::Twice => this.put_back(execution),
            Moved::Gone => this.send(execution, Step::End(Ending::Lost)),
            Moved::Unclear => this.unavailable(execution, "the names of the file could not be looked at"),
        }
    }

    fn deferred(self: Box<Self>, execution: &Execution<'_>) -> Next {
        let why = "other work has its files; a later check looks at it again".to_owned();
        self.end(execution, End::Unresolved, Some(Condition::Deferred { detail: why, never: false }))
    }

    /// Ends for what the write owner answered instead of committing.
    fn unrecorded(self: Box<Self>, execution: &Execution<'_>, outcome: WriteOutcome) -> Next {
        self.end(execution, End::Unresolved, Some(not_recorded(outcome)))
    }

    fn put_back(self: Box<Self>, execution: &Execution<'_>) -> Next {
        let Some((moving, file)) = self.changes.first() else { return self.withheld(execution, "it has no change") };
        let returned = self.issued(execution, 0, || storage::put_back(self.scope.root(), &moving.from, &moving.to, file));
        match returned {
            Some(Returned::Back) => self.send(execution, Step::End(Ending::Undone)),
            Some(Returned::Gone) => self.send(execution, Step::End(Ending::Lost)),
            Some(Returned::Astray) => self.send(execution, Step::End(Ending::Astray)),
            None => self.end(execution, End::Stopped, None),
        }
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let Some(step) = self.step.take() else { return Next::Done(Err("a write completed that the recovery did not wait for".to_owned())) };
        let Written { outcome, reservation, .. } = written;
        self.request = Some(reservation);
        let decision = match outcome {
            WriteOutcome::Committed(decision) => decision,
            other => return self.unrecorded(execution, other),
        };
        match step {
            Step::Examine => match decision.take::<Interrupted>() {
                Some(Interrupted::Change(moving, file)) => self.observe(execution, *moving, file),
                Some(Interrupted::Batch(interrupted)) => batch::Returning::begin(self, execution, *interrupted),
                Some(Interrupted::Settled) => self.end(execution, End::AlreadySettled(None), None),
                Some(Interrupted::Unknown(why)) => self.withheld(execution, why),
                None => self.withheld(execution, "nothing was decided"),
            },
            Step::Register => match decision.take::<Decided<()>>() {
                Some(Ok(())) => self.end(execution, End::Settled { outcome: COMPLETED, replayed: false }, None),
                Some(Err(_)) => self.put_back(execution),
                None => self.withheld(execution, "nothing was decided"),
            },
            Step::End(Ending::Undone) => self.end(execution, End::Settled { outcome: COMPENSATED, replayed: false }, None),
            Step::End(Ending::Lost) => self.end(execution, End::Settled { outcome: KEPT, replayed: false }, None),
            Step::End(Ending::Astray) => self.unavailable(execution, "the file could not be put back"),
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
            phase: match self.step {
                Some(Step::Examine) => "asset_examine",
                Some(Step::Register) => "asset_register",
                Some(Step::End(_)) => "asset_end",
                None => "asset_recover",
            },
            item: None,
        }
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started | Completion::Resumed => self.send(execution, Step::Examine),
            Completion::Written(written) => self.written(execution, written),
            _ => self.end(execution, End::Stopped, None),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let id = &self.operation;
        let tell = |outcome| {
            if let Some((moving, _)) = self.changes.first() {
                w.log_asset_resolved(moving, outcome);
            }
        };
        Ok(match self.step.ok_or_else(|| PersistenceError::Conflict("the recovery has nothing to write".to_owned()))? {
            Step::Examine => Decision::new(w.interrupted_asset_change(id)?),
            Step::Register => {
                let registered = w.register_asset_changes(id, &self.changes)?;
                if registered.is_ok() {
                    tell(COMPLETED);
                }
                Decision::new(registered.map(drop))
            }
            Step::End(ending) => {
                w.end_asset_changes(id, ending, Some("resolved after an interruption"))?;
                match ending {
                    Ending::Undone => tell(COMPENSATED),
                    Ending::Lost => tell(KEPT),
                    Ending::Astray => {}
                }
                Decision::new(())
            }
        })
    }
}

#[cfg(test)]
mod tests;
