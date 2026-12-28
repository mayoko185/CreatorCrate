//! Shared contained reads: opening files and directories without following
//! symbolic links, bounded byte windows of an opened file, and incremental
//! directory enumeration.
//!
//! Existing asset and scanner callers refuse every symbolic link, including
//! one that stays inside the project, so the `_nofollow` opens resolve a path
//! one plain component at a time with `openat(O_NOFOLLOW)` beneath the root's
//! directory handle. `relative_path` has already refused `..`, absolute paths
//! and empty components, so no single step can leave the directory it starts
//! from; mount points beneath a root are crossed like any directory.
//!
//! An enumeration observes names and their types at one moment. It grants no
//! authority over an entry: a caller re-opens what it found through these same
//! functions, which check the type again on the opened handle.
//!
//! HTTP range syntax, media revisions, decoder lifecycles, scanner filters
//! and catalogue reconciliation stay with the callers.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStringExt;
use std::thread;
use std::time::Duration;

use cap_std::fs::{Dir, File};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, RawDir, Stat};
use rustix::io::Errno;

use super::workspace::{
    ContainedRoot, Flow, FsError, FsErrorKind, InputFile, Streamed, classify, relative_path, stream,
};

/// Pauses between attempts of an open refused as transient: about 1.5 s in
/// all, above the roughly one-second window recorded on the reference SMB
/// topology.
const TRANSIENT_OPEN_DELAYS_MS: [u64; 5] = [50, 100, 200, 400, 800];

/// Repeats a read-only open that failed with `EINVAL`.
///
/// The Linux CIFS client refuses to open a name with `EINVAL` for about a
/// second after it was hard-linked, while its deferred close of the linked
/// file is pending (recorded in WP 1.4b); afterwards the same open succeeds.
/// Every path reaching an open has already passed `relative_path`, and the
/// open flags are fixed, so `EINVAL` here does not describe the request.
/// Opening read-only has no effect to repeat. Nothing else is retried:
/// missing, denied, unsafe and wrong-type results are final.
pub(super) fn retry_transient_open<T>(mut open: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for delay in TRANSIENT_OPEN_DELAYS_MS {
        match open() {
            Err(e) if e.raw_os_error() == Some(Errno::INVAL.raw_os_error()) => {
                thread::sleep(Duration::from_millis(delay));
            }
            other => return other,
        }
    }
    open()
}

/// What one component of a path is opened as.
#[derive(Clone, Copy)]
pub(super) enum Component {
    /// A directory opened only to reach names beneath it.
    Traverse,
    /// The final directory, opened for reading.
    Directory,
    /// The final file, opened for reading.
    File,
}

/// Opens one plain `name` in `parent` without following a symbolic link.
///
/// A traversed directory is opened `O_PATH`, which needs only search
/// permission on it, like the existing Node reader's path resolution: reading
/// a known file must not require permission to list the directories above it.
/// Looking a name up beneath such a handle still requires search permission.
/// The final component is opened read-only, non-blocking so that a FIFO cannot
/// hold the open waiting for a peer.
pub(super) fn open_component(
    parent: BorrowedFd<'_>,
    name: &str,
    component: Component,
    what: &str,
) -> Result<OwnedFd, FsError> {
    let read = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    let flags = OFlags::CLOEXEC
        | match component {
            // Without O_DIRECTORY, O_PATH | O_NOFOLLOW would open a symbolic
            // link itself instead of refusing it.
            Component::Traverse => OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW,
            Component::Directory => read | OFlags::DIRECTORY,
            Component::File => read,
        };
    retry_transient_open(|| {
        rustix::fs::openat(parent, name, flags, Mode::empty()).map_err(Into::into)
    })
    .map_err(|e| {
        // O_NOFOLLOW refuses a symbolic link with ELOOP, but together with
        // O_DIRECTORY Linux reports ENOTDIR, as for a file; only then is the
        // name looked at again, without following it, to tell which.
        let errno = e.raw_os_error();
        let link = errno == Some(Errno::LOOP.raw_os_error())
            || (errno == Some(Errno::NOTDIR.raw_os_error())
                && rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)
                    .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::Symlink));
        if link {
            FsError::new(
                FsErrorKind::Link,
                format!("{what}: {name:?} is a symbolic link"),
            )
        } else {
            classify(what, e)
        }
    })
}

impl ContainedRoot {
    /// Opens the regular file at relative `path` for reading, refusing a
    /// symbolic link at any component.
    pub fn open_regular_file_nofollow(&self, path: &str) -> Result<InputFile, FsError> {
        let what = format!("open input {path}");
        let fd = self.open_nofollow(path, Component::File, &what)?;
        InputFile::regular(File::from_std(fd.into()), &what)
    }

    /// Opens the directory at relative `path`, refusing a symbolic link at
    /// any component. The result is a root for paths beneath it. Like an
    /// enumeration, this needs read permission on the directory itself; a
    /// known file beneath a search-only directory is opened by its full path.
    pub fn open_directory_nofollow(&self, path: &str) -> Result<ContainedRoot, FsError> {
        let what = format!("open directory {path}");
        let fd = self.open_nofollow(path, Component::Directory, &what)?;
        Ok(ContainedRoot::from_dir(Dir::from_std_file(fd.into())))
    }

    /// Opens relative `path` component by component without following a
    /// symbolic link; every component but the last is traversed, and the
    /// last is opened as `last`.
    pub(super) fn open_nofollow(
        &self,
        path: &str,
        last: Component,
        what: &str,
    ) -> Result<OwnedFd, FsError> {
        relative_path(path)?;
        self.walk_nofollow(path, last, what)
    }

    /// [`ContainedRoot::open_nofollow`] of a path already known to be made of
    /// plain names.
    fn walk_nofollow(&self, path: &str, last: Component, what: &str) -> Result<OwnedFd, FsError> {
        let mut components = path.split('/').peekable();
        let mut held: Option<OwnedFd> = None;
        while let Some(name) = components.next() {
            let parent = held.as_ref().map_or(self.dir.as_fd(), |fd| fd.as_fd());
            let component = if components.peek().is_none() {
                last
            } else {
                Component::Traverse
            };
            match open_component(parent, name, component, what) {
                Ok(fd) => held = Some(fd),
                // A missing entry beneath a directory that is itself gone or
                // unreachable says nothing about the entry.
                Err(error) if error.kind == FsErrorKind::Missing => {
                    return Err(self.check_present().err().unwrap_or(error));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(held.expect("a validated path has at least one component"))
    }

    /// This root through a handle of its own.
    pub(crate) fn open_same(&self) -> Result<ContainedRoot, FsError> {
        self.dir.try_clone().map(ContainedRoot::from_dir).map_err(|e| classify("open directory", e))
    }

    /// Opens the directory at `path`, each component of which an enumeration
    /// beneath this root reported, refusing a symbolic link at any of them.
    ///
    /// A request's path is refused for what no request needs to name
    /// (`relative_path`: its length, control characters, a backslash). Names
    /// the storage itself reported are held to what keeps the walk contained
    /// alone, or a tree holding one such name could never be observed whole.
    pub(crate) fn open_listed_directory(&self, path: &str) -> Result<ContainedRoot, FsError> {
        let fd = self.open_listed(path, Component::Directory)?;
        Ok(ContainedRoot::from_dir(Dir::from_std_file(fd.into())))
    }

    /// Opens the regular file at `path` as
    /// [`ContainedRoot::open_listed_directory`] opens a directory.
    pub(crate) fn open_listed_file(&self, path: &str) -> Result<InputFile, FsError> {
        let fd = self.open_listed(path, Component::File)?;
        InputFile::regular(File::from_std(fd.into()), "open listed file")
    }

    fn open_listed(&self, path: &str, last: Component) -> Result<OwnedFd, FsError> {
        if path.split('/').any(|name| matches!(name, "" | "." | "..") || name.contains('\0')) {
            return Err(FsError::new(FsErrorKind::InvalidPath, "a listed path has a component that is no entry's name"));
        }
        self.walk_nofollow(path, last, "open listed entry")
    }

    /// What is at the listed path `path` now, without following a symbolic
    /// link at any component. `None` only for confirmed absence: the
    /// directory the entry is missing from still exists and answers.
    pub(crate) fn observe_listed(&self, path: &str) -> Result<Option<Stat>, FsError> {
        let (parent, name) = match path.rsplit_once('/') {
            Some((parent, name)) => (Some(parent), name),
            None => (None, path),
        };
        let held = match parent.map(|parent| self.open_listed(parent, Component::Traverse)).transpose() {
            Ok(held) => held,
            Err(error) if error.kind == FsErrorKind::Missing => return Ok(None),
            Err(error) => return Err(error),
        };
        let parent = held.as_ref().map_or(self.dir.as_fd(), |fd| fd.as_fd());
        match rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => Ok(Some(stat)),
            Err(Errno::NOENT) => match rustix::fs::fstat(parent) {
                Ok(stat) if stat.st_nlink > 0 => Ok(None),
                // The parent went away after it was opened, so its own
                // absence is what has to be confirmed.
                Ok(_) => self.check_present().map(|()| None),
                Err(e) => Err(directory_failure("observe directory", e.into())),
            },
            Err(e) => Err(classify("observe listed entry", e.into())),
        }
    }

    /// Confirms that this root's directory still exists and its storage
    /// answers. `Unavailable` otherwise.
    pub fn check_present(&self) -> Result<(), FsError> {
        let unavailable = |detail: String| {
            FsError::new(
                FsErrorKind::Unavailable,
                format!("authorized directory {detail}"),
            )
        };
        match rustix::fs::fstat(&self.dir) {
            // A removed directory keeps its open handle with no links.
            Ok(stat) if stat.st_nlink == 0 => Err(unavailable("no longer exists".to_owned())),
            Ok(_) => Ok(()),
            Err(e) => {
                let error = classify("observe authorized directory", e.into());
                Err(unavailable(format!("cannot be observed: {error}")))
            }
        }
    }

    /// Starts an incremental enumeration of this root's directory.
    pub fn entries(&self) -> Result<Entries<'_>, FsError> {
        // A separate open description, so the enumeration has its own
        // position; a duplicated descriptor would share the root's.
        let fd = rustix::fs::openat(
            &self.dir,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| directory_failure("enumerate directory", e.into()))?;
        Ok(Entries {
            root: self,
            fd,
            buffer: vec![MaybeUninit::uninit(); ENUMERATION_BUFFER_BYTES].into_boxed_slice(),
            batch: VecDeque::new(),
            done: false,
        })
    }
}

/// Bytes requested from each `getdents64`: glibc's `readdir` buffer, and so
/// the batches the existing Node scanner reads. On the reference SMB topology
/// much smaller batches made the CIFS client omit entries that existed
/// throughout while other entries of the directory were being removed; with
/// 32 KiB batches it did not. That is an observation, not a guarantee.
const ENUMERATION_BUFFER_BYTES: usize = 32 * 1024;

/// A failure of the directory being worked in rather than of one entry. A
/// directory that vanished mid-operation leaves nothing to conclude about
/// its entries.
fn directory_failure(what: &str, error: io::Error) -> FsError {
    let error = classify(what, error);
    if error.kind == FsErrorKind::Missing {
        FsError::new(FsErrorKind::Unavailable, error.to_string())
    } else {
        error
    }
}

/// What an enumeration observed an entry to be, without following links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    /// A FIFO, socket, device or other special file.
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    name: OsString,
    kind: EntryKind,
}

impl Entry {
    pub fn name(&self) -> &OsStr {
        &self.name
    }

    pub fn kind(&self) -> EntryKind {
        self.kind
    }
}

/// An incremental enumeration. Entries are read one `getdents64` batch at a
/// time into a fixed buffer, so memory does not grow with the directory.
///
/// Types come from the directory entries themselves; only where the
/// filesystem does not supply one is the entry looked at, without following
/// it, and an entry removed before that lookup is omitted: it no longer
/// exists. An error ends the enumeration and is either about one entry or
/// `Unavailable` for the directory itself. At the end the directory is
/// observed once more, because a directory removed during enumeration simply
/// stops yielding entries.
pub struct Entries<'r> {
    root: &'r ContainedRoot,
    fd: OwnedFd,
    buffer: Box<[MaybeUninit<u8>]>,
    /// The not yet reported names and types of the current batch.
    batch: VecDeque<(OsString, FileType)>,
    done: bool,
}

impl Iterator for Entries<'_> {
    type Item = Result<Entry, FsError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some((name, file_type)) = self.batch.pop_front() {
                match self.kind(&name, file_type) {
                    Ok(Some(kind)) => return Some(Ok(Entry { name, kind })),
                    Ok(None) => continue,
                    Err(error) => return self.end(error),
                }
            }
            if self.done {
                return None;
            }
            match self.refill() {
                Ok(true) => {}
                Ok(false) => {
                    self.done = true;
                    return self.root.check_present().err().map(Err);
                }
                Err(error) => return self.end(error),
            }
        }
    }
}

impl Entries<'_> {
    fn end(&mut self, error: FsError) -> Option<Result<Entry, FsError>> {
        self.done = true;
        self.batch.clear();
        Some(Err(error))
    }

    /// Reads one batch into `batch`; false at the end of the directory.
    fn refill(&mut self) -> Result<bool, FsError> {
        let mut raw = RawDir::new(&self.fd, &mut self.buffer);
        loop {
            match raw.next() {
                None => return Ok(false),
                Some(Err(e)) => return Err(directory_failure("enumerate directory", e.into())),
                Some(Ok(entry)) => {
                    let name = entry.file_name().to_bytes();
                    if name != b"." && name != b".." {
                        self.batch
                            .push_back((OsString::from_vec(name.to_vec()), entry.file_type()));
                    }
                }
            }
            if raw.is_buffer_empty() {
                return Ok(true);
            }
        }
    }

    /// `None` for an entry removed before its type could be looked up.
    fn kind(&self, name: &OsStr, file_type: FileType) -> Result<Option<EntryKind>, FsError> {
        let file_type = match file_type {
            FileType::Unknown => {
                match rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(stat) => FileType::from_raw_mode(stat.st_mode),
                    Err(Errno::NOENT) => return Ok(None),
                    Err(e) => {
                        return Err(classify(
                            format_args!("observe entry {}", name.display()),
                            e.into(),
                        ));
                    }
                }
            }
            known => known,
        };
        Ok(Some(entry_kind(file_type)))
    }
}

pub(super) fn entry_kind(file_type: FileType) -> EntryKind {
    match file_type {
        FileType::Symlink => EntryKind::Symlink,
        FileType::Directory => EntryKind::Directory,
        FileType::RegularFile => EntryKind::File,
        _ => EntryKind::Other,
    }
}

/// A bounded positioned reader over one byte window of an opened file.
///
/// Positioned reads (`pread`) leave the file's own offset alone, so any
/// number of windows can read one shared `InputFile` concurrently.
pub struct Window<'f> {
    file: &'f File,
    position: u64,
    end: u64,
}

impl Read for Window<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let want = buf.len().min((self.end - self.position) as usize);
        if want == 0 {
            return Ok(0);
        }
        let n = rustix::io::pread(self.file, &mut buf[..want], self.position)?;
        self.position += n as u64;
        Ok(n)
    }
}

impl InputFile {
    /// The `len` bytes from `offset`, which must lie within the length the
    /// file had when it was opened.
    pub fn window(&self, offset: u64, len: u64) -> Result<Window<'_>, FsError> {
        let end = offset
            .checked_add(len)
            .filter(|end| *end <= self.len())
            .ok_or_else(|| {
                FsError::new(
                    FsErrorKind::InvalidRange,
                    format!(
                        "{len} bytes from byte {offset} do not lie within the file's {} bytes",
                        self.len()
                    ),
                )
            })?;
        Ok(Window {
            file: &self.file,
            position: offset,
            end,
        })
    }

    /// Streams exactly the window of `len` bytes from `offset` through
    /// `buffer`, as `stream` does. Reaching the end of the file before the
    /// window's end means the file became shorter after it was opened:
    /// `Changed`, never a silently short result.
    pub fn read_range(
        &self,
        what: &str,
        offset: u64,
        len: u64,
        buffer: &mut [u8],
        chunk: impl FnMut(&[u8]) -> Result<Flow, FsError>,
    ) -> Result<Streamed, FsError> {
        let mut window = self.window(offset, len)?;
        let streamed = stream(&mut window, what, len, buffer, chunk)?;
        if !streamed.stopped && streamed.bytes < len {
            return Err(FsError::new(
                FsErrorKind::Changed,
                format!(
                    "read {what}: the file ended after {} of the {len} bytes from byte {offset}; it is shorter than when it was opened",
                    streamed.bytes
                ),
            ));
        }
        Ok(streamed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::workspace::tests::Scratch;
    use std::io::Seek;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Arc;

    fn root(scratch: &Scratch, sub: &str) -> ContainedRoot {
        ContainedRoot::open_ambient(&scratch.path.join(sub)).unwrap()
    }

    fn collect(root: &ContainedRoot) -> Vec<(String, EntryKind)> {
        let mut seen: Vec<_> = root
            .entries()
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (e.name().to_string_lossy().into_owned(), e.kind())
            })
            .collect();
        seen.sort_by(|a, b| a.0.cmp(&b.0));
        seen
    }

    #[test]
    fn nofollow_opens_refuse_links_anywhere_and_wrong_types() {
        let scratch = Scratch::new();
        let input = scratch.subdir("in");
        std::fs::create_dir_all(input.join("dir/sub")).unwrap();
        std::fs::write(input.join("dir/sub/file"), b"contents").unwrap();
        std::fs::write(scratch.path.join("secret"), b"outside").unwrap();
        std::os::unix::fs::symlink("dir/sub/file", input.join("file-link")).unwrap();
        std::os::unix::fs::symlink("dir", input.join("dir-link")).unwrap();
        std::os::unix::fs::symlink("../secret", input.join("up-link")).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            input.join("fifo"),
            rustix::fs::FileType::Fifo,
            Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        let root = root(&scratch, "in");
        let mut file = root.open_regular_file_nofollow("dir/sub/file").unwrap();
        let mut read = Vec::new();
        file.read_to_end(&mut read).unwrap();
        assert_eq!((file.len(), read.as_slice()), (8, &b"contents"[..]));

        let files = [
            ("file-link", FsErrorKind::Link),
            ("dir-link/sub/file", FsErrorKind::Link),
            ("up-link", FsErrorKind::Link),
            ("../secret", FsErrorKind::InvalidPath),
            ("dir", FsErrorKind::WrongType),
            ("dir/sub/file/x", FsErrorKind::WrongType),
            ("fifo", FsErrorKind::WrongType),
            ("dir/missing", FsErrorKind::Missing),
            ("missing/file", FsErrorKind::Missing),
        ];
        for (path, kind) in files {
            let error = root.open_regular_file_nofollow(path).err().unwrap();
            assert_eq!(error.kind, kind, "{path}: {error}");
        }
        let dirs = [
            ("dir-link", FsErrorKind::Link),
            ("dir-link/sub", FsErrorKind::Link),
            ("dir/sub/file", FsErrorKind::WrongType),
            ("missing", FsErrorKind::Missing),
        ];
        for (path, kind) in dirs {
            let error = root.open_directory_nofollow(path).err().unwrap();
            assert_eq!(error.kind, kind, "{path}: {error}");
        }
        // The existing following open still accepts an in-root link.
        assert_eq!(root.open_regular_file("file-link").unwrap().len(), 8);

        // An opened directory is a narrower root.
        let sub = root.open_directory_nofollow("dir/sub").unwrap();
        assert_eq!(sub.open_regular_file_nofollow("file").unwrap().len(), 8);
        assert_eq!(collect(&sub), [("file".to_owned(), EntryKind::File)]);
    }

    /// Requires an unprivileged identity: root bypasses mode bits.
    #[test]
    fn denied_directories_and_files_are_reported_as_denied() {
        let scratch = Scratch::new();
        let input = scratch.subdir("in");
        std::fs::create_dir(input.join("locked")).unwrap();
        std::fs::write(input.join("locked/file"), b"x").unwrap();
        std::fs::write(input.join("unreadable"), b"x").unwrap();
        let mode = |path: &str, mode| {
            std::fs::set_permissions(input.join(path), std::fs::Permissions::from_mode(mode))
                .unwrap()
        };
        mode("locked", 0o000);
        mode("unreadable", 0o000);
        let root = root(&scratch, "in");
        let results = [
            root.open_regular_file_nofollow("locked/file")
                .err()
                .unwrap(),
            root.open_directory_nofollow("locked").err().unwrap(),
            root.open_regular_file_nofollow("unreadable").err().unwrap(),
        ];
        mode("locked", 0o700);
        mode("unreadable", 0o600);
        for error in results {
            assert_eq!(error.kind, FsErrorKind::Denied, "{error}");
        }
    }

    /// Requires an unprivileged identity: root bypasses mode bits.
    #[test]
    fn known_files_open_through_search_only_directories_but_listing_is_denied() {
        let scratch = Scratch::new();
        let input = scratch.subdir("in");
        std::fs::create_dir_all(input.join("search/sub")).unwrap();
        std::fs::write(input.join("search/sub/file"), b"contents").unwrap();
        std::os::unix::fs::symlink("sub/file", input.join("search/file-link")).unwrap();
        std::os::unix::fs::symlink("sub", input.join("search/dir-link")).unwrap();
        let mode = |path: &str, mode| {
            std::fs::set_permissions(input.join(path), std::fs::Permissions::from_mode(mode))
                .unwrap()
        };
        let root = root(&scratch, "in");
        let sub = root.open_directory_nofollow("search/sub").unwrap();
        mode("search", 0o111);
        mode("search/sub", 0o111);
        let read = |opened: Result<InputFile, FsError>| {
            opened.map(|mut file| {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).map(|_| bytes)
            })
        };
        let through_root = read(root.open_regular_file_nofollow("search/sub/file"));
        let through_sub = read(sub.open_regular_file_nofollow("file"));
        let refused = [
            (root.open_regular_file_nofollow("search/file-link").err(), FsErrorKind::Link),
            (root.open_regular_file_nofollow("search/dir-link/file").err(), FsErrorKind::Link),
            (root.open_directory_nofollow("search").err(), FsErrorKind::Denied),
            (root.open_directory_nofollow("search/sub").err(), FsErrorKind::Denied),
            (sub.entries().err(), FsErrorKind::Denied),
        ];
        mode("search/sub", 0o755);
        mode("search", 0o755);
        for read in [through_root, through_sub] {
            assert_eq!(read.unwrap().unwrap(), b"contents");
        }
        for (i, (error, kind)) in refused.into_iter().enumerate() {
            let error = error.unwrap_or_else(|| panic!("case {i} was not refused"));
            assert_eq!(error.kind, kind, "case {i}: {error}");
        }
    }

    #[test]
    fn enumeration_reports_types_without_following_links() {
        let scratch = Scratch::new();
        let input = scratch.subdir("in");
        std::fs::create_dir(input.join("dir")).unwrap();
        std::fs::write(input.join("file"), b"f").unwrap();
        std::os::unix::fs::symlink("dir", input.join("dir-link")).unwrap();
        std::os::unix::fs::symlink("nowhere", input.join("dangling")).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            input.join("fifo"),
            rustix::fs::FileType::Fifo,
            Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        let root = root(&scratch, "in");
        assert_eq!(
            collect(&root),
            [
                ("dangling".to_owned(), EntryKind::Symlink),
                ("dir".to_owned(), EntryKind::Directory),
                ("dir-link".to_owned(), EntryKind::Symlink),
                ("fifo".to_owned(), EntryKind::Other),
                ("file".to_owned(), EntryKind::File),
            ]
        );
    }

    #[test]
    fn enumeration_is_incremental_and_tolerates_vanished_children() {
        let scratch = Scratch::new();
        let input = scratch.subdir("in");
        let count = 5000;
        for i in 0..count {
            std::fs::write(input.join(format!("f{i:05}")), b"").unwrap();
        }
        let root = root(&scratch, "in");
        let mut entries = root.entries().unwrap();
        let first = entries.next().unwrap().unwrap();
        let first_index: usize = first.name().to_str().unwrap()[1..].parse().unwrap();
        // Entries not yet read can be removed; those not already fetched are
        // simply not reported, and the directory itself is still present.
        for i in (0..count).step_by(2).filter(|i| *i != first_index) {
            std::fs::remove_file(input.join(format!("f{i:05}"))).unwrap();
        }
        let rest: Vec<Entry> = entries.map(Result::unwrap).collect();
        assert!(rest.len() < count - 1, "{}", rest.len());
        assert!(rest.iter().all(|e| e.kind() == EntryKind::File));
        // What was observed is re-opened through containment; an entry the
        // operating system had already fetched before its removal is an
        // ordinary missing entry.
        let mut opened = std::collections::BTreeSet::new();
        for entry in std::iter::once(first).chain(rest) {
            let name = entry.name().to_str().unwrap().to_owned();
            match root.open_regular_file_nofollow(&name) {
                Ok(_) => assert!(opened.insert(name), "reported twice"),
                Err(error) => assert_eq!(error.kind, FsErrorKind::Missing, "{error}"),
            }
        }
        // Every entry that existed throughout was reported exactly once.
        let kept: std::collections::BTreeSet<String> = (0..count)
            .filter(|i| i % 2 == 1 || *i == first_index)
            .map(|i| format!("f{i:05}"))
            .collect();
        let unreported: Vec<_> = kept.difference(&opened).collect();
        assert!(
            unreported.is_empty(),
            "{} kept entries unreported, e.g. {:?}",
            unreported.len(),
            &unreported[..unreported.len().min(5)]
        );
        assert_eq!(opened, kept);
    }

    #[test]
    fn a_removed_root_is_unavailable_not_an_empty_or_missing_entry() {
        let scratch = Scratch::new();
        let input = scratch.subdir("in");
        std::fs::create_dir(input.join("sub")).unwrap();
        std::fs::write(input.join("sub/file"), b"x").unwrap();
        let root = root(&scratch, "in");
        let sub = root.open_directory_nofollow("sub").unwrap();
        sub.check_present().unwrap();
        std::fs::remove_dir_all(input.join("sub")).unwrap();

        let error = sub.check_present().unwrap_err();
        assert_eq!(error.kind, FsErrorKind::Unavailable, "{error}");
        let error = sub.open_regular_file_nofollow("file").err().unwrap();
        assert_eq!(error.kind, FsErrorKind::Unavailable, "{error}");
        // Enumeration fails either at its start or as its only item.
        let failure = match sub.entries() {
            Err(error) => error,
            Ok(mut entries) => {
                let error = entries.next().unwrap().unwrap_err();
                assert!(entries.next().is_none());
                error
            }
        };
        assert_eq!(failure.kind, FsErrorKind::Unavailable, "{failure}");
        // The parent is unaffected: there the child is merely missing.
        let error = root.open_directory_nofollow("sub").err().unwrap();
        assert_eq!(error.kind, FsErrorKind::Missing, "{error}");
    }

    fn input_file(scratch: &Scratch, bytes: &[u8]) -> InputFile {
        std::fs::write(scratch.path.join("in/data"), bytes).unwrap();
        root(scratch, "in")
            .open_regular_file_nofollow("data")
            .unwrap()
    }

    fn range(file: &InputFile, offset: u64, len: u64, chunk: usize) -> Result<Vec<u8>, FsError> {
        let mut buffer = vec![0u8; chunk];
        let mut out = Vec::new();
        let streamed = file.read_range("data", offset, len, &mut buffer, |bytes| {
            assert!(bytes.len() <= chunk);
            out.extend_from_slice(bytes);
            Ok(Flow::Continue)
        })?;
        assert_eq!(streamed.bytes, out.len() as u64);
        Ok(out)
    }

    #[test]
    fn ranges_are_exact_bounded_and_checked() {
        let scratch = Scratch::new();
        scratch.subdir("in");
        let bytes: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let file = input_file(&scratch, &bytes);
        for (offset, len) in [(0, 10_000), (0, 0), (9_999, 1), (1234, 4321), (10_000, 0)] {
            let (start, end) = (offset as usize, (offset + len) as usize);
            assert_eq!(range(&file, offset, len, 7).unwrap(), &bytes[start..end]);
        }
        for (offset, len) in [(0, 10_001), (10_000, 1), (u64::MAX, 2), (5, u64::MAX)] {
            let error = range(&file, offset, len, 7).unwrap_err();
            assert_eq!(error.kind, FsErrorKind::InvalidRange, "{error}");
        }
        // A stop between chunks ends the window early without error.
        let mut buffer = [0u8; 100];
        let streamed = file
            .read_range("data", 0, 10_000, &mut buffer, |_| Ok(Flow::Stop))
            .unwrap();
        assert_eq!((streamed.bytes, streamed.stopped), (100, true));
    }

    #[test]
    fn a_file_shortened_after_opening_is_changed_not_a_short_success() {
        let scratch = Scratch::new();
        scratch.subdir("in");
        let file = input_file(&scratch, &[1u8; 1000]);
        std::fs::OpenOptions::new()
            .write(true)
            .open(scratch.path.join("in/data"))
            .unwrap()
            .set_len(600)
            .unwrap();
        assert_eq!(range(&file, 0, 500, 64).unwrap().len(), 500);
        let error = range(&file, 400, 500, 64).unwrap_err();
        assert_eq!(error.kind, FsErrorKind::Changed, "{error}");
        assert!(
            error.to_string().contains("after 200 of the 500"),
            "{error}"
        );
    }

    #[test]
    fn concurrent_windows_share_one_file_without_moving_its_offset() {
        let scratch = Scratch::new();
        scratch.subdir("in");
        let bytes: Vec<u8> = (0..1_000_000u32).map(|i| (i % 253) as u8).collect();
        let mut file = input_file(&scratch, &bytes);
        file.seek(io::SeekFrom::Start(17)).unwrap();
        let file = Arc::new(file);
        let readers: Vec<_> = (0..8u64)
            .map(|i| {
                let file = Arc::clone(&file);
                thread::spawn(move || range(&file, i * 100_000, 200_000, 4096).unwrap())
            })
            .collect();
        for (i, reader) in readers.into_iter().enumerate() {
            let start = i * 100_000;
            assert_eq!(reader.join().unwrap(), &bytes[start..start + 200_000]);
        }
        let mut file = Arc::into_inner(file).unwrap();
        assert_eq!(file.stream_position().unwrap(), 17);
    }

    #[test]
    fn only_einval_opens_are_retried_and_only_boundedly() {
        let inval = || io::Error::from_raw_os_error(Errno::INVAL.raw_os_error());
        let mut calls = 0;
        let result = retry_transient_open(|| {
            calls += 1;
            if calls < 3 { Err(inval()) } else { Ok(calls) }
        });
        assert_eq!(result.unwrap(), 3);

        let mut calls = 0;
        let result: io::Result<()> = retry_transient_open(|| {
            calls += 1;
            Err(inval())
        });
        assert!(result.is_err());
        assert_eq!(calls, TRANSIENT_OPEN_DELAYS_MS.len() + 1);

        for errno in [Errno::ACCESS, Errno::NOENT, Errno::LOOP, Errno::HOSTDOWN] {
            let mut calls = 0;
            let result: io::Result<()> = retry_transient_open(|| {
                calls += 1;
                Err(io::Error::from_raw_os_error(errno.raw_os_error()))
            });
            assert!(result.is_err());
            assert_eq!(calls, 1, "{errno:?}");
        }
    }

    /// On the reference SMB topology a just-hard-linked name is briefly
    /// refused with `EINVAL`; elsewhere this is an ordinary open.
    #[test]
    fn a_just_linked_name_opens() {
        let scratch = Scratch::new();
        let input = scratch.subdir("in");
        std::fs::write(input.join("staged"), b"published").unwrap();
        std::fs::hard_link(input.join("staged"), input.join("published")).unwrap();
        let file = root(&scratch, "in")
            .open_regular_file_nofollow("published")
            .unwrap();
        assert_eq!(range(&file, 0, 9, 4).unwrap(), b"published");
    }

    #[test]
    fn unreachable_storage_is_classified_as_unavailable() {
        for errno in [Errno::HOSTDOWN, Errno::HOSTUNREACH, Errno::TIMEDOUT] {
            let error = classify("read x", io::Error::from_raw_os_error(errno.raw_os_error()));
            assert_eq!(error.kind, FsErrorKind::Unavailable, "{error}");
        }
        let error = classify(
            "read x",
            io::Error::from_raw_os_error(Errno::IO.raw_os_error()),
        );
        assert_eq!(error.kind, FsErrorKind::Io, "{error}");
    }
}
