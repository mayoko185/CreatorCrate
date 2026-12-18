//! Exclusive durable publication of the recovery files (NAA-WP7-A-D05): the
//! evidence publication procedure, adapted so that nothing is ever replaced.
//!
//! A destination is resolved once, before anything is written
//! ([`Destination::resolve`]): an absolute path whose final component is an
//! ordinary name, in an existing directory that is neither inside the
//! installation root nor inside a configured storage location, by spelling
//! or by object identity of the directory or any directory containing it (a
//! bind mount or another name of such a directory has the same identity),
//! and where nothing yet has that name.
//!
//! [`publish`] writes an exclusively created private temporary sibling
//! (`.creatorcrate-recovery.<16 hex>.tmp`, mode 0600 set exactly),
//! synchronizes it, renames it into place with `RENAME_NOREPLACE` and
//! synchronizes the directory. A failure that certainly left the name
//! unchanged removes the temporary again and reports whether that failed; a
//! failure after which the name may or may not hold the file, or may not be
//! durable, is uncertain and removes nothing. [`read_back`] reopens a
//! published file without following a link and accepts it only as exactly
//! what was published.

use std::ffi::OsString;
use std::fs::File;
use std::io::Write as _;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags, Stat};
use rustix::io::Errno;
use zeroize::Zeroizing;

use super::super::evidence::{self, rename_definite};
use super::super::layout::{FILE_MODE, FileId};
use super::super::secrets;
use super::LIMIT;

/// The namespace of the temporary publication siblings.
pub(crate) const TEMPORARY_PREFIX: &str = ".creatorcrate-recovery.";
const TEMPORARY_SUFFIX: &str = ".tmp";

/// Which recovery file a destination is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Material {
    Key,
    Export,
}

impl Material {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Material::Key => "key",
            Material::Export => "export",
        }
    }
}

/// Why a destination is refused before anything is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unsafe {
    NotAbsolute,
    /// The final component is not an ordinary name (`.`, `..`, a trailing
    /// separator, or the temporary namespace).
    Name,
    /// The containing directory is not an accessible directory.
    Directory(Errno),
    /// Something already has the name (of any type).
    Exists,
    /// Both destinations name the same file.
    Same,
    /// The directory lies inside the installation root or a configured
    /// storage location, by spelling or by identity.
    Reserved,
}

impl std::fmt::Display for Unsafe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unsafe::NotAbsolute => f.write_str("the path is not absolute"),
            Unsafe::Name => f.write_str("the final component is not an ordinary file name"),
            Unsafe::Directory(errno) => write!(f, "its directory is not an accessible directory: {errno}"),
            Unsafe::Exists => f.write_str("something already exists there; nothing is ever overwritten"),
            Unsafe::Same => f.write_str("the export and the key name the same file"),
            Unsafe::Reserved => f.write_str(
                "its directory lies inside the installation root or a configured storage location; recovery material is kept apart from them",
            ),
        }
    }
}

/// Directories a destination must lie outside of: their canonical paths,
/// and the identities of those that exist.
#[derive(Debug, Default)]
pub(super) struct Refused {
    pub(super) paths: Vec<PathBuf>,
    pub(super) ids: Vec<FileId>,
}

impl Refused {
    /// Adds `path` (absolute): its canonical form where it resolves, its
    /// given form as well, and the identity of the object it reaches.
    pub(super) fn add(&mut self, path: &Path) {
        if let Ok(canonical) = std::fs::canonicalize(path) {
            self.paths.push(canonical);
        }
        self.paths.push(path.to_path_buf());
        if let Ok(stat) = rustix::fs::stat(path) {
            self.ids.push(FileId::of(&stat));
        }
    }
}

/// A resolved destination: its directory, held open, and the name in it.
#[derive(Debug)]
pub(super) struct Destination {
    pub(super) path: PathBuf,
    directory: OwnedFd,
    directory_id: FileId,
    name: OsString,
}

impl Destination {
    /// Resolves `path` as a new file outside everything `refused` names.
    pub(super) fn resolve(path: &Path, refused: &Refused) -> Result<Destination, Unsafe> {
        if !path.is_absolute() {
            return Err(Unsafe::NotAbsolute);
        }
        // The spelling's own last component must be the file name: Path
        // drops a trailing `.` or separator that would otherwise name the
        // directory instead.
        let raw = path.as_os_str().as_bytes();
        let last = raw.rsplit(|&b| b == b'/').next().unwrap_or_default();
        let name = match path.file_name() {
            Some(name) if name.as_bytes() == last && !last.starts_with(TEMPORARY_PREFIX.as_bytes()) => name.to_os_string(),
            _ => return Err(Unsafe::Name),
        };
        let parent = path.parent().ok_or(Unsafe::Name)?;
        let canonical = std::fs::canonicalize(parent)
            .map_err(|error| Unsafe::Directory(Errno::from_io_error(&error).unwrap_or(Errno::IO)))?;
        let directory = rustix::fs::open(&canonical, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())
            .map_err(Unsafe::Directory)?;
        let directory_id = FileId::of(&rustix::fs::fstat(&directory).map_err(Unsafe::Directory)?);
        if refused.paths.iter().any(|reserved| canonical.starts_with(reserved) || parent.starts_with(reserved)) {
            return Err(Unsafe::Reserved);
        }
        for ancestor in canonical.ancestors() {
            if let Ok(stat) = rustix::fs::stat(ancestor)
                && refused.ids.contains(&FileId::of(&stat))
            {
                return Err(Unsafe::Reserved);
            }
        }
        match rustix::fs::statat(&directory, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => return Err(Unsafe::Exists),
            Err(Errno::NOENT) => {}
            Err(errno) => return Err(Unsafe::Directory(errno)),
        }
        Ok(Destination { path: path.to_path_buf(), directory, directory_id, name })
    }

    /// Whether `self` and `other` name the same file.
    pub(super) fn same(&self, other: &Destination) -> bool {
        self.directory_id == other.directory_id && self.name == other.name
    }
}

/// Why a publication did not establish the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unpublished {
    /// The name is unchanged: nothing was published there. `remnant` names
    /// a temporary that could not be removed.
    NotPublished { reason: Reason, remnant: Option<PathBuf> },
    /// The name may or may not hold the file, or its publication may not be
    /// durable. `temporary` names the temporary, which may remain.
    Uncertain { errno: Errno, temporary: PathBuf },
}

/// What stopped a publication that left the name unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    /// Something took the name after it was resolved.
    Exists,
    Failed(Errno),
}

/// Test-only interruption points of a publication, armed per thread.
#[cfg(test)]
pub(crate) mod fault {
    use std::cell::Cell;

    use super::Material;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Fault {
        /// The rename fails definitely (`ENOSPC`) without renaming.
        RenameFails(Material),
        /// The rename happens and its outcome is reported unknown.
        RenameUncertain(Material),
        /// The directory synchronization after the rename fails.
        DirectorySyncFails(Material),
        /// The published file is changed before it is read back.
        Tamper(Material),
        /// Removing the temporary after a definite failure fails.
        KeepTemporary(Material),
    }

    thread_local! {
        /// Up to two faults, each hitting once at its point.
        static ARMED: Cell<[Option<Fault>; 2]> = const { Cell::new([None; 2]) };
    }

    /// Arms `fault` beside an already armed one (the later replaces the
    /// second slot).
    pub(crate) fn arm(fault: Fault) {
        ARMED.with(|armed| {
            let mut slots = armed.get();
            match slots.iter_mut().find(|slot| slot.is_none()) {
                Some(slot) => *slot = Some(fault),
                None => slots[1] = Some(fault),
            }
            armed.set(slots);
        });
    }

    pub(crate) fn disarm() {
        ARMED.with(|armed| armed.set([None; 2]));
    }

    pub(super) fn take(fault: Fault) -> bool {
        ARMED.with(|armed| {
            let mut slots = armed.get();
            let Some(slot) = slots.iter_mut().find(|slot| **slot == Some(fault)) else {
                return false;
            };
            *slot = None;
            armed.set(slots);
            true
        })
    }
}

/// Publishes `contents` at `destination` (see the module documentation);
/// the published file's identity.
pub(super) fn publish(destination: &Destination, contents: &[u8], material: Material) -> Result<FileId, Unpublished> {
    let failed = |reason| Unpublished::NotPublished { reason, remnant: None };
    let mut suffix = Zeroizing::new([0u8; 8]);
    secrets::fill_random(suffix.as_mut_slice()).map_err(|error| failed(Reason::Failed(error.0)))?;
    let temporary = format!("{TEMPORARY_PREFIX}{}{TEMPORARY_SUFFIX}", secrets::lower_hex(suffix.as_slice()).as_str());
    let at = |name: &str| destination.path.parent().map_or_else(PathBuf::new, |parent| parent.join(name));
    let directory = &destination.directory;
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(directory, temporary.as_str(), flags, Mode::from_raw_mode(FILE_MODE))
        .map_err(|errno| failed(Reason::Failed(errno)))?;
    // From here on a definite failure removes the temporary again.
    let discard = |reason| {
        #[cfg(test)]
        let kept = fault::take(fault::Fault::KeepTemporary(material));
        // `material` names the file only for the test interruption points.
        #[cfg(not(test))]
        let kept = {
            let _ = material;
            false
        };
        let removed = !kept && rustix::fs::unlinkat(directory, temporary.as_str(), AtFlags::empty()).is_ok();
        Unpublished::NotPublished { reason, remnant: (!removed).then(|| at(&temporary)) }
    };
    let written = (|| -> Result<FileId, Errno> {
        // The creation mode is narrowed by the umask; the required mode is
        // set exactly.
        rustix::fs::fchmod(&fd, Mode::from_raw_mode(FILE_MODE))?;
        let mut file = File::from(fd);
        let io = |error: std::io::Error| Errno::from_io_error(&error).unwrap_or(Errno::IO);
        file.write_all(contents).map_err(io)?;
        file.sync_all().map_err(io)?;
        Ok(FileId::of(&rustix::fs::fstat(&file)?))
    })();
    let id = match written {
        Ok(id) => id,
        Err(errno) => return Err(discard(Reason::Failed(errno))),
    };
    let uncertain = |errno| Unpublished::Uncertain { errno, temporary: at(&temporary) };
    #[cfg(test)]
    if fault::take(fault::Fault::RenameFails(material)) {
        return Err(discard(Reason::Failed(Errno::NOSPC)));
    }
    match rustix::fs::renameat_with(directory, temporary.as_str(), directory, destination.name.as_os_str(), RenameFlags::NOREPLACE) {
        Ok(()) => {}
        Err(Errno::EXIST) => return Err(discard(Reason::Exists)),
        Err(errno) if rename_definite(errno) => return Err(discard(Reason::Failed(errno))),
        Err(errno) => return Err(uncertain(errno)),
    }
    #[cfg(test)]
    if fault::take(fault::Fault::RenameUncertain(material)) {
        return Err(uncertain(Errno::IO));
    }
    #[cfg(test)]
    if fault::take(fault::Fault::DirectorySyncFails(material)) {
        return Err(uncertain(Errno::IO));
    }
    rustix::fs::fsync(directory).map_err(uncertain)?;
    #[cfg(test)]
    if fault::take(fault::Fault::Tamper(material)) {
        tamper(destination);
    }
    Ok(id)
}

/// Changes a published file's mode, as a concurrent actor could.
#[cfg(test)]
fn tamper(destination: &Destination) {
    let fd = rustix::fs::openat(&destination.directory, destination.name.as_os_str(), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
        .expect("the published file");
    rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o644)).expect("a mode change");
}

/// Why a published file was not verified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mismatch {
    /// It could not be opened or read.
    Access(Errno),
    /// Not the published object: another object has the name.
    Replaced,
    /// Not a regular file of this user, with one link and mode exactly 0600.
    Protection,
    /// Its contents are not exactly what was published.
    Contents,
}

impl std::fmt::Display for Mismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Mismatch::Access(errno) => write!(f, "it could not be read back: {errno}"),
            Mismatch::Replaced => f.write_str("another object now has its name"),
            Mismatch::Protection => {
                f.write_str("it is not a regular file of this user with one link and mode exactly 0600")
            }
            Mismatch::Contents => f.write_str("its contents are not exactly what was published"),
        }
    }
}

/// Whether `stat` is the published object `id`, protected as published.
fn protected(stat: &Stat, id: FileId) -> Result<(), Mismatch> {
    if FileId::of(stat) != id {
        return Err(Mismatch::Replaced);
    }
    let regular = FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile;
    if !regular || stat.st_nlink != 1 || stat.st_uid != rustix::process::geteuid().as_raw() || stat.st_mode & 0o7777 != FILE_MODE {
        return Err(Mismatch::Protection);
    }
    Ok(())
}

fn read_protected(fd: OwnedFd, id: FileId) -> Result<Zeroizing<Vec<u8>>, Mismatch> {
    protected(&rustix::fs::fstat(&fd).map_err(Mismatch::Access)?, id)?;
    // The bytes may be the key: cleared on release.
    let bytes = Zeroizing::new(evidence::read_limited(File::from(fd), LIMIT).map_err(Mismatch::Access)?);
    if bytes.len() > LIMIT {
        return Err(Mismatch::Contents);
    }
    Ok(bytes)
}

const READ_FLAGS: OFlags = OFlags::RDONLY.union(OFlags::NOFOLLOW).union(OFlags::NONBLOCK).union(OFlags::NOCTTY).union(OFlags::CLOEXEC);

/// Reopens the published file `id` through its directory and confirms that
/// it holds exactly `contents`.
pub(super) fn read_back(destination: &Destination, id: FileId, contents: &[u8]) -> Result<(), Mismatch> {
    let fd = rustix::fs::openat(&destination.directory, destination.name.as_os_str(), READ_FLAGS, Mode::empty())
        .map_err(Mismatch::Access)?;
    let bytes = read_protected(fd, id)?;
    match bytes.len() == contents.len() && ctutils::CtEq::ct_eq(bytes.as_slice(), contents).to_bool() {
        true => Ok(()),
        false => Err(Mismatch::Contents),
    }
}

/// Opens the published file `id` independently, by its full path, and reads
/// it, protected as published.
pub(super) fn reopen(path: &Path, id: FileId) -> Result<Zeroizing<Vec<u8>>, Mismatch> {
    let fd = rustix::fs::open(path, READ_FLAGS, Mode::empty()).map_err(Mismatch::Access)?;
    read_protected(fd, id)
}
