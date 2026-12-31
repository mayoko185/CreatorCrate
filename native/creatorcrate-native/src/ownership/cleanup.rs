//! The removal of legacy manifests that hold nothing the database does not
//! (PM-2). That the database is authoritative is never by itself a reason to
//! delete one: whatever cannot be proven a duplicate is kept as it is and told
//! of, never overwritten, imported or guessed back into place.
//!
//! **Proven** means all of this, for each file: the project is bound, adoption
//! and recovery have nothing left to tell of it, its directory holds the marker
//! of its token, the file has exactly one of the names the old writer or this
//! module gave ([`Kind`]), is a regular file, and says exactly what the old
//! writer would write for the project as it is recorded now
//! ([`super::manifest::judge`]). Immediately before a file is removed the
//! records are read again and must be the same, and the marker too; and what is
//! removed must be what was judged.
//!
//! Projects are found in the database, never by listing the projects root: a
//! directory no project records is never looked at. No transaction is open and
//! no lock is held while storage is.
//!
//! **Beside other work.** From that last reading of the records until the file
//! is gone the project's whole storage is claimed ([`Claims`]), so no relocation
//! or deletion of the project falls between them; while other work has it the
//! project is left for later. A file is judged without the claim, so a storage
//! that answers slowly holds up nothing.

use super::entry::{Entry, Unmoved};
use super::manifest::{self, Kind, Removal};
use super::marker::{self, Marker};
use super::{Directory, Finding, Standing, reason};
use crate::filesystem::workspace::ContainedRoot;
use crate::persistence::PersistenceError;
use crate::persistence::ownership::{Cleaned, Facts, NOT_READY, RECOVERY_REQUIRED, RETAINED, RETRYABLE, Subject, Unresolved};

/// The files of one project that are looked at; any more are kept.
const CANDIDATES: usize = 32;

/// What the database records of a project, read in one snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Recorded {
    pub(super) subject: Subject,
    pub(super) facts: Facts,
}

/// What came of one file.
enum Judged {
    Gone,
    Removed,
    Retained(String),
    Retryable(String),
    NotReady(String),
}

/// The directory of a project whose ownership is established, or what stands
/// in the way.
fn owned(projects: &ContainedRoot, subject: &Subject) -> Result<Directory, Unresolved> {
    let not_ready = |reason: &str| Err(Unresolved::new(NOT_READY, reason));
    let Some(name) = &subject.directory else { return not_ready("unbound") };
    let token = match &subject.row {
        None => return not_ready("unbound"),
        Some(row) if !row.bound => return not_ready("pending"),
        Some(row) => &row.token,
    };
    if let Some(unresolved) = &subject.unresolved {
        return not_ready(if unresolved.status == RECOVERY_REQUIRED { "ownership-recovery-required" } else { "ownership-retryable" });
    }
    let directory = Directory::open(projects, subject.project, name).map_err(|finding| match finding {
        Finding::Later(reason) => Unresolved::new(RETRYABLE, reason),
        Finding::Decide(reason) => Unresolved::new(NOT_READY, reason),
    })?;
    match marker::read(&directory) {
        Marker::Valid(found, _) if found == *token => Ok(directory),
        Marker::Valid(..) => not_ready("marker-mismatch"),
        Marker::Missing => not_ready("marker-missing"),
        Marker::Malformed(_) => not_ready("marker-malformed"),
        Marker::Unsafe => not_ready("marker-unsafe"),
        Marker::Unavailable | Marker::Detached => Err(Unresolved::new(RETRYABLE, reason::MARKER_UNAVAILABLE)),
    }
}

/// The files of `directory` cleanup knows the names of, the first
/// [`CANDIDATES`] in its order, and whether there are more.
fn candidates(directory: &Directory) -> Result<(Vec<(Kind, String)>, bool), &'static str> {
    let (mut found, mut more) = (Vec::with_capacity(CANDIDATES + 1), false);
    for entry in directory.root.entries().map_err(|_| reason::DIRECTORY_UNAVAILABLE)? {
        let entry = entry.map_err(|_| reason::DIRECTORY_UNAVAILABLE)?;
        let Some((kind, name)) = entry.name().to_str().and_then(|name| Some((Kind::of(name)?, name))) else { continue };
        let at = found.partition_point(|(k, n): &(Kind, String)| (*k, n.as_str()) < (kind, name));
        found.insert(at, (kind, name.to_owned()));
        if found.len() > CANDIDATES {
            found.pop();
            more = true;
        }
    }
    Ok((found, more))
}

/// How the directory a project records is claimed, at once or not at all, and
/// given up again.
pub(super) struct Claims<'c> {
    pub(super) take: &'c dyn Fn(&str) -> bool,
    pub(super) give_up: &'c dyn Fn(),
}

/// Judges the file `name` and removes it if it is proven a duplicate, once
/// `again` read the records as they are now.
fn clean_one(
    projects: &ContainedRoot,
    recorded: &Recorded,
    directory: &Directory,
    (kind, name): (Kind, &str),
    again: &mut dyn FnMut() -> Result<Option<Recorded>, PersistenceError>,
    claims: &Claims<'_>,
) -> Result<Judged, PersistenceError> {
    let of = |what: &str| format!("{}-{what}", kind.name());
    let (bytes, evidence) = match manifest::inspect(directory, name) {
        Entry::Missing => return Ok(Judged::Gone),
        Entry::Unreadable | Entry::Detached => return Ok(Judged::Retryable(of("unavailable"))),
        Entry::Changed => return Ok(Judged::Retryable(of("changed"))),
        Entry::Link | Entry::Other => return Ok(Judged::Retained(of("unsafe"))),
        Entry::File(bytes, evidence) => (bytes, evidence),
    };
    if let Err(why) = manifest::judge(bytes.as_deref(), &recorded.facts) {
        return Ok(Judged::Retained(of(why)));
    }
    drop(bytes);
    if !(claims.take)(&directory.name) {
        return Ok(Judged::Retryable("project-busy".to_owned()));
    }
    let judged = remove_proven(projects, recorded, directory, (kind, name), &evidence, again);
    (claims.give_up)();
    judged
}

/// Removes the file `name`, seen as `evidence` and proven a duplicate of
/// `recorded`, while that is still what the records and the marker say.
fn remove_proven(
    projects: &ContainedRoot,
    recorded: &Recorded,
    directory: &Directory,
    (kind, name): (Kind, &str),
    evidence: &super::entry::Evidence,
    again: &mut dyn FnMut() -> Result<Option<Recorded>, PersistenceError>,
) -> Result<Judged, PersistenceError> {
    let of = |what: &str| format!("{}-{what}", kind.name());
    let now = again()?;
    if now.as_ref() != Some(recorded) {
        return Ok(match now.map(|now| owned(projects, &now.subject)) {
            Some(Err(unresolved)) if unresolved.status == NOT_READY => Judged::NotReady(unresolved.reason().to_owned()),
            _ => Judged::Retryable(reason::STATE_CHANGED.to_owned()),
        });
    }
    // The marker too, and that the directory is still the project's.
    if let Err(unresolved) = owned(projects, &recorded.subject) {
        let why = unresolved.reason().to_owned();
        return Ok(if unresolved.status == NOT_READY { Judged::NotReady(why) } else { Judged::Retryable(why) });
    }
    if directory.standing(projects) != Standing::Same {
        return Ok(Judged::Retryable(reason::STATE_CHANGED.to_owned()));
    }
    let kept = || Judged::Retryable("quarantine-retained".to_owned());
    Ok(match manifest::remove(directory, name, evidence) {
        Removal::Removed => Judged::Removed,
        Removal::Incomplete => Judged::Retryable("removal-incomplete".to_owned()),
        Removal::Unmoved(Unmoved::Changed { kept: true } | Unmoved::Unavailable { kept: true }) => kept(),
        Removal::Unmoved(Unmoved::Gone | Unmoved::Changed { kept: false }) => Judged::Retryable(of("changed")),
        Removal::Unmoved(Unmoved::Unavailable { kept: false }) => Judged::Retryable(of("unavailable")),
    })
}

/// Removes the proven duplicates of one project, as it was `recorded`.
pub(super) fn clean(
    projects: &ContainedRoot,
    recorded: &Recorded,
    again: &mut dyn FnMut() -> Result<Option<Recorded>, PersistenceError>,
    claims: &Claims<'_>,
) -> Result<Cleaned, PersistenceError> {
    let left = |unresolved| Ok(Cleaned { unresolved: Some(unresolved), ..Cleaned::default() });
    if recorded.subject.directory.is_none() {
        return Ok(Cleaned { not_required: true, ..Cleaned::default() });
    }
    let directory = match owned(projects, &recorded.subject) {
        Ok(directory) => directory,
        Err(unresolved) => return left(unresolved),
    };
    let (found, more) = match candidates(&directory) {
        Ok(found) => found,
        Err(reason) => return left(Unresolved::new(RETRYABLE, reason)),
    };
    let mut cleaned = Cleaned::default();
    let (mut retryable, mut not_ready, mut retained) = (Vec::new(), Vec::new(), Vec::new());
    let add = |reasons: &mut Vec<String>, reason: String| {
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    };
    for (kind, name) in &found {
        match clean_one(projects, recorded, &directory, (*kind, name), again, claims)? {
            Judged::Gone => {}
            Judged::Removed if *kind == Kind::Manifest => cleaned.removed += 1,
            Judged::Removed => cleaned.others += 1,
            Judged::Retained(reason) => add(&mut retained, reason),
            Judged::Retryable(reason) => add(&mut retryable, reason),
            Judged::NotReady(reason) => add(&mut not_ready, reason),
        }
    }
    if more {
        add(&mut retained, "candidate-limit".to_owned());
    }
    // What may pass is told before what is final.
    cleaned.unresolved = [(RETRYABLE, retryable), (NOT_READY, not_ready), (RETAINED, retained)]
        .into_iter()
        .find(|(_, reasons)| !reasons.is_empty())
        .map(|(status, reasons)| Unresolved { status, reasons });
    cleaned.no_manifest = cleaned.unresolved.is_none() && cleaned.removed + cleaned.others == 0;
    Ok(cleaned)
}
