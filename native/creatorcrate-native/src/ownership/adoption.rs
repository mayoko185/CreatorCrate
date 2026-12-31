//! The adoption of projects older than the ownership marker (PM-1C1): a
//! project that has a directory but no ownership is bound to it where existing
//! evidence proves the two belong together, and a binding an interruption left
//! pending is completed. Nothing else is repaired or replaced.
//!
//! **Proof.** The one accepted fact is that the directory's legacy manifest
//! names the project ([`super::manifest::evidence`]). The directory's name, its
//! contents, its times and its file ID prove nothing. A pending token whose
//! marker is already there needs no manifest: the token is random and only this
//! protocol writes it.
//!
//! **Order.** Proof, the token pending, the marker created exclusively and read
//! back, the token bound: each its own transaction or its own look at storage
//! ([`super::background`] carries them out). An existing valid marker is never
//! replaced; without a row its token is taken over. A bound project is only
//! looked at while the one pass goes over every project, and never repaired.

use super::entry::Uncreated;
use super::manifest::{self, Proof};
use super::marker::{self, Marker};
use super::{Directory, Finding, Standing, reason};
use crate::filesystem::workspace::ContainedRoot;
use crate::persistence::ownership::{Outcome, Row, Subject};

/// What a project needs next.
pub(super) enum Decided {
    /// Nothing but its record, with the token bound that is pending.
    Settle(Outcome, Option<String>),
    /// Its token recorded as pending first.
    Keep(Binding),
    /// Its marker, for the token that is pending.
    Publish(Binding),
}

/// A binding under way: held between its steps, so that all of them are about
/// the same open directory.
pub(super) struct Binding {
    pub(super) token: String,
    directory: Directory,
    /// Whether the marker is still to be created.
    create: bool,
    outcome: Outcome,
}

/// What came of a step that may have to be decided afresh.
pub(super) enum Stepped {
    Settle(Outcome, Option<String>),
    Again,
}

impl From<Finding> for Outcome {
    fn from(finding: Finding) -> Outcome {
        match finding {
            Finding::Later(reason) => Outcome::Retryable(reason),
            Finding::Decide(reason) => Outcome::RecoveryRequired(reason),
        }
    }
}

fn proof(directory: &Directory, project: i64) -> Result<(), Outcome> {
    Err(Outcome::RecoveryRequired(match manifest::evidence(directory, project) {
        Proof::Names => return Ok(()),
        Proof::Unavailable => return Err(Outcome::Retryable("manifest-unavailable")),
        Proof::NamesAnother => "manifest-project-mismatch",
        Proof::Missing => "manifest-missing",
        Proof::Unsafe => "manifest-unsafe",
        Proof::Malformed => "manifest-malformed",
        Proof::Unsupported => "manifest-unsupported",
    }))
}

/// Looks at the directory and the marker of `subject` and decides what it
/// needs. Writes nothing.
pub(super) fn decide(projects: &ContainedRoot, subject: &Subject) -> Decided {
    decided(projects, subject).unwrap_or_else(|outcome| Decided::Settle(outcome, None))
}

fn decided(projects: &ContainedRoot, subject: &Subject) -> Result<Decided, Outcome> {
    let required = |reason| Err(Outcome::RecoveryRequired(reason));
    let settled = |outcome| Ok(Decided::Settle(outcome, None));
    let Some(name) = &subject.directory else {
        return if subject.row.is_some() { required(reason::WITHOUT_DIRECTORY) } else { settled(Outcome::NotRequired) };
    };
    let directory = Directory::open(projects, subject.project, name)?;
    let marker = marker::read(&directory);
    if matches!(marker, Marker::Unavailable | Marker::Detached) {
        return Err(Outcome::Retryable(reason::MARKER_UNAVAILABLE));
    }
    let binding = |token: String, directory, create, outcome| Binding { token, directory, create, outcome };
    match (&subject.row, marker) {
        (_, Marker::Unavailable | Marker::Detached) => Err(Outcome::Retryable(reason::MARKER_UNAVAILABLE)),

        (Some(Row { token, bound: true }), Marker::Valid(found, _)) if found == *token => settled(Outcome::Bound),
        (Some(Row { bound: true, .. }), Marker::Valid(..)) => required("bound-marker-mismatch"),
        (Some(Row { bound: true, .. }), Marker::Missing) => required("bound-marker-missing"),
        (Some(Row { bound: true, .. }), Marker::Malformed(_)) => required("bound-marker-malformed"),
        (Some(Row { bound: true, .. }), Marker::Unsafe) => required("bound-marker-unsafe"),

        // Interrupted once the marker was there: only the binding is left.
        (Some(Row { token, .. }), Marker::Valid(found, _)) if found == *token => Ok(Decided::Settle(Outcome::Completed, Some(found))),
        (Some(_), Marker::Valid(..)) => required("pending-marker-mismatch"),
        (Some(_), Marker::Malformed(_)) => required("pending-marker-malformed"),
        (Some(_), Marker::Unsafe) => required("pending-marker-unsafe"),
        // Interrupted before the marker: what was proven then is proven again.
        (Some(Row { token, .. }), Marker::Missing) => {
            proof(&directory, subject.project)?;
            Ok(Decided::Publish(binding(token.clone(), directory, true, Outcome::Completed)))
        }

        (None, Marker::Malformed(_)) => required("marker-malformed"),
        (None, Marker::Unsafe) => required("marker-unsafe"),
        // A marker newer than this database, as after an older one was restored.
        (None, Marker::Valid(found, _)) => {
            proof(&directory, subject.project)?;
            Ok(Decided::Keep(binding(found, directory, false, Outcome::Adopted)))
        }
        (None, Marker::Missing) => {
            proof(&directory, subject.project)?;
            let token = marker::new_token().ok_or(Outcome::Retryable(reason::INSPECTION_FAILED))?;
            Ok(Decided::Keep(binding(token, directory, true, Outcome::Adopted)))
        }
    }
}

impl Binding {
    /// Why the token could not be kept because another project has it.
    pub(super) fn taken(&self) -> Outcome {
        if self.create { Outcome::Retryable(reason::STATE_CHANGED) } else { Outcome::RecoveryRequired(reason::TOKEN_IN_USE) }
    }

    /// Has the marker hold the token that is pending now, so that all that is
    /// left is to bind it. It is never created over an entry of its name.
    pub(super) fn publish(self, projects: &ContainedRoot) -> Stepped {
        let changed = Stepped::Settle(Outcome::Retryable(reason::STATE_CHANGED), None);
        if self.directory.standing(projects) != Standing::Same {
            return changed;
        }
        if self.create {
            match marker::create(&self.directory, &self.token) {
                Ok(()) => {}
                Err(Uncreated::Occupied) => return Stepped::Again,
                Err(why) => return Stepped::Settle(marker::uncreated(&why).into(), None),
            }
        } else if !matches!(marker::read(&self.directory), Marker::Valid(found, _) if found == self.token) {
            return Stepped::Again;
        }
        if self.directory.standing(projects) != Standing::Same {
            return changed;
        }
        Stepped::Settle(self.outcome, Some(self.token))
    }
}
