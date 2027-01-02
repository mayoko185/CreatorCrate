//! What an interruption left of work on the files of several assets.
//!
//! **Taken back.** Unless its assets are deleted already, the records say of a
//! batch what they said before it began. So whatever it was doing, and however
//! far it came, each of its files goes back to where they say it is, from the
//! last step to the first; a copy goes away. Nothing is registered here that
//! nobody was told of. What cannot go back stays protected where it is and is
//! looked at again, and holds up no other file of the batch. A private directory
//! that alone is left protects nothing: taking it away is tried again a few times,
//! and then where the user asks or a session begins.
//!
//! **Finished.** Where the assets are deleted, their files go for good.
//!
//! **A page at a time.** What each file came to is recorded together with
//! reading the next page, so the whole of a batch is never held, and what was
//! done for one page is not done again. The names of a page are claimed while it
//! is worked on, as the batch claimed them.

use std::sync::Arc;
use std::time::Instant;

use super::{KIND, Settling};
use crate::assets::batch::{SLICE, back};
use crate::assets::storage::{self, Cleared, Discarded};
use crate::durable::Names;
use crate::filesystem::workspace::Flow;
use crate::generated::cleanup::End;
use crate::jobs::authority::{Binding, Engaged, Footprint};
use crate::jobs::{Completion, Continuation, Decision, Execution, Identity, Next, Wait, WriteClass, WriteOutcome, Written};
use crate::persistence::PersistenceError;
use crate::persistence::assets::Ending;
use crate::persistence::assets::batch::{Interruption, Kind, Leg, Unreturned};
use crate::persistence::records::Write;
use crate::recovery::Condition;

/// The claim of the names of one page.
struct Page {
    project: String,
    root: String,
    directory: String,
    names: Names,
    files: Arc<Vec<Unreturned>>,
}

impl Footprint for Page {
    fn binding(&self) -> Binding<'_> {
        Binding { project: &self.project, root: &self.root, directory: &self.directory, names: self.names }
    }

    fn reads(&self, _: &str, _: bool, _: Names) -> bool {
        false
    }

    fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        self.files.iter().any(|file| visit(&file.from, true) || visit(&file.to, true))
    }

    fn planned(&self, _: usize) -> Option<(&str, bool)> {
        None
    }

    fn hold_write(&self, _: &Engaged, _: usize, _: bool) {}

    fn release_reads(&self, _: &Engaged) {}
}

/// The write a [`Returning`] waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Records what the last page came to and reads the next.
    Page,
    /// Ends the operation if it can end.
    End,
}

/// The recovery of a batch, which goes on from [`Settling`] in the same job.
pub(super) struct Returning {
    base: Box<Settling>,
    interrupted: Interruption,
    step: Option<Step>,
    page: Arc<Vec<Unreturned>>,
    at: usize,
    /// The last item of the page before.
    beyond: Option<u32>,
    endings: Vec<(u32, Ending)>,
    /// Every page was worked on, and what is left is the private directory.
    clearing: bool,
    /// A file is left that a later check looks at again.
    left: bool,
    /// What became of the private directory.
    cleared: Cleared,
}

impl Returning {
    pub(super) fn begin(base: Box<Settling>, execution: &Execution<'_>, interrupted: Interruption) -> Next {
        let base = match base.proven(execution, (interrupted.project, &interrupted.directory, &interrupted.owner)) {
            Ok(base) => base,
            Err(ended) => return ended,
        };
        let this = Returning {
            base,
            interrupted,
            step: None,
            page: Arc::default(),
            at: 0,
            beyond: None,
            endings: Vec::new(),
            clearing: false,
            left: false,
            cleared: Cleared::Unknown,
        };
        Box::new(this).send(execution, Step::Page)
    }

    fn send(mut self: Box<Self>, execution: &Execution<'_>, step: Step) -> Next {
        let Some(reservation) = self.base.request.take() else {
            return self.base.withheld(execution, "the recovery holds no database request unit");
        };
        self.step = Some(step);
        Next::Await(self, Wait::Write { class: WriteClass::Settlement, reservation })
    }

    /// Works on the files of the page, for as long as other work can wait.
    fn go_on(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let until = Instant::now() + SLICE;
        if self.clearing {
            return self.clear(execution, until);
        }
        let page = Arc::clone(&self.page);
        while let Some(file) = page.get(self.at) {
            if Instant::now() >= until {
                return Next::Await(self, Wait::Yield);
            }
            let Some(ending) = self.base.issued(execution, file.ordinal, || self.resolve(file)) else {
                return self.base.end(execution, End::Stopped, None);
            };
            if self.interrupted.registered {
                self.left |= ending != Ending::Undone;
            } else {
                self.left |= ending == Ending::Astray;
                self.endings.push((file.ordinal, ending));
            }
            self.at += 1;
        }
        self.beyond = page.last().map(|file| file.ordinal);
        execution.release_footprint();
        self.send(execution, Step::Page)
    }

    /// Has one file be where the records say, or be gone if they say nothing of
    /// it any more.
    fn resolve(&self, file: &Unreturned) -> Ending {
        let root = self.base.scope.root();
        if self.interrupted.registered {
            let gone = file.file.as_ref().map(|facts| storage::discard(root, &file.to, facts));
            return if gone == Some(Discarded::Gone) { Ending::Undone } else { Ending::Astray };
        }
        let aside = self.interrupted.kind.aside(&self.base.operation);
        let private = |name: &str| name.strip_prefix(aside.as_str()).is_some_and(|rest| rest.starts_with('/'));
        if self.interrupted.kind == Kind::Copy {
            // What it was copied from is as it was; the copy is made under its
            // private name.
            let stage = crate::persistence::assets::batch::private(&aside, file.ordinal);
            return back(root, Kind::Copy, (&stage, &file.to), Leg::Back, file.file.as_ref());
        }
        let leg = match (private(&file.from), private(&file.to)) {
            (true, _) => Leg::Back,
            (_, true) => Leg::Aside,
            _ => Leg::Whole,
        };
        back(root, self.interrupted.kind, (&file.from, &file.to), leg, file.file.as_ref())
    }

    /// Takes the private directory away, with the copies that are left in it.
    fn clear(mut self: Box<Self>, execution: &Execution<'_>, until: Instant) -> Next {
        let aside = self.interrupted.kind.aside(&self.base.operation);
        let decide = || if Instant::now() < until { Flow::Continue } else { Flow::Stop };
        match storage::clear_aside(self.base.scope.root(), &aside, self.interrupted.kind == Kind::Copy, decide) {
            None => Next::Await(self, Wait::Yield),
            Some(cleared) => {
                self.cleared = cleared;
                self.send(execution, Step::End)
            }
        }
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let Some(step) = self.step.take() else { return Next::Done(Err("a write completed that the recovery did not wait for".to_owned())) };
        let Written { outcome, reservation, .. } = written;
        self.base.request = Some(reservation);
        let decision = match outcome {
            WriteOutcome::Committed(decision) => decision,
            other => return self.base.unrecorded(execution, other),
        };
        match step {
            Step::Page => match decision.take::<Vec<Unreturned>>() {
                Some(page) if page.is_empty() => {
                    self.clearing = true;
                    self.go_on(execution)
                }
                Some(page) => {
                    self.page = Arc::new(page);
                    (self.at, self.endings) = (0, Vec::with_capacity(self.page.len()));
                    let claim = Page {
                        project: self.interrupted.project.to_string(),
                        root: self.base.scope.root_label().to_owned(),
                        directory: self.interrupted.directory.clone(),
                        names: self.base.scope.names(),
                        files: Arc::clone(&self.page),
                    };
                    if !execution.engage(Arc::new(claim), &crate::ownership::recovery::grant(self.interrupted.project)) {
                        return self.base.deferred(execution);
                    }
                    self.go_on(execution)
                }
                None => self.base.withheld(execution, "nothing was decided"),
            },
            Step::End => match decision.take::<Option<&'static str>>() {
                Some(Some(outcome)) => self.base.end(execution, End::Settled { outcome, replayed: false }, None),
                // No file waits any more, and the storage answers. Taking that for
                // storage that does not would try again for as long as it lasts.
                Some(None) if !self.left && self.cleared == Cleared::Refused => {
                    let aside = self.interrupted.kind.aside(&self.base.operation);
                    let residue = Condition::Residue(format!("{aside}: the private directory could not be taken away; no file of the project waits for it"));
                    self.base.end(execution, End::Unresolved, Some(residue))
                }
                Some(None) => self.base.unavailable(execution, "a file could not be put back or taken away"),
                None => self.base.withheld(execution, "nothing was decided"),
            },
        }
    }
}

impl Continuation for Returning {
    fn kind(&self) -> &'static str {
        KIND.operation
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(Arc::clone(&self.base.generation)),
            operation: Some(self.base.operation.as_str().into()),
            phase: match self.step {
                Some(Step::Page) => "asset_batch_page",
                Some(Step::End) => "asset_batch_end",
                None => "asset_batch_recover",
            },
            item: None,
        }
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Resumed => self.go_on(execution),
            Completion::Written(written) => self.written(execution, written),
            _ => self.base.end(execution, End::Stopped, None),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let id = &self.base.operation;
        Ok(match self.step.ok_or_else(|| PersistenceError::Conflict("the recovery has nothing to write".to_owned()))? {
            Step::Page => {
                w.end_asset_steps(id, &self.endings, Some("resolved after an interruption"))?;
                Decision::new(w.unreturned_asset_files(id, self.interrupted.registered, self.beyond)?)
            }
            Step::End => {
                let ended = w.end_asset_batch(id, self.left || self.cleared != Cleared::Gone)?;
                if let Some(outcome) = ended {
                    w.log_batch_resolved(&self.interrupted, outcome);
                }
                Decision::new(ended)
            }
        })
    }
}

#[cfg(test)]
mod tests;
