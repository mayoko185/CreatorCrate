//! Shared native filesystem slice: contained roots, contained regular-file
//! input, Rust-owned private workspaces, bounded streaming, private staged
//! output and owned cleanup. Native operations call these functions directly;
//! nothing here knows which feature or job is calling.
//!
//! Containment comes from `cap-std` directory capabilities: every path is
//! resolved beneath a directory handle that the composition opened once, so a
//! request can name a relative path but never widen its authority. Each
//! function does one ordinary operation and reports what the operating system
//! said; there are no repeated metadata checks or identity proofs.
//!
//! Nothing here publishes into a public namespace, replaces, or records
//! durable recovery state: a completed stage is private until `publish`
//! gives it a public name.

use std::cell::Cell;
use std::fmt::{self, Display};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_std::ambient_authority;
use cap_std::fs::{Dir, File, OpenOptions, OpenOptionsExt};
use rustix::fs::{Mode, OFlags};

/// Streaming buffer size. It bounds the memory a stream uses regardless of
/// file size while keeping system calls per byte low.
pub const CHUNK_BYTES: usize = 1024 * 1024;
/// Bound on a relative path supplied by a request; it also keeps every reply
/// that echoes a path far below the protocol frame limit.
pub const MAX_PATH_BYTES: usize = 1024;
/// The common file-name limit of local Linux filesystems and SMB.
pub const MAX_COMPONENT_BYTES: usize = 255;
/// Names tried before workspace allocation gives up. Each name is fresh, so
/// only a parent being filled with colliding names concurrently exhausts it.
const WORKSPACE_NAME_ATTEMPTS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsErrorKind {
    /// The path is not an acceptable contained relative path, or the request
    /// uses it unacceptably, such as a movement onto itself or a movement
    /// plan that cannot run in its order.
    InvalidPath,
    /// A path that leads outside its authorized root.
    Escape,
    Missing,
    Denied,
    /// The input is not a regular file, or a path component is not a
    /// directory.
    WrongType,
    /// A symbolic link where the operation does not follow links.
    Link,
    /// A byte bound was reached.
    LimitExceeded,
    /// A requested byte window does not lie within the opened file.
    InvalidRange,
    /// The filesystem no longer matches what the operation established
    /// earlier, such as an input that changed length while it was read or a
    /// workspace whose name no longer refers to it.
    Changed,
    /// A workspace area holds residue of a workspace that could not be
    /// removed, so it creates no further workspaces.
    Residue,
    /// The storage cannot be reached, or the directory an operation works
    /// beneath no longer exists, so nothing is known about the entry itself.
    Unavailable,
    /// Any other operating-system failure.
    Io,
    /// A destination name is already taken; nothing there was changed.
    Occupied,
    /// The storage cannot perform the operation's primitive here, such as a
    /// hard link across filesystems or on a filesystem without them.
    Unsupported,
    /// A directory to be removed only while empty still holds entries;
    /// nothing in it was removed.
    NotEmpty,
    /// A mutation failed in a way that does not establish whether it took
    /// effect. It is never repeated blindly, and its data is kept.
    Uncertain,
    /// Never produced by the filesystem operations: the durable layer did
    /// not admit the effect (`crate::durable`), because another unsettled
    /// operation's effect is incompatible with it or its admission could
    /// not be recorded. Nothing was attempted.
    NotAdmitted,
}

impl FsErrorKind {
    /// The stable name a result reports the classification by, so that a
    /// caller never parses a message to tell outcomes apart.
    pub fn name(self) -> &'static str {
        match self {
            FsErrorKind::InvalidPath => "invalid_path",
            FsErrorKind::Escape => "escape",
            FsErrorKind::Missing => "missing",
            FsErrorKind::Denied => "denied",
            FsErrorKind::WrongType => "wrong_type",
            FsErrorKind::Link => "link",
            FsErrorKind::LimitExceeded => "limit_exceeded",
            FsErrorKind::InvalidRange => "invalid_range",
            FsErrorKind::Changed => "changed",
            FsErrorKind::Residue => "residue",
            FsErrorKind::Unavailable => "unavailable",
            FsErrorKind::Io => "io",
            FsErrorKind::Occupied => "occupied",
            FsErrorKind::Unsupported => "unsupported",
            FsErrorKind::NotEmpty => "not_empty",
            FsErrorKind::Uncertain => "uncertain",
            FsErrorKind::NotAdmitted => "not_admitted",
        }
    }
}

#[derive(Debug)]
pub struct FsError {
    /// The classification native operations branch on.
    pub kind: FsErrorKind,
    message: String,
    source: Option<io::Error>,
}

impl FsError {
    pub fn new(kind: FsErrorKind, message: impl Into<String>) -> FsError {
        FsError {
            kind,
            message: message.into(),
            source: None,
        }
    }

    /// Adds detail to the message.
    pub(super) fn append(&mut self, detail: &str) {
        self.message.push_str(detail);
    }

    /// A failure reported after its group's first consequential effect
    /// (AR-01): the text is written into storage obtained fallibly and
    /// bounded by [`NOTE_BYTES`], and an operating-system error is shown by
    /// its kind and code ([`Code`]). Storage that cannot be obtained loses
    /// only text: the classification and the operating-system error, which
    /// decide the outcome a caller records, never depend on an allocation.
    pub(crate) fn after_effect(kind: FsErrorKind, text: fmt::Arguments<'_>) -> FsError {
        FsError {
            kind,
            message: noted(text),
            source: None,
        }
    }

    /// Adds detail as [`FsError::after_effect`] writes text: at most
    /// [`NOTE_BYTES`] more, into storage obtained fallibly.
    pub(super) fn note(&mut self, detail: fmt::Arguments<'_>) {
        let _ = self.message.try_reserve_exact(NOTE_BYTES);
        let limit = self.message.len().saturating_add(NOTE_BYTES);
        let _ = fmt::Write::write_fmt(
            &mut Note {
                text: &mut self.message,
                limit,
            },
            detail,
        );
    }

    /// The operating-system error behind this failure, if there was one.
    pub fn io_error(&self) -> Option<&io::Error> {
        self.source.as_ref()
    }
}

impl Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FsError {}

/// The operating-system error as reported, with its `ErrorKind`.
pub fn describe(error: &io::Error) -> String {
    format!("{:?}: {error}", error.kind())
}

/// cap-std reports a path that would leave the directory capability, whether
/// detected by `openat2(RESOLVE_BENEATH)` or by its own resolution, as
/// `PermissionDenied` without an OS error code.
pub fn is_containment_escape(error: &io::Error) -> bool {
    error.kind() == ErrorKind::PermissionDenied && error.raw_os_error().is_none()
}

/// Whether `error` says the storage itself cannot be reached. A CIFS soft
/// mount whose server is down reports `EHOSTDOWN`, which std leaves
/// uncategorized. `EIO` is deliberately not included: local disks report it
/// for media errors too.
fn is_unreachable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::HostUnreachable
            | ErrorKind::NetworkUnreachable
            | ErrorKind::NetworkDown
            | ErrorKind::NotConnected
            | ErrorKind::TimedOut
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
    ) || error.raw_os_error() == Some(rustix::io::Errno::HOSTDOWN.raw_os_error())
}

/// The most text a failure reported after a consequential effect is given
/// at once ([`FsError::after_effect`], [`FsError::note`]): what an item's
/// recorded outcome keeps of a detail.
pub(crate) const NOTE_BYTES: usize = 1024;

/// Writes into a string only within `limit` bytes and its existing
/// capacity, so it never reallocates; text past that is cut at a character
/// boundary, and the cut marked where the marker fits.
struct Note<'s> {
    text: &'s mut String,
    limit: usize,
}

impl fmt::Write for Note<'_> {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        const CUT: &str = "...";
        let limit = self.limit.min(self.text.capacity());
        if part.len() <= limit.saturating_sub(self.text.len()) {
            self.text.push_str(part);
            return Ok(());
        }
        let keep = limit.saturating_sub(CUT.len());
        if self.text.len() > keep {
            let mut end = keep;
            while !self.text.is_char_boundary(end) {
                end -= 1;
            }
            self.text.truncate(end);
        } else {
            let mut end = (keep - self.text.len()).min(part.len());
            while !part.is_char_boundary(end) {
                end -= 1;
            }
            self.text.push_str(&part[..end]);
        }
        if self.text.len() + CUT.len() <= limit {
            self.text.push_str(CUT);
        }
        Err(fmt::Error)
    }
}

/// `text`, written as [`FsError::after_effect`] writes it: within
/// [`NOTE_BYTES`], into storage obtained fallibly, so a text that cannot be
/// stored is lost alone. Also what a database refusal met after an effect
/// reports (`persistence::records::Write::record_outcome`).
pub(crate) fn noted(text: fmt::Arguments<'_>) -> String {
    let mut written = String::new();
    if written.try_reserve_exact(NOTE_BYTES).is_ok() {
        let _ = fmt::Write::write_fmt(
            &mut Note {
                text: &mut written,
                limit: NOTE_BYTES,
            },
            text,
        );
    }
    written
}

/// An operating-system error as [`describe`] shows it, but by its code: the
/// standard library allocates the description of an operating-system
/// error each time it shows one.
pub(super) struct Code<'e>(pub(super) &'e io::Error);

impl Display for Code<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.raw_os_error() {
            Some(code) => write!(f, "{:?}: os error {code}", self.0.kind()),
            None => write!(f, "{:?}: {}", self.0.kind(), self.0),
        }
    }
}

/// A workspace's location, and an entry in it, shown as
/// `Path::join` would make the path ([`Workspace::shown`]).
pub(super) struct Shown<'a> {
    dir: &'a Path,
    name: &'a str,
    entry: Option<&'a str>,
}

impl Display for Shown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let dir = self.dir.as_os_str().as_encoded_bytes();
        write!(f, "{}", self.dir.display())?;
        let mut separated = dir.is_empty() || dir.ends_with(b"/");
        for part in [Some(self.name), self.entry].into_iter().flatten() {
            if !separated {
                f.write_str("/")?;
            }
            f.write_str(part)?;
            separated = part.ends_with('/');
        }
        Ok(())
    }
}

/// The classification of an operating-system error and what it means.
fn classification(error: &io::Error) -> (FsErrorKind, &'static str) {
    if is_containment_escape(error) {
        (FsErrorKind::Escape, "leads outside its authorized root")
    } else if is_unreachable(error) {
        (FsErrorKind::Unavailable, "storage unavailable")
    } else {
        match error.kind() {
            ErrorKind::NotFound => (FsErrorKind::Missing, "not found"),
            ErrorKind::PermissionDenied => (FsErrorKind::Denied, "permission denied"),
            ErrorKind::NotADirectory => (
                FsErrorKind::WrongType,
                "a path component is not a directory",
            ),
            _ => (FsErrorKind::Io, "failed"),
        }
    }
}

/// Classifies an operating-system error from operation `what`.
pub fn classify(what: impl Display, error: io::Error) -> FsError {
    let (kind, meaning) = classification(&error);
    failure(kind, what, meaning, error)
}

/// [`classify`], for a failure reported after its group's first
/// consequential effect ([`FsError::after_effect`]).
pub(super) fn classify_after(what: impl Display, error: io::Error) -> FsError {
    let (kind, meaning) = classification(&error);
    failure_after(kind, what, meaning, error)
}

/// [`failure`], for a failure reported after its group's first
/// consequential effect ([`FsError::after_effect`]).
pub(super) fn failure_after(
    kind: FsErrorKind,
    what: impl Display,
    meaning: &str,
    error: io::Error,
) -> FsError {
    let message = noted(format_args!("{what}: {meaning} ({})", Code(&error)));
    FsError {
        kind,
        message,
        source: Some(error),
    }
}

/// A failure of operation `what` with the given classification and meaning.
pub(super) fn failure(
    kind: FsErrorKind,
    what: impl Display,
    meaning: &str,
    error: io::Error,
) -> FsError {
    FsError {
        kind,
        message: format!("{what}: {meaning} ({})", describe(&error)),
        source: Some(error),
    }
}

/// Validates a request-supplied relative path: 1 to `MAX_PATH_BYTES` bytes of
/// `/`-separated components, each a plain name of at most
/// `MAX_COMPONENT_BYTES` bytes. Absolute paths, empty components, `.`, `..`,
/// NUL, backslashes (a separator to SMB servers) and control characters are
/// refused. Syntax only: no filesystem access, so it is safe on the
/// responsive control path. Containment itself is enforced when the path is
/// opened beneath a capability.
pub fn relative_path(path: &str) -> Result<&Path, FsError> {
    // An oversized path is not echoed, so the report stays bounded.
    let shown = if path.len() <= MAX_PATH_BYTES {
        format!("path {path:?}")
    } else {
        "path".to_owned()
    };
    let invalid = |reason: &str| {
        FsError::new(
            FsErrorKind::InvalidPath,
            format!("{shown} is invalid: {reason}"),
        )
    };
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err(invalid(&format!("it must be 1 to {MAX_PATH_BYTES} bytes")));
    }
    if path.starts_with('/') {
        return Err(invalid("it is absolute"));
    }
    if path.chars().any(|c| c.is_control() || c == '\\') {
        return Err(invalid("it contains a control character or backslash"));
    }
    for component in path.split('/') {
        match component {
            "" => return Err(invalid("it has an empty component")),
            "." | ".." => return Err(invalid("it has a \".\" or \"..\" component")),
            name if name.len() > MAX_COMPONENT_BYTES => {
                return Err(invalid(&format!(
                    "a component exceeds {MAX_COMPONENT_BYTES} bytes"
                )));
            }
            _ => {}
        }
    }
    Ok(Path::new(path))
}

/// A single plain file name, for names created in a directory.
pub(super) fn plain_name(name: &str) -> Result<&str, FsError> {
    relative_path(name)?;
    if name.contains('/') {
        return Err(FsError::new(
            FsErrorKind::InvalidPath,
            format!("{name:?} is not a single file name"),
        ));
    }
    Ok(name)
}

/// An authorized root. Only the composition binds one, from a path it was
/// given; requests then name relative paths beneath it. A directory opened
/// beneath a root through `open_directory_nofollow` is a narrower root.
pub struct ContainedRoot {
    pub(super) dir: Dir,
}

impl ContainedRoot {
    /// Binds `path` as an authorized root. This is the only use of ambient
    /// authority in the slice.
    pub fn open_ambient(path: &Path) -> io::Result<ContainedRoot> {
        Ok(ContainedRoot::from_dir(Dir::open_ambient_dir(
            path,
            ambient_authority(),
        )?))
    }

    pub fn from_dir(dir: Dir) -> ContainedRoot {
        ContainedRoot { dir }
    }

    pub fn into_dir(self) -> Dir {
        self.dir
    }

    /// The root's own directory handle, for reading an entry of the root
    /// itself through it (a project directory's ownership marker).
    pub(crate) fn dir(&self) -> &Dir {
        &self.dir
    }

    /// Opens the regular file at relative `path` for reading.
    ///
    /// The type is checked on the opened handle, not by a separate path
    /// lookup. The open is non-blocking so a FIFO or similar special file
    /// cannot hold the call waiting for a peer; it is then refused as the
    /// wrong type. `O_NOCTTY` keeps a terminal from becoming the controlling
    /// terminal. Non-blocking mode is cleared again for the regular file, so
    /// ordinary reads behave normally on every filesystem.
    pub fn open_regular_file(&self, path: &str) -> Result<InputFile, FsError> {
        let relative = relative_path(path)?;
        let what = format!("open input {path}");
        let mut options = OpenOptions::new();
        options
            .read(true)
            .custom_flags((OFlags::NONBLOCK | OFlags::NOCTTY).bits() as i32);
        let file = super::read::retry_transient_open(|| self.dir.open_with(relative, &options))
            .map_err(|e| classify(&what, e))?;
        InputFile::regular(file, &what)
    }
}

/// An open contained regular file and its length when opened.
pub struct InputFile {
    pub(super) file: File,
    len: u64,
}

impl InputFile {
    /// Accepts `file`, opened non-blocking, only if the opened handle is a
    /// regular file, then clears non-blocking mode.
    pub(super) fn regular(file: File, what: &str) -> Result<InputFile, FsError> {
        let metadata = file.metadata().map_err(|e| classify(what, e))?;
        if !metadata.is_file() {
            return Err(FsError::new(
                FsErrorKind::WrongType,
                format!("{what}: not a regular file"),
            ));
        }
        let flags = rustix::fs::fcntl_getfl(&file).map_err(|e| classify(what, e.into()))?;
        rustix::fs::fcntl_setfl(&file, flags - OFlags::NONBLOCK)
            .map_err(|e| classify(what, e.into()))?;
        Ok(InputFile {
            file,
            len: metadata.len(),
        })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    /// Hands the open file to a consumer that takes ownership of a plain
    /// descriptor, such as a codec child's standard input.
    pub fn into_std(self) -> std::fs::File {
        self.file.into_std()
    }
}

impl std::os::fd::AsFd for InputFile {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.file.as_fd()
    }
}

impl Read for InputFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl io::Seek for InputFile {
    fn seek(&mut self, position: io::SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

/// Whether a stream continues after a chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Streamed {
    pub bytes: u64,
    /// The chunk callback stopped the stream before end of input.
    pub stopped: bool,
}

/// Streams `source` to end of input through `buffer`, handing each chunk read
/// to `chunk`. A short read is an ordinary chunk; interrupted reads are
/// retried. More than `max_bytes` is `LimitExceeded`. The callback writes the
/// chunk, reports progress and decides whether to stop, so cancellation is
/// observed between chunks and never inside a system call.
pub fn stream(
    source: &mut impl Read,
    what: &str,
    max_bytes: u64,
    buffer: &mut [u8],
    mut chunk: impl FnMut(&[u8]) -> Result<Flow, FsError>,
) -> Result<Streamed, FsError> {
    let mut bytes = 0u64;
    loop {
        let n = match source.read(buffer) {
            Ok(0) => {
                return Ok(Streamed {
                    bytes,
                    stopped: false,
                });
            }
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(classify(format_args!("read {what} at byte {bytes}"), e)),
        };
        bytes += n as u64;
        if bytes > max_bytes {
            return Err(FsError::new(
                FsErrorKind::LimitExceeded,
                format!("read {what}: more than {max_bytes} bytes"),
            ));
        }
        if chunk(&buffer[..n])? == Flow::Stop {
            return Ok(Streamed {
                bytes,
                stopped: true,
            });
        }
    }
}

/// An authorized parent directory in which Rust allocates private
/// workspaces.
///
/// If a workspace cannot be removed, the area records it and refuses every
/// later allocation, so repeated work cannot pile up unremoved residue behind
/// a failure nobody has dealt with. Clearing that state is deliberately not
/// automatic. A workspace deliberately retained for an uncertain outcome is
/// not a removal failure: its operation reports where it is, and the area
/// keeps allocating. The same holds for a retention slot that holds a
/// captured original (see `movement::capture`), and for storage that does not
/// answer an empty-only removal of a workspace a durable record names.
///
/// One further exception applies only to an area marked
/// [`expendable_residue`](WorkspaceArea::expendable_residue): the area inside
/// an operation directory that `durable::prepare` created and bound to its
/// operation with a marker. There, a workspace whose recursive removal failed
/// after its name was shown to still refer to it remains at that verified
/// private name, inside a directory whose operation accounts for whatever it
/// holds (its recovery settles with residue rather than adopt or remove it),
/// so the failure is reported but does not refuse later allocation. Only
/// unretained, unrecorded workspaces, the scratch, staging and candidate
/// material an operation discards, are ever removed recursively there. A
/// workspace that moved away or whose location is unknown still latches the
/// area, as everywhere.
pub struct WorkspaceArea {
    /// Distinguishes this area value from every other in the process, so a
    /// stage is accepted only by a workspace of the area that staged it: two
    /// areas can hold workspaces of the same name. Not a filesystem identity.
    id: u64,
    dir: Dir,
    /// Where the area is, for residue reports only; never used for access.
    location: PathBuf,
    prefix: &'static str,
    workspace_bytes: u64,
    residue: Mutex<Option<String>>,
    expendable: bool,
}

impl WorkspaceArea {
    /// `prefix` starts every workspace name; `workspace_bytes` bounds the
    /// bytes written to the stages of each workspace.
    pub fn new(
        dir: Dir,
        location: PathBuf,
        prefix: &'static str,
        workspace_bytes: u64,
    ) -> WorkspaceArea {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        WorkspaceArea {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            dir,
            location,
            prefix,
            workspace_bytes,
            residue: Mutex::new(None),
            expendable: false,
        }
    }

    /// Marks the area as one whose operation accounts for residue left at a
    /// verified private name, so such residue does not refuse later
    /// allocation (see the type's documentation). Only `durable::prepare`
    /// grants this, for the area of the operation directory it has just
    /// created and bound with its marker.
    pub(crate) fn expendable_residue(mut self) -> WorkspaceArea {
        self.expendable = true;
        self
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// What is known about the first workspace that could not be removed:
    /// where it remains, or that where it is now is unknown.
    pub fn residue(&self) -> Option<String> {
        self.residue_lock().clone()
    }

    fn residue_lock(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        // The guarded value is a plain report, valid whatever panicked.
        self.residue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `<prefix>-<pid>-<n>`, where `n` is the current time in nanoseconds,
    /// raised where needed so it strictly increases within this process.
    /// Uniqueness is a convenience; exclusive creation is the guarantee.
    /// The name has at most [`generated_name_bytes`] bytes.
    fn next_name(&self) -> String {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let previous = LAST
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
                Some(nanos.max(last + 1))
            })
            .unwrap_or_default();
        format!(
            "{}-{}-{}",
            self.prefix,
            std::process::id(),
            nanos.max(previous + 1)
        )
    }

    /// Creates a new, empty workspace with a fresh name.
    pub fn create(&self) -> Result<Workspace<'_>, FsError> {
        let names: Vec<String> = (0..WORKSPACE_NAME_ATTEMPTS)
            .map(|_| self.next_name())
            .collect();
        self.create_from(names)
    }

    /// Creates the workspace under the first of `names` that does not exist.
    /// `mkdir` is exclusive, so an existing directory of that name, whoever
    /// made it, is skipped and never adopted.
    fn create_from(
        &self,
        names: impl IntoIterator<Item = String>,
    ) -> Result<Workspace<'_>, FsError> {
        self.refuse_after_residue()?;
        for name in names {
            // Owner-only: a stage is published by hard link, so the public
            // file is the stage itself and no other local identity may open
            // or replace it by name while it is private.
            match rustix::fs::mkdirat(&self.dir, &name, Mode::RWXU) {
                Ok(()) => {}
                Err(rustix::io::Errno::EXIST) => continue,
                Err(e) => return Err(classify(format_args!("create workspace {name}"), e.into())),
            }
            return self.open_created(name, None);
        }
        Err(FsError::new(
            FsErrorKind::Io,
            format!("create workspace: {WORKSPACE_NAME_ATTEMPTS} candidate names already existed"),
        ))
    }

    fn refuse_after_residue(&self) -> Result<(), FsError> {
        match self.residue() {
            Some(residue) => Err(FsError::new(
                FsErrorKind::Residue,
                format!(
                    "workspace area refuses new workspaces: an earlier workspace could not be removed: {residue}"
                ),
            )),
            None => Ok(()),
        }
    }

    /// Opens the directory `name` that this process has just created.
    fn open_created(
        &self,
        name: String,
        retained: Option<&'static str>,
    ) -> Result<Workspace<'_>, FsError> {
        // From here the directory is ours: dropping the workspace removes
        // it, including when the open below fails, unless it is retained.
        let mut workspace = Workspace {
            area: self,
            name,
            dir: None,
            used: Cell::new(0),
            removed: false,
            retained: Cell::new(retained),
            recorded: retained.is_some(),
        };
        let what = format!("open workspace {}", workspace.name);
        workspace.dir = Some(
            self.dir
                .open_dir(&workspace.name)
                .map_err(|e| classify(what, e))?,
        );
        Ok(workspace)
    }

    /// Creates the workspace `name`, which a durable operation record named
    /// before this call. `mkdir` is exclusive: an existing directory of that
    /// name is refused as `Occupied` and never adopted, whoever made it. On
    /// network storage that includes a replayed `mkdir` of this very call, so
    /// the refusal does not establish that the directory is foreign either.
    ///
    /// The workspace is retained from creation: it can hold effects of its
    /// operation that only the durable records account for, so neither
    /// removal nor a drop removes it recursively.
    pub(crate) fn create_recorded(&self, name: &str) -> Result<Workspace<'_>, FsError> {
        let name = plain_name(name)?;
        self.refuse_after_residue()?;
        let what = format!("create workspace {name}");
        match rustix::fs::mkdirat(&self.dir, name, Mode::RWXU) {
            Ok(()) => self.open_created(name.to_owned(), Some(RECORDED)),
            Err(rustix::io::Errno::EXIST) => Err(failure(
                FsErrorKind::Occupied,
                what,
                "the name already exists, and an existing directory is never adopted",
                rustix::io::Errno::EXIST.into(),
            )),
            Err(e) => Err(classify(what, e.into())),
        }
    }

    /// Reopens the existing workspace `name` that a durable record names,
    /// such as an operation workspace or a retention slot after a restart.
    /// The record is the authority: the directory is only opened as a
    /// directory without following a symbolic link, and having the recorded
    /// name does not show that it is the directory recorded, or that its
    /// contents are what the record says.
    ///
    /// The workspace is retained, so it is never removed recursively.
    ///
    /// `Missing` is reported only while the area itself is present: beneath
    /// an area that is gone or whose storage does not answer, a missing name
    /// says nothing about the workspace, so that is `Unavailable`.
    pub(crate) fn reopen_recorded(&self, name: &str) -> Result<Workspace<'_>, FsError> {
        let name = plain_name(name)?;
        let fd = rustix::fs::openat(
            &self.dir,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| {
            let error = classify(format_args!("reopen workspace {name}"), e.into());
            match error.kind {
                FsErrorKind::Missing => self.check_present().err().unwrap_or(error),
                _ => error,
            }
        })?;
        Ok(Workspace {
            area: self,
            name: name.to_owned(),
            dir: Some(Dir::from_std_file(fd.into())),
            used: Cell::new(0),
            removed: false,
            retained: Cell::new(Some(RECORDED)),
            recorded: true,
        })
    }
}

impl WorkspaceArea {
    /// The area's directory as a root, so that an entry a durable record
    /// names is removed through the shared removal operations.
    pub(crate) fn root(&self) -> Result<ContainedRoot, FsError> {
        self.dir.try_clone().map(ContainedRoot::from_dir).map_err(|e| {
            classify(
                format_args!("open workspace area {}", self.location.display()),
                e,
            )
        })
    }

    /// Confirms that the area's directory still exists and its storage
    /// answers, as `ContainedRoot::check_present` does for a root.
    fn check_present(&self) -> Result<(), FsError> {
        let dir = self.dir.try_clone().map_err(|e| {
            classify(
                format_args!("observe workspace area {}", self.location.display()),
                e,
            )
        })?;
        ContainedRoot::from_dir(dir).check_present()
    }
}

/// Why a workspace that a durable record names is kept.
const RECORDED: &str = "it belongs to a durably recorded operation";

/// Flushes the entries of `dir`. Storage without directory flushing, such as
/// some SMB clients, refuses the request with `EINVAL`, `ENOSYS` or
/// `EOPNOTSUPP`; that refusal is accepted, so a caller must not depend on the
/// flush for anything but narrowing a crash window. Every other failure, an
/// I/O error included, is reported.
///
/// The directory is reopened for reading first: a capability handle may be
/// open for path operations only (`O_PATH`), which cannot be flushed.
pub(crate) fn flush_directory(dir: &Dir) -> io::Result<()> {
    use rustix::io::Errno;

    let readable = rustix::fs::openat(
        dir,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    match rustix::fs::fsync(&readable) {
        Ok(()) | Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// The longest name `WorkspaceArea::create` gives a workspace of an area
/// with `prefix`: the prefix, then a process ID (`u32`) and a counter
/// (`u64`) in decimal, each after a `-`.
pub(crate) const fn generated_name_bytes(prefix: &str) -> usize {
    prefix.len() + 1 + 10 + 1 + 20
}

/// A private workspace that Rust created exclusively and owns. It is removed,
/// with everything in it, by `remove` or, as a fallback, when dropped; its
/// contents are removed through its own handle, and its name in the area only
/// while that name still refers to it.
pub struct Workspace<'a> {
    area: &'a WorkspaceArea,
    name: String,
    /// `None` only before the directory is opened and after removal.
    dir: Option<Dir>,
    used: Cell<u64>,
    removed: bool,
    /// Why the workspace is kept, when it holds data that ordinary removal
    /// must not destroy, such as the only known copy of data whose
    /// publication had an unknown outcome, or a captured original. Removal,
    /// including on drop, then leaves it in place.
    retained: Cell<Option<&'static str>>,
    /// A durable record names the workspace, which it keeps naming until its
    /// removal is confirmed (`create_recorded`, `reopen_recorded`).
    recorded: bool,
}

impl Workspace<'_> {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The workspace directory capability: paths beneath it stay inside the
    /// workspace.
    pub fn dir(&self) -> &Dir {
        self.dir
            .as_ref()
            .expect("a live workspace holds its directory")
    }

    /// Where the workspace is, for reports.
    pub fn location(&self) -> PathBuf {
        self.area.location.join(&self.name)
    }

    /// [`Workspace::location`], joined with `entry` if given, shown without
    /// allocating a path: for reports made after a consequential effect.
    pub(super) fn shown<'s>(&'s self, entry: Option<&'s str>) -> Shown<'s> {
        Shown {
            dir: &self.area.location,
            name: &self.name,
            entry,
        }
    }

    /// Bytes counted against the workspace bound so far: everything its
    /// stage writers accepted, including bytes of a failed write.
    pub fn used(&self) -> u64 {
        self.used.get()
    }

    /// Creates the stage `name` exclusively; it may hold at most `limit`
    /// bytes, within the workspace's own bound.
    pub fn create_stage(&self, name: &str, limit: u64) -> Result<StageWriter<'_>, FsError> {
        let name = plain_name(name)?;
        let file = self
            .dir()
            .open_with(name, OpenOptions::new().write(true).create_new(true))
            .map_err(|e| classify(format_args!("create stage {name}"), e))?;
        Ok(StageWriter {
            workspace: self,
            file,
            name: name.to_owned(),
            limit,
            written: 0,
            failure: None,
        })
    }

    /// Streams `input`, which had `len` bytes when opened, into the new stage
    /// `name` through `buffer` and completes it. After each chunk is written,
    /// `on_chunk` receives the bytes staged so far and may stop the copy;
    /// the result is then `None` and the incomplete stage is never reported.
    /// An input that ends before `len` bytes is `Changed`; one that grows
    /// beyond them is refused by the bound.
    pub fn copy_into_stage(
        &self,
        input: &mut impl Read,
        len: u64,
        name: &str,
        buffer: &mut [u8],
        mut on_chunk: impl FnMut(u64) -> Flow,
    ) -> Result<Option<Stage>, FsError> {
        let mut writer = self.create_stage(name, len)?;
        let mut done = 0u64;
        let streamed = stream(input, "input", len, buffer, |chunk| {
            writer.write(chunk)?;
            done += chunk.len() as u64;
            Ok(on_chunk(done))
        })?;
        if streamed.stopped {
            return Ok(None);
        }
        if streamed.bytes != len {
            return Err(FsError::new(
                FsErrorKind::Changed,
                format!(
                    "input ended after {} of the {len} bytes it had when opened",
                    streamed.bytes
                ),
            ));
        }
        writer.finish().map(Some)
    }

    /// Opens a completed stage of this workspace for reading.
    pub fn open_stage(&self, stage: &Stage) -> Result<File, FsError> {
        self.check_owns(stage)?;
        self.dir()
            .open(&stage.name)
            .map_err(|e| classify(format_args!("open stage {}", stage.name), e))
    }

    /// Removes a completed stage of this workspace that its operation no
    /// longer needs, through the workspace's own handle. On failure the
    /// stage stays for the workspace's own removal.
    pub fn discard(&self, stage: Stage) -> Result<(), FsError> {
        self.check_owns(&stage)?;
        self.dir()
            .remove_file(&stage.name)
            .map_err(|e| classify(format_args!("remove stage {}", stage.name), e))
    }

    /// The `id` of the area that holds this workspace.
    pub(crate) fn area_id(&self) -> u64 {
        self.area.id
    }

    /// Refuses a stage that this workspace did not stage: one of another
    /// area, even under the same workspace name, or of another workspace.
    pub(crate) fn check_owns(&self, stage: &Stage) -> Result<(), FsError> {
        if stage.area != self.area.id || stage.workspace != self.name {
            return Err(FsError::new(
                FsErrorKind::InvalidPath,
                format!("stage {} belongs to another workspace", stage.name),
            ));
        }
        Ok(())
    }

    /// Keeps the workspace and everything in it when it is removed or
    /// dropped, because `why`. The operation that retains it reports where it
    /// is; the area does not treat it as a removal failure.
    pub(super) fn retain(&self, why: &'static str) {
        self.retained.set(Some(why));
    }

    /// Removes the workspace and everything in it. Every stage writer has
    /// been dropped by now, since each borrows the workspace. A failure is
    /// recorded in the area, which then refuses new workspaces, unless the
    /// area accounts for residue at a verified name
    /// ([`WorkspaceArea::expendable_residue`]). A retained
    /// workspace is left in place and reported as `Uncertain`.
    pub fn remove(mut self) -> Result<(), FsError> {
        self.remove_owned(true)
    }

    /// Removes the workspace only if it is empty, whether or not it is
    /// retained: the disposal of a retention slot that its entry has left or
    /// never reached. The operating system's `rmdir` decides, so nothing in
    /// the workspace, whoever put it there, is ever removed. A workspace that
    /// is not empty is kept with its contents and reported as `Changed`; like
    /// any retained workspace it is not residue, and the area keeps
    /// allocating. Any other failure is residue, as for `remove`, except
    /// storage that does not answer for a workspace a durable record names:
    /// the record keeps naming it, so that is reported as `Unavailable`
    /// without refusing later workspaces.
    ///
    /// Retention is never cleared for this, and no removal is attempted again
    /// on drop, so a failed or interrupted attempt cannot fall back to
    /// recursive removal.
    pub(crate) fn remove_empty(mut self) -> Result<(), FsError> {
        self.remove_owned(false)
    }

    fn remove_owned(&mut self, recursive: bool) -> Result<(), FsError> {
        if self.removed {
            return Ok(());
        }
        self.removed = true;
        if let Some(why) = self.retained.get().filter(|_| recursive) {
            return Err(FsError::after_effect(
                FsErrorKind::Uncertain,
                format_args!("workspace kept at {}: {why}", self.shown(None)),
            ));
        }
        let outcome = match self.dir.take() {
            Some(dir) => remove_held(&self.area.dir, &self.name, dir, recursive),
            // Created but never opened: with no handle, nothing under the
            // name can be shown to be ours, so only an empty directory is
            // removed. A missing name proves nothing either.
            None => match self.area.dir.remove_dir(&self.name) {
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    Err(Unremoved::Displaced("its name no longer exists"))
                }
                other => other.map_err(Unremoved::Unlocated),
            },
        };
        self.settle_removal(outcome, recursive)
    }

    /// Reports a removal's outcome, recording a failure as residue in the
    /// area where it leaves something unaccounted for. A workspace may be
    /// removed right after a consequential effect, such as a replacement
    /// candidate after its publication, so a success allocates nothing and
    /// a failure's texts are written as after an effect
    /// ([`FsError::after_effect`]).
    fn settle_removal(&self, outcome: Result<(), Unremoved>, recursive: bool) -> Result<(), FsError> {
        let at_name = matches!(outcome, Err(Unremoved::AtName(_)));
        let location = self.shown(None);
        let (report, error) = match outcome {
            Ok(()) => return Ok(()),
            Err(Unremoved::AtName(e)) if !recursive && is_not_empty(&e) => {
                return Err(failure_after(
                    FsErrorKind::Changed,
                    format_args!("remove workspace {location}"),
                    "it is not empty, so it is kept with its contents",
                    e,
                ));
            }
            Err(Unremoved::AtName(e)) => {
                let mut error = classify_after(format_args!("remove workspace {location}"), e);
                error.note(format_args!("; its remaining contents stay there"));
                (noted(format_args!("it remains at {location}")), error)
            }
            Err(Unremoved::Unlocated(e)) => {
                let report = noted(format_args!(
                    "workspace {} originally created at {location}; current location unknown ({})",
                    self.name,
                    Code(&e)
                ));
                (
                    report,
                    classify_after(
                        format_args!("remove workspace originally created at {location}; current location unknown"),
                        e,
                    ),
                )
            }
            Err(Unremoved::Displaced(why)) => {
                let detail = format_args!(
                    "it moved away from {location} ({why}), so it was not removed and where it is now is unknown"
                );
                let error = FsError::after_effect(
                    FsErrorKind::Changed,
                    format_args!("remove workspace {}: {detail}", self.name),
                );
                (noted(format_args!("workspace {}: {detail}", self.name)), error)
            }
        };
        // Storage that does not answer leaves nothing unaccounted for when a
        // durable record still names this workspace: its reconciliation
        // repeats the empty-only removal once storage answers. Latching it
        // would refuse new workspaces in the area for good after an outage.
        if !recursive && self.recorded && error.kind == FsErrorKind::Unavailable {
            return Err(error);
        }
        // Expendable material still at its verified name inside a
        // marker-bound operation directory is accounted for by that
        // operation; see `WorkspaceArea::expendable_residue`.
        if self.area.expendable && recursive && !self.recorded && at_name {
            return Err(error);
        }
        self.area.residue_lock().get_or_insert(report);
        Err(error)
    }
}

/// Why a workspace was not removed.
enum Unremoved {
    /// Failed after the workspace's name was shown to refer to it, so it
    /// remains under that name.
    AtName(io::Error),
    /// Failed before the name was shown to refer to the workspace, so where
    /// it is now is unknown.
    Unlocated(io::Error),
    /// The workspace's name in its area no longer refers to the workspace.
    Displaced(&'static str),
}

/// `rmdir`'s refusal of a directory that is not empty; POSIX allows either.
pub(super) fn is_not_empty(error: &io::Error) -> bool {
    error.kind() == ErrorKind::DirectoryNotEmpty
        || error.raw_os_error() == Some(rustix::io::Errno::EXIST.raw_os_error())
}

/// Removes the workspace held by `dir`, named `name` in `area`; its contents
/// too only if `recursive`.
///
/// The contents go first, through the held handle, so only what is inside
/// the workspace itself is removed, wherever the workspace now is. The empty
/// directory can then only be removed by name, so that name must still refer
/// to the held directory: one moved away is reported, never assumed gone, and
/// whatever now has its name is left alone. The final `rmdir` is not
/// recursive, so if a concurrent rename swaps something in between the check
/// and the removal, at most an empty directory can be removed in its place,
/// never content. The handle is held until then, so its identity cannot be
/// reused by another directory.
fn remove_held(area: &Dir, name: &str, dir: Dir, recursive: bool) -> Result<(), Unremoved> {
    let contents = if recursive { remove_contents(&dir) } else { Ok(()) };
    let held = rustix::fs::fstat(&dir).map_err(|e| Unremoved::Unlocated(e.into()))?;
    match rustix::fs::statat(area, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW) {
        Ok(named) if (named.st_dev, named.st_ino) == (held.st_dev, held.st_ino) => {}
        Ok(_) => {
            return Err(Unremoved::Displaced(
                "its name now refers to something else",
            ));
        }
        Err(rustix::io::Errno::NOENT) => {
            return Err(Unremoved::Displaced("its name no longer exists"));
        }
        Err(e) => return Err(Unremoved::Unlocated(contents.err().unwrap_or(e.into()))),
    }
    contents.map_err(Unremoved::AtName)?;
    area.remove_dir(name).map_err(Unremoved::AtName)
}

/// Removes every entry of `dir` through `dir` itself; subdirectories are
/// removed recursively beneath it without following symbolic links.
fn remove_contents(dir: &Dir) -> io::Result<()> {
    for entry in dir.entries()? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            dir.remove_dir_all(entry.file_name())?;
        } else {
            entry.remove_file()?;
        }
    }
    Ok(())
}

impl Drop for Workspace<'_> {
    // Fallback for an unwinding or abandoned workspace: the same owned
    // removal, and a failure is still recorded as residue in the area. A
    // retained workspace is left as it is without building the report its
    // removal would return, so dropping one never allocates: a physical
    // call's retained candidate and slots are dropped between its effect and
    // the recording of its outcome.
    fn drop(&mut self) {
        if !self.removed && self.retained.get().is_some() {
            self.removed = true;
            return;
        }
        let _ = self.remove_owned(true);
    }
}

/// A workspace held open by owned state that outlives the borrow of its
/// area, such as a resumable operation waiting for the database or a codec
/// between two steps: its own directory handle is kept, so the capability
/// is never reopened by name, and it is attached again only to the very area
/// value that created or reopened it ([`HeldWorkspace::attach`]).
///
/// A retained workspace ([`Workspace::hold`]) is never removed by holding or
/// dropping it. An expendable one ([`Workspace::hold_expendable`]), private
/// staging inside a marker-bound operation directory, is removed by its
/// owner once attached again; if it is dropped while held, its contents are
/// removed through its own handle, and the empty directory left at its name
/// is accounted for by that operation directory, whose recovery clears it.
/// A privately held one ([`Workspace::hold_private`]) is removed by its
/// holder once attached again, whenever the holder ends.
#[derive(Debug)]
pub struct HeldWorkspace {
    area: u64,
    name: String,
    /// `None` only once attached again.
    dir: Option<Dir>,
    used: u64,
    retained: Option<&'static str>,
    recorded: bool,
}

impl<'a> Workspace<'a> {
    /// Holds this workspace beyond the borrow of its area; a workspace that
    /// is not retained, or no longer open, is handed back.
    pub(crate) fn hold(self) -> Result<HeldWorkspace, Workspace<'a>> {
        if self.retained.get().is_none() {
            return Err(self);
        }
        self.held()
    }

    /// Holds this unretained workspace beyond the borrow of its area, as
    /// private staging that its owner removes once attached again. Only a
    /// workspace of an area whose operation accounts for what it holds
    /// ([`WorkspaceArea::expendable_residue`]) is held so, and only while it
    /// is open; any other is handed back.
    pub(crate) fn hold_expendable(self) -> Result<HeldWorkspace, Workspace<'a>> {
        if self.retained.get().is_some() || self.recorded || !self.area.expendable {
            return Err(self);
        }
        self.held()
    }

    /// Holds this unretained workspace of an area whose residue nothing
    /// accounts for, such as the native area of a staging that publishes
    /// nothing, beyond the borrow of that area. Its holder must attach it
    /// again and remove it, also when it is itself dropped, so that a failed
    /// removal is recorded in the area as residue, as a workspace's own drop
    /// records it: a held workspace dropped unattached removes only its
    /// contents, and its empty directory then stays unaccounted for. A
    /// workspace no longer open is handed back.
    pub(crate) fn hold_private(self) -> Result<HeldWorkspace, Workspace<'a>> {
        if self.retained.get().is_some() || self.recorded {
            return Err(self);
        }
        self.held()
    }

    fn held(mut self) -> Result<HeldWorkspace, Workspace<'a>> {
        if self.removed || self.dir.is_none() {
            return Err(self);
        }
        let dir = self.dir.take();
        // Nothing of the workspace is left for its own drop to act on.
        self.removed = true;
        Ok(HeldWorkspace {
            area: self.area.id,
            name: std::mem::take(&mut self.name),
            dir,
            used: self.used.get(),
            retained: self.retained.get(),
            recorded: self.recorded,
        })
    }
}

impl HeldWorkspace {
    /// The heap its name holds, by the allocation model of
    /// `crate::specification`.
    #[cfg(target_os = "linux")]
    pub(crate) fn heap_bytes(&self) -> u64 {
        crate::specification::string(&self.name)
    }

    /// The workspace again, as a workspace of `area`, which must be the area
    /// value it was held from; otherwise it is handed back unchanged.
    pub(crate) fn attach(mut self, area: &WorkspaceArea) -> Result<Workspace<'_>, HeldWorkspace> {
        if area.id != self.area || self.dir.is_none() {
            return Err(self);
        }
        Ok(Workspace {
            area,
            name: std::mem::take(&mut self.name),
            dir: self.dir.take(),
            used: Cell::new(self.used),
            removed: false,
            retained: Cell::new(self.retained),
            recorded: self.recorded,
        })
    }

    /// The workspace's name in its area.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether [`HeldWorkspace::attach`] would attach it to `area`.
    pub(crate) fn belongs_to(&self, area: &WorkspaceArea) -> bool {
        area.id == self.area && self.dir.is_some()
    }

    /// Whether it is held as expendable staging ([`Workspace::hold_expendable`]).
    #[cfg_attr(not(test), expect(dead_code, reason = "observed by the tests of the resumable staging"))]
    pub fn expendable(&self) -> bool {
        self.retained.is_none()
    }
}

impl Drop for HeldWorkspace {
    // Only expendable staging is removed, and only through its own handle:
    // its name can no longer be checked against its area here, so the empty
    // directory stays for its operation's recovery.
    fn drop(&mut self) {
        if self.retained.is_none()
            && let Some(dir) = self.dir.take()
        {
            let _ = remove_contents(&dir);
        }
    }
}

/// A stage being written. Dropping it without `finish` leaves an incomplete
/// file that is never reported as a stage and is removed with the workspace.
pub struct StageWriter<'w> {
    workspace: &'w Workspace<'w>,
    file: File,
    name: String,
    limit: u64,
    written: u64,
    /// The first failed write. A failed write may have moved none, some or
    /// all of its bytes, so the file no longer has known content; the length
    /// check in `finish` cannot tell, since a write that moved nothing leaves
    /// it matching.
    failure: Option<(FsErrorKind, String)>,
}

impl StageWriter<'_> {
    /// Writes all of `bytes`, within the stage and workspace bounds. A
    /// partial write is continued. Any failure leaves the stage incomplete
    /// for good: later writes and `finish` fail too.
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), FsError> {
        if let Some(failure) = &self.failure {
            return Err(self.failed(format!("write stage {}", self.name), failure));
        }
        let result = self.write_within_bounds(bytes);
        if let Err(error) = &result {
            self.failure = Some((error.kind, error.message.clone()));
        }
        result
    }

    fn failed(&self, what: String, (kind, message): &(FsErrorKind, String)) -> FsError {
        FsError::new(*kind, format!("{what}: an earlier write failed: {message}"))
    }

    fn write_within_bounds(&mut self, bytes: &[u8]) -> Result<(), FsError> {
        let len = bytes.len() as u64;
        let used = self.workspace.used.get();
        if self.written + len > self.limit {
            return Err(FsError::new(
                FsErrorKind::LimitExceeded,
                format!(
                    "write stage {}: exceeds its {}-byte limit",
                    self.name, self.limit
                ),
            ));
        }
        if used + len > self.workspace.area.workspace_bytes {
            return Err(FsError::new(
                FsErrorKind::LimitExceeded,
                format!(
                    "write stage {}: workspace exceeds its {}-byte limit",
                    self.name, self.workspace.area.workspace_bytes
                ),
            ));
        }
        // Counted before writing: bytes of a failed write may be on disk.
        self.workspace.used.set(used + len);
        self.file.write_all(bytes).map_err(|e| {
            classify(
                format_args!("write stage {} at byte {}", self.name, self.written),
                e,
            )
        })?;
        self.written += len;
        Ok(())
    }

    /// Completes the stage. `sync_data` is where the operating system reports
    /// write-back failures deferred since `write` returned, notably on network
    /// storage; it is used to detect those errors, not as a durability
    /// promise. The length on the open handle must equal what was written.
    /// Dropping the handle afterwards cannot report a close error, so none is
    /// claimed.
    pub fn finish(self) -> Result<Stage, FsError> {
        let what = format!("complete stage {}", self.name);
        if let Some(failure) = &self.failure {
            return Err(self.failed(what, failure));
        }
        self.file.sync_data().map_err(|e| classify(&what, e))?;
        let len = self.file.metadata().map_err(|e| classify(&what, e))?.len();
        if len != self.written {
            return Err(FsError::new(
                FsErrorKind::Changed,
                format!(
                    "{what}: holds {len} bytes after {} were written",
                    self.written
                ),
            ));
        }
        drop(self.file);
        Ok(Stage {
            area: self.workspace.area.id,
            workspace: self.workspace.name.clone(),
            name: self.name,
            len,
        })
    }
}

/// A stage being written, held beyond the borrow of its workspace between
/// the steps of a resumable job ([`StageWriter::hold`]): the open file,
/// what was written and any failure are kept, so the partly written stage
/// is never reopened by name, and it continues only in the very workspace
/// that created it ([`HeldStageWriter::attach`]). Dropped, it leaves the
/// incomplete file to that workspace, as a dropped writer does.
pub struct HeldStageWriter {
    area: u64,
    workspace: String,
    /// The workspace directory's device and inode when the writer was held.
    directory: (u64, u64),
    file: File,
    name: String,
    limit: u64,
    written: u64,
    failure: Option<(FsErrorKind, String)>,
}

/// The device and inode of `dir`.
fn identity(dir: &Dir) -> Result<(u64, u64), FsError> {
    rustix::fs::fstat(dir)
        .map(|stat| (stat.st_dev, stat.st_ino))
        .map_err(|e| classify("observe workspace directory", e.into()))
}

impl StageWriter<'_> {
    /// Holds this writer beyond the borrow of its workspace. Fails only if
    /// the workspace directory cannot be observed; the writer is then
    /// dropped, its incomplete file left to the workspace.
    pub(crate) fn hold(self) -> Result<HeldStageWriter, FsError> {
        let directory = identity(self.workspace.dir())?;
        Ok(HeldStageWriter {
            area: self.workspace.area.id,
            workspace: self.workspace.name.clone(),
            directory,
            file: self.file,
            name: self.name,
            limit: self.limit,
            written: self.written,
            failure: self.failure,
        })
    }
}

impl HeldStageWriter {
    /// The writer again, writing in `workspace`, which must be the workspace
    /// it was held from: of the same area value, under the same name, and
    /// the same directory, by device and inode. Otherwise it is handed back
    /// unchanged.
    pub(crate) fn attach<'w>(
        self,
        workspace: &'w Workspace<'w>,
    ) -> Result<StageWriter<'w>, HeldStageWriter> {
        let same = workspace.area.id == self.area
            && workspace.name == self.workspace
            && workspace
                .dir
                .as_ref()
                .is_some_and(|dir| identity(dir).is_ok_and(|found| found == self.directory));
        if !same {
            return Err(self);
        }
        Ok(StageWriter {
            workspace,
            file: self.file,
            name: self.name,
            limit: self.limit,
            written: self.written,
            failure: self.failure,
        })
    }

    /// The bytes written so far.
    #[cfg_attr(not(test), expect(dead_code, reason = "observed by the tests of the resumable staging"))]
    pub fn written(&self) -> u64 {
        self.written
    }
}

/// A completed, closed private stage. It is deliberately not `Clone`:
/// publication consumes it, so one stage cannot be given two public names.
#[derive(Debug)]
pub struct Stage {
    /// The `id` of the area whose workspace staged it.
    area: u64,
    pub(super) workspace: String,
    pub(super) name: String,
    pub(super) len: u64,
}

impl Stage {
    pub fn len(&self) -> u64 {
        self.len
    }

    /// The heap its workspace's name and its own hold, by the allocation
    /// model of `crate::specification`.
    #[cfg(target_os = "linux")]
    pub(crate) fn heap_bytes(&self) -> u64 {
        crate::specification::string(&self.workspace) + crate::specification::string(&self.name)
    }

    /// The stage's name in its workspace.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::AtomicU32;

    /// A fresh, exclusively created directory under the test temporary
    /// directory, removed on drop.
    pub(crate) struct Scratch {
        pub(crate) path: PathBuf,
    }

    impl Scratch {
        pub(crate) fn new() -> Scratch {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "creatorcrate-workspace-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Scratch { path }
        }

        pub(crate) fn dir(&self) -> Dir {
            Dir::open_ambient_dir(&self.path, ambient_authority()).unwrap()
        }

        pub(crate) fn subdir(&self, name: &str) -> PathBuf {
            let path = self.path.join(name);
            std::fs::create_dir(&path).unwrap();
            path
        }

        pub(crate) fn names(&self, sub: &str) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.path.join(sub))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o700));
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn area(scratch: &Scratch, workspace_bytes: u64) -> WorkspaceArea {
        WorkspaceArea::new(
            scratch.dir(),
            scratch.path.clone(),
            "test-ws",
            workspace_bytes,
        )
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn relative_paths_are_validated_by_syntax() {
        for good in ["a", "a/b/c.bin", "with space", "ünï/çödé", &"n".repeat(255)] {
            assert!(relative_path(good).is_ok(), "{good:?}");
        }
        let long = "a/".repeat(MAX_PATH_BYTES / 2) + "a";
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../b",
            "a/./b",
            ".",
            "a//b",
            "a/",
            "a\\b",
            "a\0b",
            "a\nb",
            &"n".repeat(256),
            &long,
        ] {
            let error = relative_path(bad).unwrap_err();
            assert_eq!(error.kind, FsErrorKind::InvalidPath, "{bad:?}");
        }
    }

    #[test]
    fn contained_regular_files_open_with_their_length() {
        let scratch = Scratch::new();
        std::fs::create_dir_all(scratch.path.join("in/sub")).unwrap();
        std::fs::write(scratch.path.join("in/sub/file.bin"), b"twelve bytes").unwrap();
        let root = ContainedRoot::open_ambient(&scratch.path.join("in")).unwrap();
        let mut input = root.open_regular_file("sub/file.bin").unwrap();
        assert_eq!(input.len(), 12);
        let mut read = Vec::new();
        input.read_to_end(&mut read).unwrap();
        assert_eq!(read, b"twelve bytes");
        // Non-blocking mode was cleared on the regular file.
        let flags = rustix::fs::fcntl_getfl(&input.file).unwrap();
        assert!(!flags.contains(OFlags::NONBLOCK));
    }

    #[test]
    fn contained_input_refuses_escapes_missing_paths_and_other_types() {
        let scratch = Scratch::new();
        let input = scratch.subdir("in");
        std::fs::write(scratch.path.join("secret"), b"outside").unwrap();
        std::fs::create_dir(input.join("dir")).unwrap();
        std::fs::write(input.join("file"), b"f").unwrap();
        std::os::unix::fs::symlink("../secret", input.join("up-link")).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", input.join("abs-link")).unwrap();
        std::os::unix::fs::symlink("file", input.join("in-link")).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            input.join("fifo"),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        let root = ContainedRoot::open_ambient(&input).unwrap();
        let cases = [
            ("../secret", FsErrorKind::InvalidPath),
            ("/etc/passwd", FsErrorKind::InvalidPath),
            ("up-link", FsErrorKind::Escape),
            ("abs-link", FsErrorKind::Escape),
            ("missing", FsErrorKind::Missing),
            ("missing/deeper", FsErrorKind::Missing),
            ("file/child", FsErrorKind::WrongType),
            ("dir", FsErrorKind::WrongType),
            // A FIFO with no writer would block an ordinary open forever.
            ("fifo", FsErrorKind::WrongType),
        ];
        for (path, kind) in cases {
            let error = root.open_regular_file(path).err().unwrap();
            assert_eq!(error.kind, kind, "{path}: {error}");
        }
        // A link that stays inside the root is an ordinary contained input.
        assert_eq!(root.open_regular_file("in-link").unwrap().len(), 1);
        assert_eq!(
            std::fs::read(scratch.path.join("secret")).unwrap(),
            b"outside"
        );
    }

    /// Requires an unprivileged identity: root bypasses mode bits.
    #[test]
    fn unreadable_input_is_reported_as_denied() {
        let scratch = Scratch::new();
        let input = scratch.subdir("in");
        std::fs::write(input.join("locked"), b"x").unwrap();
        set_mode(&input.join("locked"), 0o000);
        let root = ContainedRoot::open_ambient(&input).unwrap();
        let error = root.open_regular_file("locked").err().unwrap();
        set_mode(&input.join("locked"), 0o600);
        assert_eq!(error.kind, FsErrorKind::Denied, "{error}");
    }

    #[test]
    fn workspaces_are_created_exclusively_and_skip_existing_names() {
        let scratch = Scratch::new();
        let area = area(&scratch, 1024);
        std::fs::create_dir(scratch.path.join("taken")).unwrap();
        std::fs::write(scratch.path.join("taken/foreign"), b"keep").unwrap();
        let workspace = area
            .create_from(["taken".to_owned(), "fresh".to_owned()])
            .unwrap();
        assert_eq!(workspace.name(), "fresh");
        assert_eq!(scratch.names(""), ["fresh", "taken"]);
        let mode = std::fs::metadata(scratch.path.join("fresh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700, "{mode:o}");
        workspace.remove().unwrap();
        // The colliding directory was neither adopted nor touched.
        assert_eq!(scratch.names(""), ["taken"]);
        assert_eq!(scratch.names("taken"), ["foreign"]);

        let error = area.create_from(["taken".to_owned()]).err().unwrap();
        assert_eq!(error.kind, FsErrorKind::Io);
        let first = area.create().unwrap();
        let second = area.create().unwrap();
        assert_ne!(first.name(), second.name());
        let parts: Vec<&str> = first
            .name()
            .strip_prefix("test-ws-")
            .unwrap()
            .split('-')
            .collect();
        assert_eq!(parts[0], std::process::id().to_string());
        assert!(
            parts.len() == 2 && parts[1].parse::<u64>().is_ok(),
            "{}",
            first.name()
        );
    }

    #[test]
    fn stages_complete_with_their_content_and_cleanup_spares_siblings() {
        let scratch = Scratch::new();
        std::fs::write(scratch.path.join("sibling"), b"keep").unwrap();
        let area = area(&scratch, 1 << 20);
        let workspace = area.create().unwrap();
        let mut writer = workspace.create_stage("out", 100).unwrap();
        writer.write(b"hello ").unwrap();
        writer.write(b"stage").unwrap();
        let stage = writer.finish().unwrap();
        assert_eq!((stage.name.as_str(), stage.len()), ("out", 11));
        let mut read = Vec::new();
        workspace
            .open_stage(&stage)
            .unwrap()
            .read_to_end(&mut read)
            .unwrap();
        assert_eq!(read, b"hello stage");

        // Exclusive: an existing stage name is refused and left intact.
        let collision = workspace.create_stage("out", 100).err().unwrap();
        assert_eq!(
            collision.io_error().unwrap().kind(),
            ErrorKind::AlreadyExists
        );
        for bad in ["a/b", "..", ""] {
            assert_eq!(
                workspace.create_stage(bad, 1).err().unwrap().kind,
                FsErrorKind::InvalidPath
            );
        }
        let other = area.create().unwrap();
        assert_eq!(
            other.open_stage(&stage).err().unwrap().kind,
            FsErrorKind::InvalidPath
        );
        drop(other);
        // Nor does a workspace of the same name in another area.
        let elsewhere = scratch.subdir("elsewhere");
        std::fs::create_dir(elsewhere.join(workspace.name())).unwrap();
        let dir = Dir::open_ambient_dir(&elsewhere, ambient_authority()).unwrap();
        let other_area = WorkspaceArea::new(dir, elsewhere.clone(), "test-ws", 1 << 20);
        let namesake = other_area.reopen_recorded(workspace.name()).unwrap();
        assert_eq!(
            namesake.open_stage(&stage).err().unwrap().kind,
            FsErrorKind::InvalidPath
        );
        drop(namesake);
        std::fs::remove_dir_all(&elsewhere).unwrap();

        workspace.remove().unwrap();
        assert_eq!(scratch.names(""), ["sibling"]);
        assert_eq!(
            std::fs::read(scratch.path.join("sibling")).unwrap(),
            b"keep"
        );
        assert!(area.residue().is_none());
    }

    #[test]
    fn stage_and_workspace_bounds_are_enforced() {
        let scratch = Scratch::new();
        let area = area(&scratch, 10);
        let workspace = area.create().unwrap();
        let mut a = workspace.create_stage("a", 6).unwrap();
        a.write(b"12345").unwrap();
        assert_eq!(a.write(b"67").unwrap_err().kind, FsErrorKind::LimitExceeded);
        assert_eq!(a.written, 5);
        // A refused write fails the writer like any other failed write.
        assert_eq!(a.finish().unwrap_err().kind, FsErrorKind::LimitExceeded);
        let mut b = workspace.create_stage("b", 100).unwrap();
        b.write(b"1234").unwrap();
        // 5 + 4 bytes are used; two more exceed the workspace's 10.
        assert_eq!(b.write(b"xy").unwrap_err().kind, FsErrorKind::LimitExceeded);
        assert_eq!(workspace.used.get(), 9);
        drop(b);
        // Failed stages stay counted until the workspace is removed, so only
        // one byte is left for a new stage.
        let mut c = workspace.create_stage("c", 100).unwrap();
        assert_eq!(c.write(b"12").unwrap_err().kind, FsErrorKind::LimitExceeded);
        let mut d = workspace.create_stage("d", 100).unwrap();
        d.write(b"1").unwrap();
        assert_eq!(d.finish().unwrap().len(), 1);
        drop(c);
        // The incomplete stages were never reported; removal takes them along.
        drop(workspace);
        assert!(scratch.names("").is_empty());
    }

    #[test]
    fn a_failed_write_leaves_an_incomplete_stage_that_is_removed() {
        let scratch = Scratch::new();
        let area = area(&scratch, u64::MAX);
        let workspace = area.create().unwrap();
        let mut writer = workspace.create_stage("out", u64::MAX).unwrap();
        writer.write(b"partial").unwrap();
        // Replacing the handle with a read-only one makes the next write fail
        // with a real operating-system error.
        writer.file = workspace.dir().open("out").unwrap();
        let error = writer.write(b"more").unwrap_err();
        assert_eq!(error.kind, FsErrorKind::Io, "{error}");
        assert!(
            error.to_string().contains("write stage out at byte 7"),
            "{error}"
        );
        drop(writer);
        workspace.remove().unwrap();
        assert!(scratch.names("").is_empty());
    }

    #[test]
    fn a_write_that_failed_without_transferring_bytes_never_completes() {
        let scratch = Scratch::new();
        let area = area(&scratch, u64::MAX);
        let workspace = area.create().unwrap();
        let mut writer = workspace.create_stage("out", u64::MAX).unwrap();
        writer.write(b"partial").unwrap();
        // A read-only handle fails the next write before any byte moves, so
        // the file length still equals the bytes recorded as written.
        writer.file = workspace.dir().open("out").unwrap();
        writer.write(b"more").unwrap_err();
        assert_eq!(writer.file.metadata().unwrap().len(), writer.written);
        let error = writer.finish().err().unwrap();
        assert!(
            error.to_string().contains("an earlier write failed"),
            "{error}"
        );
        assert_eq!(workspace.used.get(), 11);
        workspace.remove().unwrap();
        assert!(scratch.names("").is_empty());
    }

    #[test]
    fn a_failed_writer_cannot_be_resumed_into_a_completed_stage() {
        let scratch = Scratch::new();
        let area = area(&scratch, u64::MAX);
        let workspace = area.create().unwrap();
        let mut writer = workspace.create_stage("out", u64::MAX).unwrap();
        writer.write(b"abc").unwrap();
        let writable = std::mem::replace(&mut writer.file, workspace.dir().open("out").unwrap());
        writer.write(b"lost").unwrap_err();
        // Even with a working handle again, the writer stays failed.
        writer.file = writable;
        let again = writer.write(b"def").unwrap_err();
        assert!(
            again.to_string().contains("an earlier write failed"),
            "{again}"
        );
        assert_eq!(writer.file.metadata().unwrap().len(), writer.written);
        assert!(writer.finish().is_err());
        workspace.remove().unwrap();
    }

    #[test]
    fn a_partially_transferred_failed_write_never_completes_and_stays_accounted() {
        let scratch = Scratch::new();
        let area = area(&scratch, u64::MAX);
        let workspace = area.create().unwrap();
        let mut writer = workspace.create_stage("out", u64::MAX).unwrap();
        // A non-blocking pipe accepts only its capacity, then refuses the
        // rest: a real partial transfer followed by an error.
        let (mut reader, pipe) = io::pipe().unwrap();
        let pipe = std::os::fd::OwnedFd::from(pipe);
        let flags = rustix::fs::fcntl_getfl(&pipe).unwrap();
        rustix::fs::fcntl_setfl(&pipe, flags | OFlags::NONBLOCK).unwrap();
        writer.file = File::from_std(std::fs::File::from(pipe));
        let bytes = vec![7u8; 4 * CHUNK_BYTES];
        let error = writer.write(&bytes).unwrap_err();
        assert_eq!(error.kind, FsErrorKind::Io, "{error}");
        let mut transferred = vec![0u8; bytes.len()];
        let n = reader.read(&mut transferred).unwrap();
        assert!(n > 0 && n < bytes.len(), "{n}");
        // The reserved bytes stay counted until the workspace is removed.
        assert_eq!(workspace.used.get(), bytes.len() as u64);
        assert!(writer.write(b"x").is_err());
        assert!(writer.finish().is_err());
        assert_eq!(workspace.used.get(), bytes.len() as u64);
        workspace.remove().unwrap();
        assert!(scratch.names("").is_empty());
    }

    #[test]
    fn finish_rejects_a_stage_whose_length_differs_from_what_was_written() {
        let scratch = Scratch::new();
        let area = area(&scratch, u64::MAX);
        let workspace = area.create().unwrap();
        let mut writer = workspace.create_stage("out", u64::MAX).unwrap();
        writer.write(b"0123456789").unwrap();
        writer.file.set_len(4).unwrap();
        let error = writer.finish().unwrap_err();
        assert_eq!(error.kind, FsErrorKind::Changed, "{error}");
    }

    struct Chunks(Vec<io::Result<Vec<u8>>>);

    impl Read for Chunks {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let chunk = self.0.remove(0)?;
            buf[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    #[test]
    fn stream_handles_short_and_interrupted_reads_limits_errors_and_stops() {
        let mut buffer = [0u8; 8];
        let interrupted = || Err(io::Error::from(ErrorKind::Interrupted));
        let mut source = Chunks(vec![Ok(b"ab".to_vec()), interrupted(), Ok(b"cde".to_vec())]);
        let mut seen = Vec::new();
        let streamed = stream(&mut source, "src", 5, &mut buffer, |chunk| {
            seen.push(chunk.to_vec());
            Ok(Flow::Continue)
        })
        .unwrap();
        assert_eq!(
            streamed,
            Streamed {
                bytes: 5,
                stopped: false
            }
        );
        assert_eq!(seen, [b"ab".to_vec(), b"cde".to_vec()]);

        let mut source = Chunks(vec![Ok(b"abc".to_vec()), Ok(b"def".to_vec())]);
        let error = stream(&mut source, "src", 5, &mut buffer, |_| Ok(Flow::Continue)).unwrap_err();
        assert_eq!(error.kind, FsErrorKind::LimitExceeded);

        let mut source = Chunks(vec![
            Ok(b"abc".to_vec()),
            Err(io::Error::other("device gone")),
        ]);
        let error =
            stream(&mut source, "src", 100, &mut buffer, |_| Ok(Flow::Continue)).unwrap_err();
        assert_eq!(error.kind, FsErrorKind::Io);
        assert!(error.to_string().contains("read src at byte 3"), "{error}");

        let mut source = Chunks(vec![Ok(b"abc".to_vec()), Ok(b"def".to_vec())]);
        let streamed = stream(&mut source, "src", 100, &mut buffer, |_| Ok(Flow::Stop)).unwrap();
        assert_eq!(
            streamed,
            Streamed {
                bytes: 3,
                stopped: true
            }
        );
    }

    /// Requires an unprivileged identity: a read-only area denies removing
    /// the workspace's own entry.
    #[test]
    fn a_workspace_that_cannot_be_removed_stops_further_allocation() {
        let scratch = Scratch::new();
        let area = area(&scratch, u64::MAX);
        let workspace = area.create().unwrap();
        let mut writer = workspace.create_stage("out", u64::MAX).unwrap();
        writer.write(b"data").unwrap();
        writer.finish().unwrap();
        let name = workspace.name().to_owned();
        set_mode(&scratch.path, 0o500);
        let error = workspace.remove().unwrap_err();
        set_mode(&scratch.path, 0o700);
        assert_eq!(error.kind, FsErrorKind::Denied, "{error}");
        let location = scratch.path.join(&name).display().to_string();
        assert!(error.to_string().contains(&location), "{error}");
        assert!(!error.to_string().contains("unknown"), "{error}");
        assert_eq!(area.residue(), Some(format!("it remains at {location}")));
        assert_eq!(scratch.names(""), [name.clone()]);

        let refused = area.create().err().unwrap();
        assert_eq!(refused.kind, FsErrorKind::Residue);
        assert!(refused.to_string().contains(&location), "{refused}");
        assert_eq!(scratch.names(""), [name]);
    }

    /// A workspace holding one stage, renamed to `moved`, with an unrelated
    /// directory holding `foreign.txt` created under its original name.
    fn displace_and_replace(scratch: &Scratch, workspace: &Workspace) {
        let mut writer = workspace.create_stage("out", u64::MAX).unwrap();
        writer.write(b"owned").unwrap();
        writer.finish().unwrap();
        let original = scratch.path.join(workspace.name());
        std::fs::rename(&original, scratch.path.join("moved")).unwrap();
        std::fs::create_dir(&original).unwrap();
        std::fs::write(original.join("foreign.txt"), b"foreign").unwrap();
    }

    fn assert_replacement_kept_and_area_fenced(
        scratch: &Scratch,
        area: &WorkspaceArea,
        name: &str,
    ) {
        assert_eq!(
            std::fs::read(scratch.path.join(name).join("foreign.txt")).unwrap(),
            b"foreign"
        );
        // The displaced workspace was emptied through its own handle but is
        // not claimed as removed.
        assert!(scratch.path.join("moved").is_dir());
        assert!(scratch.names("moved").is_empty());
        let residue = area.residue().expect("displacement is recorded as residue");
        assert!(residue.contains("unknown"), "{residue}");
        assert_eq!(area.create().err().unwrap().kind, FsErrorKind::Residue);
    }

    #[test]
    fn a_renamed_and_replaced_workspace_never_removes_the_replacement() {
        let scratch = Scratch::new();
        let area = area(&scratch, u64::MAX);
        let workspace = area.create().unwrap();
        let name = workspace.name().to_owned();
        displace_and_replace(&scratch, &workspace);
        let error = workspace.remove().unwrap_err();
        assert_eq!(error.kind, FsErrorKind::Changed, "{error}");
        assert!(
            error.to_string().contains("refers to something else"),
            "{error}"
        );
        assert!(!error.to_string().contains("stay there"), "{error}");
        assert_replacement_kept_and_area_fenced(&scratch, &area, &name);
    }

    #[test]
    fn dropping_a_renamed_and_replaced_workspace_never_removes_the_replacement() {
        let scratch = Scratch::new();
        let area = area(&scratch, u64::MAX);
        let workspace = area.create().unwrap();
        let name = workspace.name().to_owned();
        displace_and_replace(&scratch, &workspace);
        drop(workspace);
        assert_replacement_kept_and_area_fenced(&scratch, &area, &name);
    }

    #[test]
    fn a_workspace_moved_away_from_its_name_is_not_reported_as_removed() {
        let scratch = Scratch::new();
        let area = area(&scratch, u64::MAX);
        let workspace = area.create().unwrap();
        std::fs::rename(
            scratch.path.join(workspace.name()),
            scratch.path.join("moved"),
        )
        .unwrap();
        let error = workspace.remove().unwrap_err();
        assert_eq!(error.kind, FsErrorKind::Changed, "{error}");
        assert!(error.to_string().contains("no longer exists"), "{error}");
        assert!(scratch.path.join("moved").is_dir());
        assert!(area.residue().is_some());
    }

    #[test]
    fn a_workspace_that_was_never_opened_removes_only_an_empty_directory() {
        let scratch = Scratch::new();
        let area = area(&scratch, u64::MAX);
        // As after a failed open: the name was created, but no handle is
        // held, so whatever is now under it cannot be shown to be ours.
        std::fs::create_dir(scratch.path.join("unopened")).unwrap();
        std::fs::write(scratch.path.join("unopened/foreign.txt"), b"foreign").unwrap();
        drop(Workspace {
            area: &area,
            name: "unopened".to_owned(),
            dir: None,
            used: Cell::new(0),
            removed: false,
            retained: Cell::new(None),
            recorded: false,
        });
        assert_eq!(
            std::fs::read(scratch.path.join("unopened/foreign.txt")).unwrap(),
            b"foreign"
        );
        let residue = area.residue().unwrap();
        assert!(residue.contains("current location unknown"), "{residue}");
        assert_eq!(area.create().err().unwrap().kind, FsErrorKind::Residue);

        let clean = area_named(&scratch, "empty");
        drop(Workspace {
            area: &clean.0,
            name: "empty".to_owned(),
            dir: None,
            used: Cell::new(0),
            removed: false,
            retained: Cell::new(None),
            recorded: false,
        });
        assert!(!clean.1.exists());
        assert!(clean.0.residue().is_none());
    }

    /// A CIFS soft mount reports a server outage as `EHOSTDOWN`, whether
    /// the `rmdir` itself or the lookups before it fail.
    #[test]
    fn an_outage_during_empty_only_removal_of_a_recorded_workspace_is_not_residue() {
        let hostdown = || io::Error::from_raw_os_error(rustix::io::Errno::HOSTDOWN.raw_os_error());
        let scratch = Scratch::new();
        let area = area(&scratch, u64::MAX);
        let recorded = area.create_recorded("recorded").unwrap();
        for unremoved in [Unremoved::AtName(hostdown()), Unremoved::Unlocated(hostdown())] {
            let error = recorded
                .settle_removal(Err(unremoved), false)
                .unwrap_err();
            assert_eq!(error.kind, FsErrorKind::Unavailable, "{error}");
        }
        // Once storage answers, the area still prepares new work and the
        // recorded workspace's removal can be repeated.
        assert!(area.residue().is_none());
        area.create_recorded("next").unwrap().remove_empty().unwrap();
        area.create().unwrap().remove().unwrap();
        recorded.remove_empty().unwrap();
        assert!(scratch.names("").is_empty());

        // Every other failure is still residue: a displaced recorded
        // workspace, and an outage for a workspace no record names or during
        // a recursive removal.
        let cases: [(bool, bool, Unremoved); 3] = [
            (true, false, Unremoved::Displaced("its name no longer exists")),
            (false, false, Unremoved::AtName(hostdown())),
            (true, true, Unremoved::AtName(hostdown())),
        ];
        for (recorded, recursive, unremoved) in cases {
            let scratch = Scratch::new();
            let area = self::area(&scratch, u64::MAX);
            // Marked removed, so its drop attempts nothing further.
            let workspace = Workspace {
                area: &area,
                name: "here".to_owned(),
                dir: None,
                used: Cell::new(0),
                removed: true,
                retained: Cell::new(recorded.then_some(RECORDED)),
                recorded,
            };
            assert!(workspace.settle_removal(Err(unremoved), recursive).is_err());
            assert!(area.residue().is_some());
            assert_eq!(area.create_recorded("refused").err().unwrap().kind, FsErrorKind::Residue);
        }
    }

    /// In an area whose operation accounts for residue at a verified name
    /// (a marker-bound operation directory's area), a discarded workspace
    /// whose recursive removal failed at its verified name is reported but
    /// leaves the area allocating fresh workspaces and retention slots; one
    /// that moved away, whose location is unknown, or that a record names
    /// still latches it, and an ordinary area still latches on any failure.
    #[test]
    fn only_expendable_residue_at_its_verified_name_leaves_allocation_open() {
        let failed = || io::Error::from_raw_os_error(rustix::io::Errno::IO.raw_os_error());
        let settle = |area: &WorkspaceArea, recorded: bool, unremoved: Unremoved| {
            // Marked removed, so its drop attempts nothing further.
            let workspace = Workspace {
                area,
                name: "here".to_owned(),
                dir: None,
                used: Cell::new(0),
                removed: true,
                retained: Cell::new(None),
                recorded,
            };
            workspace.settle_removal(Err(unremoved), true).unwrap_err()
        };

        let scratch = Scratch::new();
        let area = area(&scratch, u64::MAX).expendable_residue();
        let error = settle(&area, false, Unremoved::AtName(failed()));
        assert!(error.to_string().contains("remaining contents stay there"), "{error}");
        assert!(area.residue().is_none());
        area.create().unwrap().remove().unwrap();
        let slot = area.create().unwrap();
        slot.retain("it holds a captured original");
        assert!(slot.remove().is_err(), "a retained slot is kept");
        assert!(area.residue().is_none());

        let latching: [(bool, Unremoved); 3] = [
            (false, Unremoved::Displaced("its name now refers to something else")),
            (false, Unremoved::Unlocated(failed())),
            (true, Unremoved::AtName(failed())),
        ];
        for (recorded, unremoved) in latching {
            let scratch = Scratch::new();
            let area = self::area(&scratch, u64::MAX).expendable_residue();
            settle(&area, recorded, unremoved);
            assert!(area.residue().is_some());
            assert_eq!(area.create().err().unwrap().kind, FsErrorKind::Residue);
        }
        let scratch = Scratch::new();
        let ordinary = self::area(&scratch, u64::MAX);
        settle(&ordinary, false, Unremoved::AtName(failed()));
        assert_eq!(ordinary.create().err().unwrap().kind, FsErrorKind::Residue);
    }

    /// An area in its own subdirectory holding one empty directory `name`.
    fn area_named(scratch: &Scratch, name: &str) -> (WorkspaceArea, PathBuf) {
        let root = scratch.subdir("sub");
        std::fs::create_dir(root.join(name)).unwrap();
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).unwrap();
        (
            WorkspaceArea::new(dir, root.clone(), "test-ws", u64::MAX),
            root.join(name),
        )
    }

    /// An area of an operation directory that accounts for its residue, as
    /// `durable::prepare` makes one, in the new subdirectory `name`.
    fn expendable(scratch: &Scratch, name: &str) -> WorkspaceArea {
        let path = scratch.subdir(name);
        let dir = Dir::open_ambient_dir(&path, ambient_authority()).unwrap();
        WorkspaceArea::new(dir, path, "work", u64::MAX).expendable_residue()
    }

    fn read_stage(workspace: &Workspace<'_>, stage: &Stage) -> Vec<u8> {
        let mut bytes = Vec::new();
        workspace.open_stage(stage).unwrap().read_to_end(&mut bytes).unwrap();
        bytes
    }

    /// Private staging held across a suspension keeps its own directory
    /// handle and identity, and only the area value that created it takes
    /// it back; only expendable staging of an area that accounts for its
    /// residue may be held unretained.
    #[test]
    fn expendable_staging_is_held_beyond_its_area_and_attached_only_to_it() {
        let scratch = Scratch::new();
        let staging = expendable(&scratch, "op");
        let other = expendable(&scratch, "other");
        let workspace = staging.create().unwrap();
        let name = workspace.name().to_owned();
        let identity_before = identity(workspace.dir()).unwrap();
        let mut writer = workspace.create_stage("s", u64::MAX).unwrap();
        writer.write(b"staged").unwrap();
        let stage = writer.finish().unwrap();
        let held = workspace.hold_expendable().ok().unwrap();
        assert!(held.expendable());
        assert_eq!(held.name(), name);
        // Held, it is still there and nothing was removed.
        assert_eq!(scratch.names("op"), [name.clone()]);
        // Another area value, even of the same directory, is refused.
        let held = held.attach(&other).err().unwrap();
        let same_directory = WorkspaceArea::new(
            Dir::open_ambient_dir(scratch.path.join("op"), ambient_authority()).unwrap(),
            scratch.path.join("op"),
            "work",
            u64::MAX,
        )
        .expendable_residue();
        let held = held.attach(&same_directory).err().unwrap();
        let workspace = held.attach(&staging).unwrap();
        assert_eq!(identity(workspace.dir()).unwrap(), identity_before);
        assert_eq!(read_stage(&workspace, &stage), b"staged");
        assert_eq!(workspace.used(), 6);
        workspace.remove().unwrap();
        assert!(scratch.names("op").is_empty());

        // An area that does not account for residue holds no unretained
        // workspace, and a retained one is held only as retained.
        let plain = area(&scratch, u64::MAX);
        let unaccounted = plain.create().unwrap();
        let unaccounted = unaccounted.hold_expendable().unwrap_err();
        unaccounted.remove().unwrap();
        let retained = staging.create().unwrap();
        retained.retain("kept for the test");
        let retained = retained.hold_expendable().err().unwrap().hold().ok().unwrap();
        assert!(!retained.expendable());
    }

    /// A partly written stage held across a suspension keeps its file, what
    /// was written and its bound, and continues only in the very workspace
    /// that created it: not one of the same name in another area value, nor
    /// a directory that replaced the workspace at its name.
    #[test]
    fn a_held_stage_writer_continues_only_in_its_own_workspace() {
        let scratch = Scratch::new();
        let staging = expendable(&scratch, "op");
        let workspace = staging.create().unwrap();
        let mut writer = workspace.create_stage("partial", 10).unwrap();
        writer.write(b"abcd").unwrap();
        let held = writer.hold().unwrap();
        assert_eq!(held.written(), 4);
        let name = workspace.name().to_owned();
        let other_workspace = staging.create().unwrap();
        let held = match held.attach(&other_workspace) {
            Err(held) => held,
            Ok(_) => panic!("a writer continued in another workspace"),
        };
        other_workspace.remove().unwrap();
        let held_workspace = workspace.hold_expendable().ok().unwrap();

        // The same name in another area value of another directory.
        let elsewhere = expendable(&scratch, "elsewhere");
        std::fs::create_dir(scratch.path.join("elsewhere").join(&name)).unwrap();
        let impostor = elsewhere.reopen_recorded(&name).unwrap();
        let held = match held.attach(&impostor) {
            Err(held) => held,
            Ok(_) => panic!("a writer continued in a workspace of another area"),
        };
        drop(impostor);

        let workspace = held_workspace.attach(&staging).unwrap();
        let mut writer = match held.attach(&workspace) {
            Ok(writer) => writer,
            Err(_) => panic!("a writer did not continue in its own workspace"),
        };
        writer.write(b"efgh").unwrap();
        // Its bound is still the one it was created with.
        assert_eq!(writer.write(b"ijk").unwrap_err().kind, FsErrorKind::LimitExceeded);
        drop(writer);
        let mut writer = workspace.create_stage("whole", u64::MAX).unwrap();
        writer.write(b"one").unwrap();
        let held = writer.hold().unwrap();
        let mut writer = match held.attach(&workspace) {
            Ok(writer) => writer,
            Err(_) => panic!("a writer did not continue in its own workspace"),
        };
        writer.write(b" two").unwrap();
        let stage = writer.finish().unwrap();
        assert_eq!(stage.len(), 7);
        assert_eq!(read_stage(&workspace, &stage), b"one two");
        // The failed writer's incomplete file and the stage go with the
        // workspace.
        workspace.remove().unwrap();
        assert!(scratch.names("op").is_empty());

        // A directory that replaced the workspace at its name is not it.
        let workspace = staging.create().unwrap();
        let name = workspace.name().to_owned();
        let mut writer = workspace.create_stage("partial", u64::MAX).unwrap();
        writer.write(b"x").unwrap();
        let held = writer.hold().unwrap();
        let held_workspace = workspace.hold_expendable().ok().unwrap();
        let path = scratch.path.join("op").join(&name);
        std::fs::rename(&path, scratch.path.join("moved")).unwrap();
        std::fs::create_dir(&path).unwrap();
        let replacement = staging.reopen_recorded(&name).unwrap();
        let held = match held.attach(&replacement) {
            Err(held) => held,
            Ok(_) => panic!("a writer continued in a directory that replaced its workspace"),
        };
        drop((held, replacement, held_workspace));
    }

    /// Expendable staging dropped while held, as when its owner is dropped
    /// unwinding, removes its contents through its own handle and leaves the
    /// empty directory at its name for its operation's recovery; a retained
    /// workspace dropped while held keeps everything.
    #[test]
    fn dropped_held_staging_leaves_only_an_empty_directory() {
        let scratch = Scratch::new();
        let staging = expendable(&scratch, "op");
        let workspace = staging.create().unwrap();
        let name = workspace.name().to_owned();
        let mut writer = workspace.create_stage("stage", u64::MAX).unwrap();
        writer.write(b"bytes").unwrap();
        writer.finish().unwrap();
        let mut partial = workspace.create_stage("partial", u64::MAX).unwrap();
        partial.write(b"part").unwrap();
        let partial = partial.hold().unwrap();
        workspace.dir().create_dir("nested").unwrap();
        let held = workspace.hold_expendable().ok().unwrap();
        drop(held);
        drop(partial);
        assert_eq!(scratch.names("op"), [name.clone()]);
        assert!(scratch.names(&format!("op/{name}")).is_empty());
        assert!(staging.residue().is_none());

        let retained = staging.create().unwrap();
        let kept = retained.name().to_owned();
        retained.create_stage("kept", u64::MAX).unwrap().finish().unwrap();
        retained.retain("kept for the test");
        drop(retained.hold().ok().unwrap());
        assert_eq!(scratch.names(&format!("op/{kept}")), ["kept"]);
    }
}
