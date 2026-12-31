//! What the lifecycle of a project does in the projects root: makes a
//! project's directory, moves one to another name and removes one.
//!
//! **Recognized by its token.** A directory is acted on only while it holds
//! the marker of exactly the token that is recorded ([`look`]). Where a name is
//! private to one operation, being unpredictable and recorded before it is
//! used, the name says whose a directory without a marker is.
//!
//! **What moved is looked at, not inferred.** A failed answer does not tell
//! that nothing moved: a share may have done it and lost the reply. After every
//! movement both names are looked at ([`relocate`]). The directory is looked at
//! immediately before it moves as well, and what took its place even so goes
//! back.
//!
//! **Nothing is replaced.** A directory moves only to a free name. Storage that
//! cannot refuse to replace is asked to make an empty directory there first,
//! which fails where anything has the name, and only that empty directory is
//! then replaced.
//!
//! No handle is kept on a directory while it moves: a server may refuse to move
//! one that is open.

use rustix::fs::{AtFlags, FileType, RenameFlags};
use rustix::io::Errno;

use crate::filesystem::directory::{Child, Exclusive, create_exclusive, inspect_child, remove_empty_child};
use crate::filesystem::removal::{self, Outcome};
use crate::filesystem::workspace::{ContainedRoot, Flow, flush_directory};
use crate::ownership::marker;
use crate::recovery::job::{WORKSPACE_MARKER as MARKER, project_marker};

/// What a name of the projects root holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    /// The directory with the token.
    Ours,
    /// A directory without a marker, or with one that was not written whole.
    Unmarked,
    /// Another directory, or no directory.
    Other,
    Absent,
    /// The storage did not tell.
    Unknown,
}

/// What the name `name` of `projects` holds, `token` being the one looked for.
pub(crate) fn look(projects: &ContainedRoot, name: &str, token: &str) -> Found {
    #[cfg(test)]
    if fault::at(projects, "look", name) {
        return Found::Unknown;
    }
    let stat = match rustix::fs::statat(projects.dir(), name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return if projects.check_present().is_ok() { Found::Absent } else { Found::Unknown },
        Err(_) => return Found::Unknown,
    };
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
        return Found::Other;
    }
    let Ok(directory) = projects.open_directory_nofollow(name) else { return Found::Unknown };
    match project_marker(&directory) {
        Ok(Ok(found)) if found == token => Found::Ours,
        Ok(Ok(_)) => Found::Other,
        Ok(Err("is missing" | "is malformed")) => Found::Unmarked,
        Ok(Err(_)) => Found::Other,
        Err(_) => Found::Unknown,
    }
}

/// Directory flushing narrows a crash window only, and storage may refuse it.
fn flush(root: &ContainedRoot) {
    let _ = flush_directory(root.dir());
}

/// Makes the directory `name`, whole: a directory for each of `slugs` and the
/// marker of `token`. Where it fails, what it made stays for [`unmake`].
pub(crate) fn make<'s>(projects: &ContainedRoot, name: &str, slugs: impl Iterator<Item = &'s str>, token: &str) -> Result<(), String> {
    let exclusively = |root: &ContainedRoot, name: &str| match create_exclusive(root, name, false, || Flow::Continue) {
        Exclusive::Created => Ok(()),
        Exclusive::Occupied(error) | Exclusive::Refused(error) | Exclusive::Uncertain(error) => Err(error.to_string()),
        Exclusive::Stopped => Err("stopped".to_owned()),
    };
    exclusively(projects, name)?;
    let root = projects.open_directory_nofollow(name).map_err(|error| error.to_string())?;
    for slug in slugs {
        #[cfg(test)]
        if fault::at(projects, "category", slug) {
            return Err("the category directory was refused".to_owned());
        }
        exclusively(&root, slug)?;
    }
    #[cfg(test)]
    if fault::at(projects, "marker", name) {
        return Err("the marker was refused".to_owned());
    }
    marker::create_in(root.dir(), token).map_err(|why| format!("the ownership marker was not created: {why:?}"))?;
    flush(&root);
    Ok(())
}

/// How a directory that was to move ended up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Moved {
    /// It has the new name.
    There,
    /// Nothing has moved. `taken`: something else has the new name.
    Here { taken: bool },
    /// Neither name could be shown to hold it, and only it.
    Unclear,
}

fn rename(projects: &ContainedRoot, from: &str, to: &str) -> Result<(), Errno> {
    let dir = projects.dir();
    let renamed = rustix::fs::renameat_with(dir, from, dir, to, RenameFlags::NOREPLACE);
    #[cfg(test)]
    let renamed = if fault::at(projects, "without-noreplace", from) && renamed.is_ok() {
        rustix::fs::renameat(dir, to, dir, from).and(Err(Errno::INVAL))
    } else {
        renamed
    };
    match renamed {
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {}
        outcome => return outcome,
    }
    match create_exclusive(projects, to, false, || Flow::Continue) {
        Exclusive::Created => {}
        Exclusive::Occupied(_) => return Err(Errno::EXIST),
        _ => return Err(Errno::IO),
    }
    rustix::fs::renameat(dir, from, dir, to).inspect_err(|_| {
        // Empty, or not this call's any more.
        let _ = remove_empty_child(projects, to);
    })
}

/// Moves the directory of `token` from `from` to `to`, and looks.
pub(crate) fn relocate(projects: &ContainedRoot, from: &str, to: &str, token: &str) -> Moved {
    #[cfg(test)]
    if fault::at(projects, "rename", from) {
        return settled(projects, from, to, token);
    }
    if look(projects, from, token) == Found::Ours && rename(projects, from, to).is_ok() {
        #[cfg(test)]
        fault::at(projects, "renamed", to);
        if matches!(look(projects, to, token), Found::Other | Found::Unmarked) {
            let _ = rename(projects, to, from);
        }
        flush(projects);
    }
    settled(projects, from, to, token)
}

/// Which of the two names the directory of `token` has.
pub(crate) fn settled(projects: &ContainedRoot, from: &str, to: &str, token: &str) -> Moved {
    match (look(projects, from, token), look(projects, to, token)) {
        // Something else at the old name has nothing to be put back for it.
        (Found::Ours | Found::Other | Found::Unmarked, Found::Absent) => Moved::Here { taken: false },
        (Found::Ours, Found::Other | Found::Unmarked) => Moved::Here { taken: true },
        (Found::Absent | Found::Other | Found::Unmarked, Found::Ours) => Moved::There,
        _ => Moved::Unclear,
    }
}

/// How what an operation left was cleared away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cleared {
    /// Nothing is left.
    Gone,
    /// It holds something this operation did not put there, or is another's.
    Kept,
    /// The storage did not tell, or did not do it: to be tried again.
    Later,
}

/// Takes the directory [`make`] made as `staged`, which may have been moved to
/// `name` since, away again, only while it holds nothing but what was made:
/// empty directories and the marker.
pub(crate) fn unmake(projects: &ContainedRoot, staged: &str, name: &str, token: &str) -> Cleared {
    match look(projects, name, token) {
        Found::Ours => {}
        Found::Unknown => return Cleared::Later,
        // What has the name is not this operation's.
        Found::Absent | Found::Other | Found::Unmarked => return unmake_staged(projects, staged, token),
    }
    match untouched(projects, name) {
        Ok(true) => {}
        Ok(false) => return Cleared::Kept,
        Err(()) => return Cleared::Later,
    }
    // Back to its private name first, so that one that is taken away only in
    // part is never met under the project's.
    match relocate(projects, name, staged, token) {
        Moved::There => unmake_staged(projects, staged, token),
        Moved::Here { taken: true } => Cleared::Kept,
        Moved::Here { taken: false } | Moved::Unclear => Cleared::Later,
    }
}

fn unmake_staged(projects: &ContainedRoot, staged: &str, token: &str) -> Cleared {
    match look(projects, staged, token) {
        Found::Absent => return Cleared::Gone,
        Found::Ours | Found::Unmarked => {}
        Found::Other => return Cleared::Kept,
        Found::Unknown => return Cleared::Later,
    }
    match untouched(projects, staged) {
        Ok(true) => {}
        Ok(false) => return Cleared::Kept,
        Err(()) => return Cleared::Later,
    }
    #[cfg(test)]
    if fault::at(projects, "unmake", staged) {
        return Cleared::Later;
    }
    let emptied = (|| {
        let root = projects.open_directory_nofollow(staged).ok()?;
        for entry in names(&root)? {
            if entry == MARKER {
                continue;
            }
            remove_empty_child(&root, &entry).ok()?;
        }
        match rustix::fs::unlinkat(root.dir(), MARKER, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Some(()),
            Err(_) => None,
        }
    })();
    if emptied.is_none() || remove_empty_child(projects, staged).is_err() {
        return Cleared::Later;
    }
    flush(projects);
    Cleared::Gone
}

/// The names directly in `root`; none where one cannot be told.
fn names(root: &ContainedRoot) -> Option<Vec<String>> {
    root.entries().ok()?.map(|entry| entry.ok()?.name().to_str().map(str::to_owned)).collect()
}

/// Whether the directory `name` holds only empty directories and a marker.
fn untouched(projects: &ContainedRoot, name: &str) -> Result<bool, ()> {
    let root = projects.open_directory_nofollow(name).map_err(drop)?;
    for entry in root.entries().map_err(drop)? {
        let entry = entry.map_err(drop)?;
        let Some(name) = entry.name().to_str() else { return Ok(false) };
        if name == MARKER {
            continue;
        }
        let stat = rustix::fs::statat(root.dir(), name, AtFlags::SYMLINK_NOFOLLOW).map_err(drop)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
            return Ok(false);
        }
        let child = root.open_directory_nofollow(name).map_err(drop)?;
        if child.entries().map_err(drop)?.next().is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// How far the removal of a directory came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Removed {
    Whole,
    /// `decide` stopped it; what is left is removed by another call.
    Stopped,
    /// Something could not be removed.
    Incomplete,
}

/// Removes the directory a deletion moved to the private name `aside`, with
/// everything in it, until `decide` stops. Without `whole` a part of it may be
/// gone already, its marker with it.
pub(crate) fn remove(projects: &ContainedRoot, aside: &str, token: &str, whole: bool, decide: impl FnMut() -> Flow) -> Removed {
    match look(projects, aside, token) {
        Found::Absent => return Removed::Whole,
        Found::Ours => {}
        Found::Unmarked if !whole => {}
        _ => return Removed::Incomplete,
    }
    #[cfg(test)]
    if fault::at(projects, "remove", aside) {
        return Removed::Incomplete;
    }
    match removal::remove_tree(projects, aside, decide).outcome {
        Outcome::Complete | Outcome::Absent(_) => {
            flush(projects);
            Removed::Whole
        }
        Outcome::Stopped => Removed::Stopped,
        Outcome::Failed(_) => match inspect_child(projects, aside) {
            // The answer was lost, not the removal.
            Ok(Child::Absent) => Removed::Whole,
            _ => Removed::Incomplete,
        },
    }
}

/// What tests have happen at a point of what is done in one projects root.
#[cfg(test)]
pub(crate) mod fault {
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;
    use std::sync::{Mutex, PoisonError};

    use crate::filesystem::workspace::ContainedRoot;

    /// Called at its point with the name at hand; whether the step there fails.
    type Fault = Box<dyn FnMut(&str) -> bool + Send>;
    static FAULTS: Mutex<Vec<(u64, &'static str, Fault)>> = Mutex::new(Vec::new());

    pub(crate) fn arm(projects: &Path, point: &'static str, fault: impl FnMut(&str) -> bool + Send + 'static) {
        let id = std::fs::metadata(projects).unwrap().ino();
        FAULTS.lock().unwrap_or_else(PoisonError::into_inner).push((id, point, Box::new(fault)));
    }

    pub(crate) fn clear(projects: &Path) {
        let id = std::fs::metadata(projects).unwrap().ino();
        FAULTS.lock().unwrap_or_else(PoisonError::into_inner).retain(|(of, ..)| *of != id);
    }

    pub(crate) fn at(projects: &ContainedRoot, point: &str, name: &str) -> bool {
        let Ok(stat) = rustix::fs::fstat(projects.dir()) else { return false };
        let faults = || FAULTS.lock().unwrap_or_else(PoisonError::into_inner);
        // Called without the lock, so that one that waits holds up no other
        // point.
        let mut armed: Vec<_> = faults().extract_if(.., |(id, of, _)| *id == stat.st_ino && *of == point).collect();
        let mut fails = false;
        for (.., fault) in &mut armed {
            fails |= fault(name);
        }
        faults().splice(..0, armed);
        fails
    }
}

#[cfg(test)]
mod tests;
