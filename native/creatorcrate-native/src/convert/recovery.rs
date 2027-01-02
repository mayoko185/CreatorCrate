//! What becomes of a conversion that was not registered: everything it did is
//! taken back, by its own job where that goes on, and otherwise by the recovery
//! of its operation. A prompt edit (`super::prompts`) is taken back by the same
//! steps: to them it is a conversion of every image in its own place.
//!
//! **Its records decide, and nothing else.** With a committed registration the
//! conversion is done, and what is left is private: the shared cleanup disposes
//! of the originals it took out (`crate::generated::cleanup`). Without one the
//! catalogue says what it said before, so the project's files are put back to
//! match it. The round is closed first, in the transaction that reads this, so
//! nothing can register it meanwhile. Nothing is registered here that nobody was
//! told of.
//!
//! **From the last item to the first,** so that each finds what it left: an
//! original goes back to its own name, an image is withdrawn, a source that an
//! image replaced is put back in its place, and a folder that was made for
//! originals goes if it is empty. What each came to is recorded together with
//! reading the next few, so a conversion is never held whole, and one that is
//! interrupted again goes on where it was.
//!
//! **What is withdrawn is what was made.** An image is removed only while it holds
//! exactly the bytes that were published: a file that was saved over it is its
//! author's and stays. An original is never removed at all; where it cannot go
//! back, because something has its name, it stays where it is, protected, and is
//! looked at again.
//!
//! **An outcome nobody recorded** is found by looking. At most one call was under
//! way as a job ended, and it says by its item what may be where: a file whose
//! bytes are the recorded ones, or one in a slot that no other item names.

use std::time::{Duration, Instant};

use crate::filesystem::directory::remove_empty_child;
use crate::filesystem::movement::move_entry;
use crate::filesystem::read::EntryKind;
use crate::filesystem::removal::{self, Outcome as Removal};
use crate::filesystem::workspace::FsErrorKind;
use crate::generated::cleanup::{Cleaned, Compensation, Disposals, End, Rounds};
use crate::generated::registration::Settlement;
use crate::generated::{OutputResult, OutputState};
use crate::jobs::{Authority, IssueAction, IssueScope};
use crate::persistence::conversions::{Ended, Interrupted, Interruption, PAGE, Unreturned};
use crate::persistence::records::{ItemState, Phase};
use crate::persistence::registration::Extent;
use crate::recovery::Condition;

use super::*;

/// How long it goes on before it gives other work a turn.
const SLICE: Duration = Duration::from_millis(25);

/// What it holds at most: itself, and a few items with their paths.
pub(crate) const HELD_BYTES: u64 = std::mem::size_of::<Settling>() as u64
    + PAGE as u64 * (std::mem::size_of::<Unreturned>() as u64 + 3 * (MAX_PATH_BYTES as u64 + specification::ALLOCATION_OVERHEAD))
    + READ_BYTES as u64;
// A recovered entry's structure, which is the same for every kind, holds it.
const _: () = assert!(HELD_BYTES <= crate::generated::registration::RECOVERED_STRUCTURE_BYTES);

/// What a live conversion hands over to have taken back.
pub(crate) struct Parts {
    pub(crate) kind: &'static generated::Kind,
    pub(crate) operation: Operation,
    pub(crate) outputs: Vec<crate::generated::OutputResult>,
    pub(crate) request: Reservation,
    pub(crate) retained: Reservation,
    pub(crate) structure: Reservation,
    pub(crate) settlement: Settlement,
}

/// What a live conversion's result says beside what its records do.
struct Live {
    outputs: Vec<OutputResult>,
    settlement: Settlement,
    why: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Reads what the records say and closes the round.
    Examine,
    /// Records what the last items came to and reads the next.
    Page,
    /// Ends the operation, if nothing of it is left.
    End,
}

/// The names of the items that are worked on.
struct Page {
    project: String,
    root: String,
    directory: String,
    names: Names,
    items: Arc<Vec<Unreturned>>,
}

impl Footprint for Page {
    fn binding(&self) -> Binding<'_> {
        Binding { project: &self.project, root: &self.root, directory: &self.directory, names: self.names }
    }

    fn reads(&self, _: &str, _: bool, _: Names) -> bool {
        false
    }

    fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        self.items.iter().any(|item| visit(&item.path, true) || item.source.as_deref().is_some_and(|source| visit(source, true)))
    }

    /// All are held from the claim until it is given up.
    fn planned(&self, _: usize) -> Option<(&str, bool)> {
        None
    }

    fn hold_write(&self, _: &Engaged, _: usize, _: bool) {}

    fn release_reads(&self, _: &Engaged) {}
}

/// What a name holds, as it was found.
enum Holds {
    Nothing,
    /// A file, and whether it holds exactly what was recorded, with what it was
    /// told apart by as it was read.
    File { recorded: bool, seen: Seen },
    Other,
}

type Seen = (u64, u64, u64, i64, i64);

/// The recovery of one conversion, or the withdrawal of a live one, as the rest
/// of its job.
pub(crate) struct Settling {
    kind: &'static generated::Kind,
    operation: OperationId,
    generation: Arc<str>,
    authority: Option<Authority>,
    scope: Arc<Scope>,
    request: Option<Reservation>,
    retained: Option<Reservation>,
    /// For the shared cleanup of one that is registered or never began; `None`
    /// for a live one, which is neither.
    shared: Option<(Extent, Disposals)>,
    live: Option<Live>,
    step: Option<Step>,
    interrupted: Option<Box<Interruption>>,
    page: Arc<Vec<Unreturned>>,
    at: usize,
    /// The last item that was worked on.
    beyond: Option<u32>,
    endings: Vec<(u32, Ended)>,
    /// Every item was worked on, and what is left is the private directory.
    clearing: bool,
    /// What could not be put back or taken away, and whether the storage told
    /// why.
    left: Option<(Condition, bool)>,
    report: Option<Report>,
    structure: Option<Reservation>,
}

impl Settling {
    pub(crate) fn recovered(
        kind: &'static generated::Kind,
        operation: OperationId,
        authority: Authority,
        (scope, dispositions): (Arc<Scope>, Disposals),
        (request, retained): (Reservation, Reservation),
        extent: Extent,
        report: Report,
    ) -> Settling {
        Settling::of((kind, operation), authority, scope, (request, retained), (Some((extent, dispositions)), None), report, None)
    }

    /// Takes back what the live conversion `parts` did, for `why`, or for a stop.
    pub(crate) fn live(parts: Parts, why: Option<String>, report: Report) -> Box<Settling> {
        let Parts { kind, operation, outputs, request, retained, structure, settlement } = parts;
        let id = operation.id().clone();
        // Its private directory is opened again by its recorded name.
        let (scope, _, dir, authority) = operation.into_cleanup();
        drop(dir);
        let live = Live { outputs, settlement, why };
        Box::new(Settling::of((kind, id), authority, scope, (request, retained), (None, Some(live)), report, Some(structure)))
    }

    fn of(
        (kind, operation): (&'static generated::Kind, OperationId),
        authority: Authority,
        scope: Arc<Scope>,
        (request, retained): (Reservation, Reservation),
        (shared, live): (Option<(Extent, Disposals)>, Option<Live>),
        report: Report,
        structure: Option<Reservation>,
    ) -> Settling {
        Settling {
            kind,
            generation: Arc::from(authority.generation()),
            operation,
            authority: Some(authority),
            scope,
            request: Some(request),
            retained: Some(retained),
            shared,
            live,
            step: None,
            interrupted: None,
            page: Arc::default(),
            at: 0,
            beyond: None,
            endings: Vec::new(),
            clearing: false,
            left: None,
            report: Some(report),
            structure,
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
        let why = format!("{}: {why}", self.kind.label);
        self.end(execution, End::Withheld(why), None)
    }

    /// Ends with what is established, and tells it.
    fn end(mut self: Box<Self>, execution: &Execution<'_>, end: End, condition: Option<Condition>) -> Next {
        execution.release_footprint();
        let Some(report) = self.report.take() else { return Next::Done(Err("the recovery's result was already delivered".to_owned())) };
        drop(self.authority.take());
        let structure = self.structure.take().or_else(|| {
            let mut retained = self.retained.take()?;
            let held = retained.holds(Resource::Structures);
            (!held.is_zero()).then(|| retained.split(Resource::Structures, held).ok()).flatten()
        });
        let settled = matches!(end, End::Settled { .. } | End::AlreadySettled(_));
        let (outputs, registration, why) = match self.live.take() {
            None => (None, Settlement::NotRequired, None),
            Some(Live { mut outputs, settlement, why }) => {
                for output in outputs.iter_mut().filter(|output| matches!(output.state, OutputState::Published | OutputState::Replaced)) {
                    // What is not known to be taken back is told as that.
                    output.state = if settled { OutputState::NotPublished } else { OutputState::Uncertain };
                }
                // A stop that took everything back is a stop.
                let why = why.or_else(|| (!settled).then(|| "stopped".to_owned()));
                let why = why.map(|why| if settled { why } else { format!("{why}; what the {} did is not all taken back, which its recovery goes on with", noun(self.kind.label)) });
                (Some(outputs), settlement, why)
            }
        };
        let cleaned = Cleaned {
            kind: self.kind,
            operation: self.operation.clone(),
            registration,
            outputs,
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
        let reported = report(execution, cleaned);
        Next::Done(match (why, reported) {
            (Some(why), Err(reported)) => Err(format!("{why}; {reported}")),
            (Some(why), Ok(())) => Err(why),
            (None, reported) => reported,
        })
    }

    /// Goes on with what the records say of the conversion.
    fn examined(mut self: Box<Self>, execution: &Execution<'_>, interrupted: Interrupted) -> Next {
        let interrupted = match interrupted {
            Interrupted::Withdrawn(interrupted) => interrupted,
            Interrupted::Unknown(why) => return self.withheld(execution, why),
            Interrupted::Shared => return self.shared(execution),
        };
        if self.scope.project_id() != Some(interrupted.project) || self.scope.directory() != Some(&interrupted.directory) {
            return self.withheld(execution, "the project's directory is not the one it was made in");
        }
        match project_marker(self.scope.root()) {
            Ok(Ok(token)) if token == interrupted.owner => {}
            Ok(_) => return self.withheld(execution, "the project's directory is not proven the one it was made in"),
            Err(_) => return self.end(execution, End::Unavailable("the project's directory does not answer".to_owned()), None),
        }
        self.interrupted = Some(interrupted);
        self.send(execution, Step::Page)
    }

    /// One that is registered, or changed nothing, is cleaned up as every
    /// generated operation is.
    fn shared(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let (Some((extent, dispositions)), Some(authority), Some(request), Some(retained), Some(report)) =
            (self.shared.take(), self.authority.take(), self.request.take(), self.retained.take(), self.report.take())
        else {
            return self.withheld(execution, "its records say that it is not to be taken back");
        };
        let next = crate::recovery::generated::recovering(
            self.kind,
            self.operation.clone(),
            authority,
            (request, retained),
            Some(extent),
            (Arc::clone(&self.scope), dispositions),
            report,
        );
        Next::Await(next, Wait::Yield)
    }

    /// Works on the items that were read, for as long as other work can wait.
    fn go_on(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let until = Instant::now() + SLICE;
        if self.clearing {
            return self.clear(execution, until);
        }
        let page = Arc::clone(&self.page);
        while let Some(item) = page.get(self.at) {
            if Instant::now() >= until {
                return Next::Await(self, Wait::Yield);
            }
            let scope = IssueScope {
                generation: self.generation.to_string(),
                operation: self.operation.as_str().to_owned(),
                first: item.ordinal as usize,
                count: 1,
                action: IssueAction::Effect,
            };
            let Ok(issue) = execution.issue(scope) else { return self.end(execution, End::Stopped, None) };
            let ended = match self.take_back(item) {
                Ok(ended) => ended,
                Err(error) => {
                    self.left = Some((Condition::Unavailable(error.to_string()), false));
                    Ended::Astray(error.to_string())
                }
            };
            drop(issue);
            if let Ended::Astray(why) = &ended
                && self.left.is_none()
            {
                let condition = Condition::RestorationRefused { ordinal: item.ordinal, path: item.path.clone(), error: why.clone() };
                self.left = Some((condition, true));
            }
            self.endings.push((item.ordinal, ended));
            self.at += 1;
        }
        self.beyond = page.last().map(|item| item.ordinal);
        if self.live.is_none() {
            execution.release_footprint();
        }
        self.send(execution, Step::Page)
    }

    /// Undoes what `item` did, whatever of it was done. An error is of storage
    /// that did not tell.
    fn take_back(&self, item: &Unreturned) -> Result<Ended, FsError> {
        let root = self.scope.root();
        match item.effect {
            Effect::Publish | Effect::Replace => {
                if let Holds::File { recorded: true, seen } = holds(root, &item.path, item.holds.as_ref())? {
                    let same = |found: &rustix::fs::Stat| {
                        let now = (found.st_dev, found.st_ino, found.st_size as u64, found.st_mtime, found.st_mtime_nsec as i64);
                        if now == seen { Ok(()) } else { Err(FsError::new(FsErrorKind::Changed, "it changed after it was read".to_owned())) }
                    };
                    match removal::remove_file_checked(root, &item.path, same, || Flow::Continue).outcome {
                        Removal::Complete | Removal::Absent(_) => {}
                        Removal::Stopped => return Err(FsError::new(FsErrorKind::Io, "its removal was stopped".to_owned())),
                        // A share may have done it and lost the answer.
                        Removal::Failed(error) => match holds(root, &item.path, item.holds.as_ref())? {
                            Holds::File { recorded: true, .. } if crate::recovery::not_answering(error.kind) => return Err(error),
                            Holds::File { recorded: true, .. } => return Ok(Ended::Astray(format!("the image could not be removed: {error}"))),
                            _ => {}
                        },
                    }
                }
                Ok(Ended::Returned)
            }
            Effect::Capture => self.put_back(item),
            Effect::Move => self.move_back(item),
            Effect::CreateDirectory => {
                let (above, name) = match item.path.rsplit_once('/') {
                    None => (None, item.path.as_str()),
                    Some((above, name)) => match root.open_directory_nofollow(above) {
                        Ok(above) => (Some(above), name),
                        Err(error) if error.kind == FsErrorKind::Missing => return Ok(Ended::Returned),
                        Err(error) => return Err(error),
                    },
                };
                match remove_empty_child(above.as_ref().unwrap_or(root), name) {
                    Ok(_) => Ok(Ended::Returned),
                    // It goes once the original that could not leave it has.
                    Err(error) if error.kind == FsErrorKind::NotEmpty && self.left.is_some() => {
                        Ok(Ended::Astray("the folder still holds what could not go back".to_owned()))
                    }
                    // Something was put there since, which makes it its own.
                    Err(error) if matches!(error.kind, FsErrorKind::NotEmpty | FsErrorKind::WrongType | FsErrorKind::Link) => Ok(Ended::Returned),
                    Err(error) => Err(error),
                }
            }
            Effect::Copy | Effect::Remove => Ok(Ended::Astray(format!("a {} does nothing of the kind", noun(self.kind.label)))),
        }
    }

    /// Puts a source back that was taken out of its place.
    fn put_back(&self, item: &Unreturned) -> Result<Ended, FsError> {
        let root = self.scope.root();
        let private = self.private()?;
        let kept = match &private {
            Some(private) => kept_at(private, item)?,
            None => None,
        };
        let public = holds(root, &item.path, None)?;
        match (private.as_ref().zip(kept), public) {
            (Some((private, kept)), Holds::Nothing) => returned(private, &kept, root, &item.path),
            (Some(_), _) => Ok(Ended::Astray("something else has the name of the original, which is kept".to_owned())),
            // It never left, or was put back before that was recorded.
            (None, Holds::File { .. }) => Ok(Ended::Returned),
            // There was nothing to take out.
            (None, _) if item.state == ItemState::NotApplied => Ok(Ended::Returned),
            (None, _) => Ok(Ended::Astray("the original is in neither place".to_owned())),
        }
    }

    /// Moves an original back from where it was moved to.
    fn move_back(&self, item: &Unreturned) -> Result<Ended, FsError> {
        let root = self.scope.root();
        let Some(source) = item.source.as_deref() else { return Ok(Ended::Astray("its movement names no source".to_owned())) };
        let applied = item.state == ItemState::Applied;
        match (holds(root, &item.path, item.holds.as_ref())?, holds(root, source, item.holds.as_ref())?) {
            // Nothing but this conversion writes there while it is recorded, so
            // whatever the file holds by now, it is the one that was moved.
            (Holds::File { recorded, .. }, Holds::Nothing) if recorded || applied => returned(root, &item.path, root, source),
            (_, Holds::File { recorded: true, .. }) => Ok(Ended::Returned),
            (Holds::File { recorded, .. }, _) if recorded || applied => {
                Ok(Ended::Astray("something else has the name of the original, which is where it was moved to".to_owned()))
            }
            (_, Holds::File { .. }) => Ok(Ended::Returned),
            _ => Ok(Ended::Astray("the original is in neither place".to_owned())),
        }
    }

    /// The operation's private directory, if it is there. Its recorded name is
    /// its own: nothing was done before it was made.
    fn private(&self) -> Result<Option<ContainedRoot>, FsError> {
        let Some(interrupted) = self.interrupted.as_ref() else { return Ok(None) };
        match self.scope.native().root()?.open_directory_nofollow(&interrupted.record.private_dir) {
            Ok(private) => Ok(Some(private)),
            Err(error) if error.kind == FsErrorKind::Missing => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Takes the private directory away with what is left in it, once every
    /// original is back: images that were staged, and empty slots.
    fn clear(mut self: Box<Self>, execution: &Execution<'_>, until: Instant) -> Next {
        let Some(interrupted) = self.interrupted.as_ref().filter(|_| self.left.is_none()) else { return self.send(execution, Step::End) };
        let name = &interrupted.record.private_dir;
        let decide = || if Instant::now() < until { Flow::Continue } else { Flow::Stop };
        let cleared = self.scope.native().root().map(|native| removal::remove_tree(&native, name, decide).outcome);
        match cleared {
            Ok(Removal::Complete | Removal::Absent(_)) => {}
            Ok(Removal::Stopped) => return Next::Await(self, Wait::Yield),
            Ok(Removal::Failed(error)) | Err(error) => {
                let told = !crate::recovery::not_answering(error.kind);
                self.left = Some((Condition::Residue(format!("{name}: {error}")), told));
            }
        }
        self.send(execution, Step::End)
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let Some(step) = self.step.take() else { return Next::Done(Err("a write completed that the recovery did not wait for".to_owned())) };
        self.request = Some(written.reservation);
        let decision = match written.outcome {
            WriteOutcome::Committed(decision) => decision,
            outcome => {
                let (recoverable, detail) = match outcome {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => (fault.class.recoverable(), fault.detail),
                    other => (true, format!("{other:?}")),
                };
                let condition = Condition::DatabaseFailure { failure: "unrecorded", recoverable, detail };
                return self.end(execution, End::Unresolved, Some(condition));
            }
        };
        match step {
            Step::Examine => match decision.take::<Interrupted>() {
                Some(interrupted) => self.examined(execution, interrupted),
                None => self.withheld(execution, "nothing was decided"),
            },
            Step::Page => match decision.take::<Vec<Unreturned>>() {
                Some(items) => self.turned(execution, items),
                None => self.withheld(execution, "nothing was decided"),
            },
            Step::End => match (decision.take::<Option<&'static str>>(), self.left.take()) {
                (Some(Some(outcome)), _) => self.end(execution, End::Settled { outcome, replayed: false }, None),
                (Some(None), Some((condition, true))) => self.end(execution, End::Unresolved, Some(condition)),
                (Some(None), Some((condition, false))) => {
                    let why = "the storage did not tell what is there, or did not do what it was asked".to_owned();
                    self.end(execution, End::Unavailable(why), Some(condition))
                }
                _ => self.withheld(execution, "nothing was decided"),
            },
        }
    }

    /// Goes on with the next items, whose names are claimed unless the live
    /// conversion holds them already.
    fn turned(mut self: Box<Self>, execution: &Execution<'_>, items: Vec<Unreturned>) -> Next {
        self.endings = Vec::with_capacity(items.len());
        self.at = 0;
        if items.is_empty() {
            self.clearing = true;
            return self.go_on(execution);
        }
        self.page = Arc::new(items);
        let Some(interrupted) = self.interrupted.as_ref() else { return self.withheld(execution, "it was not examined") };
        if self.live.is_none() {
            let claim = Page {
                project: interrupted.project.to_string(),
                root: self.scope.root_label().to_owned(),
                directory: interrupted.directory.clone(),
                names: self.scope.names(),
                items: Arc::clone(&self.page),
            };
            if !execution.engage(Arc::new(claim), &crate::ownership::recovery::grant(interrupted.project)) {
                let detail = "other work has its files; a later check looks at it again".to_owned();
                return self.end(execution, End::Unresolved, Some(Condition::Deferred { detail, never: false }));
            }
        }
        self.go_on(execution)
    }
}

/// What `path` holds, and, of a file, whether it is what was `recorded` of it.
fn holds(root: &ContainedRoot, path: &str, recorded: Option<&(String, u64)>) -> Result<Holds, FsError> {
    let mut file = match root.open_regular_file_nofollow(path) {
        Ok(file) => file.into_std(),
        Err(error) if error.kind == FsErrorKind::Missing => return Ok(Holds::Nothing),
        Err(error) if matches!(error.kind, FsErrorKind::WrongType | FsErrorKind::Link) => return Ok(Holds::Other),
        Err(error) => return Err(error),
    };
    let io = |error| workspace::classify(format_args!("read {path}"), error);
    let metadata = file.metadata().map_err(io)?;
    let seen = (metadata.dev(), metadata.ino(), metadata.len(), metadata.mtime(), metadata.mtime_nsec());
    let recorded = match recorded {
        Some((sha256, bytes)) if *bytes == metadata.len() => {
            digest(&mut file, &|| false).map_err(io)?.is_some_and(|(found, _)| generated::hex(&found) == *sha256)
        }
        _ => false,
    };
    Ok(Holds::File { recorded, seen })
}

/// Where in the operation's `private` directory the file is that `item` took
/// out, if it is there: in its recorded slot, or, for a call whose outcome was
/// not recorded, in one that holds a file of its name and no item names.
fn kept_at(private: &ContainedRoot, item: &Unreturned) -> Result<Option<String>, FsError> {
    let name = item.path.rsplit('/').next().unwrap_or(&item.path);
    let held = |slot: &str| {
        let path = format!("{slot}/{name}");
        match holds(private, &path, None)? {
            Holds::File { .. } => Ok(Some(path)),
            _ => Ok(None),
        }
    };
    if let Some(slot) = &item.slot {
        return held(slot);
    }
    for entry in private.entries()? {
        let entry = entry?;
        let Some(slot) = entry.name().to_str().filter(|slot| entry.kind() == EntryKind::Directory && !item.others.iter().any(|other| other == slot)) else {
            continue;
        };
        if let Some(path) = held(slot)? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Moves the file `from` back `to` its name, which nothing has.
fn returned(from_root: &ContainedRoot, from: &str, to_root: &ContainedRoot, to: &str) -> Result<Ended, FsError> {
    match move_entry(from_root, from, to_root, to, EntryKind::File, || Flow::Continue) {
        Ok(Some(_)) => Ok(Ended::Returned),
        Ok(None) => Ok(Ended::Astray("its movement was stopped".to_owned())),
        // A share may have done it and lost the answer.
        Err(error) => match (holds(from_root, from, None)?, holds(to_root, to, None)?) {
            (Holds::Nothing, Holds::File { .. }) => Ok(Ended::Returned),
            _ if crate::recovery::not_answering(error.kind) => Err(error),
            _ => Ok(Ended::Astray(format!("the original could not be put back: {error}"))),
        },
    }
}

impl Continuation for Settling {
    fn kind(&self) -> &'static str {
        self.kind.operation
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(Arc::clone(&self.generation)),
            operation: Some(self.operation.as_str().into()),
            phase: match self.step {
                Some(Step::Examine) => "conversion_examine",
                Some(Step::Page) => "conversion_page",
                Some(Step::End) => "conversion_end",
                None => "conversion_withdraw",
            },
            item: self.page.get(self.at).map(|item| u64::from(item.ordinal)),
        }
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started | Completion::Resumed if self.interrupted.is_none() => self.send(execution, Step::Examine),
            Completion::Resumed => self.go_on(execution),
            Completion::Written(written) => self.written(execution, written),
            _ => self.end(execution, End::Stopped, None),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let id = &self.operation;
        Ok(match self.step.ok_or_else(|| PersistenceError::Conflict("the recovery has nothing to write".to_owned()))? {
            Step::Examine => Decision::new(w.withdraw_conversion(id)?),
            Step::Page => {
                w.end_items(id, &self.endings)?;
                Decision::new(w.unreturned_items(id, self.beyond)?)
            }
            Step::End => Decision::new(w.end_withdrawal(id, self.left.is_some())?),
        })
    }
}
