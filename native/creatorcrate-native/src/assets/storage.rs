//! What a change of an asset's file does in the project's directory: looks at
//! names and moves one file from one to another.
//!
//! **Contained.** A name is reached beneath the project's proven directory
//! without following a link at any component, and names what the storage itself
//! reports, so a file a scan recorded can always be reached.
//!
//! **Nothing is replaced.** A file moves only to a free name, which the kernel
//! or the share itself refuses to replace. Storage that has no such rename (a
//! Windows folder bound into a container, NAD-033) is given a second name for
//! the file, which it refuses where anything has that name, and only then loses
//! the first. Between the two the file has both names; [`settled`] tells that
//! apart from two files, and from one name that the storage finds in either
//! case.
//!
//! **What moved is looked at, not inferred.** A failed answer does not tell
//! that nothing moved: a share may have done it and lost the reply. After every
//! movement both names are looked at, and what is there is compared with what
//! the file was recognized by before ([`Facts`]).
//!
//! **Private names.** Work on several files keeps some of them in a directory of
//! its own for a while, whose name nobody else can know. A file found there is
//! the one that was put there, whatever else looks like it.

use std::fs::File;
use std::io::{Read as _, Write as _};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;

use crate::filesystem::directory::{Exclusive, create_exclusive, remove_empty_child};
use crate::filesystem::movement::rename_no_replace;
use crate::filesystem::removal::{self, Outcome as Removal};
use crate::filesystem::workspace::{ContainedRoot, Flow, FsError, FsErrorKind, InputFile, flush_directory};
use crate::persistence::assets::Facts;
#[cfg(test)]
use crate::projects::storage::fault;
use crate::scan::walk::{facts as recorded, kind_of, name_of};

/// What a name holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    File(Facts),
    Directory,
    Link,
    /// Neither a file nor a directory.
    Other,
    Absent,
    /// A directory above it is a link or none.
    Unsafe,
    /// The storage did not tell.
    Unknown,
}

pub(crate) fn facts(stat: &Stat) -> Facts {
    let (size, modified_ms) = recorded(stat);
    Facts {
        device: stat.st_dev,
        file: stat.st_ino,
        size,
        modified_ns: i128::from(stat.st_mtime) * 1_000_000_000 + i128::from(stat.st_mtime_nsec),
        modified_ms,
    }
}

pub(crate) fn look(root: &ContainedRoot, path: &str) -> Found {
    seen(root, path).0
}

/// What `path` holds, and how many names that has.
fn seen(root: &ContainedRoot, path: &str) -> (Found, u64) {
    #[cfg(test)]
    if fault::at(root, "look", path) {
        return (Found::Unknown, 0);
    }
    match root.observe_listed(path) {
        Ok(None) => (Found::Absent, 0),
        Ok(Some(stat)) => {
            let found = match kind_of(&stat) {
                FileType::RegularFile => Found::File(facts(&stat)),
                FileType::Directory => Found::Directory,
                FileType::Symlink => Found::Link,
                _ => Found::Other,
            };
            (found, u64::from(stat.st_nlink))
        }
        Err(error) => match error.kind {
            FsErrorKind::Link | FsErrorKind::WrongType | FsErrorKind::InvalidPath | FsErrorKind::Escape => (Found::Unsafe, 0),
            _ => (Found::Unknown, 0),
        },
    }
}

/// Where a file that was to move from one name to another is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Moved {
    /// At the new name, as it is there.
    There(Facts),
    /// At the old one. `taken`: something else has the new name.
    Here { taken: bool },
    /// At both, as one file with two names.
    Twice,
    /// At neither, both having been seen.
    Gone,
    /// The storage did not tell.
    Unclear,
}

/// Where the file recognized by `file` is, of the names `from` and `to`.
pub(crate) fn settled(root: &ContainedRoot, from: &str, to: &str, file: &Facts) -> Moved {
    let ((old, _), (new, names)) = (seen(root, from), seen(root, to));
    placed(old, new, names, file)
}

/// Where the file is that `old` and `new` were seen for, `new` having `names`
/// names.
fn placed(old: Found, new: Found, names: u64, file: &Facts) -> Moved {
    if old == Found::Unknown || new == Found::Unknown {
        return Moved::Unclear;
    }
    // Two files may have one size and time, so these tell the file only where
    // neither name has its number.
    let numbered = [old, new].iter().any(|found| matches!(found, Found::File(now) if now.numbered_as(file)));
    let ours = |found: Found| match found {
        Found::File(now) if if numbered { now.numbered_as(file) } else { now.same_file(file) } => Some(now),
        _ => None,
    };
    match (ours(old), ours(new)) {
        // Storage that finds a name in either case shows one file with one name
        // at both, and taking either away would lose the file.
        (Some(old), Some(new)) if names >= 2 && old.numbered_as(&new) => Moved::Twice,
        (Some(_), _) => Moved::Here { taken: new != Found::Absent },
        (None, Some(now)) => Moved::There(now),
        (None, None) => Moved::Gone,
    }
}

/// The directory `path` lies in, unless that is `root` itself, and its name.
fn within<'p>(root: &ContainedRoot, path: &'p str) -> Result<(Option<ContainedRoot>, &'p str), FsError> {
    let parent = path.rsplit_once('/').map(|(parent, _)| root.open_listed_directory(parent)).transpose()?;
    Ok((parent, name_of(path)))
}

/// Gives the file a second name and takes the first away.
fn relink(from: (&ContainedRoot, &str), to: (&ContainedRoot, &str), file: &Facts) -> Result<(), Errno> {
    rustix::fs::linkat(from.0.dir(), from.1, to.0.dir(), to.1, AtFlags::empty())?;
    #[cfg(test)]
    if fault::at(from.0, "linked", from.1) {
        return Err(Errno::IO);
    }
    let linked = matches!(look(to.0, to.1), Found::File(now) if now.same_file(file));
    // What took the file's place meanwhile keeps its own name alone.
    let (directory, name) = if linked { from } else { to };
    rustix::fs::unlinkat(directory.dir(), name, AtFlags::empty())
}

/// Moves the file recognized by `file` from `from` to `to`, where nothing may
/// be, and looks.
pub(crate) fn relocate(root: &ContainedRoot, from: &str, to: &str, file: &Facts) -> Moved {
    relocate_within(root, from, to, file, true)
}

/// [`relocate`], flushing the directories only if `flush`: who moves many files
/// between the same directories flushes them once.
pub(crate) fn relocate_within(root: &ContainedRoot, from: &str, to: &str, file: &Facts, flush: bool) -> Moved {
    let (Ok((old, old_name)), Ok((new, new_name))) = (within(root, from), within(root, to)) else {
        return settled(root, from, to, file);
    };
    let (old, new) = (old.as_ref().unwrap_or(root), new.as_ref().unwrap_or(root));
    #[cfg(test)]
    if fault::at(root, "rename", from) {
        return settled(root, from, to, file);
    }
    // Looked at last before it moves: another file that took its place stays.
    if !matches!(look(old, old_name), Found::File(now) if now.same_file(file)) {
        return settled(root, from, to, file);
    }
    let renamed = rename_no_replace(old.dir(), old_name, new.dir(), new_name);
    #[cfg(test)]
    let renamed = if fault::at(root, "without-noreplace", from) && renamed.is_ok() {
        rename_no_replace(new.dir(), new_name, old.dir(), old_name).and(Err(Errno::INVAL.into()))
    } else {
        renamed
    };
    let refused = |error: &std::io::Error| Errno::from_io_error(error).is_some_and(|e| matches!(e, Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP));
    if renamed.as_ref().is_err_and(refused) {
        // What came of it is looked at below.
        let _ = relink((old, old_name), (new, new_name), file);
    }
    if flush {
        // Flushing narrows a crash window only, and storage may refuse it.
        let _ = flush_directory(new.dir());
        let _ = flush_directory(old.dir());
    }
    #[cfg(test)]
    let _ = fault::at(root, "moved", from);
    match settled(root, from, to, file) {
        Moved::Twice => single(root, from, to, file),
        moved => moved,
    }
}

/// Takes the name `to` from the file that has both names.
fn single(root: &ContainedRoot, from: &str, to: &str, file: &Facts) -> Moved {
    if let Ok((new, name)) = within(root, to) {
        let _ = rustix::fs::unlinkat(new.as_ref().unwrap_or(root).dir(), name, AtFlags::empty());
    }
    settled(root, from, to, file)
}

/// How a file that was to move was put back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Returned {
    /// It is where it was, and nowhere else.
    Back,
    /// It is at neither name.
    Gone,
    /// It could not be, or the storage did not tell.
    Astray,
}

/// Has the file be at `from` alone, wherever it is of the two.
pub(crate) fn put_back(root: &ContainedRoot, from: &str, to: &str, file: &Facts) -> Returned {
    let mut moved = settled(root, from, to, file);
    if moved == Moved::Twice {
        moved = single(root, from, to, file);
    }
    if let Moved::There(now) = moved {
        // Seen from the other end, it is there once it is back.
        moved = match relocate(root, to, from, &now) {
            Moved::There(_) => Moved::Here { taken: false },
            Moved::Gone => Moved::Gone,
            _ => Moved::Unclear,
        };
    }
    match moved {
        Moved::Here { .. } => Returned::Back,
        Moved::Gone => Returned::Gone,
        Moved::There(_) | Moved::Twice | Moved::Unclear => Returned::Astray,
    }
}

/// [`put_back`] where one of the names is private (see the module
/// documentation): `to`, or, with `from_private`, `from`.
pub(crate) fn put_back_private(root: &ContainedRoot, from: &str, to: &str, from_private: bool, file: &Facts) -> Returned {
    if settled(root, from, to, file) == Moved::Twice {
        return put_back(root, from, to, file);
    }
    let private = if from_private { from } else { to };
    match look(root, private) {
        Found::File(_) if from_private => Returned::Back,
        Found::File(now) => match relocate(root, to, from, &now) {
            Moved::There(_) => Returned::Back,
            Moved::Gone => Returned::Gone,
            _ => Returned::Astray,
        },
        Found::Unknown | Found::Unsafe => Returned::Astray,
        _ => put_back(root, from, to, file),
    }
}

/// How a file that is no longer wanted was taken away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Discarded {
    /// Nothing is at the name.
    Gone,
    /// Something is there that is not the file as it was left.
    Other,
    /// The storage did not tell, or did not do it.
    Unclear,
}

/// Takes the file recognized by `file` away from `path`, unless it was changed
/// since.
pub(crate) fn discard(root: &ContainedRoot, path: &str, file: &Facts) -> Discarded {
    match look(root, path) {
        Found::Absent => return Discarded::Gone,
        Found::File(now) if now.same_file(file) && (now.size, now.modified_ns) == (file.size, file.modified_ns) => {}
        Found::Unknown | Found::Unsafe => return Discarded::Unclear,
        _ => return Discarded::Other,
    }
    #[cfg(test)]
    if fault::at(root, "discard", path) {
        return Discarded::Unclear;
    }
    if let Ok((parent, name)) = within(root, path) {
        let _ = rustix::fs::unlinkat(parent.as_ref().unwrap_or(root).dir(), name, AtFlags::empty());
    }
    // A share may have done it and lost the reply.
    if look(root, path) == Found::Absent { Discarded::Gone } else { Discarded::Unclear }
}

/// Makes the private directory `name`.
pub(crate) fn set_aside(root: &ContainedRoot, name: &str) -> Result<(), String> {
    #[cfg(test)]
    if fault::at(root, "aside", name) {
        return Err("the private directory was refused".to_owned());
    }
    match create_exclusive(root, name, false, || Flow::Continue) {
        Exclusive::Created => Ok(()),
        Exclusive::Occupied(error) | Exclusive::Refused(error) | Exclusive::Uncertain(error) => Err(error.to_string()),
        Exclusive::Stopped => Err("stopped".to_owned()),
    }
}

/// What became of a private directory that was to be taken away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cleared {
    /// Nothing is left of it.
    Gone,
    /// It is there, and the storage, which answers, does not let it go: something
    /// is in it, has it open or denies it. That may last.
    Refused,
    /// The storage did not tell.
    Unknown,
}

/// Takes the private directory `name` away, or tells `None` where `decide`
/// stopped. Only what it holds of this operation's own making (`made`) goes with
/// it; a file of the project's keeps it.
pub(crate) fn clear_aside(root: &ContainedRoot, name: &str, made: bool, decide: impl FnMut() -> Flow) -> Option<Cleared> {
    #[cfg(test)]
    if fault::at(root, "clear", name) {
        return Some(Cleared::Refused);
    }
    let error = if made {
        match removal::remove_tree(root, name, decide).outcome {
            Removal::Complete | Removal::Absent(_) => return Some(Cleared::Gone),
            Removal::Stopped => return None,
            Removal::Failed(error) => error,
        }
    } else {
        match remove_empty_child(root, name) {
            Ok(_) => return Some(Cleared::Gone),
            Err(error) => error,
        }
    };
    // A share may have done it and lost the reply.
    Some(match look(root, name) {
        Found::Absent => Cleared::Gone,
        Found::Unknown => Cleared::Unknown,
        _ if error.kind == FsErrorKind::Unavailable => Cleared::Unknown,
        _ => Cleared::Refused,
    })
}

/// A file on its way into another, a part at a time.
pub(crate) struct Copying {
    input: InputFile,
    output: File,
    left: u64,
}

impl Copying {
    /// Begins to copy the file at `from`, recognized by `file`, to `to`, where
    /// nothing may be.
    pub(crate) fn begin(root: &ContainedRoot, from: &str, to: &str, file: &Facts) -> Result<Copying, String> {
        #[cfg(test)]
        if fault::at(root, "copy", from) {
            return Err("the copy was refused".to_owned());
        }
        let input = root.open_listed_file(from).map_err(|error| error.to_string())?;
        let stat = rustix::fs::fstat(&input).map_err(|error| error.to_string())?;
        let now = facts(&stat);
        if !now.same_file(file) || (now.size, now.modified_ns) != (file.size, file.modified_ns) {
            return Err("the file changed before it was copied".to_owned());
        }
        let (parent, name) = within(root, to).map_err(|error| error.to_string())?;
        // It may be read by whom the file it is copied from may.
        let mode = Mode::from_raw_mode(stat.st_mode & 0o777);
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let output = rustix::fs::openat(parent.as_ref().unwrap_or(root).dir(), name, flags, mode).map_err(|error| error.to_string())?;
        // Storage without permissions of its own may refuse them.
        let _ = rustix::fs::fchmod(&output, mode);
        Ok(Copying { left: input.len(), input, output: File::from(output) })
    }

    /// Copies the next part through `buffer`: whether all of it is copied.
    pub(crate) fn go_on(&mut self, buffer: &mut [u8]) -> Result<bool, String> {
        let read = loop {
            match self.input.read(buffer) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                read => break read.map_err(|error| error.to_string())?,
            }
        };
        if read as u64 > self.left || read == 0 && self.left > 0 {
            return Err("the file changed while it was copied".to_owned());
        }
        self.left -= read as u64;
        self.output.write_all(&buffer[..read]).map_err(|error| error.to_string())?;
        if read == 0 {
            // A share may tell only here that something was not written.
            self.output.sync_all().map_err(|error| error.to_string())?;
        }
        Ok(read == 0)
    }
}

#[cfg(test)]
mod tests;
