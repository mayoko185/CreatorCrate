//! That the directory a scan reads is the project's own, and still is once it
//! was read (PM-1B, `src/services/project-directory-ownership.js`).
//!
//! A scan makes the catalogue what it finds, so it only reads a directory
//! proven to be the project's: the one its record names, holding the marker of
//! its established ownership. That is proven once, before anything of it is
//! read. Afterwards one constant check, however many files were read,
//! establishes that the directory at that name is still the one that was read:
//! by its file ID where the storage reports one, and where it does not (SMB
//! without server file IDs reports 0, which any two directories share) by
//! proving the directory at that name again. A project that was renamed
//! meanwhile has the same directory under another name, so the scan goes on
//! with what it has once that is confirmed there ([`Root::follow`]).

use rustix::fs::{AtFlags, FileType};

use crate::filesystem::workspace::{ContainedRoot, FsErrorKind};
use crate::persistence::scan::{IDENTITY_CHANGED, PROJECT_DIRECTORY_INVALID};
use crate::recovery::job::{Project, project_marker};

pub(crate) const PROJECT_DIRECTORY_MISSING: &str = "PROJECT_DIRECTORY_MISSING";
pub(crate) const PROJECT_DIRECTORY_UNREADABLE: &str = "PROJECT_DIRECTORY_UNREADABLE";
pub(crate) const MARKER_MISSING: &str = "MARKER_MISSING";
pub(crate) const MARKER_UNSAFE: &str = "MARKER_UNSAFE";
pub(crate) const MARKER_UNREADABLE: &str = "MARKER_UNREADABLE";
pub(crate) const MARKER_MALFORMED: &str = "MARKER_MALFORMED";
pub(crate) const MARKER_MISMATCH: &str = "MARKER_MISMATCH";

/// A project's proven directory.
pub(crate) struct Root {
    pub(crate) directory: ContainedRoot,
    name: String,
    owner: String,
    /// Its device and file ID, where the storage reports a usable one.
    identity: Option<(u64, u64)>,
}

/// What a directory is recognized by, and whether that is usable: `Err`
/// where there is no directory.
fn identified(stat: &rustix::fs::Stat, name: &str) -> Result<Option<(u64, u64)>, ()> {
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory || stat.st_nlink == 0 {
        return Err(());
    }
    #[cfg(test)]
    if name.ends_with(probe::WITHOUT_FILE_ID) {
        return Ok(None);
    }
    let _ = name;
    Ok((stat.st_ino > 0).then_some((stat.st_dev, stat.st_ino)))
}

/// Opens the directory `name` beneath `projects` and proves it holds the
/// marker of `owner`.
fn prove(projects: &ContainedRoot, name: &str, owner: &str) -> Result<ContainedRoot, &'static str> {
    let directory = projects.open_directory_nofollow(name).map_err(|error| match error.kind {
        FsErrorKind::Missing => PROJECT_DIRECTORY_MISSING,
        FsErrorKind::Link | FsErrorKind::WrongType | FsErrorKind::InvalidPath | FsErrorKind::Escape => PROJECT_DIRECTORY_INVALID,
        _ => PROJECT_DIRECTORY_UNREADABLE,
    })?;
    #[cfg(test)]
    probe::count(name);
    match project_marker(&directory) {
        Err(_) => Err(MARKER_UNREADABLE),
        Ok(Err("is missing")) => Err(MARKER_MISSING),
        Ok(Err("is malformed")) => Err(MARKER_MALFORMED),
        Ok(Err(_)) => Err(MARKER_UNSAFE),
        Ok(Ok(token)) if token != owner => Err(MARKER_MISMATCH),
        Ok(Ok(_)) => Ok(directory),
    }
}

/// Whether `name` is one the directory of project `id` can have.
fn canonical(id: i64, name: &str) -> bool {
    Project::recorded(id, name.to_owned()).is_ok() && name.starts_with(&format!("{id:06}-"))
}

impl Root {
    /// The directory the record of project `id` names, proven its own by the
    /// token `owner`, or the application's code for why it is not.
    pub(crate) fn open(projects: &ContainedRoot, id: i64, name: &str, owner: &str) -> Result<Root, &'static str> {
        if !canonical(id, name) {
            return Err(PROJECT_DIRECTORY_INVALID);
        }
        let directory = prove(projects, name, owner)?;
        let mut root = Root { directory, name: name.to_owned(), owner: owner.to_owned(), identity: None };
        root.identity = root.at_its_name(projects)?;
        Ok(root)
    }

    /// What the opened directory is recognized by, once it is the one at its
    /// name.
    fn at_its_name(&self, projects: &ContainedRoot) -> Result<Option<(u64, u64)>, &'static str> {
        let named = rustix::fs::statat(projects.dir(), self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW);
        let held = rustix::fs::fstat(self.directory.dir());
        let (Ok(named), Ok(held)) = (named, held) else { return Err(IDENTITY_CHANGED) };
        match (identified(&named, &self.name), identified(&held, &self.name)) {
            (Ok(named), Ok(held)) if named == held => Ok(held),
            _ => Err(IDENTITY_CHANGED),
        }
    }

    /// Has the directory be looked for at `name`, which the record of project
    /// `id` gives it now. Whether it is there is for [`Root::still`] to tell.
    pub(crate) fn follow(&mut self, id: i64, name: &str) -> Result<(), &'static str> {
        if !canonical(id, name) {
            return Err(PROJECT_DIRECTORY_INVALID);
        }
        name.clone_into(&mut self.name);
        Ok(())
    }

    /// Confirms that the directory read is still the project's.
    pub(crate) fn still(&self, projects: &ContainedRoot) -> Result<(), &'static str> {
        if self.at_its_name(projects)? != self.identity {
            return Err(IDENTITY_CHANGED);
        }
        if self.identity.is_none() {
            prove(projects, &self.name, &self.owner).map_err(|_| IDENTITY_CHANGED)?;
        }
        Ok(())
    }
}

/// How often a project's directory was proven, and a name for one whose
/// storage reports no file ID.
#[cfg(test)]
pub(crate) mod probe {
    use std::collections::HashMap;
    use std::sync::{Mutex, PoisonError};

    pub(crate) const WITHOUT_FILE_ID: &str = "-without-file-id";
    static PROVEN: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);

    pub(super) fn count(name: &str) {
        let mut proven = PROVEN.lock().unwrap_or_else(PoisonError::into_inner);
        *proven.get_or_insert_default().entry(name.to_owned()).or_default() += 1;
    }

    pub(crate) fn proven(name: &str) -> u32 {
        let proven = PROVEN.lock().unwrap_or_else(PoisonError::into_inner);
        proven.as_ref().and_then(|proven| proven.get(name)).copied().unwrap_or_default()
    }
}
