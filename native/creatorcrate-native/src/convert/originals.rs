//! What a conversion does once its images are public: it moves its originals
//! away or takes them out, reads the settled facts of every file, and registers
//! all of it in one transaction.
//!
//! **Originals.** A moved original is renamed into the folder `originals` of the
//! one it was in, where nothing may have its name. That folder is made only now,
//! when every image was rendered and published, and is an item of the operation
//! like the rest, so what is taken back leaves no empty folder. A deleted
//! original is captured into a retention slot, whole, and disposed of only once
//! the registration committed. Each is read again right before it goes, and
//! stays where it is unless it holds exactly what its image was made from: what
//! was saved meanwhile is not what the user converted.
//!
//! **A published release keeps its originals.** Whether one has an original that
//! is to be deleted is decided before anything is rendered, again as the
//! original is taken out, and last in the registration's own transaction, where
//! no release can be published meanwhile. Any of them ends the whole conversion.
//!
//! **Registered whole or taken back.** Anything that keeps the conversion from
//! its registration hands it over to [`recovery`](super::recovery), in the same
//! job and under the names it still holds. Only a write whose outcome is not
//! known leaves it as it is: the records then say less than was done, and the
//! recovery of the operation, which reads them again, decides.
//!
//! **A source that was left alone** (a prompt edit that changes nothing) is no
//! part of any of this: only its output says so.

use crate::durable::resumable::{Admission, Admitted, Command, Completed, Operation};
use crate::filesystem::movement::{Capture, Checked, Ending, Hop};
use crate::filesystem::read::EntryKind;
use crate::filesystem::workspace::FsErrorKind;
use crate::generated::cleanup::Cleanup;
use crate::generated::registration::{Decided, Reconciling, Registration, Settled as Attempted, Settlement, captured, capturing, deliver, reconcile, settle};
use crate::generated::resumable::Physical;
use crate::generated::{CreateOutcome, OutputResult, OutputState, result};
use crate::jobs::{ClaimRefused, Disposition, IssueRefused, Unrecorded};
use crate::persistence::conversions::{Change, Original};
use crate::persistence::generated::Standing;
use crate::persistence::records::Phase;
use crate::persistence::registration::RegistrationRequest;

use super::recovery::{Parts, Settling};
use super::*;

/// What the steps of this module hold beside the conversion's own storage.
pub(super) const HELD_BYTES: u64 = (std::mem::size_of::<Exchanging>() + std::mem::size_of::<Registering>()) as u64
    + 2 * specification::ALLOCATION_OVERHEAD
    + READ_BYTES as u64
    + 4 * (4096 + specification::ALLOCATION_OVERHEAD);

/// Whether the folder `path` is there. Anything else that has its name, or a
/// link on the way to it, is an error.
pub(super) fn folder_there(root: &ContainedRoot, path: &str) -> Result<bool, FsError> {
    match root.open_directory_nofollow(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind == FsErrorKind::Missing => Ok(false),
        Err(error) => Err(error),
    }
}

/// The device and inode of the source at `path`, if it still holds what was
/// `read` of it; `None` once `stopped`.
pub(crate) fn unchanged(root: &ContainedRoot, path: &str, read: &Source, stopped: &dyn Fn() -> bool) -> Result<Option<(u64, u64)>, FsError> {
    let mut file = root.open_regular_file_nofollow(path)?.into_std();
    let io = |error| workspace::classify(format_args!("read original {path}"), error);
    let metadata = file.metadata().map_err(io)?;
    let changed = || FsError::new(FsErrorKind::Changed, "it no longer holds what was converted".to_owned());
    if metadata.len() != read.bytes {
        return Err(changed());
    }
    match digest(&mut file, stopped).map_err(io)? {
        None => Ok(None),
        Some((sha256, bytes)) if (sha256, bytes) == (read.sha256, read.bytes) => Ok(Some((metadata.dev(), metadata.ino()))),
        Some(_) => Err(changed()),
    }
}

/// Where a test watches what comes after the publication.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Moment {
    /// The call for further item `n` is admitted, and not issued yet.
    Admitted(usize),
    /// It returned, and its outcome is not recorded.
    Issued(usize),
    Recorded(usize),
    /// Every file is as it is to be, and the facts of each are read.
    Settled,
    /// The round is fixed, and its registration is not attempted.
    Finished,
    /// The registration committed, and nothing is cleaned up.
    Registered,
}

/// What a test sees of what comes after the publication, and puts in its place.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Watch {
    pub(crate) at: Option<Box<dyn FnMut(Moment) -> generated::resumable::Action + Send>>,
    /// Receives the conversion instead of its registration.
    pub(crate) successor: Option<Successor>,
    /// A failure that the registration's attempts end with.
    pub(crate) injected: Option<crate::generated::registration::Injected>,
}

#[cfg(test)]
impl Watch {
    /// `Some` once the test loses the job here, as when its process ends.
    fn lost(&mut self, moment: Moment, execution: &Execution<'_>) -> Option<Next> {
        let lose = self.at.as_mut().is_some_and(|at| at(moment) == generated::resumable::Action::Lose);
        lose.then(|| {
            execution.forgo_result();
            Next::Done(Ok(()))
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    /// The claim of this planned write, which another job's read excludes now.
    Claim(usize),
    Write(Command),
}

/// A further item of the operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Folder(usize),
    Original(usize),
}

/// Why a conversion is taken back: a stop, or what kept it from going on.
type Why = Option<String>;

/// Says of every output without an image that it was left alone.
fn left_alone(outputs: &mut [OutputResult], staged: impl Fn(usize) -> bool) {
    for (_, output) in outputs.iter_mut().enumerate().filter(|(at, _)| !staged(*at)) {
        output.state = OutputState::Unchanged;
    }
}

/// The end of an operation that has nothing to change: its private directory
/// goes, as after any other, and its record with it.
pub(super) fn nothing_changed(ready: Ready, report: Report) -> Box<dyn Continuation> {
    let Ready { kind, operation, physical, mut outputs, request, retained, structure } = ready;
    left_alone(&mut outputs, |_| false);
    let registration = Registration { kind, operation, physical, settlement: Settlement::NotRequired, outputs, request, retained, structure };
    Box::new(Cleanup::live(registration, Arc::new(generated::disposition), report))
}

/// The conversion from its published images to its fixed round.
pub(super) struct Exchanging {
    operation: Option<Operation>,
    /// Its generation and identifier, made once: between an effect and the
    /// request that records it, nothing is allocated.
    ids: (Arc<str>, Arc<str>),
    outputs: Vec<OutputResult>,
    request: Option<Reservation>,
    retained: Option<Reservation>,
    specification: Shared,
    staged: Vec<Option<Staged>>,
    /// The ordinal of the first further item, and how many of them are done.
    first: usize,
    at: usize,
    /// Of each original to be moved, the device and inode it had as it was last
    /// read.
    files: Vec<Option<(u64, u64)>>,
    settled: Vec<(usize, Settled)>,
    moved: Vec<Moved>,
    pending: Option<Pending>,
    /// Set by a call that was not carried out, until that is recorded.
    ended: Option<Why>,
    report: Option<Report>,
    #[cfg(test)]
    watch: Watch,
    /// Declared last, so that what it covers is freed before it is released.
    structure: Option<Reservation>,
}

impl Exchanging {
    pub(super) fn new(ready: Ready, specification: Shared, staged: Vec<Option<Staged>>, first: usize, report: Report) -> Exchanging {
        let Ready { operation, mut outputs, request, retained, structure, .. } = ready;
        left_alone(&mut outputs, |at| staged.get(at).is_some_and(Option::is_some));
        let conversions = specification.get().request.conversions.len();
        Exchanging {
            ids: (operation.generation().into(), operation.id().as_str().into()),
            operation: Some(operation),
            outputs,
            request: Some(request),
            retained: Some(retained),
            staged,
            first,
            at: 0,
            files: vec![None; conversions],
            settled: Vec::with_capacity(conversions),
            moved: Vec::with_capacity(if specification.get().request.originals == Originals::Move { conversions } else { 0 }),
            specification,
            pending: None,
            ended: None,
            report: Some(report),
            #[cfg(test)]
            watch: Watch::default(),
            structure: Some(structure),
        }
    }

    #[cfg(test)]
    pub(super) fn watched(mut self, watch: Watch) -> Exchanging {
        self.watch = watch;
        self
    }

    fn work(&self) -> &'static generated::Kind {
        self.specification.get().request.kind
    }

    /// The next further item, if one is left.
    fn step(&self) -> Option<Step> {
        let specification = self.specification.get();
        if self.at == specification.further() {
            return None;
        }
        Some(match self.at.checked_sub(specification.folders.len()) {
            None => Step::Folder(self.at),
            Some(original) => Step::Original(original),
        })
    }

    /// The planned writes `step` needs claimed, as the specification numbers
    /// them.
    fn claims(&self, step: Step) -> [Option<usize>; 2] {
        let request = &self.specification.get().request;
        let count = request.conversions.len();
        match step {
            Step::Folder(folder) => [Some(3 * count + folder), None],
            Step::Original(original) => {
                [Some(count + original), (request.originals == Originals::Move).then_some(2 * count + original)]
            }
        }
    }

    fn unclaimed(&self, step: Step) -> Option<usize> {
        let writes = &self.specification.get().writes;
        self.claims(step).into_iter().flatten().find(|index| !writes.get(*index).is_some_and(|held| held.load(Ordering::Acquire)))
    }

    /// Every image is public, or the whole conversion is taken back.
    fn begin(self: Box<Self>, execution: &Execution<'_>) -> Next {
        let missing = self.outputs.iter().find(|output| !matches!(output.state, OutputState::Published | OutputState::Replaced | OutputState::Unchanged));
        let Some(output) = missing else { return self.advance(execution) };
        let stopped = matches!(output.state, OutputState::Stopped | OutputState::NotAttempted) && execution.stop_requested();
        let why = (!stopped).then(|| {
            let reason = output.reason.map_or(output.state.name(), FsErrorKind::name);
            format!("{} {:?} was not published ({reason})", self.work().output, output.path)
        });
        self.withdraw(why)
    }

    /// Goes on to the next further item, or settles what was done.
    fn advance(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        loop {
            if execution.stop_requested() {
                return self.withdraw(None);
            }
            let Some(step) = self.step() else { return self.settle(execution) };
            let Some(operation) = self.operation.as_mut() else { return self.incomplete() };
            let ordinal = self.first + self.at;
            if let Step::Folder(folder) = step {
                let folder = self.specification.get().folder(folder).unwrap_or_default();
                match folder_there(operation.scope().root(), folder) {
                    // Made before, or by another: it is used, and is nothing this
                    // conversion would remove.
                    Ok(true) => {
                        if let Err(error) = operation.pass(ordinal + 1) {
                            return self.withdraw(Some(error.to_string()));
                        }
                        self.at += 1;
                        continue;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        let why = format!("originals directory {folder:?}: {error}");
                        return self.withdraw(Some(why));
                    }
                }
            }
            if let Some(index) = self.unclaimed(step) {
                match execution.claim_write(index) {
                    Ok(()) => continue,
                    Err(ClaimRefused::Conflict { .. }) => {
                        self.pending = Some(Pending::Claim(index));
                        return Next::Await(self, Wait::Claim { index, footprint: None });
                    }
                    Err(refused) => return self.withdraw(Some(format!("the claim of an original cannot be made: {refused}"))),
                }
            }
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

    /// The admitted call for the next further item, whose outcome is recorded
    /// whatever it is.
    fn issue(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        #[cfg(test)]
        if let Some(lost) = self.watch.lost(Moment::Admitted(self.at), execution) {
            return lost;
        }
        let (Some(step), Some(operation)) = (self.step(), self.operation.as_mut()) else { return self.incomplete() };
        let specification = self.specification.get();
        let stopped = || execution.stop_requested();
        // A movement checks nothing itself, so its original is read before its
        // permit is asked for: an admitted call that is not issued is recorded
        // as one that was not.
        if let Step::Original(original) = step
            && specification.request.originals == Originals::Move
        {
            let (conversion, Some(read)) = (&specification.request.conversions[original], specification.read[original].get()) else {
                return self.incomplete();
            };
            let refused = match unchanged(operation.scope().root(), &conversion.source, read, &stopped) {
                Ok(Some(file)) => {
                    self.files[original] = Some(file);
                    None
                }
                Ok(None) => Some((None, "stopped before the original was touched".to_owned())),
                Err(error) => {
                    let why = format!("original {:?}: {error}", conversion.source);
                    Some((Some(why), error.to_string()))
                }
            };
            if let Some((why, reason)) = refused {
                return self.withhold(why, &reason);
            }
        }
        let Some(scope) = operation.issue_scope() else {
            return self.withdraw(Some("the admitted call has no issue scope".to_owned()));
        };
        let issue = match execution.issue(scope) {
            Ok(issue) => issue,
            Err(refused @ (IssueRefused::Retiring | IssueRefused::Unrecordable)) => return self.withhold(None, refused.reason()),
            Err(refused @ IssueRefused::NotOwned) => return self.leave(format!("an admitted call was not authorized: {}", refused.reason()), None),
        };
        let decide = || if execution.stop_requested() { Flow::Stop } else { Flow::Continue };
        let called = match step {
            Step::Folder(folder) => {
                let folder = specification.folder(folder).unwrap_or_default().to_owned();
                operation.create_directory(issue, false, decide).map(|made| {
                    use crate::durable::resumable::Made;
                    match made {
                        Made::Created => None,
                        Made::Stopped => Some(None),
                        other => Some(Some(format!("originals directory {folder:?} could not be made: {other:?}"))),
                    }
                })
            }
            Step::Original(original) => {
                let conversion = &specification.request.conversions[original];
                let told = |error: &FsError| Some(Some(format!("original {:?}: {error}", conversion.source)));
                match &conversion.original {
                    Some(destination) => {
                        let hop = Hop { kind: EntryKind::File, source: conversion.source.to_string(), destination: destination.clone() };
                        operation.move_ordered(issue, &[hop], decide).map(|moved| match &moved {
                            Ok(moved) => match &moved.ending {
                                Ending::Complete => None,
                                Ending::Stopped => Some(None),
                                Ending::Failed(error) => told(error),
                            },
                            Err(error) => told(error),
                        })
                    }
                    None => {
                        let read = specification.read[original].get();
                        let same = |root: &ContainedRoot, path: &str, _: &rustix::fs::Stat| match read.map(|read| unchanged(root, path, read, &stopped)) {
                            Some(Ok(Some(_))) => Ok(()),
                            Some(Err(error)) => Err(error),
                            // The capture's own stop decision follows.
                            Some(Ok(None)) | None => Err(FsError::new(FsErrorKind::Changed, "it was not read whole".to_owned())),
                        };
                        operation.capture_checked(issue, EntryKind::File, same, decide, |checked| match checked {
                            Checked::Capture(Capture::Captured(_)) => None,
                            Checked::Capture(Capture::Stopped { .. }) => Some(None),
                            Checked::Capture(Capture::Refused { error, .. } | Capture::Uncertain { error, .. }) | Checked::Absent { error, .. } => told(error),
                        })
                    }
                }
            }
        };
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

    /// Records the admitted call as never issued, for `reason`, and then takes
    /// the conversion back for `why`.
    fn withhold(mut self: Box<Self>, why: Why, reason: &str) -> Next {
        self.ended = Some(why);
        match self.operation.as_mut().map(|operation| operation.withhold(reason)) {
            Some(Ok(())) => self.send(Command::Record),
            Some(Err(error)) => self.withdraw(Some(error.to_string())),
            None => self.incomplete(),
        }
    }

    /// Reads the settled facts of every file and fixes the round.
    fn settle(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let Some(operation) = self.operation.as_ref() else { return self.incomplete() };
        let specification = self.specification.get();
        let root = operation.scope().root();
        for (at, (output, staged)) in self.outputs.iter().zip(&self.staged).enumerate() {
            let Some(staged) = staged else { continue };
            match settled(root, &output.path, staged) {
                Ok(facts) => self.settled.push((at, facts)),
                Err(why) => {
                    let why = format!("{} {:?}: {why}", self.work().output, output.path);
                    return self.withdraw(Some(why));
                }
            }
        }
        for ((conversion, read), file) in specification.request.conversions.iter().zip(&specification.read).zip(&self.files) {
            let (Some(original), Some(read), Some(file)) = (&conversion.original, read.get(), file) else { continue };
            let known = Known { file: *file, bytes: read.bytes, sha256: read.sha256 };
            let facts = open_known(root, original, &known)
                .and_then(|(_, metadata, _)| Ok(Moved { size_bytes: metadata.len(), modified_at: modified_at(&metadata)? }));
            match facts {
                Ok(facts) => self.moved.push(facts),
                Err(why) => {
                    let why = format!("original {original:?}: {why}");
                    return self.withdraw(Some(why));
                }
            }
        }
        #[cfg(test)]
        if let Some(lost) = self.watch.lost(Moment::Settled, execution) {
            return lost;
        }
        let _ = execution;
        self.send(Command::Finish)
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, command: Command, written: Written) -> Next {
        let (disposition, uncertain) = (written.disposition(), written.uncertain);
        self.request = Some(written.reservation);
        let decision = match written.outcome {
            WriteOutcome::Committed(decision) => decision,
            outcome => {
                let why = not_committed(self.work(), command, &outcome, disposition);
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

    /// Hands the conversion to its registration.
    fn register(mut self: Box<Self>, execution: &Execution<'_>, round: RegistrationRequest) -> Next {
        #[cfg(test)]
        if let Some(lost) = self.watch.lost(Moment::Finished, execution) {
            return lost;
        }
        let (Some(operation), Some(request), Some(retained), Some(structure), Some(report)) =
            (self.operation.take(), self.request.take(), self.retained.take(), self.structure.take(), self.report.take())
        else {
            return self.incomplete();
        };
        let after_registration = operation.after_registration();
        let ready = Ready {
            kind: self.work(),
            operation,
            physical: Physical::Finished { registration: Some(round), after_registration },
            outputs: std::mem::take(&mut self.outputs),
            request,
            retained,
            structure,
        };
        let converted = Converted {
            ready,
            specification: Arc::clone(&self.specification),
            settled: std::mem::take(&mut self.settled),
            moved: std::mem::take(&mut self.moved),
        };
        #[cfg(test)]
        if let Some(successor) = self.watch.successor.take() {
            return Next::Await(successor(converted), Wait::Yield);
        }
        let registering = Registering {
            kind: self.work(),
            converted: Some(converted),
            report: Some(report),
            reconciling: None,
            capture: execution.report_identity_limit(),
            #[cfg(test)]
            watch: std::mem::take(&mut self.watch),
        };
        Box::new(registering).send()
    }

    /// Takes everything back that the conversion did.
    fn withdraw(mut self: Box<Self>, why: Why) -> Next {
        let (Some(operation), Some(request), Some(retained), Some(structure), Some(report)) =
            (self.operation.take(), self.request.take(), self.retained.take(), self.structure.take(), self.report.take())
        else {
            return self.incomplete();
        };
        let outputs = std::mem::take(&mut self.outputs);
        let parts = Parts { kind: self.work(), operation, outputs, request, retained, structure, settlement: Settlement::NotRequired };
        Next::Await(Settling::live(parts, why, report), Wait::Yield)
    }

    /// Ends the job with the operation as its records hold it, for recovery.
    fn leave(mut self: Box<Self>, why: String, recording: Option<Unrecorded>) -> Next {
        let Some(mut operation) = self.operation.take() else { return Next::Done(Err(why)) };
        operation.halt();
        let left = left_to_recovery(
            self.work(),
            &mut operation,
            std::mem::take(&mut self.outputs),
            (self.structure.as_mut(), self.retained.as_mut()),
            why,
            recording,
        );
        Next::Await(left, Wait::Yield)
    }

    fn incomplete(self: Box<Self>) -> Next {
        let why = format!("the {} lacks what its next step needs", noun(self.work().label));
        self.leave(why, None)
    }

    /// Whether the next further item may be carried out now, in the transaction
    /// that admits it.
    fn authorized(&self, w: &Write<'_>) -> Result<Result<(), String>, PersistenceError> {
        let Some(step) = self.step() else { return Ok(Err("no further item is left".to_owned())) };
        let request = &self.specification.get().request;
        if self.unclaimed(step).is_some() {
            return Ok(Err("another job holds a live read of the original".to_owned()));
        }
        if let Err(stale) = project_current(w, &request.project)? {
            return Ok(Err(stale));
        }
        if let Err(stale) = project_owned(w, &request.project, &request.owner)? {
            return Ok(Err(stale));
        }
        let Step::Original(original) = step else { return Ok(Ok(())) };
        let conversion = &request.conversions[original];
        if !w.selected_at(request.project.id, conversion.asset, &conversion.source)? {
            return Ok(Err(format!("asset {} is no longer recorded at {:?}", conversion.asset, specification::shown(&conversion.source))));
        }
        Ok(match &conversion.original {
            Some(destination) if w.records_asset_at(request.project.id, destination)? => {
                Err(format!("an asset is already recorded at {:?}", specification::shown(destination)))
            }
            Some(_) => Ok(()),
            None => match w.published_assets(request.project.id, std::iter::once(conversion.asset))? {
                published if published.is_empty() => Ok(()),
                published => Err(published_refusal(&published)),
            },
        })
    }
}

/// Why the write of `command` is not known to have committed.
pub(crate) fn not_committed(kind: &generated::Kind, command: Command, outcome: &WriteOutcome, disposition: Disposition) -> String {
    let why = match outcome {
        WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => format!("{}: {}", fault.class.name(), fault.detail),
        WriteOutcome::NotAttempted(refusal) => format!("not attempted: {refusal:?}"),
        WriteOutcome::Committed(_) => String::new(),
    };
    format!("the {} write of the {} did not commit ({}): {why}", command.name(), noun(kind.label), disposition.name())
}

/// The end of a job whose `operation` its records, and so its recovery, go on
/// with: what it did stays as it is, and is told with `why`.
pub(crate) fn left_to_recovery(
    kind: &'static generated::Kind,
    operation: &mut Operation,
    outputs: Vec<OutputResult>,
    (structure, outcomes): (Option<&mut Reservation>, Option<&mut Reservation>),
    why: String,
    recording: Option<Unrecorded>,
) -> Box<dyn Continuation> {
    let unrecorded = recording.and_then(|recording| operation.unrecorded(recording));
    let outcomes = outcomes.filter(|_| unrecorded.is_some());
    let outcome = CreateOutcome {
        kind,
        operation_id: operation.id().as_str().to_owned(),
        outputs,
        registered: None,
        refusal: None,
        phase: None,
        failure: Some(format!("{why}; the operation is left to recovery")),
        unrecorded,
    };
    result::Interrupted::new(outcome, structure, outcomes)
}

impl Continuation for Exchanging {
    fn kind(&self) -> &'static str {
        self.work().operation
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: self.operation.as_ref().map(|_| Arc::clone(&self.ids.0)),
            operation: self.operation.as_ref().map(|_| Arc::clone(&self.ids.1)),
            phase: match self.pending {
                Some(Pending::Write(command)) => command.name(),
                _ => "originals",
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
                let why = format!("the {} waited for {pending:?} and resumed with {completion:?}", noun(self.work().label));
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
            _ => Err(PersistenceError::Conflict(format!("the {} has nothing to write", noun(self.work().label)))),
        }
    }
}

/// The registration of a conversion, as the last thing that can keep it from
/// being one.
struct Registering {
    kind: &'static generated::Kind,
    converted: Option<Converted>,
    report: Option<Report>,
    /// Set while the records are read to tell whether an attempt committed.
    reconciling: Option<Reconciling>,
    /// The most identities the job's report can take of the round, which are
    /// read in the transaction that commits it or finds it committed.
    capture: Option<u32>,
    #[cfg(test)]
    watch: Watch,
}

impl Registering {
    fn send(mut self: Box<Self>) -> Next {
        match self.converted.as_mut().and_then(|converted| converted.ready.request.split(Resource::DatabaseRequests, Need::count(1)).ok()) {
            Some(reservation) => Next::Await(self, Wait::Write { class: WriteClass::Settlement, reservation }),
            None => Next::Done(Err("the registration holds no database request unit".to_owned())),
        }
    }

    fn round(&self) -> Option<(&Converted, &RegistrationRequest, Phase)> {
        let converted = self.converted.as_ref()?;
        match &converted.ready.physical {
            Physical::Finished { registration: Some(request), after_registration } => Some((converted, request, *after_registration)),
            _ => None,
        }
    }

    /// Goes on from what the registration came to. What it refused, or is known
    /// not to have recorded, is taken back; what it may have recorded is not.
    fn settled(mut self: Box<Self>, execution: &Execution<'_>, settlement: Settlement) -> Next {
        #[cfg(test)]
        if matches!(settlement, Settlement::Committed { .. })
            && let Some(lost) = self.watch.lost(Moment::Registered, execution)
        {
            return lost;
        }
        let (Some(converted), Some(report)) = (self.converted.take(), self.report.take()) else {
            return Next::Done(Err("the registration was already settled".to_owned()));
        };
        let Ready { kind, mut operation, physical, outputs, request, mut retained, mut structure } = converted.ready;
        let why = match &settlement {
            Settlement::Committed { .. } => {
                // That is the conversion's whole work: a stop from here on ends
                // the cleanup, which recovery goes on with.
                execution.complete();
                let registration = Registration { kind, operation, physical, settlement, outputs, request, retained, structure };
                return Next::Await(Box::new(Cleanup::live(registration, Arc::new(generated::disposition), report)), Wait::Yield);
            }
            Settlement::Refused { reason, .. } => format!("the registration of the {}s was refused: {reason}", noun(kind.label)),
            Settlement::Persistent { shared: false, detail, .. } | Settlement::Contradicted(detail) => {
                format!("the {}s could not be registered: {detail}", noun(kind.label))
            }
            other => {
                let why = format!("whether the {}s are registered is not established: {other:?}", noun(kind.label));
                return Next::Await(left_to_recovery(kind, &mut operation, outputs, (Some(&mut structure), Some(&mut retained)), why, None), Wait::Yield);
            }
        };
        Next::Await(Settling::live(Parts { kind, operation, outputs, request, retained, structure, settlement }, Some(why), report), Wait::Yield)
    }
}

impl Continuation for Registering {
    fn kind(&self) -> &'static str {
        self.kind.operation
    }

    fn identity(&self) -> Identity {
        let operation = self.converted.as_ref().map(|converted| &converted.ready.operation);
        Identity {
            generation: operation.map(|operation| operation.generation().into()),
            operation: operation.map(|operation| operation.id().as_str().into()),
            phase: if self.reconciling.is_some() { "reconcile" } else { "register" },
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        let Completion::Written(written) = completion else {
            return Next::Done(Err(format!("the registration resumed with {completion:?}")));
        };
        let disposition = written.disposition();
        if let Some(converted) = self.converted.as_mut() {
            converted.ready.request = written.reservation;
        }
        let (outcome, identities) = captured(written.outcome);
        if let Some(pending) = self.reconciling.take() {
            let settlement = reconcile(outcome, disposition, pending);
            deliver(execution, &settlement, identities);
            return self.settled(execution, settlement);
        }
        match settle(outcome, disposition) {
            Attempted::Uncertain(pending) => {
                self.reconciling = Some(pending);
                self.send()
            }
            Attempted::Settled(settlement) => {
                deliver(execution, &settlement, identities);
                self.settled(execution, settlement)
            }
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let Some((converted, request, next)) = self.round() else {
            return Err(PersistenceError::Conflict(format!("the {} has no round to register", noun(self.kind.label))));
        };
        #[cfg(test)]
        if let Some(error) = self.watch.injected.as_ref().and_then(|injected| injected(1)) {
            return Err(error);
        }
        let standing = w.registration_standing(request)?;
        if self.reconciling.is_some() || standing != Standing::Registering {
            return capturing(w, request, Decided::Standing(standing), self.capture);
        }
        let specification = converted.specification.get();
        let conversions = &specification.request.conversions;
        let in_place = |image: usize| converted.settled.get(image).and_then(|(at, _)| conversions.get(*at)).is_some_and(Conversion::in_place);
        // Two items of a replacement, of which the second published it. Only
        // conversions that keep their originals have any.
        let ordinals = std::cell::Cell::new((0usize, 0u32));
        let ordinal = |at: usize| {
            let (mut from, mut ordinal) = ordinals.get();
            if at < from {
                (from, ordinal) = (0, 0);
            }
            while from < at {
                ordinal += if in_place(from) { 2 } else { 1 };
                from += 1;
            }
            ordinals.set((from, ordinal));
            ordinal + u32::from(in_place(at))
        };
        // By the images that were written: a source that was left alone is none.
        let change = |image: usize| {
            let (at, settled) = converted.settled.get(image)?;
            let conversion = conversions.get(*at)?;
            let original = match (specification.request.originals, &conversion.original) {
                (Originals::Delete, _) => Original::Deleted,
                (Originals::Move, Some(path)) => {
                    let moved = converted.moved.get(*at)?;
                    Original::Moved { path, size_bytes: moved.size_bytes, modified_at: &moved.modified_at }
                }
                _ => Original::Kept,
            };
            Some(Change {
                asset: conversion.asset,
                source: &conversion.source,
                output: &conversion.path,
                ordinal: ordinal(image),
                size_bytes: settled.size_bytes,
                modified_at: &settled.modified_at,
                source_animated: settled.source_animated,
                provenance: settled.output_provenance.as_deref(),
                original,
            })
        };
        let registered = w.register_conversions(request, next, &change)?;
        capturing(w, request, Decided::Registered(registered), self.capture)
    }
}
