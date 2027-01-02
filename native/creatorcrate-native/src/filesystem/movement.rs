//! Contained movement of one regular file or one directory: Move, Rename and
//! Restore.
//!
//! Every movement is a single `renameat2(RENAME_NOREPLACE)` between two
//! directories reached beneath authorized roots without following symbolic
//! links. Local storage and SMB use this same operation. Rename is a move
//! whose destination differs only in its final name; restoring a retained
//! entry is a move from its retention location into an available name.
//!
//! The no-replace rename is what protects an existing destination: the
//! kernel, or the SMB server, refuses to replace it. A preliminary no-follow
//! lookup settles a known collision before any attempt, so `Occupied` means
//! nothing was attempted. There is no overwrite-capable fallback, and a rename
//! the storage refuses is never turned into copy-and-delete: across
//! filesystems the result is `Unsupported`.
//!
//! Both paths are validated relative paths, so neither can name an authorized
//! root itself: a storage root the composition binds is never moved or
//! replaced by these operations. A directory beneath a root, such as a
//! project or category directory, is moved through that root's authority.
//! Holding a directory open, including as a narrower `ContainedRoot`, does
//! not pin it; conflicting CreatorCrate operations are kept apart by their
//! resource grants. Which roots are bound, and that one is not authorized
//! beneath another, is the composition's decision. The operating system
//! refuses to rename a mount point or to rename across mounts, so a contained
//! path cannot move a mounted subtree.
//!
//! `capture` moves an authorized entry, such as an incumbent about to be
//! replaced or removed, into an exclusive retention slot of a workspace area
//! on the same filesystem; `Retained::restore` moves it back out into a free
//! name. Both are one `move_entry`, and the slot is kept whenever it may hold
//! the entry. `Retained::dispose` removes a settled entry through the shared
//! authorized removal (`removal`) instead, by the mode the caller authorizes.
//!
//! `move_ordered` executes an authorized ordered plan of such movements within
//! one root, such as a Batch Move or the temporary and final hops of a rename
//! swap, cycle or case-only rename. The plan names every hop, including its
//! temporary names; each hop is one `move_entry`. Execution stops at the first
//! hop that does not complete and reports the completed prefix. Nothing is
//! reversed or retried: recovery of a partial or uncertain outcome belongs to
//! the durable-effect layer.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::ops::Deref;
use std::path::{Component, Path, PathBuf};

use cap_std::fs::Dir;
use rustix::fs::{AtFlags, FileType, RenameFlags, Stat};
use rustix::io::Errno;

use super::publish::vacant;
use super::read::{self, EntryKind, entry_kind};
use super::removal::{self, Outcome, Removal};
use super::workspace::{
    ContainedRoot, Flow, FsError, FsErrorKind, Workspace, WorkspaceArea, classify,
    classify_after, failure_after, plain_name, relative_path,
};

/// Renames `from` in `from_dir` to `to` in `to_dir` without replacing an
/// existing `to`. Both names must be single plain components: the directory
/// capabilities provide containment, and a single component cannot leave them
/// (a final-component symlink is renamed itself, not followed).
pub(crate) fn rename_no_replace(
    from_dir: &Dir,
    from: &str,
    to_dir: &Dir,
    to: &str,
) -> io::Result<()> {
    for name in [from, to] {
        let mut components = Path::new(name).components();
        let plain = matches!(components.next(), Some(Component::Normal(c)) if c == OsStr::new(name))
            && components.next().is_none();
        if !plain {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("{name:?} is not a single plain file name"),
            ));
        }
    }
    rustix::fs::renameat_with(from_dir, from, to_dir, to, RenameFlags::NOREPLACE)
        .map_err(io::Error::from)
}

/// A completed movement: the entry now exists only at `destination`.
#[derive(Debug, PartialEq, Eq)]
pub struct Moved {
    pub kind: EntryKind,
    pub source: String,
    pub destination: String,
}

/// Moves the `kind` entry at `source_path` beneath `source` to the free name
/// `destination_path` beneath `destination`, never replacing anything there.
///
/// Every potentially blocking preliminary step runs first: opening both
/// parent directories, checking the source's type and looking the
/// destination up. Then `decide` is consulted once; a stop returns `None`
/// with nothing moved, whatever the preliminary steps found. Otherwise the
/// next filesystem operation is the rename itself, and its outcome is settled
/// as reported, never retried. A failure that does not establish whether the
/// rename took effect is `Uncertain`.
pub fn move_entry(
    source: &ContainedRoot,
    source_path: &str,
    destination: &ContainedRoot,
    destination_path: &str,
    kind: EntryKind,
    decide: impl FnOnce() -> Flow,
) -> Result<Option<Moved>, FsError> {
    move_entry_checked(source, source_path, destination, destination_path, kind, |_| Ok(()), decide)
        .map_err(|unmoved| unmoved.error)
}

/// Why a checked movement was not made. `absent` is set only when the
/// source's own lookup, in a parent shown to be present, found nothing there:
/// a missing parent, slot or destination never establishes that.
pub(crate) struct Unmoved {
    pub(crate) error: FsError,
    pub(crate) absent: bool,
}

impl From<FsError> for Unmoved {
    fn from(error: FsError) -> Unmoved {
        Unmoved {
            error,
            absent: false,
        }
    }
}

/// `move_entry`, where `check` also receives the source's no-follow lookup
/// once every preliminary step has succeeded, before `decide`, and may refuse
/// the movement. It is the caller's operation-time authorization of the
/// entry, such as of an incumbent about to be replaced, taken on the same
/// prepared parent and name that the rename then uses.
pub(crate) fn move_entry_checked(
    source: &ContainedRoot,
    source_path: &str,
    destination: &ContainedRoot,
    destination_path: &str,
    kind: EntryKind,
    check: impl FnOnce(&Stat) -> Result<(), FsError>,
    decide: impl FnOnce() -> Flow,
) -> Result<Option<Moved>, Unmoved> {
    let what = format!("move {} {source_path} to {destination_path}", noun(kind));
    let prepared = prepare(source, source_path, destination, destination_path, kind, &what)
        .and_then(|prepared| Ok(check(&prepared.found).map(|()| prepared)?));
    if decide() == Flow::Stop {
        return Ok(None);
    }
    let Prepared { from, from_name, to, to_name, .. } = prepared?;
    // What a completed movement reports is made before the rename (AR-01).
    let moved = Moved {
        kind,
        source: source_path.to_owned(),
        destination: destination_path.to_owned(),
    };
    let renamed = rename_no_replace(&from.dir, from_name, &to.dir, to_name);
    #[cfg(test)]
    crate::allocations::issued(source_path);
    renamed.map_err(|error| rename_failure(error, &what))?;
    Ok(Some(moved))
}

/// Renames the `kind` entry at `path` beneath `root` to `name` in the same
/// directory, through `move_entry`. An invalid `name` is settled like any
/// other preliminary failure: a stop still wins.
pub fn rename_entry(
    root: &ContainedRoot,
    path: &str,
    name: &str,
    kind: EntryKind,
    decide: impl FnOnce() -> Flow,
) -> Result<Option<Moved>, FsError> {
    let name = match plain_name(name) {
        Ok(name) => name,
        Err(error) => {
            return match decide() {
                Flow::Stop => Ok(None),
                Flow::Continue => Err(error),
            };
        }
    };
    let destination = match path.rsplit_once('/') {
        Some((directory, _)) => format!("{directory}/{name}"),
        None => name.to_owned(),
    };
    move_entry(root, path, root, &destination, kind, decide)
}

/// One movement of an ordered plan: the `kind` entry at `source` moves to
/// `destination`, both relative to the plan's root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hop {
    pub kind: EntryKind,
    pub source: String,
    pub destination: String,
}

/// How an ordered plan ended. The hop it ended at is the one after the
/// completed prefix; every hop after that was not attempted.
#[derive(Debug)]
pub enum Ending {
    /// Every hop completed.
    Complete,
    /// A stop was decided before the next hop's rename; nothing of it moved.
    Stopped,
    /// The next hop failed. Unless the error is `Uncertain`, nothing of it
    /// moved; if it is, its entry may be at its source or its destination,
    /// and both are left for reconciliation.
    Failed(FsError),
}

/// The result of an ordered plan that passed its preflight.
#[derive(Debug)]
pub struct OrderedMoves {
    /// The completed hops, in plan order: always a prefix of the plan.
    pub completed: Vec<Moved>,
    pub ending: Ending,
    /// Where the completed hops placed entries that a hop not completed was
    /// to move on, such as a temporary name of a swap: the plan's logical
    /// outcome was not reached for them. In plan order; empty when
    /// `Complete`.
    ///
    /// These are inferred from the completed hops alone, not observed. After
    /// `Failed` with `Uncertain`, the hop the plan ended at may already have
    /// moved its entry from one of these locations to its own destination;
    /// that hop's source and destination are both candidates, and nothing
    /// here says which holds the entry.
    pub intermediate: Vec<String>,
}

/// Executes the authorized `hops` beneath `root` in order, each through
/// `move_entry`, never replacing an existing entry.
///
/// A preflight first refuses a plan that cannot run as ordered, before any
/// hop is attempted: a request `move_entry` would refuse, a source an earlier
/// hop already moved away, an entry an earlier hop places that is not the
/// requested kind, two entries placed at one name, or a path beneath a moved
/// directory, which the plan's path bookkeeping cannot follow. It also looks
/// up each source and destination as `move_entry` does, temporary names
/// included, so a known collision refuses the whole plan (`Occupied`) with
/// nothing moved. A destination that an earlier hop vacates, as in a swap or
/// cycle through temporary names, need not be vacant yet. The one destination
/// left to its own hop's lookup is a case variant of the moved entry's own
/// original location, reached through an earlier hop of that entry, since
/// storage that folds case would find the entry still there; a distinct
/// occupant there is found only when that hop runs.
///
/// Each hop then consults `decide` after its own preliminary steps, as
/// `move_entry` does; a refused preflight consults it once, and a stop wins.
/// Execution ends at the first stop or failure and reports the completed
/// prefix as it is. A hop's outcome is settled whatever is decided later, and
/// nothing is retried or reversed. The caller holds the resource grants for
/// the plan's paths for the whole call.
pub fn move_ordered(
    root: &ContainedRoot,
    hops: &[Hop],
    mut decide: impl FnMut() -> Flow,
) -> Result<OrderedMoves, FsError> {
    if let Err(error) = check_plan(root, hops) {
        return match decide() {
            Flow::Stop => Ok(OrderedMoves {
                completed: Vec::new(),
                ending: Ending::Stopped,
                intermediate: Vec::new(),
            }),
            Flow::Continue => Err(error),
        };
    }
    let mut completed = Vec::with_capacity(hops.len());
    let mut ending = Ending::Complete;
    for hop in hops {
        let moved = move_entry(root, &hop.source, root, &hop.destination, hop.kind, &mut decide);
        match moved {
            Ok(Some(moved)) => completed.push(moved),
            Ok(None) => {
                ending = Ending::Stopped;
                break;
            }
            Err(error) => {
                ending = Ending::Failed(error);
                break;
            }
        }
    }
    let intermediate = intermediate(&completed, &hops[completed.len()..]);
    Ok(OrderedMoves {
        completed,
        ending,
        intermediate,
    })
}

/// What the plan has done to a path so far.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Planned {
    Vacated,
    Placed(EntryKind),
}

fn check_plan(root: &ContainedRoot, hops: &[Hop]) -> Result<(), FsError> {
    let describe = |index: usize, hop: &Hop| {
        format!(
            "hop {} of {}: move {} {} to {}",
            index + 1,
            hops.len(),
            noun(hop.kind),
            hop.source,
            hop.destination
        )
    };
    for (index, hop) in hops.iter().enumerate() {
        check_request(true, &hop.source, &hop.destination, hop.kind, &describe(index, hop))?;
    }
    for (index, hop) in hops.iter().enumerate() {
        if hop.kind != EntryKind::Directory {
            continue;
        }
        let others = hops.iter().enumerate().filter(|(j, _)| *j != index);
        for (_, other) in others {
            for path in [&other.source, &other.destination] {
                if beneath(path, &hop.source) || beneath(path, &hop.destination) {
                    return Err(invalid(
                        &describe(index, hop),
                        &format!("{path} lies beneath the moved directory"),
                    ));
                }
            }
        }
    }

    let mut planned: HashMap<&str, Planned> = HashMap::new();
    // Where the entry each planned placement holds was before the plan.
    let mut origins: HashMap<&str, &str> = HashMap::new();
    for (index, hop) in hops.iter().enumerate() {
        let what = describe(index, hop);
        let (source, destination) = (hop.source.as_str(), hop.destination.as_str());
        match planned.get(source) {
            Some(Planned::Placed(kind)) if *kind == hop.kind => {}
            Some(Planned::Placed(kind)) => {
                return Err(FsError::new(
                    FsErrorKind::WrongType,
                    format!("{what}: an earlier hop places a {} there", noun(*kind)),
                ));
            }
            Some(Planned::Vacated) => {
                return Err(invalid(&what, "an earlier hop already moves the source away"));
            }
            None => {
                let (from, name) = parent(root, source, &what)?;
                check_source(&from, name, hop.kind, &what).map_err(|unmoved| unmoved.error)?;
            }
        }
        let origin = origins.remove(source).unwrap_or(source);
        match planned.get(destination) {
            Some(Planned::Placed(_)) => {
                return Err(invalid(&what, "an earlier hop already moves an entry there"));
            }
            Some(Planned::Vacated) => {}
            // The final hop of a case-only rename through a temporary name:
            // this entry returns to a case variant of the location an earlier
            // hop of its own moved it from, and nothing has refilled that
            // location. Storage that folds case would find the entry itself
            // there now, so the destination is judged by this hop's own
            // lookup once it runs; a distinct occupant on case-sensitive
            // storage then ends the plan with the entry at its temporary
            // name, and the no-replace rename never replaces it. Only the
            // entry's own earlier location qualifies: another entry's vacated
            // spelling does not.
            None if planned.get(origin) == Some(&Planned::Vacated)
                && destination.to_lowercase() == origin.to_lowercase() => {}
            None => {
                let (to, name) = parent(root, destination, &what)?;
                vacant(&to, name, &what)?;
            }
        }
        planned.insert(source, Planned::Vacated);
        planned.insert(destination, Planned::Placed(hop.kind));
        origins.insert(destination, origin);
    }
    Ok(())
}

/// Destinations of `completed` hops that a `remaining` hop was to move on,
/// inferred from the completed hops alone; see `OrderedMoves::intermediate`.
fn intermediate(completed: &[Moved], remaining: &[Hop]) -> Vec<String> {
    // A plan that came to its end left nothing on its way, and is to be recorded
    // without allocating first.
    if remaining.is_empty() {
        return Vec::new();
    }
    let mut placed: Vec<&str> = Vec::new();
    for moved in completed {
        placed.retain(|path| *path != moved.source);
        placed.push(&moved.destination);
    }
    placed
        .into_iter()
        .filter(|path| remaining.iter().any(|hop| hop.source == *path))
        .map(str::to_owned)
        .collect()
}

/// A parent directory: the root itself, or a directory opened beneath it.
pub(super) enum Parent<'r> {
    Root(&'r ContainedRoot),
    Opened(ContainedRoot),
}

impl Deref for Parent<'_> {
    type Target = ContainedRoot;

    fn deref(&self) -> &ContainedRoot {
        match self {
            Parent::Root(root) => root,
            Parent::Opened(opened) => opened,
        }
    }
}

struct Prepared<'a> {
    from: Parent<'a>,
    from_name: &'a str,
    to: Parent<'a>,
    to_name: &'a str,
    /// The source's no-follow lookup.
    found: Stat,
}

fn prepare<'a>(
    source: &'a ContainedRoot,
    source_path: &'a str,
    destination: &'a ContainedRoot,
    destination_path: &'a str,
    kind: EntryKind,
    what: &str,
) -> Result<Prepared<'a>, Unmoved> {
    let same_root = std::ptr::eq(source, destination);
    check_request(same_root, source_path, destination_path, kind, what)?;
    let (from, from_name) = parent(source, source_path, what)?;
    let (to, to_name) = parent(destination, destination_path, what)?;
    let found = check_source(&from, from_name, kind, what)?;
    vacant(&to, to_name, what)?;
    Ok(Prepared {
        from,
        from_name,
        to,
        to_name,
        found,
    })
}

/// The checks on one movement request that need no filesystem access.
fn check_request(
    same_root: bool,
    source_path: &str,
    destination_path: &str,
    kind: EntryKind,
    what: &str,
) -> Result<(), FsError> {
    if !matches!(kind, EntryKind::File | EntryKind::Directory) {
        return Err(FsError::new(
            FsErrorKind::WrongType,
            format!("{what}: only a regular file or a directory is moved"),
        ));
    }
    relative_path(source_path)?;
    relative_path(destination_path)?;
    // Within one root the request itself can be refused, as an unchanged
    // location or a directory beneath itself. Across two root handles the
    // lookup and the rename refuse these instead.
    if same_root {
        if source_path == destination_path {
            return Err(invalid(what, "the destination is the source itself"));
        }
        if beneath(destination_path, source_path) {
            return Err(invalid(what, "the destination lies beneath the source"));
        }
    }
    Ok(())
}

fn invalid(what: &str, reason: &str) -> FsError {
    FsError::new(FsErrorKind::InvalidPath, format!("{what}: {reason}"))
}

/// Whether relative `path` lies strictly beneath relative `ancestor`.
fn beneath(path: &str, ancestor: &str) -> bool {
    path.strip_prefix(ancestor).is_some_and(|rest| rest.starts_with('/'))
}

/// The directory holding validated `path` beneath `root`, opened search-only
/// without following links, and the entry's name in it.
pub(super) fn parent<'a>(
    root: &'a ContainedRoot,
    path: &'a str,
    what: &str,
) -> Result<(Parent<'a>, &'a str), FsError> {
    let Some((directory, name)) = path.rsplit_once('/') else {
        return Ok((Parent::Root(root), path));
    };
    let what = format!("{what}: open {directory}");
    let fd = root.open_nofollow(directory, read::Component::Traverse, &what)?;
    let opened = ContainedRoot::from_dir(Dir::from_std_file(fd.into()));
    Ok((Parent::Opened(opened), name))
}

/// Requires `name` in `parent` to be a `kind` entry, without following a
/// symbolic link, and returns its lookup.
pub(super) fn check_source(
    parent: &ContainedRoot,
    name: &str,
    kind: EntryKind,
    what: &str,
) -> Result<Stat, Unmoved> {
    let stat = rustix::fs::statat(&parent.dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| {
        let error = classify(format_args!("{what}: look up the source"), e.into());
        if error.kind != FsErrorKind::Missing {
            return Unmoved::from(error);
        }
        // A missing source beneath a directory that is itself gone or
        // unreachable says nothing about the source.
        match parent.check_present() {
            Ok(()) => Unmoved {
                error,
                absent: true,
            },
            Err(gone) => Unmoved::from(gone),
        }
    })?;
    let refused = match entry_kind(FileType::from_raw_mode(stat.st_mode)) {
        found if found == kind => return Ok(stat),
        EntryKind::Symlink => FsError::new(
            FsErrorKind::Link,
            format!("{what}: the source is a symbolic link"),
        ),
        found => FsError::new(
            FsErrorKind::WrongType,
            format!("{what}: the source is a {}", noun(found)),
        ),
    };
    Err(refused.into())
}

pub(super) fn noun(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::File => "file",
        EntryKind::Directory => "directory",
        EntryKind::Symlink => "symbolic link",
        EntryKind::Other => "special file",
    }
}

/// Classifies a failed no-replace rename. Only errors that the kernel or a
/// server reports instead of renaming establish that nothing moved; anything
/// else, notably a network failure after the request may have reached the
/// server, is `Uncertain`, and both locations are left for the caller.
///
/// `EEXIST` and `ENOENT` are uncertain because the preliminary steps found
/// the source present and the destination free: a network client that
/// replays a rename whose first attempt succeeded and lost its reply sees
/// exactly these. `EINVAL` is the kernel's refusal of `RENAME_NOREPLACE` on a
/// filesystem without it, or of a directory moved beneath itself;
/// `EOPNOTSUPP` is a filesystem's or server's refusal of the operation.
/// Unlike its hard-link request, Linux CIFS does not report other rename
/// failures as `EOPNOTSUPP`, so here it is not ambiguous. This settlement is
/// for no-replace renames only; an overwriting rename is not settled by it
/// (see `replacement`). The rename was issued, so the failure is written as
/// after an effect ([`FsError::after_effect`]).
pub(super) fn rename_failure(error: io::Error, what: &str) -> FsError {
    let Some(errno) = error.raw_os_error().map(Errno::from_raw_os_error) else {
        // The wrapper refused a name before any system call.
        return FsError::new(FsErrorKind::InvalidPath, format!("{what}: {error}"));
    };
    let (kind, meaning) = match errno {
        Errno::XDEV => (
            FsErrorKind::Unsupported,
            "the source and destination are on different filesystems; nothing is copied instead",
        ),
        Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP => (
            FsErrorKind::Unsupported,
            "the filesystem refused the rename",
        ),
        Errno::BUSY => (FsErrorKind::Denied, "the entry is in use or is a mount point"),
        Errno::ACCESS
        | Errno::PERM
        | Errno::ROFS
        | Errno::NOTDIR
        | Errno::ISDIR
        | Errno::NOSPC
        | Errno::DQUOT
        | Errno::MLINK
        | Errno::NAMETOOLONG
        | Errno::LOOP => return classify_after(what, error),
        _ => (
            FsErrorKind::Uncertain,
            "the outcome is unknown; the source and destination are left as they are",
        ),
    };
    failure_after(kind, what, meaning, error)
}

const CAPTURED: &str = "it holds a captured original awaiting its disposition";
const UNSETTLED: &str = "a movement of the entry it holds had an unknown outcome";
const UNDISPOSED: &str = "a disposal of the entry it holds removed part of it or had an unknown outcome";

/// An entry kept in an exclusive retention slot: a workspace of a retention
/// area. Holding this value is the authority for the entry's later explicit
/// disposition; its name or content alone is not.
///
/// The slot is retained while this value exists and after it is dropped,
/// including on unwinding: ordinary workspace removal never destroys it, and
/// the area does not count it as a removal failure. The slot is disposed of
/// only by empty-only removal, after a capture that moved nothing, a
/// completed restoration or a completed disposal, so whatever it still holds
/// is never destroyed.
pub struct Retained<'a> {
    slot: Workspace<'a>,
    /// The slot's directory as a movement root.
    root: ContainedRoot,
    kind: EntryKind,
    /// The entry's name in the slot: the final name it was captured from.
    name: String,
    source: String,
    settled: bool,
}

impl<'a> Retained<'a> {
    pub fn kind(&self) -> EntryKind {
        self.kind
    }

    /// Where the entry was captured from, relative to the capture's source
    /// root.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The entry's location relative to the retention area:
    /// `<slot>/<name>`.
    pub fn relative_path(&self) -> String {
        format!("{}/{}", self.slot.name(), self.name)
    }

    /// The name of the slot that retains the entry, without allocating: what
    /// an outcome records once the capture was issued.
    pub fn slot_name(&self) -> &str {
        self.slot.name()
    }

    /// Whether the retained entry is a directory that holds nothing, read
    /// in its slot without following a link. Read-only; it authorizes
    /// nothing, and `dispose` still decides again.
    pub fn holds_nothing(&self) -> Result<bool, FsError> {
        let opened = self.root.open_directory_nofollow(&self.name)?;
        Ok(opened.entries()?.next().transpose()?.is_none())
    }

    /// Where the entry is kept, for reports.
    pub fn location(&self) -> PathBuf {
        self.slot.location().join(&self.name)
    }

    /// Whether every operation on the entry so far settled. `false` after an
    /// uncertain capture or restoration, when the entry may be in the slot or
    /// at the other location of that movement, and after a disposal that was
    /// uncertain or removed only part of the entry. The slot is then kept for
    /// reconciliation, and the entry authorizes neither restoration nor
    /// another disposal.
    pub fn settled(&self) -> bool {
        self.settled
    }

    /// Reconstructs, after a restart, the retained entry that a durable
    /// record of its capture names: `slot` is the recorded slot, reopened
    /// through its operation's workspace authority, and `kind` and `source`
    /// are the recorded kind and captured path. Settlement comes from that
    /// record alone, never from what the slot now holds: an entry of the
    /// recorded name and kind there establishes nothing, so a capture
    /// recorded as uncertain reattaches unsettled and authorizes neither
    /// restoration nor disposal. The slot stays retained, and `restore` and
    /// `dispose` apply every safeguard they apply to a live capture.
    pub(crate) fn reattach(
        slot: Workspace<'a>,
        kind: EntryKind,
        source: &str,
        settled: bool,
    ) -> Result<Retained<'a>, FsError> {
        relative_path(source)?;
        if !matches!(kind, EntryKind::File | EntryKind::Directory) {
            return Err(FsError::new(
                FsErrorKind::WrongType,
                format!("reattach {source}: only a regular file or a directory is retained"),
            ));
        }
        slot.retain(if settled { CAPTURED } else { UNSETTLED });
        let root = slot
            .dir()
            .try_clone()
            .map_err(|e| classify(format_args!("open retention slot {}", slot.name()), e))?;
        Ok(Retained {
            slot,
            root: ContainedRoot::from_dir(root),
            kind,
            name: source.rsplit('/').next().unwrap_or(source).to_owned(),
            source: source.to_owned(),
            settled,
        })
    }

    fn unsettled(mut self, mut error: FsError) -> (FsError, Self) {
        self.slot.retain(UNSETTLED);
        self.settled = false;
        error.note(format_args!("; the retention slot {} is kept", self.slot.shown(None)));
        (error, self)
    }

    /// Restores the entry to the free name `destination_path` beneath
    /// `destination`, through `move_entry`, never replacing anything there.
    /// `decide` is consulted as `move_entry` consults it.
    ///
    /// An unsettled entry is refused as `Uncertain` without any movement:
    /// after an unknown outcome the slot may hold something other than the
    /// entry, and holding this value does not establish what it holds.
    /// Reconciliation is the durable-effect layer's. A stop still wins.
    ///
    /// The destination must lie outside the retention area. The slot's own
    /// root is never handed out, so only a root bound over the retention
    /// area could name it, and the composition authorizes no such root as a
    /// restoration destination. Whatever the destination, the slot is
    /// removed only if empty, so an entry restored into it is never deleted.
    ///
    /// Only a completed restoration consumes the retained entry; its slot is
    /// then removed if empty, and a slot that is kept or cannot be removed is
    /// reported as `cleanup` without undoing the restoration. Every other
    /// outcome hands the retained entry back with its slot kept, including
    /// `Absent`, where the slot no longer holds the entry and where it is now
    /// is not established.
    pub fn restore(
        self,
        destination: &ContainedRoot,
        destination_path: &str,
        decide: impl FnOnce() -> Flow,
    ) -> Restoration<'a> {
        if !self.settled {
            let error = FsError::new(
                FsErrorKind::Uncertain,
                format!(
                    "restore {}: an earlier movement of the entry had an unknown outcome, so what the retention slot holds is not established; it is kept for reconciliation",
                    self.location().display()
                ),
            );
            return match decide() {
                Flow::Stop => Restoration::Stopped(self),
                Flow::Continue => Restoration::Refused {
                    error,
                    retained: self,
                },
            };
        }
        let moved = move_entry_checked(
            &self.root,
            &self.name,
            destination,
            destination_path,
            self.kind,
            |_| Ok(()),
            decide,
        );
        match moved {
            Ok(Some(mut moved)) => {
                moved.source = self.relative_path();
                Restoration::Restored {
                    moved,
                    cleanup: self.slot.remove_empty().err(),
                }
            }
            Ok(None) => Restoration::Stopped(self),
            Err(Unmoved { error, .. }) if error.kind == FsErrorKind::Uncertain => {
                let (error, retained) = self.unsettled(error);
                Restoration::Uncertain { error, retained }
            }
            // The slot answered and no longer holds the entry. It is not
            // removed: its record is the only reference to where the entry
            // was, and the entry may yet be found at the destination or
            // elsewhere.
            Err(Unmoved {
                error,
                absent: true,
            }) => {
                let (error, retained) = self.unsettled(error);
                Restoration::Absent { error, retained }
            }
            Err(Unmoved { error, .. }) => Restoration::Refused {
                error,
                retained: self,
            },
        }
    }

    /// Disposes of the retained entry by the removal `mode` selects, from its
    /// slot through the shared authorized removal, then removes the slot only
    /// if that leaves it empty. Consuming this value is the disposal
    /// authority; the caller first establishes that disposal is permitted,
    /// such as after registration, and which mode its authorization covers.
    /// `decide` is consulted as the removal consults it.
    ///
    /// The mode is never inferred from the entry: a directory is removed
    /// recursively only under `DisposalMode::Tree`, and a nonempty directory
    /// under `EmptyDirectory` is refused as `NotEmpty` with its contents
    /// intact and the entry still settled. A mode that does not match the
    /// recorded kind (`File` for a file, `EmptyDirectory` or `Tree` for a
    /// directory) is refused as `WrongType` before any removal, so whatever
    /// the slot now holds cannot widen the authorization; the removal's own
    /// lookup still refuses a current entry of another kind.
    ///
    /// An unsettled entry is refused as `Uncertain` without any removal, as
    /// `restore` refuses it; a stop still wins over either refusal, and a
    /// refused entry keeps its slot and settlement. An entry that is not removed
    /// completely is handed back with its slot kept. If its removal was
    /// uncertain or removed part of it, the entry is no longer the captured
    /// original, so it becomes unsettled and authorizes neither restoration
    /// nor a retried disposal; reconciliation is the durable-effect layer's.
    pub fn dispose(mut self, mode: DisposalMode, mut decide: impl FnMut() -> Flow) -> Disposal<'a> {
        if !self.settled {
            let error = FsError::new(
                FsErrorKind::Uncertain,
                format!(
                    "dispose of {}: an earlier operation on the entry did not settle, so what the retention slot holds is not established; it is kept for reconciliation",
                    self.location().display()
                ),
            );
            return self.refuse_disposal(error, decide);
        }
        let compatible = matches!(
            (self.kind, mode),
            (EntryKind::File, DisposalMode::File)
                | (EntryKind::Directory, DisposalMode::EmptyDirectory | DisposalMode::Tree)
        );
        if !compatible {
            let error = FsError::new(
                FsErrorKind::WrongType,
                format!(
                    "dispose of {}: {mode:?} disposal does not apply to the retained {}",
                    self.location().display(),
                    noun(self.kind)
                ),
            );
            return self.refuse_disposal(error, decide);
        }
        let Removal { removed, outcome } = match mode {
            DisposalMode::File => removal::remove_file(&self.root, &self.name, decide),
            DisposalMode::EmptyDirectory => {
                removal::remove_empty_directory(&self.root, &self.name, decide)
            }
            DisposalMode::Tree => removal::remove_tree(&self.root, &self.name, &mut decide),
        };
        let mut outcome = match outcome {
            Outcome::Complete => {
                return Disposal::Disposed {
                    removed,
                    cleanup: self.slot.remove_empty().err(),
                };
            }
            Outcome::Absent(error) => {
                return Disposal::Absent {
                    error,
                    cleanup: self.slot.remove_empty().err(),
                };
            }
            outcome => outcome,
        };
        let uncertain = matches!(&outcome, Outcome::Failed(e) if e.kind == FsErrorKind::Uncertain);
        if uncertain || removed > 0 {
            self.slot.retain(UNDISPOSED);
            self.settled = false;
            if let Outcome::Failed(error) = &mut outcome {
                error.append(&format!(
                    "; the retention slot {} is kept with whatever remains",
                    self.slot.location().display()
                ));
            }
        }
        Disposal::Kept {
            removal: Removal { removed, outcome },
            retained: self,
        }
    }

    /// Hands the entry back unchanged with nothing removed: stopped if
    /// `decide` stops, otherwise refused with `error`.
    fn refuse_disposal(self, error: FsError, mut decide: impl FnMut() -> Flow) -> Disposal<'a> {
        let outcome = match decide() {
            Flow::Stop => Outcome::Stopped,
            Flow::Continue => Outcome::Failed(error),
        };
        Disposal::Kept {
            removal: Removal { removed: 0, outcome },
            retained: self,
        }
    }
}

/// The removal `Retained::dispose` is authorized to perform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisposalMode {
    /// The retained regular file.
    File,
    /// The retained directory, only if it is empty, such as a captured
    /// category directory.
    EmptyDirectory,
    /// The retained directory and everything in it, such as an owned
    /// captured project tree whose purge is explicitly authorized.
    Tree,
}

/// The outcome of `Retained::dispose`.
pub enum Disposal<'a> {
    /// The entry, with everything in it, was removed: `removed` entries.
    /// The slot was then removed if empty; `cleanup` reports a slot that was
    /// kept or could not be removed, without making the disposal a failure.
    Disposed {
        removed: u64,
        cleanup: Option<FsError>,
    },
    /// The slot's own lookup found no entry, so nothing was removed; the slot
    /// was removed if empty. Whether that satisfies the disposal is the
    /// caller's decision.
    Absent {
        error: FsError,
        cleanup: Option<FsError>,
    },
    /// The entry was not removed completely: `removal` reports how far the
    /// removal got, and the entry is handed back with its slot kept.
    Kept {
        removal: Removal,
        retained: Retained<'a>,
    },
}

/// The outcome of `capture`.
pub enum Capture<'a> {
    /// A stop was decided before the capture's rename: nothing moved, and
    /// the unused slot, if one was allocated, was removed if empty.
    /// `cleanup` reports a slot that was kept or could not be removed.
    Stopped { cleanup: Option<FsError> },
    /// Refused before the rename, or refused by it: nothing moved, and the
    /// unused slot, if one was allocated, was removed if empty. `cleanup`
    /// reports a slot that was kept or could not be removed.
    Refused {
        error: FsError,
        cleanup: Option<FsError>,
    },
    Captured(Retained<'a>),
    /// The rename's outcome is unknown: the entry may still be at its source
    /// or in the slot. The slot is kept, and nothing is retried or restored.
    Uncertain {
        error: FsError,
        retained: Retained<'a>,
    },
}

/// The outcome of `Retained::restore`.
pub enum Restoration<'a> {
    /// The entry is at the destination. `moved.source` is its former location
    /// relative to the retention area.
    Restored {
        moved: Moved,
        cleanup: Option<FsError>,
    },
    /// A stop was decided before the rename: the entry stays retained.
    Stopped(Retained<'a>),
    /// Refused before the rename, or refused by it, such as an occupied
    /// destination or an unsettled entry: the entry and any occupant stay as
    /// they were.
    Refused {
        error: FsError,
        retained: Retained<'a>,
    },
    /// The slot's own lookup, in a slot shown to be present, found no entry:
    /// nothing moved. That establishes neither a restoration nor a loss, such
    /// as after a restoration whose completion was never recorded. The entry
    /// is handed back unsettled with its slot kept, and nothing is retried.
    Absent {
        error: FsError,
        retained: Retained<'a>,
    },
    /// The rename's outcome is unknown: the entry may be in the slot or at
    /// the destination. The slot is kept, and nothing is retried.
    Uncertain {
        error: FsError,
        retained: Retained<'a>,
    },
}

/// Captures the authorized `kind` entry at `source_path` beneath `source`
/// into a new exclusive retention slot of `area`, through `move_entry`. The
/// area must be on the source's filesystem: across filesystems the rename is
/// refused (`Unsupported`) and nothing is copied instead.
///
/// The slot is marked retained as soon as it is allocated, before
/// `move_entry`'s own preliminary steps and its single `decide` call, so
/// neither the result nor a drop or unwinding can remove it with anything in
/// it. A stop, or a refusal that establishes nothing moved, removes the slot
/// only if it is empty. A preliminary failure before `move_entry` also
/// consults `decide` once, and a stop wins, as in `move_entry`.
///
/// Which entries are eligible for capture, and what they mean to the
/// catalogue, is the caller's decision; the caller holds the resource grants
/// for the entry for the whole call.
pub fn capture<'a>(
    source: &ContainedRoot,
    source_path: &str,
    kind: EntryKind,
    area: &'a WorkspaceArea,
    decide: impl FnOnce() -> Flow,
) -> Capture<'a> {
    match capture_checked(source, source_path, kind, area, |_| Ok(()), decide) {
        Checked::Capture(capture) => capture,
        Checked::Absent { error, cleanup } => Capture::Refused { error, cleanup },
    }
}

/// The outcome of `capture_checked`.
pub(crate) enum Checked<'a> {
    Capture(Capture<'a>),
    /// The source's own lookup established that nothing is at the source
    /// path, as `Unmoved::absent` defines it: nothing moved, and the unused
    /// slot was removed if empty. Every other refusal, including a missing
    /// parent or retention area, is a `Refused` capture.
    Absent {
        error: FsError,
        cleanup: Option<FsError>,
    },
}

/// `capture`, with the operation-time authorization `check` of
/// `move_entry_checked`. A refusal by `check` is a `Refused` capture.
pub(crate) fn capture_checked<'a>(
    source: &ContainedRoot,
    source_path: &str,
    kind: EntryKind,
    area: &'a WorkspaceArea,
    check: impl FnOnce(&Stat) -> Result<(), FsError>,
    decide: impl FnOnce() -> Flow,
) -> Checked<'a> {
    let name = match relative_path(source_path) {
        Ok(_) => source_path.rsplit('/').next().unwrap_or(source_path).to_owned(),
        Err(error) => return refused_before_capture(error, None, decide),
    };
    let slot = match area.create() {
        Ok(slot) => slot,
        Err(error) => return refused_before_capture(error, None, decide),
    };
    slot.retain(CAPTURED);
    let root = match slot.dir().try_clone() {
        Ok(dir) => ContainedRoot::from_dir(dir),
        Err(error) => {
            let error = classify(format_args!("open retention slot {}", slot.name()), error);
            return refused_before_capture(error, slot.remove_empty().err(), decide);
        }
    };
    // Made before the capture's rename, so a capture allocates nothing for
    // what it retains once it took effect (AR-01).
    let source_path_kept = source_path.to_owned();
    let moved = move_entry_checked(source, source_path, &root, &name, kind, check, decide);
    let retained = Retained {
        slot,
        root,
        kind,
        name,
        source: source_path_kept,
        settled: true,
    };
    Checked::Capture(match moved {
        Ok(Some(_)) => Capture::Captured(retained),
        Err(Unmoved { error, .. }) if error.kind == FsErrorKind::Uncertain => {
            let (error, retained) = retained.unsettled(error);
            Capture::Uncertain { error, retained }
        }
        Ok(None) => Capture::Stopped {
            cleanup: retained.slot.remove_empty().err(),
        },
        Err(Unmoved {
            error,
            absent: true,
        }) => {
            return Checked::Absent {
                error,
                cleanup: retained.slot.remove_empty().err(),
            };
        }
        Err(Unmoved { error, .. }) => Capture::Refused {
            error,
            cleanup: retained.slot.remove_empty().err(),
        },
    })
}

/// A capture refused before `move_entry` ran; a stop still wins.
fn refused_before_capture<'a>(
    error: FsError,
    cleanup: Option<FsError>,
    decide: impl FnOnce() -> Flow,
) -> Checked<'a> {
    Checked::Capture(match decide() {
        Flow::Stop => Capture::Stopped { cleanup },
        Flow::Continue => Capture::Refused { error, cleanup },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::workspace::tests::Scratch;
    use crate::staging::tests::pattern;

    const FILE: EntryKind = EntryKind::File;
    const DIR: EntryKind = EntryKind::Directory;

    fn go() -> Flow {
        Flow::Continue
    }

    /// A scratch directory with `root/` bound as an authorized root.
    struct Fixture {
        scratch: Scratch,
        base: PathBuf,
        root: ContainedRoot,
    }

    impl Fixture {
        fn new() -> Fixture {
            let scratch = Scratch::new();
            let base = scratch.subdir("root");
            let root = ContainedRoot::open_ambient(&base).unwrap();
            Fixture {
                scratch,
                base,
                root,
            }
        }

        fn write(&self, path: &str, bytes: &[u8]) {
            let path = self.base.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }

        fn read(&self, path: &str) -> Vec<u8> {
            std::fs::read(self.base.join(path)).unwrap()
        }

        fn mkdir(&self, path: &str) {
            std::fs::create_dir_all(self.base.join(path)).unwrap();
        }

        fn exists(&self, path: &str) -> bool {
            std::fs::symlink_metadata(self.base.join(path)).is_ok()
        }

        /// Whether a symbolic link could be created; SMB shares on the
        /// reference topology refuse them.
        fn symlink(&self, target: &str, path: &str) -> bool {
            std::os::unix::fs::symlink(target, self.base.join(path)).is_ok()
        }
    }

    #[test]
    fn files_and_directories_move_and_rename_with_their_contents() {
        let f = Fixture::new();
        let content = pattern(1 << 20);
        f.write("a/file.bin", &content);
        f.write("a/tree/x/y.txt", b"nested");
        f.write("a/tree/top.txt", b"top");
        f.mkdir("b");

        let moved = move_entry(&f.root, "a/file.bin", &f.root, "b/moved.bin", FILE, go);
        assert_eq!(
            moved.unwrap().unwrap(),
            Moved {
                kind: FILE,
                source: "a/file.bin".to_owned(),
                destination: "b/moved.bin".to_owned(),
            }
        );
        assert!(!f.exists("a/file.bin"));
        assert!(f.read("b/moved.bin") == content, "moved content differs");

        let renamed = rename_entry(&f.root, "b/moved.bin", "renamed.bin", FILE, go);
        assert_eq!(renamed.unwrap().unwrap().destination, "b/renamed.bin");
        assert!(!f.exists("b/moved.bin"));
        assert!(f.read("b/renamed.bin") == content, "renamed content differs");

        // A directory moves with everything in it, here into a narrower root
        // opened on a directory beneath the first.
        let b = ContainedRoot::open_ambient(&f.base.join("b")).unwrap();
        move_entry(&f.root, "a/tree", &b, "tree", DIR, go).unwrap().unwrap();
        assert!(!f.exists("a/tree"));
        assert_eq!(f.read("b/tree/x/y.txt"), b"nested");
        assert_eq!(f.read("b/tree/top.txt"), b"top");

        // A top-level directory, with no parent component, renames too, as a
        // project directory does through the projects root. Holding it open
        // as a narrower root does not pin it.
        rename_entry(&f.root, "b", "c", DIR, go).unwrap().unwrap();
        assert_eq!(f.scratch.names("root"), ["a", "c"]);
        assert_eq!(f.scratch.names("root/c"), ["renamed.bin", "tree"]);
        assert_eq!(f.read("c/tree/x/y.txt"), b"nested");
    }

    #[test]
    fn known_destination_occupants_are_never_replaced() {
        let f = Fixture::new();
        f.write("src/file", b"source file");
        f.write("src/dir/inner", b"source dir");
        f.write("out/taken", b"foreign file");
        f.mkdir("out/empty");
        f.write("out/full/inner", b"foreign dir");
        let mut occupants = vec!["taken", "empty", "full"];
        if f.symlink("taken", "out/link") {
            occupants.push("link");
        }
        for (source, kind) in [("src/file", FILE), ("src/dir", DIR)] {
            for occupant in &occupants {
                let destination = format!("out/{occupant}");
                let error = move_entry(&f.root, source, &f.root, &destination, kind, go)
                    .unwrap_err();
                // Only the preliminary lookup reports `Occupied`: no rename
                // was attempted.
                assert_eq!(error.kind, FsErrorKind::Occupied, "{error}");
            }
        }
        assert_eq!(f.read("src/file"), b"source file");
        assert_eq!(f.read("src/dir/inner"), b"source dir");
        assert_eq!(f.read("out/taken"), b"foreign file");
        assert_eq!(f.read("out/full/inner"), b"foreign dir");
        assert!(f.scratch.names("root/out/empty").is_empty());
        let mut expected = occupants.clone();
        expected.sort();
        assert_eq!(f.scratch.names("root/out"), expected);
    }

    #[test]
    fn restoration_keeps_the_retained_entry_on_collision_and_restores_into_a_free_name() {
        let f = Fixture::new();
        let retention = ContainedRoot::open_ambient(&f.scratch.subdir("retained")).unwrap();
        std::fs::write(f.scratch.path.join("retained/asset.bin"), b"retained file").unwrap();
        std::fs::create_dir_all(f.scratch.path.join("retained/chapter")).unwrap();
        std::fs::write(f.scratch.path.join("retained/chapter/p1"), b"page").unwrap();
        f.write("project/asset.bin", b"current occupant");
        f.write("project/chapter/p9", b"current dir");

        for (path, kind) in [("asset.bin", FILE), ("chapter", DIR)] {
            let destination = format!("project/{path}");
            let error = move_entry(&retention, path, &f.root, &destination, kind, go).unwrap_err();
            assert_eq!(error.kind, FsErrorKind::Occupied, "{error}");
        }
        assert_eq!(f.scratch.names("retained"), ["asset.bin", "chapter"]);
        assert_eq!(f.read("project/asset.bin"), b"current occupant");
        assert_eq!(f.scratch.names("root/project/chapter"), ["p9"]);

        move_entry(&retention, "asset.bin", &f.root, "project/asset (restored).bin", FILE, go)
            .unwrap()
            .unwrap();
        move_entry(&retention, "chapter", &f.root, "project/chapter-restored", DIR, go)
            .unwrap()
            .unwrap();
        assert!(f.scratch.names("retained").is_empty());
        assert_eq!(f.read("project/asset (restored).bin"), b"retained file");
        assert_eq!(f.read("project/chapter-restored/p1"), b"page");
        assert_eq!(f.read("project/asset.bin"), b"current occupant");
    }

    #[test]
    fn unsafe_paths_wrong_types_and_links_are_refused_before_any_rename() {
        let f = Fixture::new();
        f.write("dir/file", b"file");
        f.write("dir/other", b"other");
        f.mkdir("dir/sub");
        f.mkdir("out");
        std::fs::write(f.scratch.path.join("outside"), b"outside").unwrap();
        let links = f.symlink("file", "dir/file-link")
            && f.symlink("../dir", "out/up")
            && f.symlink("../../outside", "dir/escape");
        let mut cases = vec![
            // The authorized root itself is never a source or destination.
            ("", "out/x", DIR, FsErrorKind::InvalidPath),
            (".", "out/x", DIR, FsErrorKind::InvalidPath),
            ("dir/sub", ".", DIR, FsErrorKind::InvalidPath),
            ("../outside", "out/x", FILE, FsErrorKind::InvalidPath),
            ("dir/file", "/abs", FILE, FsErrorKind::InvalidPath),
            ("dir/file", "out/../x", FILE, FsErrorKind::InvalidPath),
            ("dir/file", "out/a\\b", FILE, FsErrorKind::InvalidPath),
            ("dir/file", "dir/file", FILE, FsErrorKind::InvalidPath),
            ("dir/sub", "dir/sub/inner", DIR, FsErrorKind::InvalidPath),
            ("dir/missing", "out/x", FILE, FsErrorKind::Missing),
            ("nowhere/file", "out/x", FILE, FsErrorKind::Missing),
            ("dir/file", "nowhere/x", FILE, FsErrorKind::Missing),
            ("dir/file", "dir/file/x", FILE, FsErrorKind::InvalidPath),
            ("dir/file", "dir/other/x", FILE, FsErrorKind::WrongType),
            ("dir/sub", "out/x", FILE, FsErrorKind::WrongType),
            ("dir/file", "out/x", DIR, FsErrorKind::WrongType),
            ("dir/file", "out/x", EntryKind::Symlink, FsErrorKind::WrongType),
        ];
        if links {
            cases.extend([
                ("dir/file-link", "out/x", FILE, FsErrorKind::Link),
                ("dir/escape", "out/x", FILE, FsErrorKind::Link),
                ("out/up/file", "out/x", FILE, FsErrorKind::Link),
                ("dir/file", "out/up/x", FILE, FsErrorKind::Link),
            ]);
        }
        for (source, destination, kind, expected) in cases {
            let mut decided = false;
            let error = move_entry(&f.root, source, &f.root, destination, kind, || {
                decided = true;
                Flow::Continue
            })
            .unwrap_err();
            assert_eq!(error.kind, expected, "{source} -> {destination}: {error}");
            // The decision is consulted even when the preliminary steps fail.
            assert!(decided);
        }
        for name in ["a/b", "", ".."] {
            let mut decided = false;
            let error = rename_entry(&f.root, "dir/file", name, FILE, || {
                decided = true;
                Flow::Continue
            })
            .unwrap_err();
            assert_eq!(error.kind, FsErrorKind::InvalidPath, "{name:?}: {error}");
            assert!(decided);
        }
        assert_eq!(f.read("dir/file"), b"file");
        assert!(f.scratch.names("root/out").len() == usize::from(links));
        assert_eq!(std::fs::read(f.scratch.path.join("outside")).unwrap(), b"outside");
    }

    #[test]
    fn a_stop_decided_after_the_preliminary_steps_moves_nothing() {
        let f = Fixture::new();
        f.write("a/file", b"file");
        f.write("a/dir/inner", b"inner");
        f.mkdir("b");
        for (source, kind) in [("a/file", FILE), ("a/dir", DIR)] {
            let mut calls = 0;
            let stopped = move_entry(&f.root, source, &f.root, "b/x", kind, || {
                calls += 1;
                Flow::Stop
            });
            assert!(stopped.unwrap().is_none());
            assert_eq!(calls, 1);
        }
        // A stop also wins over a preliminary refusal.
        f.write("b/x", b"occupant");
        let stopped = move_entry(&f.root, "a/file", &f.root, "b/x", FILE, || Flow::Stop);
        assert!(stopped.unwrap().is_none());
        // Rename consults the decision once, whether its new name is valid
        // or not.
        for name in ["renamed", "a/b"] {
            let mut calls = 0;
            let stopped = rename_entry(&f.root, "a/file", name, FILE, || {
                calls += 1;
                Flow::Stop
            });
            assert!(stopped.unwrap().is_none(), "{name:?}");
            assert_eq!(calls, 1, "{name:?}");
        }
        assert_eq!(f.scratch.names("root/a"), ["dir", "file"]);
        assert_eq!(f.read("a/dir/inner"), b"inner");
        assert_eq!(f.read("b/x"), b"occupant");
    }

    /// An occupant that appears after the lookup, here inside the decision,
    /// is refused by the no-replace rename itself and left as it was.
    #[test]
    fn the_rename_itself_never_replaces_an_occupant_the_lookup_did_not_see() {
        let f = Fixture::new();
        f.write("a/file", b"source");
        f.mkdir("b");
        let occupant = f.base.join("b/x");
        let error = move_entry(&f.root, "a/file", &f.root, "b/x", FILE, || {
            std::fs::write(&occupant, b"occupant").unwrap();
            Flow::Continue
        })
        .unwrap_err();
        assert_eq!(error.kind, FsErrorKind::Uncertain, "{error}");
        let errno = error.io_error().unwrap().raw_os_error();
        assert_eq!(errno, Some(Errno::EXIST.raw_os_error()));
        assert_eq!(f.read("a/file"), b"source");
        assert_eq!(f.read("b/x"), b"occupant");
    }

    #[test]
    fn rename_failures_after_the_attempt_are_classified_conservatively() {
        let errno = |e: Errno| io::Error::from_raw_os_error(e.raw_os_error());
        for (e, kind) in [
            (Errno::XDEV, FsErrorKind::Unsupported),
            (Errno::INVAL, FsErrorKind::Unsupported),
            (Errno::NOSYS, FsErrorKind::Unsupported),
            (Errno::OPNOTSUPP, FsErrorKind::Unsupported),
            (Errno::BUSY, FsErrorKind::Denied),
            (Errno::ACCESS, FsErrorKind::Denied),
            (Errno::PERM, FsErrorKind::Denied),
            (Errno::NOSPC, FsErrorKind::Io),
            // May be the reply to a replayed rename that already succeeded.
            (Errno::EXIST, FsErrorKind::Uncertain),
            (Errno::NOENT, FsErrorKind::Uncertain),
            (Errno::IO, FsErrorKind::Uncertain),
            (Errno::HOSTDOWN, FsErrorKind::Uncertain),
            (Errno::TIMEDOUT, FsErrorKind::Uncertain),
            (Errno::INTR, FsErrorKind::Uncertain),
        ] {
            let error = rename_failure(errno(e), "move file a to b");
            assert_eq!(error.kind, kind, "{e:?}: {error}");
            assert_eq!(error.io_error().unwrap().raw_os_error(), Some(e.raw_os_error()));
        }
        let refused = io::Error::new(ErrorKind::InvalidInput, "not a plain name");
        assert_eq!(rename_failure(refused, "move").kind, FsErrorKind::InvalidPath);
    }

    fn hop(source: &str, destination: &str) -> Hop {
        Hop {
            kind: FILE,
            source: source.to_owned(),
            destination: destination.to_owned(),
        }
    }

    fn plan(pairs: &[(&str, &str)]) -> Vec<Hop> {
        pairs.iter().map(|(s, d)| hop(s, d)).collect()
    }

    #[test]
    fn ordered_moves_swaps_cycles_and_case_only_renames_complete_with_their_contents() {
        let f = Fixture::new();
        let large = pattern(1 << 20);
        f.write("a/1.bin", &large);
        f.write("a/2.txt", b"two");
        f.write("a/tree/inner", b"inner");
        f.mkdir("b");
        f.write("swap/x", b"x");
        f.write("swap/y", b"y");
        f.write("cycle/p", b"p");
        f.write("cycle/q", b"q");
        f.write("cycle/r", b"r");
        f.write("case/Photo.JPG", b"photo");
        let mut hops = plan(&[
            // An ordinary Batch Move: independent hops, no temporary names.
            ("a/1.bin", "b/1.bin"),
            ("a/2.txt", "b/2.txt"),
            // A swap and a three-name cycle through temporary names, in
            // the temporary-then-final order of Auto Rename.
            ("swap/x", "swap/~tx"),
            ("swap/y", "swap/~ty"),
            ("swap/~tx", "swap/y"),
            ("swap/~ty", "swap/x"),
            ("cycle/p", "cycle/~tp"),
            ("cycle/q", "cycle/~tq"),
            ("cycle/r", "cycle/~tr"),
            ("cycle/~tp", "cycle/q"),
            ("cycle/~tq", "cycle/r"),
            ("cycle/~tr", "cycle/p"),
            // A case-only rename through a temporary name.
            ("case/Photo.JPG", "case/~tc"),
            ("case/~tc", "case/photo.jpg"),
        ]);
        hops.insert(
            2,
            Hop {
                kind: DIR,
                source: "a/tree".to_owned(),
                destination: "b/tree".to_owned(),
            },
        );
        let mut decisions = 0;
        let result = move_ordered(&f.root, &hops, || {
            decisions += 1;
            Flow::Continue
        })
        .unwrap();
        assert!(matches!(result.ending, Ending::Complete), "{:?}", result.ending);
        assert_eq!(decisions, hops.len());
        let expected: Vec<Moved> = hops
            .iter()
            .map(|h| Moved {
                kind: h.kind,
                source: h.source.clone(),
                destination: h.destination.clone(),
            })
            .collect();
        assert_eq!(result.completed, expected);
        assert!(result.intermediate.is_empty());

        assert!(f.scratch.names("root/a").is_empty());
        assert!(f.read("b/1.bin") == large, "moved content differs");
        assert_eq!(f.read("b/2.txt"), b"two");
        assert_eq!(f.read("b/tree/inner"), b"inner");
        assert_eq!(f.scratch.names("root/swap"), ["x", "y"]);
        assert_eq!(f.read("swap/x"), b"y");
        assert_eq!(f.read("swap/y"), b"x");
        assert_eq!(f.scratch.names("root/cycle"), ["p", "q", "r"]);
        assert_eq!(f.read("cycle/q"), b"p");
        assert_eq!(f.read("cycle/r"), b"q");
        assert_eq!(f.read("cycle/p"), b"r");
        assert_eq!(f.scratch.names("root/case"), ["photo.jpg"]);
        assert_eq!(f.read("case/photo.jpg"), b"photo");
    }

    #[test]
    fn occupied_destinations_refuse_the_plan_or_stop_after_the_completed_prefix() {
        let f = Fixture::new();
        for name in ["1", "2", "3"] {
            f.write(&format!("a/{name}"), name.as_bytes());
        }
        f.write("b/3", b"foreign");
        f.write("c/y", b"y");
        f.write("swap/x", b"x");
        f.write("swap/y", b"y");
        f.write("swap/~ty", b"foreign temporary");
        f.write("case/Photo.JPG", b"photo");
        f.write("case/photo-final.jpg", b"foreign final");
        // Distinct case variants coexist only on case-sensitive storage.
        f.write("cv/X", b"X");
        f.write("cv/x", b"x");
        let case_sensitive = f.scratch.names("root/cv").len() == 2;
        f.write("cw/x", b"independent");

        // Every destination occupied before the plan runs, final or
        // temporary, is found by the preflight, even in a directory an
        // earlier hop moves an entry out of, and even when it is a case
        // variant of a name another entry's hop vacates: nothing moves.
        for hops in [
            plan(&[("a/1", "b/1"), ("a/2", "b/2"), ("a/3", "b/3")]),
            plan(&[("a/1", "b/3"), ("b/3", "a/1")]),
            plan(&[("a/1", "b/1"), ("c/y", "a/2")]),
            plan(&[
                ("swap/x", "swap/~tx"),
                ("swap/y", "swap/~ty"),
                ("swap/~tx", "swap/y"),
                ("swap/~ty", "swap/x"),
            ]),
            plan(&[("case/Photo.JPG", "case/~tc"), ("case/~tc", "case/photo-final.jpg")]),
            plan(&[("cv/X", "b/X"), ("cw/x", "cv/x")]),
        ] {
            let error = move_ordered(&f.root, &hops, go).unwrap_err();
            assert_eq!(error.kind, FsErrorKind::Occupied, "{hops:?}: {error}");
        }
        assert_eq!(f.scratch.names("root/a"), ["1", "2", "3"]);
        assert_eq!(f.scratch.names("root/b"), ["3"]);
        assert_eq!(f.scratch.names("root/c"), ["y"]);
        assert_eq!(f.read("b/3"), b"foreign");
        assert_eq!(f.scratch.names("root/swap"), ["x", "y", "~ty"]);
        assert_eq!(f.read("swap/~ty"), b"foreign temporary");
        assert_eq!(f.scratch.names("root/case"), ["Photo.JPG", "photo-final.jpg"]);
        if case_sensitive {
            assert_eq!(f.scratch.names("root/cv"), ["X", "x"]);
            assert_eq!(f.read("cv/X"), b"X");
        } else {
            assert_eq!(f.scratch.names("root/cv"), ["X"]);
        }
        assert_eq!(f.read("cv/x"), b"x");
        assert_eq!(f.read("cw/x"), b"independent");

        // On case-sensitive storage, the final name of a genuine case-only
        // rename may be a distinct occupant that only the final hop finds:
        // the occupant and the entry at its temporary name are kept, and the
        // rename is not complete.
        if case_sensitive {
            f.write("alias/Photo.JPG", b"photo");
            f.write("alias/photo.jpg", b"foreign alias");
            let hops = plan(&[("alias/Photo.JPG", "alias/~tc"), ("alias/~tc", "alias/photo.jpg")]);
            let result = move_ordered(&f.root, &hops, go).unwrap();
            assert_eq!(result.completed.len(), 1);
            assert_eq!(result.completed[0].destination, "alias/~tc");
            let Ending::Failed(error) = &result.ending else {
                panic!("{:?}", result.ending)
            };
            assert_eq!(error.kind, FsErrorKind::Occupied, "{error}");
            assert_eq!(result.intermediate, ["alias/~tc"]);
            assert_eq!(f.scratch.names("root/alias"), ["photo.jpg", "~tc"]);
            assert_eq!(f.read("alias/~tc"), b"photo");
            assert_eq!(f.read("alias/photo.jpg"), b"foreign alias");
        }

        // A final name taken after the temporary hop, here during its
        // decision: the temporary entry is kept and reported, and the rename
        // is not complete.
        let late = f.base.join("case/photo-late.jpg");
        let hops = plan(&[("case/Photo.JPG", "case/~tc"), ("case/~tc", "case/photo-late.jpg")]);
        let mut decisions = 0;
        let result = move_ordered(&f.root, &hops, || {
            decisions += 1;
            if decisions == 1 {
                std::fs::write(&late, b"foreign late").unwrap();
            }
            Flow::Continue
        })
        .unwrap();
        assert_eq!(result.completed.len(), 1);
        let Ending::Failed(error) = &result.ending else {
            panic!("{:?}", result.ending)
        };
        assert_eq!(error.kind, FsErrorKind::Occupied, "{error}");
        assert_eq!(result.intermediate, ["case/~tc"]);
        assert_eq!(f.read("case/~tc"), b"photo");
        assert_eq!(f.read("case/photo-late.jpg"), b"foreign late");
    }

    #[test]
    fn plans_that_cannot_run_in_their_order_are_refused_before_any_hop() {
        let f = Fixture::new();
        f.write("a/1", b"1");
        f.write("a/2", b"2");
        f.mkdir("b");
        let mut nested = plan(&[("a/1", "b/1")]);
        nested.insert(
            0,
            Hop {
                kind: DIR,
                source: "a".to_owned(),
                destination: "z".to_owned(),
            },
        );
        let mut link_kind = plan(&[("a/1", "b/1"), ("a/2", "b/2")]);
        link_kind[1].kind = EntryKind::Symlink;
        // A file placed at a temporary name moved on as a directory.
        let mut placed_kind = plan(&[("a/1", "a/~t"), ("a/~t", "b/1")]);
        placed_kind[1].kind = DIR;
        let cases = [
            (plan(&[("a/1", "b/1"), ("a/2", "../x")]), FsErrorKind::InvalidPath),
            (plan(&[("a/1", "b/1"), ("a/2", "a/2")]), FsErrorKind::InvalidPath),
            (plan(&[("a/1", "b/1"), ("a/1", "b/2")]), FsErrorKind::InvalidPath),
            (plan(&[("a/1", "b/x"), ("a/2", "b/x")]), FsErrorKind::InvalidPath),
            // The entry at a destination is moved away only by a later hop.
            (plan(&[("a/1", "a/2"), ("a/2", "b/2")]), FsErrorKind::Occupied),
            (nested, FsErrorKind::InvalidPath),
            (link_kind, FsErrorKind::WrongType),
            (placed_kind, FsErrorKind::WrongType),
            (plan(&[("a/1", "b/1"), ("a/missing", "b/2")]), FsErrorKind::Missing),
            (plan(&[("a/1", "b/1"), ("a/2", "nowhere/2")]), FsErrorKind::Missing),
        ];
        for (hops, expected) in &cases {
            let mut decisions = 0;
            let error = move_ordered(&f.root, hops, || {
                decisions += 1;
                Flow::Continue
            })
            .unwrap_err();
            assert_eq!(error.kind, *expected, "{hops:?}: {error}");
            assert_eq!(decisions, 1);
            // A stop decided instead wins over the refusal.
            let stopped = move_ordered(&f.root, hops, || Flow::Stop).unwrap();
            assert!(matches!(stopped.ending, Ending::Stopped));
            assert!(stopped.completed.is_empty());
        }
        assert_eq!(f.scratch.names("root/a"), ["1", "2"]);
        assert!(f.scratch.names("root/b").is_empty());
    }

    #[test]
    fn a_stop_or_an_uncertain_hop_after_a_completed_hop_keeps_the_completed_prefix() {
        let f = Fixture::new();
        for name in ["1", "2", "3"] {
            f.write(&format!("a/{name}"), name.as_bytes());
        }
        f.mkdir("b");
        let hops = plan(&[("a/1", "b/1"), ("a/2", "b/2"), ("a/3", "b/3")]);

        let mut decisions = 0;
        let result = move_ordered(&f.root, &hops, || {
            decisions += 1;
            if decisions == 1 {
                Flow::Continue
            } else {
                Flow::Stop
            }
        })
        .unwrap();
        assert!(matches!(result.ending, Ending::Stopped), "{:?}", result.ending);
        assert_eq!(decisions, 2);
        let first = Moved {
            kind: FILE,
            source: "a/1".to_owned(),
            destination: "b/1".to_owned(),
        };
        assert_eq!(result.completed, [first]);
        assert_eq!(f.scratch.names("root/a"), ["2", "3"]);
        assert_eq!(f.scratch.names("root/b"), ["1"]);

        // An occupant appearing after the final hop's lookup makes its
        // rename fail without establishing the outcome: it is reported as
        // `Uncertain`, after the completed temporary hop, and not retried.
        // The temporary name is reported as inferred from the completed hop;
        // it and the final name are the uncertain hop's two candidates.
        let occupant = f.base.join("b/2");
        let hops = plan(&[("a/2", "b/~t2"), ("b/~t2", "b/2")]);
        let mut decisions = 0;
        let result = move_ordered(&f.root, &hops, || {
            decisions += 1;
            if decisions == 2 {
                std::fs::write(&occupant, b"occupant").unwrap();
            }
            Flow::Continue
        })
        .unwrap();
        assert_eq!(result.completed.len(), 1);
        assert_eq!(result.completed[0].destination, "b/~t2");
        let Ending::Failed(error) = &result.ending else {
            panic!("{:?}", result.ending)
        };
        assert_eq!(error.kind, FsErrorKind::Uncertain, "{error}");
        assert_eq!(result.intermediate, ["b/~t2"]);
        assert_eq!(hops[result.completed.len()].source, result.intermediate[0]);
        // Here the refusal was real, so the entry is still at its temporary
        // name and the occupant is untouched.
        assert_eq!(f.read("b/~t2"), b"2");
        assert_eq!(f.read("b/2"), b"occupant");
        assert_eq!(f.read("a/3"), b"3");
    }

    /// A retention area in `retention/`, beside the fixture's root.
    fn retention_area(f: &Fixture) -> WorkspaceArea {
        let path = f.scratch.subdir("retention");
        let dir = Dir::open_ambient_dir(&path, cap_std::ambient_authority()).unwrap();
        WorkspaceArea::new(dir, path, "test-retain", u64::MAX)
    }

    fn captured<'a>(capture: Capture<'a>) -> Retained<'a> {
        match capture {
            Capture::Captured(retained) => retained,
            _ => panic!("not captured"),
        }
    }

    #[test]
    fn settled_retained_entries_are_disposed_and_others_are_kept() {
        let f = Fixture::new();
        let area = retention_area(&f);
        f.write("project/asset.bin", b"asset");
        f.write("project/tree/a.txt", b"a");
        f.write("project/tree/sub/b.txt", b"b");
        f.write("project/category/kept.txt", b"kept");
        f.mkdir("project/empty");
        f.write("keep.bin", b"keep");

        // Settled file, empty-directory and explicitly authorized tree
        // disposals complete, and their emptied slots go through empty-only
        // cleanup without residue.
        let file = captured(capture(&f.root, "project/asset.bin", FILE, &area, go));
        let Disposal::Disposed { removed: 1, cleanup: None } = file.dispose(DisposalMode::File, go)
        else {
            panic!("the settled file was not disposed of")
        };
        let empty = captured(capture(&f.root, "project/empty", DIR, &area, go));
        let Disposal::Disposed { removed: 1, cleanup: None } =
            empty.dispose(DisposalMode::EmptyDirectory, go)
        else {
            panic!("the settled empty directory was not disposed of")
        };
        let tree = captured(capture(&f.root, "project/tree", DIR, &area, go));
        let Disposal::Disposed { removed: 4, cleanup: None } = tree.dispose(DisposalMode::Tree, go)
        else {
            panic!("the settled tree was not disposed of")
        };
        assert!(f.scratch.names("retention").is_empty());
        assert!(area.residue().is_none());
        assert_eq!(f.read("keep.bin"), b"keep");

        // Empty-only disposal of a directory with contents is refused with
        // nothing removed, never widened to a tree removal; so is a mode that
        // does not match the entry. The entry stays settled and restorable.
        let mut category = captured(capture(&f.root, "project/category", DIR, &area, go));
        for (mode, kind) in [
            (DisposalMode::EmptyDirectory, FsErrorKind::NotEmpty),
            (DisposalMode::File, FsErrorKind::WrongType),
        ] {
            let Disposal::Kept {
                removal: Removal { removed: 0, outcome: Outcome::Failed(error) },
                retained,
            } = category.dispose(mode, go)
            else {
                panic!("{mode:?} disposal of a nonempty directory was not refused")
            };
            assert_eq!(error.kind, kind, "{error}");
            assert!(retained.settled());
            assert_eq!(std::fs::read(retained.location().join("kept.txt")).unwrap(), b"kept");
            category = retained;
        }
        let Restoration::Restored { cleanup: None, .. } =
            category.restore(&f.root, "project/category", go)
        else {
            panic!("a refused category disposal left the entry unrestorable")
        };
        assert_eq!(f.read("project/category/kept.txt"), b"kept");
        assert!(f.scratch.names("retention").is_empty());

        // The mode is checked against the recorded kind, not the slot's
        // current entry: a captured file whose slot now holds an empty
        // directory is refused in both directory modes with that directory
        // intact, and a stop still wins. The entry stays settled.
        f.write("project/asset.bin", b"recorded");
        let mut retained = captured(capture(&f.root, "project/asset.bin", FILE, &area, go));
        std::fs::remove_file(retained.location()).unwrap();
        std::fs::create_dir(retained.location()).unwrap();
        let Disposal::Kept {
            removal: Removal { removed: 0, outcome: Outcome::Stopped },
            retained: kept,
        } = retained.dispose(DisposalMode::Tree, || Flow::Stop)
        else {
            panic!("a stopped incompatible disposal was not stopped")
        };
        retained = kept;
        for mode in [DisposalMode::EmptyDirectory, DisposalMode::Tree] {
            let Disposal::Kept {
                removal: Removal { removed: 0, outcome: Outcome::Failed(error) },
                retained: kept,
            } = retained.dispose(mode, go)
            else {
                panic!("{mode:?} disposal of a recorded file was not refused")
            };
            assert_eq!(error.kind, FsErrorKind::WrongType, "{error}");
            assert!(kept.settled() && kept.location().is_dir());
            retained = kept;
        }
        std::fs::remove_dir(retained.location()).unwrap();
        std::fs::write(retained.location(), b"recorded").unwrap();
        let Disposal::Disposed { removed: 1, cleanup: None } =
            retained.dispose(DisposalMode::File, go)
        else {
            panic!("the refused file was not disposed of in its recorded mode")
        };
        assert!(f.scratch.names("retention").is_empty());

        // An entry missing from its slot is absent, not disposed of.
        f.write("project/asset.bin", b"gone");
        let retained = captured(capture(&f.root, "project/asset.bin", FILE, &area, go));
        std::fs::remove_file(retained.location()).unwrap();
        let Disposal::Absent { error, cleanup: None } = retained.dispose(DisposalMode::File, go)
        else {
            panic!("a missing retained entry was not reported as absent")
        };
        assert_eq!(error.kind, FsErrorKind::Missing, "{error}");
        assert!(f.scratch.names("retention").is_empty());

        // An unsettled entry is refused without any removal in every mode; a
        // stop still wins, and dropping it keeps the slot.
        f.write("project/asset.bin", b"original");
        let mut retained = captured(capture(&f.root, "project/asset.bin", FILE, &area, go));
        retained.settled = false;
        let Disposal::Kept {
            removal: Removal { removed: 0, outcome: Outcome::Stopped },
            mut retained,
        } = retained.dispose(DisposalMode::File, || Flow::Stop)
        else {
            panic!("a stopped unsettled disposal was not stopped")
        };
        for mode in [DisposalMode::File, DisposalMode::EmptyDirectory, DisposalMode::Tree] {
            let Disposal::Kept {
                removal: Removal { removed: 0, outcome: Outcome::Failed(error) },
                retained: kept,
            } = retained.dispose(mode, go)
            else {
                panic!("an unsettled {mode:?} disposal was not refused")
            };
            assert_eq!(error.kind, FsErrorKind::Uncertain, "{error}");
            retained = kept;
        }
        let location = retained.location();
        drop(retained);
        assert_eq!(std::fs::read(&location).unwrap(), b"original");

        // A tree disposal stopped part-way keeps the remainder in its slot,
        // and the entry is no longer restorable or disposable.
        f.write("project/tree/a.txt", b"a");
        f.write("project/tree/sub/b.txt", b"b");
        let tree = captured(capture(&f.root, "project/tree", DIR, &area, go));
        let mut decisions = 0;
        let partial = tree.dispose(DisposalMode::Tree, || {
            decisions += 1;
            if decisions > 1 {
                Flow::Stop
            } else {
                Flow::Continue
            }
        });
        let Disposal::Kept {
            removal: Removal { removed: 1, outcome: Outcome::Stopped },
            retained,
        } = partial
        else {
            panic!("a partially disposed tree was not kept")
        };
        assert!(!retained.settled());
        let Restoration::Refused { error, retained } = retained.restore(&f.root, "project/tree", go)
        else {
            panic!("a partially disposed tree was restored")
        };
        assert_eq!(error.kind, FsErrorKind::Uncertain, "{error}");
        let Disposal::Kept { removal: Removal { removed: 0, .. }, retained } =
            retained.dispose(DisposalMode::Tree, go)
        else {
            panic!("a partially disposed tree was disposed of again")
        };
        let location = retained.location();
        drop(retained);
        assert!(location.is_dir());
        assert!(!f.exists("project/tree"));
        assert!(area.residue().is_none());
    }

    #[test]
    fn captured_entries_survive_drop_and_restore_only_into_free_names() {
        let f = Fixture::new();
        let area = retention_area(&f);
        let content = pattern(1 << 20);
        f.write("project/asset.bin", &content);
        f.write("project/chapter/p1", b"page");

        let file = captured(capture(&f.root, "project/asset.bin", FILE, &area, go));
        let dir = captured(capture(&f.root, "project/chapter", DIR, &area, go));
        assert!(f.scratch.names("root/project").is_empty());
        assert!(file.settled() && dir.settled());
        assert_eq!((file.kind(), dir.kind()), (FILE, DIR));
        assert_eq!(file.source(), "project/asset.bin");
        let kept = f.scratch.path.join("retention").join(dir.relative_path());
        assert_eq!(kept, dir.location());

        // Dropping a retained entry, as on an abandoned or unwinding
        // operation, keeps its slot; the area records no residue and keeps
        // allocating unrelated workspaces.
        drop(dir);
        assert_eq!(std::fs::read(kept.join("p1")).unwrap(), b"page");
        assert!(area.residue().is_none());
        area.create().unwrap().remove().unwrap();
        assert_eq!(f.scratch.names("retention").len(), 2);

        // An occupied destination keeps both entries and hands the retained
        // entry back; a stopped restoration moves nothing.
        f.write("project/asset.bin", b"replacement");
        let Restoration::Refused { error, retained } =
            file.restore(&f.root, "project/asset.bin", go)
        else {
            panic!("an occupied destination was not refused")
        };
        assert_eq!(error.kind, FsErrorKind::Occupied, "{error}");
        let Restoration::Stopped(retained) =
            retained.restore(&f.root, "project/free.bin", || Flow::Stop)
        else {
            panic!("a stopped restoration was not stopped")
        };
        assert_eq!(f.read("project/asset.bin"), b"replacement");
        assert!(std::fs::read(retained.location()).unwrap() == content);
        assert!(!f.exists("project/free.bin"));

        // A restoration into a free name completes, and the emptied slot is
        // removed by ordinary cleanup.
        let relative = retained.relative_path();
        let Restoration::Restored { moved, cleanup } =
            retained.restore(&f.root, "project/asset (restored).bin", go)
        else {
            panic!("restoration into a free name did not complete")
        };
        assert!(cleanup.is_none(), "{cleanup:?}");
        assert_eq!(moved.source, relative);
        assert!(f.read("project/asset (restored).bin") == content);
        assert_eq!(f.scratch.names("retention").len(), 1);
        assert!(area.residue().is_none());

        // Even a root wrongly bound over the retention area cannot make the
        // slot's disposal delete what was restored into the slot itself.
        let retention = f.scratch.path.join("retention");
        let restored = "project/asset (restored).bin";
        let retained = captured(capture(&f.root, restored, FILE, &area, go));
        let overlapping = ContainedRoot::open_ambient(&retention).unwrap();
        let relative = retained.relative_path();
        let (slot, _) = relative.rsplit_once('/').unwrap();
        let into_slot = format!("{slot}/kept.bin");
        let Restoration::Restored {
            cleanup: Some(cleanup),
            ..
        } = retained.restore(&overlapping, &into_slot, go)
        else {
            panic!("restoration into its own slot did not report the kept slot")
        };
        assert_eq!(cleanup.kind, FsErrorKind::Changed, "{cleanup}");
        assert!(std::fs::read(retention.join(&into_slot)).unwrap() == content);
        assert!(area.residue().is_none());
    }

    #[test]
    fn stopped_refused_and_uncertain_captures_never_lose_the_entry() {
        let f = Fixture::new();
        let area = retention_area(&f);
        f.write("project/asset.bin", b"original");

        // A stop, or a definite refusal, moves nothing and removes the unused
        // slot.
        let Capture::Stopped { cleanup: None } =
            capture(&f.root, "project/asset.bin", FILE, &area, || Flow::Stop)
        else {
            panic!("a stopped capture was not stopped cleanly")
        };
        for (path, kind, expected) in [
            ("project/missing", FILE, FsErrorKind::Missing),
            ("project/asset.bin", DIR, FsErrorKind::WrongType),
            ("..", FILE, FsErrorKind::InvalidPath),
        ] {
            let Capture::Refused { error, cleanup: None } = capture(&f.root, path, kind, &area, go)
            else {
                panic!("{path}: not refused cleanly")
            };
            assert_eq!(error.kind, expected, "{path}: {error}");
        }
        assert!(f.scratch.names("retention").is_empty());
        assert_eq!(f.read("project/asset.bin"), b"original");

        // A name taken in the slot after the lookup, here during the
        // decision, makes the capture's rename fail without establishing its
        // outcome: the slot is kept and the entry is reported unsettled.
        let retention = f.scratch.path.join("retention");
        let Capture::Uncertain { error, retained } =
            capture(&f.root, "project/asset.bin", FILE, &area, || {
                let slot = &f.scratch.names("retention")[0];
                std::fs::write(retention.join(slot).join("asset.bin"), b"intruder").unwrap();
                Flow::Continue
            })
        else {
            panic!("the capture was not uncertain")
        };
        assert_eq!(error.kind, FsErrorKind::Uncertain, "{error}");
        assert!(!retained.settled());

        // The unsettled value is no authority to move what the slot now
        // holds: restoration is refused without any movement, and a stop
        // still wins.
        let Restoration::Stopped(retained) =
            retained.restore(&f.root, "project/free.bin", || Flow::Stop)
        else {
            panic!("a stopped unsettled restoration was not stopped")
        };
        let Restoration::Refused { error, retained } =
            retained.restore(&f.root, "project/free.bin", go)
        else {
            panic!("an unsettled restoration was not refused")
        };
        assert_eq!(error.kind, FsErrorKind::Uncertain, "{error}");
        assert!(!retained.settled() && !f.exists("project/free.bin"));
        let location = retained.location();
        drop(retained);
        assert_eq!(std::fs::read(location).unwrap(), b"intruder");
        assert_eq!(f.read("project/asset.bin"), b"original");
        assert!(area.residue().is_none());

        // Likewise an uncertain restoration hands the entry back unsettled,
        // with its slot kept.
        let retained = captured(capture(&f.root, "project/asset.bin", FILE, &area, go));
        let occupant = f.base.join("project/asset.bin");
        let Restoration::Uncertain { error, retained } =
            retained.restore(&f.root, "project/asset.bin", || {
                std::fs::write(&occupant, b"late occupant").unwrap();
                Flow::Continue
            })
        else {
            panic!("the restoration was not uncertain")
        };
        assert_eq!(error.kind, FsErrorKind::Uncertain, "{error}");
        assert!(!retained.settled());
        let location = retained.location();
        drop(retained);
        assert_eq!(std::fs::read(location).unwrap(), b"original");
        assert_eq!(f.read("project/asset.bin"), b"late occupant");

        // A slot that answers without its entry, as after a restoration
        // whose completion went unrecorded, is reported as absent, not as a
        // refusal by the occupied destination; the entry is handed back
        // unsettled and its slot is kept.
        f.write("project/moved.bin", b"moved");
        let retained = captured(capture(&f.root, "project/moved.bin", FILE, &area, go));
        let slot = retained.location().parent().unwrap().to_owned();
        std::fs::rename(retained.location(), f.base.join("project/moved.bin")).unwrap();
        let Restoration::Absent { error, retained } =
            retained.restore(&f.root, "project/moved.bin", go)
        else {
            panic!("a slot without its entry was not reported as absent")
        };
        assert_eq!(error.kind, FsErrorKind::Missing, "{error}");
        assert!(!retained.settled());
        drop(retained);
        assert!(slot.is_dir());
        assert_eq!(f.read("project/moved.bin"), b"moved");

        // A definitely refused capture, here denied by a source directory
        // made read-only during the decision, keeps whatever reached its slot
        // and reports the kept slot; dropping the result removes nothing.
        use std::os::unix::fs::PermissionsExt as _;
        let before = f.scratch.names("retention");
        let project = f.base.join("project");
        let mut slot = None;
        let refused = capture(&f.root, "project/asset.bin", FILE, &area, || {
            let name = f.scratch.names("retention").into_iter().find(|n| !before.contains(n));
            let path = retention.join(name.unwrap());
            std::fs::write(path.join("valuable"), b"valuable").unwrap();
            slot = Some(path);
            std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o500)).unwrap();
            Flow::Continue
        });
        std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o700)).unwrap();
        let Capture::Refused { error, cleanup: Some(cleanup) } = refused else {
            panic!("the capture was not refused with its slot kept (tests must not run as root)")
        };
        assert_eq!(error.kind, FsErrorKind::Denied, "{error}");
        assert_eq!(cleanup.kind, FsErrorKind::Changed, "{cleanup}");
        assert_eq!(std::fs::read(slot.unwrap().join("valuable")).unwrap(), b"valuable");
        assert_eq!(f.read("project/asset.bin"), b"late occupant");
        assert!(area.residue().is_none());
    }

    /// A source on one filesystem and a destination on another, when the
    /// environment names a directory on a second filesystem.
    #[test]
    fn movement_across_filesystems_is_unsupported_without_fallback() {
        let Some(other) = std::env::var_os("CREATORCRATE_TEST_SECOND_FS") else {
            eprintln!("skipped: CREATORCRATE_TEST_SECOND_FS is not set");
            return;
        };
        let f = Fixture::new();
        f.write("file", b"file");
        f.write("dir/inner", b"inner");
        let elsewhere = ContainedRoot::open_ambient(Path::new(&other)).unwrap();
        for (source, kind) in [("file", FILE), ("dir", DIR)] {
            let name = format!("wp33-cross-{}-{source}", std::process::id());
            let error = move_entry(&f.root, source, &elsewhere, &name, kind, go).unwrap_err();
            eprintln!("cross-filesystem {}: {error}", noun(kind));
            assert_eq!(error.kind, FsErrorKind::Unsupported, "{error}");
            let errno = error.io_error().unwrap().raw_os_error();
            assert_eq!(errno, Some(Errno::XDEV.raw_os_error()));
            assert!(!Path::new(&other).join(&name).exists());
        }
        assert_eq!(f.read("file"), b"file");
        assert_eq!(f.read("dir/inner"), b"inner");
    }
}
