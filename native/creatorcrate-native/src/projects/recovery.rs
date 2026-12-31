//! What an interruption left of a project's creation, relocation or deletion.
//!
//! The records say what was about to be done, and the project's own record, which
//! changes in the operation's last transaction alone, whether it was done. The
//! rest is only ever put back, never carried on: a creation without its project
//! is taken away, a moved directory whose project records the old name goes
//! back there. A deleted project's directory alone is removed further, as
//! nothing is left it could be put back for.
//!
//! **Who does it.** The session itself, before adoption and cleanup look at the
//! projects (`crate::ownership::background`), in the job of that run. It owns
//! the operation meanwhile, so a live one is never touched, reads its record
//! again once it does, and claims the project's storage as the operation did.
//!
//! **What is not resolved** stays recorded, and protects the project's directory
//! from being moved or deleted, until storage tells more: it is looked at again
//! with whatever adoption still has to look at. One whose own job could not put
//! the directory back is looked at by the first run of a session alone, so that
//! what its requester was told, that nothing is tried again, holds until the
//! application is started again.
//!
//! **Another generation.** A record a Restore brought back tells of storage as
//! it was in another database. A directory is still put back for the project
//! that is bound to its token, which harms nothing, but nothing is taken away or
//! removed.

use serde_json::json;

use super::storage::{self, Cleared, Found, Moved, Removed};
use crate::filesystem::workspace::{ContainedRoot, Flow};
use crate::persistence::projects::{CLEANUP_INCOMPLETE, COMPENSATED, COMPLETED, Interrupted, KEPT, Kind, Recorded, Told};
use crate::persistence::records::{ItemState, Write};
use crate::persistence::PersistenceError;

/// What became of an interrupted operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Resolved {
    /// Everything is as it was before it.
    Undone,
    /// It is done.
    Completed,
    /// The project is deleted; its directory, or a part of it, is left.
    Left,
    /// What is there is not recognized as the operation's, or not only its.
    Kept,
    /// Storage does not tell enough yet.
    Later,
}

/// Puts back, or finishes, what `interrupted` left in the projects root.
/// `stop` ends the removal of a deleted project's directory.
pub(crate) fn resolve(projects: &ContainedRoot, interrupted: &Interrupted, stop: &dyn Fn() -> bool) -> Resolved {
    if projects.check_present().is_err() {
        return Resolved::Later;
    }
    let Interrupted { kind, current, token, from, to, staged, recorded, held, .. } = interrupted;
    let bound = |recorded: &Recorded, directory: &str| {
        recorded.directory.as_deref() == Some(directory) && recorded.owner.as_ref().is_some_and(|(owner, bound)| *bound && owner == token)
    };
    match (kind, from, recorded) {
        // The project appears with the end of its operation, never before it.
        (Kind::Creation, ..) if *held || !current => Resolved::Kept,
        (Kind::Creation, ..) => match storage::unmake(projects, staged, to, token) {
            Cleared::Gone => Resolved::Undone,
            Cleared::Kept => Resolved::Kept,
            Cleared::Later => Resolved::Later,
        },
        (_, Some(from), Some(recorded)) if bound(recorded, from) => put_back(projects, from, to, token),
        (Kind::Deletion, Some(_), None) if !*held => remove(projects, to, token, *current, stop),
        _ => Resolved::Kept,
    }
}

fn put_back(projects: &ContainedRoot, from: &str, to: &str, token: &str) -> Resolved {
    match storage::settled(projects, from, to, token) {
        Moved::Here { .. } => Resolved::Undone,
        Moved::There => match storage::relocate(projects, to, from, token) {
            Moved::There => Resolved::Undone,
            _ => Resolved::Later,
        },
        Moved::Unclear => Resolved::Later,
    }
}

fn remove(projects: &ContainedRoot, aside: &str, token: &str, current: bool, stop: &dyn Fn() -> bool) -> Resolved {
    match storage::look(projects, aside, token) {
        Found::Absent => return Resolved::Completed,
        Found::Unknown => return Resolved::Later,
        Found::Other => return Resolved::Left,
        Found::Ours | Found::Unmarked if !current => return Resolved::Left,
        Found::Ours | Found::Unmarked => {}
    }
    match storage::remove(projects, aside, token, false, || if stop() { Flow::Stop } else { Flow::Continue }) {
        Removed::Whole => Resolved::Completed,
        Removed::Stopped => Resolved::Later,
        Removed::Incomplete => Resolved::Left,
    }
}

impl Write<'_> {
    /// Records what became of `interrupted`. What is to be looked at again is
    /// left as it is.
    pub(crate) fn settle_interrupted(&self, interrupted: &Interrupted, resolved: Resolved) -> Result<(), PersistenceError> {
        let (state, outcome) = match resolved {
            Resolved::Undone => (ItemState::NotApplied, COMPENSATED),
            Resolved::Completed => (ItemState::Applied, COMPLETED),
            Resolved::Left => (ItemState::Applied, CLEANUP_INCOMPLETE),
            Resolved::Kept => (ItemState::Uncertain, KEPT),
            Resolved::Later => return Ok(()),
        };
        self.settle_project(&interrupted.id, state, outcome, Some("resolved after an interruption"))?;
        if resolved == Resolved::Completed {
            self.log_deleted(interrupted.project);
        }
        let clean = matches!(resolved, Resolved::Undone | Resolved::Completed);
        self.log_project(&Told {
            level: if clean { "info" } else { "warn" },
            kind: "diagnostic",
            event: "project.interruption.resolved",
            message: if clean {
                "An interrupted project operation was resolved."
            } else {
                "An interrupted project operation left a directory in the projects folder."
            },
            project: interrupted.project,
            context: &json!({
                "operation": interrupted.kind.label(), "outcome": outcome,
                "directory": if clean { None } else { Some(&interrupted.to) },
            }),
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests;
