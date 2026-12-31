//! One small file directly in a project's directory, handled by what it was
//! seen to hold: read without following a link, moved aside, put back and
//! removed. Everything goes through the directory's own open handle, so a
//! directory renamed meanwhile is still the one that was proven.
//!
//! **Never compared and then unlinked.** An entry is removed only from a name
//! nobody else knows: it is first renamed to an unpredictable sibling name,
//! read again there, and only then unlinked if it is still what was judged
//! ([`set_aside`], [`discard`]). What was moved and is something else goes back
//! without replacing whatever took its place ([`put_back`]), and what cannot go
//! back stays where it is.
//!
//! **File IDs.** Storage may report none (0, as SMB without server file IDs),
//! which proves nothing: what an entry holds then decides alone. They are used
//! within one attempt and never recorded.

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::IntoRawFd as _;

use cap_std::fs::Dir;
use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags, Stat};
use rustix::io::Errno;
use sha2::{Digest as _, Sha256};

use crate::authentication::{fill_random, lower_hex};
use crate::filesystem::workspace::flush_directory;

/// How often another name is tried for one that is taken.
const NAMES: usize = 8;

/// What an entry was recognized by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Evidence {
    size: u64,
    digest: [u8; 32],
    identity: (u64, u64),
}

impl Evidence {
    /// Its size and digest, without what only holds within one attempt.
    pub(super) fn content(&self) -> (u64, [u8; 32]) {
        (self.size, self.digest)
    }

    fn matches(&self, other: &Evidence) -> bool {
        self.content() == other.content() && same_file(self.identity, other.identity)
    }
}

/// A file ID of 0 is unknown, which contradicts nothing.
fn same_file(a: (u64, u64), b: (u64, u64)) -> bool {
    a.1 == 0 || b.1 == 0 || a == b
}

fn identity(stat: &Stat) -> (u64, u64) {
    (stat.st_dev, stat.st_ino)
}

/// What is at a name.
#[derive(Debug)]
pub(super) enum Entry {
    Missing,
    Link,
    /// A directory or another entry that is no regular file.
    Other,
    /// It was replaced while it was read.
    Changed,
    /// The storage did not tell.
    Unreadable,
    /// The directory itself is gone.
    Detached,
    /// `None` for its bytes where they are more than may be read.
    File(Option<Vec<u8>>, Evidence),
}

/// The entry `name` of `dir`, of which at most `limit` bytes are read.
pub(super) fn inspect(dir: &Dir, name: &str, limit: usize) -> Entry {
    let absent = || match rustix::fs::fstat(dir) {
        Ok(stat) if stat.st_nlink == 0 => Entry::Detached,
        Ok(_) => Entry::Missing,
        Err(_) => Entry::Unreadable,
    };
    let before = match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return absent(),
        Err(_) => return Entry::Unreadable,
    };
    #[cfg(test)]
    if fault::at(dir, "read") {
        return Entry::Unreadable;
    }
    match FileType::from_raw_mode(before.st_mode) {
        FileType::RegularFile => {}
        FileType::Symlink => return Entry::Link,
        _ => return Entry::Other,
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let file = match rustix::fs::openat(dir, name, flags, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => return absent(),
        Err(Errno::LOOP) => return Entry::Link,
        Err(_) => return Entry::Unreadable,
    };
    let Ok(opened) = rustix::fs::fstat(&file) else { return Entry::Unreadable };
    if FileType::from_raw_mode(opened.st_mode) != FileType::RegularFile || !same_file(identity(&opened), identity(&before)) {
        return Entry::Changed;
    }
    // One byte beyond the most that is accepted, so that growth is noticed.
    let mut bytes = Vec::with_capacity(usize::try_from(opened.st_size).unwrap_or(limit).min(limit) + 1);
    if file.take(limit as u64 + 1).read_to_end(&mut bytes).is_err() {
        return Entry::Unreadable;
    }
    let evidence = Evidence {
        size: u64::try_from(opened.st_size).unwrap_or(u64::MAX).max(bytes.len() as u64),
        digest: Sha256::digest(&bytes).into(),
        identity: identity(&opened),
    };
    let whole = evidence.size <= limit as u64;
    Entry::File(whole.then_some(bytes), evidence)
}

/// Directory flushing narrows a crash window only, and storage may refuse it.
fn flush(dir: &Dir) {
    let _ = flush_directory(dir);
}

/// Why no file was created.
#[derive(Debug)]
pub(crate) enum Uncreated {
    /// Something has the name, and was left untouched.
    Occupied,
    /// Nothing was created.
    Refused,
    /// The name was exposed and what is at it is not confirmed to be what was
    /// written. It stays exactly as it is: no check of a name can show that it
    /// is still this attempt's own when it is unlinked.
    Remnant,
}

/// Creates `name` with exactly `bytes`, never over anything, and confirms it.
pub(super) fn create(dir: &Dir, name: &str, bytes: &[u8]) -> Result<Evidence, Uncreated> {
    #[cfg(test)]
    if fault::at(dir, "create") {
        return Err(Uncreated::Refused);
    }
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut file = match rustix::fs::openat(dir, name, flags, Mode::from_raw_mode(0o644)) {
        Ok(fd) => File::from(fd),
        Err(Errno::EXIST) => return Err(Uncreated::Occupied),
        Err(_) => return Err(Uncreated::Refused),
    };
    let created = rustix::fs::fstat(&file).map(|stat| identity(&stat));
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    #[cfg(test)]
    let written = if fault::at(dir, "written") { Err(Errno::IO.into()) } else { written };
    // Storage may report a failed write only as the file is closed.
    // SAFETY: the descriptor is this function's own and is given up here.
    let closed = unsafe { libc::close(file.into_raw_fd()) } == 0;
    let (Ok(created), Ok(()), true) = (created, written, closed) else { return Err(Uncreated::Remnant) };
    flush(dir);
    match inspect(dir, name, bytes.len()) {
        Entry::File(Some(found), evidence) if found == bytes && same_file(evidence.identity, created) => Ok(evidence),
        _ => Err(Uncreated::Remnant),
    }
}

/// How an entry that was moved aside came back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Returned {
    Back,
    /// It is back, and still under the other name as well.
    BackAndKept,
    /// Nothing was left to put back.
    Gone,
    /// Something else has its name.
    Occupied,
    Failed,
}

impl Returned {
    /// Whether an entry is left under the other name.
    pub(super) fn kept(self) -> bool {
        !matches!(self, Returned::Back | Returned::Gone)
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Returned::Back => "restored",
            Returned::BackAndKept => "restored-retained",
            Returned::Gone => "gone",
            Returned::Occupied => "occupied",
            Returned::Failed => "failed",
        }
    }
}

/// Puts what is at `from` back at `to`, never replacing what is there now: by
/// a link, which fails rather than replaces, and where the storage has none by
/// a new file with exactly its bytes.
pub(super) fn put_back(dir: &Dir, from: &str, to: &str, limit: usize) -> Returned {
    match rustix::fs::statat(dir, from, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => {}
        Err(Errno::NOENT) => return Returned::Gone,
        Err(_) => return Returned::Failed,
    }
    let linked = rustix::fs::linkat(dir, from, dir, to, AtFlags::empty());
    #[cfg(test)]
    let linked = if linked.is_ok() && fault::at(dir, "link") {
        let _ = rustix::fs::unlinkat(dir, to, AtFlags::empty());
        Err(Errno::OPNOTSUPP)
    } else {
        linked
    };
    match linked {
        Ok(()) => {
            // Both names are the same file until the other one is gone.
            let _ = rustix::fs::unlinkat(dir, from, AtFlags::empty());
            flush(dir);
            return Returned::Back;
        }
        Err(Errno::EXIST) => return Returned::Occupied,
        Err(Errno::PERM | Errno::OPNOTSUPP | Errno::NOSYS | Errno::XDEV | Errno::INVAL | Errno::MLINK) => {}
        Err(_) => return Returned::Failed,
    }
    copy_back(dir, from, to, limit)
}

fn copy_back(dir: &Dir, from: &str, to: &str, limit: usize) -> Returned {
    let (bytes, evidence) = match inspect(dir, from, limit) {
        Entry::File(Some(bytes), evidence) => (bytes, evidence),
        Entry::Missing => return Returned::Gone,
        _ => return Returned::Failed,
    };
    match create(dir, to, &bytes) {
        Ok(_) if discard(dir, from, &evidence, limit) => Returned::Back,
        Ok(_) => Returned::BackAndKept,
        Err(Uncreated::Occupied) => Returned::Occupied,
        Err(_) => Returned::Failed,
    }
}

/// Why an entry was not moved aside.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unmoved {
    /// It was gone before it could be moved.
    Gone,
    /// What was moved was not what was seen. `kept`: it could not be put back.
    Changed { kept: bool },
    Unavailable { kept: bool },
}

/// `prefix`, the time and 72 random bits.
fn aside(prefix: &str) -> Option<String> {
    let mut random = [0u8; 9];
    fill_random(&mut random).ok()?;
    let mut time = Vec::with_capacity(13);
    let mut left = crate::persistence::now_ms().unsigned_abs();
    while left > 0 || time.is_empty() {
        time.push(char::from_digit((left % 36) as u32, 36)?);
        left /= 36;
    }
    let time: String = time.into_iter().rev().collect();
    Some(format!("{prefix}{time}-{}", *lower_hex(&random)))
}

/// Renames `from` to the free name `to`. The name is unpredictable, so storage
/// that cannot refuse to replace is asked whether it is free beforehand.
fn rename_aside(dir: &Dir, from: &str, to: &str) -> Result<(), Errno> {
    match rustix::fs::renameat_with(dir, from, dir, to, RenameFlags::NOREPLACE) {
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => match rustix::fs::statat(dir, to, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Err(Errno::EXIST),
            Err(Errno::NOENT) => rustix::fs::renameat(dir, from, dir, to),
            Err(error) => Err(error),
        },
        outcome => outcome,
    }
}

/// Moves the entry `name` to a new name beginning with `prefix` and proves
/// that it is the one seen as `evidence`; the name it then has.
pub(super) fn set_aside(dir: &Dir, name: &str, prefix: &str, evidence: &Evidence, limit: usize) -> Result<String, Unmoved> {
    for _ in 0..NAMES {
        let Some(moved) = aside(prefix) else { break };
        #[cfg(test)]
        if fault::at(dir, "aside") {
            return Err(Unmoved::Unavailable { kept: false });
        }
        let renamed = rename_aside(dir, name, &moved);
        #[cfg(test)]
        let renamed = if fault::at(dir, "aside-reply") { Err(Errno::IO) } else { renamed };
        match renamed {
            Ok(()) => {}
            Err(Errno::EXIST | Errno::NOTEMPTY) => continue,
            Err(error) => {
                // A failed answer does not tell that nothing moved: a share may
                // have done it and lost the reply.
                if rustix::fs::statat(dir, moved.as_str(), AtFlags::SYMLINK_NOFOLLOW).is_err() {
                    return Err(if error == Errno::NOENT { Unmoved::Gone } else { Unmoved::Unavailable { kept: false } });
                }
                return Err(Unmoved::Unavailable { kept: put_back(dir, &moved, name, limit).kept() });
            }
        }
        flush(dir);
        let found = inspect(dir, &moved, limit);
        if matches!(&found, Entry::File(_, now) if now.matches(evidence)) {
            return Ok(moved);
        }
        let kept = put_back(dir, &moved, name, limit).kept();
        return Err(match found {
            Entry::Unreadable => Unmoved::Unavailable { kept },
            _ => Unmoved::Changed { kept },
        });
    }
    Err(Unmoved::Unavailable { kept: false })
}

/// Removes the entry moved aside to `name`, only while it is still what was
/// seen as `evidence`; whether nothing is left there.
pub(super) fn discard(dir: &Dir, name: &str, evidence: &Evidence, limit: usize) -> bool {
    match inspect(dir, name, limit) {
        Entry::Missing => return true,
        Entry::File(_, now) if now.matches(evidence) => {}
        _ => return false,
    }
    #[cfg(test)]
    if fault::at(dir, "unlink") {
        return false;
    }
    let removed = matches!(rustix::fs::unlinkat(dir, name, AtFlags::empty()), Ok(()) | Err(Errno::NOENT));
    flush(dir);
    removed
}

/// What tests have happen at a point of what is done in one directory.
#[cfg(test)]
pub(super) mod fault {
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;
    use std::sync::{Mutex, PoisonError};

    use cap_std::fs::Dir;

    /// Called at its point; whether the step there fails.
    type Fault = Box<dyn FnMut() -> bool + Send>;
    static FAULTS: Mutex<Vec<(u64, &'static str, Fault)>> = Mutex::new(Vec::new());

    /// Has `fault` called at `point` of what is done in `directory`.
    pub(crate) fn arm(directory: &Path, point: &'static str, fault: impl FnMut() -> bool + Send + 'static) {
        let id = std::fs::metadata(directory).unwrap().ino();
        FAULTS.lock().unwrap_or_else(PoisonError::into_inner).push((id, point, Box::new(fault)));
    }

    /// Nothing fails in `directory` any more.
    pub(crate) fn clear(directory: &Path) {
        let id = std::fs::metadata(directory).unwrap().ino();
        FAULTS.lock().unwrap_or_else(PoisonError::into_inner).retain(|(of, ..)| *of != id);
    }

    pub(super) fn at(dir: &Dir, point: &str) -> bool {
        let Ok(stat) = rustix::fs::fstat(dir) else { return false };
        let mut faults = FAULTS.lock().unwrap_or_else(PoisonError::into_inner);
        let mut fails = false;
        for (_, _, fault) in faults.iter_mut().filter(|(id, at, _)| *id == stat.st_ino && *at == point) {
            fails |= fault();
        }
        fails
    }
}
