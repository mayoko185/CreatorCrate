//! Whose directory a project's directory is, established and repaired: the
//! automatic adoption of projects older than the ownership marker (PM-1C1,
//! [`adoption`]), the recovery an operator asks for (PM-1C2, [`recovery`]) and
//! the removal of `project.json` files that are proven duplicates (PM-2,
//! [`cleanup`]).
//!
//! A project's directory is its own while its ownership row is `bound` to a
//! token and the marker in the directory holds that token
//! (`ARCHITECTURE.md`, "Project-directory ownership"). Everything here writes
//! the two in one order: the token `pending`, then the marker, created
//! exclusively and read back, then `bound`. No transaction spans storage, so
//! each step is conditional on the exact project, token and state, and whatever
//! an interruption leaves is a state the next attempt recognizes.
//!
//! **What storage says.** That something could not be looked at is never
//! evidence ([`Finding::Later`]). Only what was seen to be wrong is final until
//! someone acts ([`Finding::Decide`]).
//!
//! **Who asks.** Adoption and cleanup run by themselves inside the serving
//! session ([`background`]) and answer to no request. They are not the adoption
//! of legacy recovery records (`recovery::legacy::adoption`), which they share
//! nothing with. A recovery is one request's, under that request's own
//! authority. What makes, moves and deletes a project's directory together with
//! its marker is `crate::projects`; adoption begins by resolving what an
//! interruption left of that.

pub(crate) mod adoption;
pub(crate) mod background;
pub(crate) mod cleanup;
mod entry;
mod manifest;
pub(crate) mod marker;
pub(crate) mod recovery;

use rustix::fs::{AtFlags, FileType, Stat};
use rustix::io::Errno;

use crate::filesystem::workspace::{ContainedRoot, FsErrorKind};

/// Why a project is left as it is. The words are the reasons the application
/// records and shows; none holds a path or a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Finding {
    /// It could not be looked at, or changed meanwhile: tried again later.
    Later(&'static str),
    /// What was seen does not prove whose it is: for an operator to decide.
    Decide(&'static str),
}

/// Reasons more than one place gives.
pub(crate) mod reason {
    pub(crate) const ROOT_UNAVAILABLE: &str = "projects-root-unavailable";
    pub(crate) const DIRECTORY_INVALID: &str = "project-directory-invalid";
    pub(crate) const DIRECTORY_UNSAFE: &str = "project-directory-unsafe";
    pub(crate) const DIRECTORY_MISSING: &str = "project-directory-missing";
    pub(crate) const DIRECTORY_UNAVAILABLE: &str = "project-directory-unavailable";
    pub(crate) const MARKER_UNAVAILABLE: &str = "marker-unavailable";
    pub(crate) const MARKER_REMNANT: &str = "marker-write-remnant";
    pub(crate) const MARKER_WRITE_FAILED: &str = "marker-write-failed";
    pub(crate) const TOKEN_IN_USE: &str = "marker-token-in-use";
    pub(crate) const STATE_CHANGED: &str = "state-changed";
    pub(crate) const WITHOUT_DIRECTORY: &str = "binding-without-directory";
    pub(crate) const INSPECTION_FAILED: &str = "inspection-failed";
}

/// A project's stored directory, open, as it was found at its name.
pub(crate) struct Directory {
    root: ContainedRoot,
    name: String,
    identity: (u64, u64),
}

fn is_directory(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::Directory
}

/// How a directory is at its name now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    Same,
    Changed,
    Unavailable,
}

impl Directory {
    /// The directory `name` that project `project` records, one plain name
    /// directly beneath `projects` that begins with the project's id. Nothing
    /// about it is ever repaired.
    pub(crate) fn open(projects: &ContainedRoot, project: i64, name: &str) -> Result<Directory, Finding> {
        use reason::{DIRECTORY_INVALID, DIRECTORY_MISSING, DIRECTORY_UNAVAILABLE, DIRECTORY_UNSAFE, ROOT_UNAVAILABLE};
        projects.check_present().map_err(|_| Finding::Later(ROOT_UNAVAILABLE))?;
        if crate::recovery::job::Project::recorded(project, name.to_owned()).is_err() {
            return Err(Finding::Decide(DIRECTORY_INVALID));
        }
        let found = match rustix::fs::statat(projects.dir(), name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink => return Err(Finding::Decide(DIRECTORY_UNSAFE)),
            Ok(stat) => Some(stat),
            Err(Errno::NOENT) => None,
            Err(_) => return Err(Finding::Later(DIRECTORY_UNAVAILABLE)),
        };
        if !name.starts_with(&format!("{project:06}-")) {
            return Err(Finding::Decide(DIRECTORY_INVALID));
        }
        match found {
            None => return Err(Finding::Later(DIRECTORY_MISSING)),
            Some(stat) if !is_directory(&stat) => return Err(Finding::Decide(DIRECTORY_UNSAFE)),
            Some(_) => {}
        }
        let root = projects.open_directory_nofollow(name).map_err(|error| match error.kind {
            FsErrorKind::Missing => Finding::Later(DIRECTORY_MISSING),
            FsErrorKind::Link | FsErrorKind::WrongType => Finding::Decide(DIRECTORY_UNSAFE),
            _ => Finding::Later(DIRECTORY_UNAVAILABLE),
        })?;
        let held = rustix::fs::fstat(root.dir()).map_err(|_| Finding::Later(DIRECTORY_UNAVAILABLE))?;
        Ok(Directory { root, name: name.to_owned(), identity: (held.st_dev, held.st_ino) })
    }

    /// Whether the directory at its name is still the one that is open. Where
    /// the storage reports no file IDs only its absence is noticed.
    pub(crate) fn standing(&self, projects: &ContainedRoot) -> Standing {
        match rustix::fs::statat(projects.dir(), self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if is_directory(&stat) && (stat.st_dev, stat.st_ino) == self.identity => Standing::Same,
            Ok(_) | Err(Errno::NOENT | Errno::NOTDIR) => Standing::Changed,
            Err(_) => Standing::Unavailable,
        }
    }
}

#[cfg(test)]
mod tests;
