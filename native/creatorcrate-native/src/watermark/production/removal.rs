//! What a Watermark that deletes its sources does once everything it made of
//! them is public: it takes the sources out, and has all of it registered in one
//! transaction, which deletes their rows.
//!
//! **Never unlinked before the registration.** A source is captured whole into
//! a retention slot of the operation, and disposed of only once the registration
//! committed (`crate::generated::cleanup`). Right before that it is read again,
//! and it stays where it is unless it holds exactly the bytes everything was
//! made from: what was saved over it meanwhile is not what the user watermarked.
//!
//! **A published release keeps its sources.** Whether one has a source that is
//! to be deleted is decided before anything is rendered
//! ([`super::staging`]), again with the admission that takes the source out, and
//! last in the registration's own transaction
//! (`crate::persistence::generated`), where no release can be published
//! meanwhile. Any of them ends the whole batch.
//!
//! **Registered whole or taken back.** Whatever keeps the batch from its
//! registration, an output that was not published, a source that cannot go, a
//! stop, a refusal or the end of the process, everything it did is taken back
//! from its records, as a conversion is (`crate::convert::recovery`): by this
//! job while it goes on, and otherwise by the recovery of its operation. Only a
//! write whose outcome is not known leaves it as it is, for that recovery.

use std::sync::Arc;

use super::REMOVING;
use super::specification::Shared;
use crate::convert::originals::{left_to_recovery, not_committed, unchanged};
use crate::convert::recovery::{self, Parts, Settling};
use crate::durable::resumable::{Admission, Admitted, Command, Completed, Operation};
use crate::filesystem::movement::{Capture, Checked};
use crate::filesystem::read::EntryKind;
use crate::filesystem::workspace::{ContainedRoot, Flow, FsError, FsErrorKind};
use crate::generated::authorization::{project_current, project_owned};
use crate::generated::cleanup::Cleanup;
use crate::generated::registration::{self, Registration, Settlement};
use crate::generated::resumable::{Physical, Ready};
use crate::generated::{self, OutputResult, OutputState, result};
use crate::jobs::{
    ClaimRefused, Completion, Continuation, Decision, Disposition, Execution, Identity, IssueRefused, Next, Reservation,
    Unrecorded, Wait, WriteOutcome, Written,
};
use crate::persistence::PersistenceError;
use crate::persistence::conversions::published_refusal;
use crate::persistence::records::Write;
use crate::persistence::registration::RegistrationRequest;
use crate::specification;

/// What the steps of this module, and those that take a batch back, hold beside
/// the shared generated chain.
pub(super) const HELD_BYTES: u64 = std::mem::size_of::<Removing>() as u64 + specification::ALLOCATION_OVERHEAD + recovery::HELD_BYTES;

/// Why a batch is taken back: a stop, or what kept it from going on.
type Why = Option<String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    /// The claim of this planned write, which another job's read excludes now.
    Claim(usize),
    Write(Command),
}

/// Where a test watches the removal.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Moment {
    /// The capture of source `n` is admitted, and not issued yet.
    Admitted(usize),
    /// It returned, and its outcome is not recorded.
    Issued(usize),
    Recorded(usize),
    /// The round is fixed, and its registration is not attempted.
    Finished,
    /// The registration committed, and nothing is cleaned up.
    Registered,
}

/// What a test sees of the removal, and whether it loses the job there.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Watch(pub(crate) Option<Box<dyn FnMut(Moment) -> generated::resumable::Action + Send>>);

#[cfg(test)]
impl Watch {
    fn lost(&mut self, moment: Moment, execution: &Execution<'_>) -> Option<Next> {
        let lose = self.0.as_mut().is_some_and(|at| at(moment) == generated::resumable::Action::Lose);
        lose.then(|| {
            execution.forgo_result();
            Next::Done(Ok(()))
        })
    }
}

/// A Watermark batch from its published outputs to its fixed round.
pub(super) struct Removing {
    operation: Option<Operation>,
    /// Its generation and identifier, made once: between an effect and the
    /// request that records it, nothing is allocated.
    ids: (Arc<str>, Arc<str>),
    outputs: Vec<OutputResult>,
    request: Option<Reservation>,
    retained: Option<Reservation>,
    specification: Shared,
    /// The ordinal of the first source's item, and how many of them are out.
    first: usize,
    at: usize,
    pending: Option<Pending>,
    /// Set by a call that was not carried out, until that is recorded.
    ended: Option<Why>,
    #[cfg(test)]
    watch: Watch,
    /// Declared last, so that what it covers is freed before it is released.
    structure: Option<Reservation>,
}

impl Removing {
    /// The batch `ready` hands over, all of whose outputs were staged.
    pub(super) fn new(ready: Ready, specification: Shared) -> Removing {
        let Ready { operation, outputs, request, retained, structure, .. } = ready;
        let first = specification.get().request.publications.iter().map(|publication| if publication.incumbent.is_some() { 2 } else { 1 }).sum();
        let ids = (operation.generation().into(), operation.id().as_str().into());
        Removing {
            ids,
            operation: Some(operation),
            outputs,
            request: Some(request),
            retained: Some(retained),
            specification,
            first,
            at: 0,
            pending: None,
            ended: None,
            #[cfg(test)]
            watch: Watch::default(),
            structure: Some(structure),
        }
    }

    #[cfg(test)]
    pub(super) fn watched(mut self, watch: Watch) -> Removing {
        self.watch = watch;
        self
    }

    /// The planned write of the next source, as the specification numbers it.
    fn claim(&self) -> usize {
        self.specification.get().request.publications.len() + self.at
    }

    /// Every output is public, or the whole batch is taken back.
    fn begin(self: Box<Self>, execution: &Execution<'_>) -> Next {
        let missing = self.outputs.iter().find(|output| !matches!(output.state, OutputState::Published | OutputState::Replaced));
        let Some(output) = missing else { return self.advance(execution) };
        let stopped = matches!(output.state, OutputState::Stopped | OutputState::NotAttempted) && execution.stop_requested();
        let why = (!stopped).then(|| {
            let reason = output.reason.map_or(output.state.name(), FsErrorKind::name);
            format!("{} {:?} was not published ({reason}{})", REMOVING.output, output.path, output.detail.as_ref().map_or(String::new(), |detail| format!(": {detail}")))
        });
        self.withdraw(why)
    }

    /// Goes on to the next source, or fixes the round once all are out.
    fn advance(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        loop {
            if execution.stop_requested() {
                return self.withdraw(None);
            }
            if self.at == self.specification.get().request.removed.len() {
                return self.send(Command::Finish);
            }
            let index = self.claim();
            if !self.specification.get().holds_write(index) {
                match execution.claim_write(index) {
                    Ok(()) => continue,
                    Err(ClaimRefused::Conflict { .. }) => {
                        self.pending = Some(Pending::Claim(index));
                        return Next::Await(self, Wait::Claim { index, footprint: None });
                    }
                    Err(refused) => return self.withdraw(Some(format!("the claim of a source cannot be made: {refused}"))),
                }
            }
            let ordinal = self.first + self.at;
            return match self.operation.as_mut().map(|operation| operation.at(ordinal)) {
                Some(Ok(())) => self.send(Command::Admit(1)),
                Some(Err(error)) => self.withdraw(Some(error.to_string())),
                None => self.incomplete(),
            };
        }
    }

    fn send(mut self: Box<Self>, command: Command) -> Next {
        let Some(reservation) = self.request.take() else { return self.incomplete() };
        self.pending = Some(Pending::Write(command));
        Next::Await(self, Wait::Write { class: command.class(), reservation })
    }

    /// The admitted capture of the next source, whose outcome is recorded
    /// whatever it is.
    fn issue(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        #[cfg(test)]
        if let Some(lost) = self.watch.lost(Moment::Admitted(self.at), execution) {
            return lost;
        }
        let request = &self.specification.get().request;
        let (Some(operation), Some(removed)) = (self.operation.as_mut(), request.removed.get(self.at)) else {
            return self.incomplete();
        };
        let Some(scope) = operation.issue_scope() else {
            return self.withdraw(Some("the admitted call has no issue scope".to_owned()));
        };
        let issue = match execution.issue(scope) {
            Ok(issue) => issue,
            Err(refused @ (IssueRefused::Retiring | IssueRefused::Unrecordable)) => {
                // Admitted and never issued: recorded so, then taken back.
                self.ended = Some(None);
                return match operation.withhold(refused.reason()) {
                    Ok(()) => self.send(Command::Record),
                    Err(error) => self.withdraw(Some(error.to_string())),
                };
            }
            Err(refused @ IssueRefused::NotOwned) => {
                return self.leave(format!("an admitted call was not authorized: {}", refused.reason()), None);
            }
        };
        let path = request.removed_path(removed);
        let stopped = || execution.stop_requested();
        let told = |error: &FsError| Some(Some(format!("source {path:?}: {error}")));
        let same = |root: &ContainedRoot, path: &str, _: &rustix::fs::Stat| match removed.read.get().map(|read| unchanged(root, path, read, &stopped)) {
            Some(Ok(Some(_))) => Ok(()),
            Some(Err(error)) => Err(error),
            // The capture's own stop decision follows.
            Some(Ok(None)) | None => Err(FsError::new(FsErrorKind::Changed, "it was not read whole".to_owned())),
        };
        let decide = || if execution.stop_requested() { Flow::Stop } else { Flow::Continue };
        let called = operation.capture_checked(issue, EntryKind::File, same, decide, |checked| match checked {
            Checked::Capture(Capture::Captured(_)) => None,
            Checked::Capture(Capture::Stopped { .. }) => Some(None),
            Checked::Capture(Capture::Refused { error, .. } | Capture::Uncertain { error, .. }) | Checked::Absent { error, .. } => told(error),
        });
        match called {
            Ok(ended) => self.ended = ended,
            // Refused by the durable layer before it was issued.
            Err(refused) => {
                let why = refused.to_string();
                return self.withdraw(Some(why));
            }
        }
        #[cfg(test)]
        if let Some(lost) = self.watch.lost(Moment::Issued(self.at), execution) {
            return lost;
        }
        self.send(Command::Record)
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, command: Command, written: Written) -> Next {
        let (disposition, uncertain) = (written.disposition(), written.uncertain);
        self.request = Some(written.reservation);
        let decision = match written.outcome {
            WriteOutcome::Committed(decision) => decision,
            outcome => {
                let why = not_committed(&REMOVING, command, &outcome, disposition);
                return match (command, disposition) {
                    // Nothing of it was done, and the records say so.
                    (Command::Admit(_) | Command::Finish, Disposition::NotApplied(_)) => self.withdraw(Some(why)),
                    _ => self.leave(why, Unrecorded::new(outcome, disposition, uncertain).filter(|_| command == Command::Record)),
                };
            }
        };
        let Some(operation) = self.operation.as_mut() else { return self.incomplete() };
        match command {
            Command::Admit(count) => match decision.take::<Admission>().map(|admission| operation.admitted(count, admission)) {
                Some(Admitted::Issue) => self.issue(execution),
                Some(Admitted::Refused(error)) => self.withdraw(Some(error.to_string())),
                None => self.leave("an admission committed without its decision".to_owned(), None),
            },
            Command::Record => {
                operation.recorded();
                if let Some(why) = self.ended.take() {
                    return self.withdraw(why);
                }
                #[cfg(test)]
                if let Some(lost) = self.watch.lost(Moment::Recorded(self.at), execution) {
                    return lost;
                }
                self.at += 1;
                self.advance(execution)
            }
            Command::Finish => match decision.take::<Completed>() {
                Some(Completed(Some(round))) => self.register(execution, round),
                _ => self.leave("the completion committed without a round".to_owned(), None),
            },
            other => self.leave(format!("a {} write completed that nothing waited for", other.name()), None),
        }
    }

    /// Hands the batch to the shared registration of its round, and from there
    /// to the cleanup, or back.
    fn register(mut self: Box<Self>, execution: &Execution<'_>, round: RegistrationRequest) -> Next {
        #[cfg(test)]
        if let Some(lost) = self.watch.lost(Moment::Finished, execution) {
            return lost;
        }
        let _ = execution;
        let (Some(operation), Some(request), Some(retained), Some(structure)) =
            (self.operation.take(), self.request.take(), self.retained.take(), self.structure.take())
        else {
            return self.incomplete();
        };
        let after_registration = operation.after_registration();
        let ready = Ready {
            kind: &REMOVING,
            operation,
            physical: Physical::Finished { registration: Some(round), after_registration },
            outputs: std::mem::take(&mut self.outputs),
            request,
            retained,
            structure,
        };
        #[cfg(test)]
        let watch = std::mem::take(&mut self.watch);
        let registered: registration::Successor = Box::new(move |registration| {
            #[cfg(test)]
            if let Some(at) = watch.0
                && matches!(registration.settlement, Settlement::Committed { .. })
            {
                return Box::new(Watched { at, registration: Some(registration) });
            }
            registered(registration)
        });
        Next::Await(registration::registering(registered)(ready), Wait::Yield)
    }

    /// Takes everything back that the batch did.
    fn withdraw(mut self: Box<Self>, why: Why) -> Next {
        let (Some(operation), Some(request), Some(retained), Some(structure)) =
            (self.operation.take(), self.request.take(), self.retained.take(), self.structure.take())
        else {
            return self.incomplete();
        };
        let outputs = std::mem::take(&mut self.outputs);
        let parts = Parts { kind: &REMOVING, operation, outputs, request, retained, structure, settlement: Settlement::NotRequired };
        Next::Await(Settling::live(parts, why, result::report()), Wait::Yield)
    }

    /// Ends the job with the operation as its records hold it, for recovery.
    fn leave(mut self: Box<Self>, why: String, recording: Option<Unrecorded>) -> Next {
        let Some(mut operation) = self.operation.take() else { return Next::Done(Err(why)) };
        operation.halt();
        let left = left_to_recovery(
            &REMOVING,
            &mut operation,
            std::mem::take(&mut self.outputs),
            (self.structure.as_mut(), self.retained.as_mut()),
            why,
            recording,
        );
        Next::Await(left, Wait::Yield)
    }

    fn incomplete(self: Box<Self>) -> Next {
        self.leave("the removal of the sources lacks what its next step needs".to_owned(), None)
    }

    /// Whether the next source may be taken out now, in the transaction that
    /// admits it.
    fn authorized(&self, w: &Write<'_>) -> Result<Result<(), String>, PersistenceError> {
        let specification = self.specification.get();
        let request = &specification.request;
        let Some(removed) = request.removed.get(self.at) else { return Ok(Err("no source is left".to_owned())) };
        if !specification.holds_write(self.claim()) {
            return Ok(Err("another job holds a live read of the source".to_owned()));
        }
        if let Err(stale) = project_current(w, &request.project)? {
            return Ok(Err(stale));
        }
        if let Err(stale) = project_owned(w, &request.project, request.sources.owner())? {
            return Ok(Err(stale));
        }
        let (asset, path) = (request.sources.ids[removed.source as usize], request.removed_path(removed));
        if !w.selected_at(request.project.id, asset, path)? {
            return Ok(Err(format!("asset {asset} is no longer recorded at {:?}", specification::shown(path))));
        }
        let published = w.published_assets(request.project.id, std::iter::once(asset))?;
        Ok(if published.is_empty() { Ok(()) } else { Err(published_refusal(&published)) })
    }
}

/// Goes on from what the registration came to. What it refused, or is known not
/// to have recorded, is taken back; what it may have recorded is not.
fn registered(registration: Registration) -> Box<dyn Continuation> {
    let why = match &registration.settlement {
        Settlement::Committed { .. } => {
            return Box::new(Cleanup::live(registration, Arc::new(generated::disposition), result::settling()));
        }
        Settlement::Refused { reason, .. } => format!("the registration of the published {} was refused: {reason}", REMOVING.outputs),
        Settlement::Persistent { shared: false, detail, .. } | Settlement::Contradicted(detail) => {
            format!("the published {} could not be registered: {detail}", REMOVING.outputs)
        }
        other => {
            let why = format!("whether the published {} are registered is not established: {other:?}", REMOVING.outputs);
            let Registration { mut operation, outputs, mut retained, mut structure, .. } = registration;
            return left_to_recovery(&REMOVING, &mut operation, outputs, (Some(&mut structure), Some(&mut retained)), why, None);
        }
    };
    let Registration { kind, operation, settlement, outputs, request, retained, structure, .. } = registration;
    Settling::live(Parts { kind, operation, outputs, request, retained, structure, settlement }, Some(why), result::report())
}

/// A committed registration as a test watches it.
#[cfg(test)]
struct Watched {
    at: Box<dyn FnMut(Moment) -> generated::resumable::Action + Send>,
    registration: Option<Registration>,
}

#[cfg(test)]
impl Continuation for Watched {
    fn kind(&self) -> &'static str {
        REMOVING.operation
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, _: Completion) -> Next {
        if (self.at)(Moment::Registered) == generated::resumable::Action::Lose {
            execution.forgo_result();
            return Next::Done(Ok(()));
        }
        Next::Await(registered(self.registration.take().expect("held until now")), Wait::Yield)
    }
}

impl Continuation for Removing {
    fn kind(&self) -> &'static str {
        REMOVING.operation
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: self.operation.as_ref().map(|_| Arc::clone(&self.ids.0)),
            operation: self.operation.as_ref().map(|_| Arc::clone(&self.ids.1)),
            phase: match self.pending {
                Some(Pending::Write(command)) => command.name(),
                _ => "sources",
            },
            item: Some((self.first + self.at) as u64),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match (self.pending.take(), completion) {
            (None, Completion::Resumed) => self.begin(execution),
            (Some(Pending::Claim(_)), Completion::Claimed) => self.advance(execution),
            (Some(Pending::Claim(_)), Completion::Stopped | Completion::Retired) => self.withdraw(None),
            (Some(Pending::Write(command)), Completion::Written(written)) => self.written(execution, command, written),
            (pending, completion) => {
                let why = format!("the removal of the sources waited for {pending:?} and resumed with {completion:?}");
                self.withdraw(Some(why))
            }
        }
    }

    fn records_outcome(&self) -> bool {
        self.pending == Some(Pending::Write(Command::Record))
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        match (self.pending, self.operation.as_ref()) {
            (Some(Pending::Write(command @ Command::Admit(_))), Some(operation)) => operation.write(command, Some(&|w| self.authorized(w)), w),
            (Some(Pending::Write(command)), Some(operation)) => operation.write(command, None, w),
            _ => Err(PersistenceError::Conflict("the removal of the sources has nothing to write".to_owned())),
        }
    }
}
