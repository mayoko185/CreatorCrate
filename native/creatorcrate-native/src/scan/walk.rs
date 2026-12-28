//! What a project's directory holds, observed without a database: which
//! entries the asset index knows, and the traversal that lists them.
//!
//! The rules are the application's (`src/services/asset-scanner.js`,
//! `src/services/asset-metadata.js`): a recorded file whose extension, media
//! type or time were derived differently here would be rewritten by its next
//! scan.
//!
//! A traversal either observes the whole project or ends without an answer.
//! The one thing it goes on without is an entry confirmed to be gone: missing
//! from a directory that is itself still there and answers. Anything else it
//! cannot observe ends it, as what it did not see would otherwise be taken for
//! missing.

use std::borrow::Cow;
use std::os::unix::ffi::OsStrExt;
use std::time::{Duration, Instant};

use rustix::fs::{AtFlags, FileType, Stat};
use rustix::io::Errno;

use super::animation::{self, Unread};
use super::set::{Budget, Capacity, DIRECTORY, Full, IGNORED, LISTED, Mark, Set, VANISHED};
use crate::filesystem::read::EntryKind;
use crate::filesystem::workspace::{ContainedRoot, FsError, FsErrorKind, classify};

/// How much a traversal does before it gives other work its turn.
pub(crate) const SLICE_ENTRIES: usize = 256;
pub(crate) const SLICE: Duration = Duration::from_millis(25);

const SKIPPED_NAMES: [&[u8]; 4] = [b"project.json", b".DS_Store", b"Thumbs.db", b"desktop.ini"];
const TEMPORARY_MANIFEST: &[u8] = b".project.json.tmp";

/// The last component of `path`.
pub(crate) fn name_of(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// A file name's extension, in lower case and without its dot; empty for a
/// name whose only dot begins it.
pub(crate) fn extension(name: &str) -> Cow<'_, str> {
    match name.rfind('.') {
        None | Some(0) => Cow::Borrowed(""),
        Some(dot) => {
            let extension = &name[dot + 1..];
            if extension.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
                Cow::Borrowed(extension)
            } else {
                Cow::Owned(extension.to_lowercase())
            }
        }
    }
}

pub(crate) fn media_type(extension: &str) -> &'static str {
    match extension {
        "png" => "image/png",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        "bmp" => "image/bmp",
        "gif" => "image/gif",
        "tif" | "tiff" => "image/tiff",
        "kra" | "krz" => "application/x-krita",
        "webm" => "video/webm",
        "mp4" => "video/mp4",
        "cbz" => "application/vnd.comicbook+zip",
        "cbr" => "application/vnd.comicbook-rar",
        "cb7" => "application/x-cb7",
        _ => "application/octet-stream",
    }
}

pub(crate) fn is_comic(extension: &str) -> bool {
    matches!(extension, "cbz" | "cbr" | "cb7")
}

/// A name the scan passes over whatever it is: the application's own and the
/// systems' files, a manifest being replaced, and anything hidden directly in
/// the project's directory.
fn skipped_name(name: &[u8], root: bool) -> bool {
    let manifest = || {
        name.strip_prefix(b".")
            .and_then(|rest| rest.strip_suffix(TEMPORARY_MANIFEST))
            .is_some_and(|hex| !hex.is_empty() && hex.iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)))
    };
    (root && name.first() == Some(&b'.')) || SKIPPED_NAMES.contains(&name) || manifest()
}

fn skipped_directory(name: &[u8]) -> bool {
    name.first() == Some(&b'.')
}

/// Archives that are no comics.
fn skipped_file(name: &[u8]) -> bool {
    let extension = match name.iter().rposition(|b| *b == b'.') {
        None | Some(0) => return false,
        Some(dot) => &name[dot + 1..],
    };
    extension.eq_ignore_ascii_case(b"zip") || extension.eq_ignore_ascii_case(b"7z")
}

/// Whether the rules keep a file at `path` out of the index.
pub(crate) fn is_excluded(path: &str) -> bool {
    let mut components = path.split('/').map(str::as_bytes).enumerate().peekable();
    while let Some((depth, name)) = components.next() {
        let last = components.peek().is_none();
        if skipped_name(name, depth == 0) || if last { skipped_file(name) } else { skipped_directory(name) } {
            return true;
        }
    }
    false
}

/// A requested path as the application compares it with a file's.
pub(crate) fn normalized(path: &str) -> Cow<'_, str> {
    if path.contains('\\') {
        return Cow::Owned(path.replace('\\', "/").trim_matches('/').to_owned());
    }
    Cow::Borrowed(path.trim_matches('/'))
}

/// What an inspection of the requested path `path` establishes, for one the
/// scan's rules keep it from observing: `e` where nothing is there or no
/// directory is, `i` for a directory, which is neither entered nor accounted
/// for, and for storage that does not say. 0 for a path it observes.
pub(crate) fn inspect_excluded(root: &ContainedRoot, path: &str) -> u8 {
    let path = normalized(path);
    if path.is_empty() || !(is_excluded(&path) || skipped_directory(name_of(&path).as_bytes())) {
        return 0;
    }
    match root.observe_listed(&path) {
        Ok(Some(stat)) if kind_of(&stat) == FileType::Directory => b'i',
        Ok(_) => b'e',
        Err(_) => b'i',
    }
}

pub(crate) fn kind_of(stat: &Stat) -> FileType {
    FileType::from_raw_mode(stat.st_mode)
}

/// A file's size and modification time as the index holds them.
pub(crate) fn facts(stat: &Stat) -> (i64, i64) {
    (stat.st_size, crate::backup::modified_millis(stat.st_mtime as i64, stat.st_mtime_nsec as i64))
}

/// Why a scan ended without observing the whole project.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Abort {
    Stopped,
    Full(Full),
    /// What could not be observed, and how that is classified.
    Storage(FsErrorKind),
    /// An entry whose name is not text the index can hold.
    Name,
}

impl From<Full> for Abort {
    fn from(full: Full) -> Abort {
        Abort::Full(full)
    }
}

impl From<FsError> for Abort {
    fn from(error: FsError) -> Abort {
        Abort::Storage(error.kind)
    }
}

/// Whether the file `name` of `directory` is animated, where that is asked.
/// `Err(Missing)` only for confirmed absence.
pub(crate) fn animated(
    directory: &ContainedRoot,
    name: &str,
    stop: &dyn Fn() -> bool,
) -> Result<Result<Option<bool>, FsError>, Abort> {
    let extension = extension(name_of(name));
    if extension != "gif" && extension != "webp" {
        return Ok(Ok(None));
    }
    let mut file = match directory.open_listed_file(name) {
        Ok(file) => file,
        Err(error) => return Ok(Err(error)),
    };
    let len = file.len();
    match animation::inspect(&mut file, len, &extension, stop) {
        Ok(animated) => Ok(Ok(animated)),
        Err(Unread::Stopped) => Err(Abort::Stopped),
        Err(Unread::Failed(error)) => Err(classify("read listed file", error).into()),
    }
}

/// The directory whose entries are being looked at.
struct Current {
    /// `None` for the project's own.
    index: Option<usize>,
    directory: ContainedRoot,
    before: Mark,
    next: usize,
}

/// A traversal in progress, resumed slice by slice.
///
/// The set itself is the queue: a directory is an entry of it, and its
/// children are added behind it. Only the project's directory and the one
/// being looked at are open between slices.
#[derive(Default)]
pub(crate) struct Walk {
    began: bool,
    current: Option<Current>,
    /// Entries before this one that are directories were listed.
    listed: usize,
    pub(crate) vanished: usize,
}

/// What a slice of the traversal works with.
pub(crate) struct Slice<'s> {
    pub(crate) set: &'s mut Set,
    pub(crate) budget: &'s mut Budget,
    pub(crate) capacity: &'s dyn Capacity,
    pub(crate) stop: &'s dyn Fn() -> bool,
}

impl Walk {
    /// Observes the next entries beneath `root`; whether that was all.
    pub(crate) fn advance(&mut self, root: &ContainedRoot, slice: &mut Slice<'_>) -> Result<bool, Abort> {
        let until = Instant::now() + SLICE;
        if !self.began {
            self.list(root, None, slice)?;
            self.began = true;
        }
        for _ in 0..SLICE_ENTRIES {
            if (slice.stop)() {
                return Err(Abort::Stopped);
            }
            if !self.observe_next(root, slice)? {
                return Ok(true);
            }
            if Instant::now() >= until {
                break;
            }
        }
        Ok(false)
    }

    /// Looks at one file or lists one directory; false when none is left.
    fn observe_next(&mut self, root: &ContainedRoot, slice: &mut Slice<'_>) -> Result<bool, Abort> {
        while let Some(current) = self.current.as_mut() {
            if current.next == slice.set.len() {
                self.current = None;
                break;
            }
            let index = current.next;
            current.next += 1;
            if slice.set.get(index).flags & LISTED != 0 {
                self.look(root, index, slice)?;
                return Ok(true);
            }
        }
        while self.listed < slice.set.len() {
            let index = self.listed;
            self.listed += 1;
            if slice.set.get(index).flags & DIRECTORY != 0 {
                self.list(root, Some(index), slice)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn lose(&mut self, index: usize, set: &mut Set) {
        set.get_mut(index).flags = VANISHED;
        self.vanished += 1;
    }

    /// Adds the entries of the directory at `index` to the set.
    fn list(&mut self, root: &ContainedRoot, index: Option<usize>, slice: &mut Slice<'_>) -> Result<(), Abort> {
        let opened = match index {
            None => root.open_same(),
            Some(index) => {
                let entry = *slice.set.get(index);
                root.open_listed_directory(slice.set.path(&entry))
            }
        };
        let directory = match (opened, index) {
            (Ok(directory), _) => directory,
            // Gone, or a link in its place, which is never followed: no
            // directory of the project is there any more.
            (Err(error), Some(index)) if matches!(error.kind, FsErrorKind::Missing | FsErrorKind::Link) => {
                self.lose(index, slice.set);
                return Ok(());
            }
            (Err(error), _) => return Err(error.into()),
        };
        let before = slice.set.mark();
        match enumerate(&directory, index, slice) {
            Ok(()) => {
                self.current = Some(Current { index, directory, before, next: before.entries() });
                Ok(())
            }
            Err(abort) => {
                self.current = Some(Current { index, directory, before, next: before.entries() });
                self.gone(root, slice, abort)
            }
        }
    }

    /// Looks at the listed file at `index` through its open directory.
    fn look(&mut self, root: &ContainedRoot, index: usize, slice: &mut Slice<'_>) -> Result<(), Abort> {
        let Some(current) = self.current.as_ref() else { return Ok(()) };
        let entry = *slice.set.get(index);
        let name = name_of(slice.set.path(&entry));
        let looked = match rustix::fs::statat(current.directory.dir(), name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => match kind_of(&stat) {
                FileType::RegularFile => animated(&current.directory, name, slice.stop)?.map(|animated| Some((stat, animated))),
                FileType::Symlink => Ok(None),
                _ => Err(FsError::new(FsErrorKind::WrongType, "no longer a file")),
            },
            Err(Errno::NOENT) => {
                let missing = FsError::new(FsErrorKind::Missing, "gone");
                Err(current.directory.check_present().err().unwrap_or(missing))
            }
            Err(error) => Err(classify("observe listed entry", error.into())),
        };
        match looked {
            Ok(Some((stat, animated))) => {
                let entry = slice.set.get_mut(index);
                entry.flags = 0;
                (entry.file_size, entry.file_mtime_ms) = facts(&stat);
                entry.set_animated(animated);
            }
            Ok(None) => slice.set.get_mut(index).flags = IGNORED,
            Err(error) => match error.kind {
                FsErrorKind::Link => slice.set.get_mut(index).flags = IGNORED,
                FsErrorKind::Missing | FsErrorKind::WrongType => self.lose(index, slice.set),
                _ => return self.gone(root, slice, error.into()),
            },
        }
        Ok(())
    }

    /// The directory being looked at failed with `abort`. Goes on without it
    /// only where it is itself confirmed to be gone: its open handle has no
    /// name left, and the project, which is still there, has none for it
    /// either. What it was seen to hold went with it.
    fn gone(&mut self, root: &ContainedRoot, slice: &mut Slice<'_>, abort: Abort) -> Result<(), Abort> {
        let Some(current) = self.current.take() else { return Err(abort) };
        let (Some(index), Abort::Storage(FsErrorKind::Unavailable | FsErrorKind::Missing)) = (current.index, &abort) else {
            return Err(abort);
        };
        let unlinked = rustix::fs::fstat(current.directory.dir()).is_ok_and(|stat| stat.st_nlink == 0);
        let entry = *slice.set.get(index);
        if !unlinked || !matches!(root.observe_listed(slice.set.path(&entry)), Ok(None)) || root.check_present().is_err() {
            return Err(abort);
        }
        slice.set.truncate(current.before);
        self.lose(index, slice.set);
        Ok(())
    }
}

fn enumerate(directory: &ContainedRoot, parent: Option<usize>, slice: &mut Slice<'_>) -> Result<(), Abort> {
    for (count, entry) in directory.entries()?.enumerate() {
        if count % SLICE_ENTRIES == 0 && (slice.stop)() {
            return Err(Abort::Stopped);
        }
        let entry = entry?;
        let name = entry.name().as_bytes();
        if skipped_name(name, parent.is_none()) {
            continue;
        }
        let flags = match entry.kind() {
            // Neither followed nor opened.
            EntryKind::Symlink | EntryKind::Other => continue,
            EntryKind::Directory if skipped_directory(name) => continue,
            EntryKind::File if skipped_file(name) => continue,
            EntryKind::Directory => DIRECTORY,
            EntryKind::File => LISTED,
        };
        let name = std::str::from_utf8(name).map_err(|_| Abort::Name)?;
        slice.set.push_child(parent, name, flags, slice.budget, slice.capacity)?;
    }
    Ok(())
}
