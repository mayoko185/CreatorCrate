//! The second look at each recorded file a scan would mark missing, restore
//! or take for another source, and at each file it would record as new though
//! the project's catalogue changed while its files were being observed.
//!
//! An outgoing processing writer may have moved a file away and put it back
//! while the project was being traversed, and nothing recorded tells of it
//! afterwards (`persistence::scan`). Such a writer commits its evidence before
//! it touches a file and deletes it only once the file is settled. So a file
//! that is not protected is settled for as long as no other connection commits
//! anything, and what is seen of it meanwhile is a fact.
//!
//! The files are looked at in windows. A window reads what is protected
//! together with SQLite's count of others' commits, looks at some files, and
//! reads the count again: only if it is unchanged does anything seen in the
//! window count. Otherwise the window is repeated, smaller, so that a busy
//! database does not keep a scan from ever settling anything; a file no window
//! of its own could settle is left as it is recorded.
//!
//! A file the application renames is on disk under its new name before its row
//! is, and may have been traversed under the old one. Once its row has moved,
//! the old name looks like a new file's; that it is gone tells the two apart.

use std::hash::{DefaultHasher, Hasher};

use super::set::{Budget, CHUNK_BYTES, CONFIRMED, Capacity, Full, HELD, Paths, Set};
use super::walk::{Abort, animated, facts, is_excluded, kind_of};
use crate::durable::Names;
use crate::filesystem::workspace::{ContainedRoot, FsErrorKind};
use crate::persistence::{PersistenceError, Store};
use crate::recovery::legacy::ReconciliationRequest;
use rustix::fs::FileType;

/// Of an examined file: the scan found it, with other facts than recorded.
pub(crate) const FOUND: u16 = 1 << 8;

const WINDOW: usize = 256;
/// Windows of one file alone before it is left as it is.
const TRIES: u32 = 4;

/// Why the files could not be looked at again.
#[derive(Debug)]
pub(crate) enum Unverified {
    Abort(Abort),
    Database(PersistenceError),
    /// The paths protected now do not fit their storage.
    Outgrown,
}

impl<T: Into<Abort>> From<T> for Unverified {
    fn from(abort: T) -> Unverified {
        Unverified::Abort(abort.into())
    }
}

/// What was seen of one file in a window.
#[derive(Clone, Copy, Default)]
struct Seen {
    flags: u16,
    file: Option<(i64, i64, Option<bool>)>,
}

pub(crate) struct Verify {
    next: usize,
    window: usize,
    tries: u32,
    seen: Vec<Seen>,
    /// The found files by the hash of their folded paths, made once a file is
    /// there that the traversal did not list.
    alike: Option<Vec<(u64, u32)>>,
    /// Whether the storage of `alike` is reserved.
    reserved: bool,
}

/// What the files are looked at with.
pub(crate) struct Looking<'s> {
    pub(crate) store: &'s Store,
    pub(crate) root: &'s ContainedRoot,
    pub(crate) project: i64,
    pub(crate) root_label: &'s str,
    pub(crate) request: Option<&'s ReconciliationRequest>,
    pub(crate) set: &'s mut Set,
    pub(crate) examined: &'s mut Set,
    pub(crate) held: &'s mut Paths,
    pub(crate) budget: &'s mut Budget,
    pub(crate) capacity: &'s dyn Capacity,
    pub(crate) stop: &'s dyn Fn() -> bool,
}

impl Verify {
    pub(crate) fn new() -> Result<Verify, Full> {
        let mut seen = Vec::new();
        seen.try_reserve_exact(WINDOW).map_err(|_| Full::Memory)?;
        Ok(Verify { next: 0, window: WINDOW, tries: 0, seen, alike: None, reserved: false })
    }

    /// Begins again with other files, in the storage it has.
    pub(crate) fn reset(&mut self) {
        (self.next, self.window, self.tries) = (0, WINDOW, 0);
        self.seen.clear();
        self.alike = None;
    }

    /// Looks at the files of one window; whether all were looked at.
    pub(crate) fn advance(&mut self, looking: &mut Looking<'_>) -> Result<bool, Unverified> {
        if self.next >= looking.examined.len() {
            return Ok(true);
        }
        looking.held.clear();
        let (project, label, request) = (looking.project, looking.root_label, looking.request);
        let held = &mut *looking.held;
        let read = looking.store.read(|store| store.protected_now(project, label, request, held));
        let version = match read.and_then(|read| read).map_err(Unverified::Database)? {
            Ok(version) => version,
            Err(_) => return Err(Unverified::Outgrown),
        };
        looking.held.seal();
        self.seen.clear();
        let end = looking.examined.len().min(self.next + self.window);
        for index in self.next..end {
            if (looking.stop)() {
                return Err(Abort::Stopped.into());
            }
            let seen = self.look(index, looking)?;
            self.seen.push(seen);
        }
        if looking.store.data_version().map_err(Unverified::Database)? == version {
            for (index, seen) in (self.next..end).zip(&self.seen) {
                self::settle(index, seen, looking);
            }
            self.next = end;
            self.window = (self.window * 2).min(WINDOW);
            self.tries = 0;
        } else if self.window > 1 {
            self.window = (self.window / 8).max(1);
        } else {
            self.tries += 1;
            if self.tries == TRIES {
                (self.next, self.tries) = (end, 0);
            }
        }
        Ok(self.next >= looking.examined.len())
    }

    fn look(&mut self, index: usize, looking: &mut Looking<'_>) -> Result<Seen, Unverified> {
        let examined = *looking.examined.get(index);
        let path = looking.examined.path(&examined);
        if looking.held.touches(path, &mut String::new()) {
            return Ok(Seen { flags: HELD, file: None });
        }
        let found = examined.flags & FOUND != 0;
        let settled = Seen { flags: CONFIRMED, file: None };
        if !found && is_excluded(path) {
            return Ok(settled);
        }
        let stat = match looking.root.observe_listed(path) {
            Ok(stat) => stat.filter(|stat| kind_of(stat) == FileType::RegularFile),
            // An ancestor is a link or no directory, or the path is none an
            // enumeration could report, so no file of the project is there.
            Err(error) if matches!(error.kind, FsErrorKind::Link | FsErrorKind::WrongType | FsErrorKind::InvalidPath) => None,
            Err(error) => return Err(error.into()),
        };
        Ok(match (found, stat) {
            (false, None) => settled,
            (false, Some(stat)) => {
                let path = path.to_owned();
                if self.is_alias(&path, &stat, looking)? { settled } else { Seen::default() }
            }
            (true, None) => Seen::default(),
            (true, Some(stat)) => match animated(looking.root, path, looking.stop)? {
                Ok(animated) => {
                    let (size, modified) = facts(&stat);
                    Seen { flags: CONFIRMED, file: Some((size, modified, animated)) }
                }
                Err(error) if matches!(error.kind, FsErrorKind::Missing | FsErrorKind::Link | FsErrorKind::WrongType) => Seen::default(),
                Err(error) => return Err(error.into()),
            },
        })
    }

    /// Whether the file `stat` at `path`, which the traversal did not list, is
    /// one it listed under a name differing in case alone: storage that
    /// ignores case answers for the recorded spelling of a renamed file too.
    fn is_alias(&mut self, path: &str, stat: &rustix::fs::Stat, looking: &mut Looking<'_>) -> Result<bool, Unverified> {
        let mut key = String::new();
        let alike = match self.alike.take() {
            Some(alike) => alike,
            None => alike_files(looking, &mut self.reserved, &mut key)?,
        };
        Names::Folded.key_into(path, &mut key);
        let hash = hashed(&key);
        let from = alike.partition_point(|(other, _)| *other < hash);
        let (mut found, mut other) = (false, String::new());
        for (_, index) in alike[from..].iter().take_while(|(other, _)| *other == hash) {
            let entry = *looking.set.get(*index as usize);
            let listed = looking.set.path(&entry);
            Names::Folded.key_into(listed, &mut other);
            if other == key
                && let Some(listed) = looking.root.observe_listed(listed)?
            {
                // Without file IDs nothing tells the two apart.
                found |= listed.st_ino == 0 || (listed.st_dev, listed.st_ino) == (stat.st_dev, stat.st_ino);
            }
        }
        self.alike = Some(alike);
        Ok(found)
    }
}

fn settle(index: usize, seen: &Seen, looking: &mut Looking<'_>) {
    looking.examined.get_mut(index).flags |= seen.flags;
    let Some((size, modified, animated)) = seen.file else { return };
    let examined = *looking.examined.get(index);
    if let Some(at) = looking.set.find(looking.examined.path(&examined)) {
        let found = looking.set.get_mut(at);
        (found.file_size, found.file_mtime_ms) = (size, modified);
        found.set_animated(animated);
    }
}

fn hashed(key: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(key.as_bytes());
    hasher.finish()
}

fn alike_files(looking: &mut Looking<'_>, reserved: &mut bool, key: &mut String) -> Result<Vec<(u64, u32)>, Unverified> {
    let len = looking.set.len();
    if !*reserved {
        looking.budget.grow(looking.capacity, (len * size_of::<(u64, u32)>()).div_ceil(CHUNK_BYTES).max(1))?;
        *reserved = true;
    }
    let mut alike = Vec::new();
    alike.try_reserve_exact(len).map_err(|_| Full::Memory)?;
    for index in 0..len {
        let entry = *looking.set.get(index);
        if entry.is_file() {
            Names::Folded.key_into(looking.set.path(&entry), key);
            alike.push((hashed(key), index as u32));
        }
    }
    alike.sort_unstable();
    Ok(alike)
}
