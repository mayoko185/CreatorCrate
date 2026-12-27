//! The session's bounded cache of what explicit verifications established
//! about the managed Backup files, owned by [`Managed`].
//!
//! **What an observation is.** One observation says that the complete
//! validation ([`super::check`]) of one file, identified by its name and its
//! [`FileIdentity`], ended with one result at one time. It is reused only for
//! a file whose name, validation contract and complete identity are the same,
//! and it never says that the file has not been corrupted since: silent
//! corruption changes none of these. Nothing that must not act on a corrupted
//! Backup reads it, so a Restore validates its own copy completely, whatever
//! is recorded here (`crate::restore`).
//!
//! **Bounds.** The cache is one allocation of fixed size
//! ([`BACKUP_CACHE_BYTES`]), made only once its bytes are reserved in the
//! engine's ledger and never grown: beyond [`CAPACITY`] observations the least
//! recently used one is forgotten, and its Backup is reported unverified
//! again. It lives for the session only; a new session starts with none.
//!
//! **Verifications.** The cache also bounds explicit verifications
//! ([`MAX_EXPLICIT_VERIFICATIONS`]): each holds a [`Claim`], whose drop ends
//! the claim and removes its unfinished observation on every path, so no
//! Backup stays reported as being verified and no later verification is ever
//! blocked by one that ended.
//!
//! Its lock is held only for work in memory that no number of Backups grows,
//! never across a system call on one. No other lock is taken under it but,
//! once, the ledger's, for the cache's own reservation.

use std::fs;
use std::hash::Hasher as _;
use std::io;
use std::mem::size_of;
use std::os::unix::fs::MetadataExt as _;
use std::ptr::addr_of_mut;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{INITIAL_MIGRATION, MAX_NAME_BYTES, Managed, message};
use crate::jobs::resources::BACKUP_CACHE_BYTES;
use crate::jobs::{Class, Ledger, Need, Reservation, Resource};

/// The most observations held at once.
pub const CAPACITY: usize = 512;
/// Index positions: twice the capacity, so a probe always finds a free one.
const POSITIONS: usize = 2 * CAPACITY;
/// The explicit verifications accepted at once, waiting or running.
pub const MAX_EXPLICIT_VERIFICATIONS: u16 = 1;
/// No entry, in the index and the entry lists.
const NIL: u16 = u16::MAX;

/// Every validation message, by the bit that records it.
const MESSAGES: [&str; 10] = [
    message::MISSING,
    message::SYMLINK,
    message::NOT_FILE,
    message::EMPTY,
    message::UNOPENABLE,
    message::INTEGRITY,
    message::NO_LEDGER,
    message::NO_MARKER,
    message::NEWER,
    message::UNVALIDATED,
];

/// What a validation of this build establishes: its checks and the migrations
/// it accepts. An observation made under another contract is never reused.
const CONTRACT: u64 = {
    const fn mixed(mut hash: u64, text: &str) -> u64 {
        let bytes = text.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            hash = (hash ^ bytes[at] as u64).wrapping_mul(0x0000_0100_0000_01b3);
            at += 1;
        }
        // A separator no UTF-8 text holds.
        (hash ^ 0xff).wrapping_mul(0x0000_0100_0000_01b3)
    }
    let mut hash = mixed(0xcbf2_9ce4_8422_2325, "integrity_check;schema_migrations");
    hash = mixed(hash, INITIAL_MIGRATION);
    let shipped = crate::persistence::initialize::inventory::REQUIRED;
    let mut at = 0;
    while at < shipped.len() {
        hash = mixed(hash, shipped[at]);
        at += 1;
    }
    hash
};

/// `errors` as bits of [`MESSAGES`].
pub(super) fn bits_of(errors: &[&'static str]) -> u16 {
    errors.iter().fold(0, |bits, error| {
        let at = MESSAGES.iter().position(|message| message == error);
        debug_assert!(at.is_some(), "every validation message is recorded: {error}");
        bits | 1 << at.unwrap_or(MESSAGES.len() - 1)
    })
}

/// The messages `bits` records, in the order a validation reports them.
pub(super) fn errors_of(bits: u16) -> Vec<&'static str> {
    MESSAGES.iter().enumerate().filter(|(at, _)| bits & 1 << at != 0).map(|(_, message)| *message).collect()
}

/// What tells one state of one file from any other: a rewrite, a replacement
/// or a rename changes at least one of these.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    dev: u64,
    ino: u64,
    size_bytes: u64,
    mtime_sec: i64,
    ctime_sec: i64,
    mtime_nsec: u32,
    ctime_nsec: u32,
}

impl FileIdentity {
    /// The identity of the regular file `metadata` describes, or `None` where
    /// the storage establishes none an observation could rest on.
    pub fn of(metadata: &fs::Metadata) -> Option<FileIdentity> {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return None;
        }
        FileIdentity::adequate(
            (metadata.dev(), metadata.ino()),
            metadata.len(),
            (metadata.mtime(), metadata.mtime_nsec()),
            (metadata.ctime(), metadata.ctime_nsec()),
        )
    }

    pub(super) fn adequate((dev, ino): (u64, u64), size_bytes: u64, mtime: (i64, i64), ctime: (i64, i64)) -> Option<FileIdentity> {
        let nanoseconds = |value: i64| u32::try_from(value).ok().filter(|value| *value < 1_000_000_000);
        if dev == 0 && ino == 0 {
            return None;
        }
        Some(FileIdentity {
            dev,
            ino,
            size_bytes,
            mtime_sec: mtime.0,
            ctime_sec: ctime.0,
            mtime_nsec: nanoseconds(mtime.1)?,
            ctime_nsec: nanoseconds(ctime.1)?,
        })
    }
}

/// An entry's state. A free entry is `EMPTY`. An unavailable result
/// establishes nothing about a file, so none is ever recorded; the state is
/// still read as what it says.
mod state {
    pub const EMPTY: u8 = 0;
    pub const VERIFYING: u8 = 1;
    pub const VERIFIED: u8 = 2;
    pub const FAILED: u8 = 3;
    pub const UNAVAILABLE: u8 = 4;
}

#[repr(C)]
struct ObservationEntry {
    identity: FileIdentity,
    completed_at_ms: i64,
    contract_hash: u64,
    /// The verification that wrote it.
    run_id: u64,
    /// A failed validation's messages ([`MESSAGES`]).
    error_bits: u16,
    lru_prev: u16,
    /// The next older entry, or the next free one.
    lru_next: u16,
    state: u8,
    unavailable_reason: u8,
    name_len: u8,
    name: [u8; MAX_NAME_BYTES],
}

impl ObservationEntry {
    fn name(&self) -> &[u8] {
        &self.name[..usize::from(self.name_len)]
    }
}

/// The observations: an open-addressed index over fixed entries, which are
/// linked from the most to the least recently used, or as free.
#[repr(C)]
pub(super) struct ObservationTable {
    entries: [ObservationEntry; CAPACITY],
    index: [u16; POSITIONS],
    next_run_id: u64,
    hash_seed: [u64; 2],
    len: u16,
    lru_head: u16,
    lru_tail: u16,
    free_head: u16,
    active_verifications: u16,
    _pad: [u8; 6],
    /// What holds the table's own bytes, for its whole life.
    _reservation: Reservation,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<FileIdentity>() == 48);
    assert!(size_of::<ObservationEntry>() == 336);
    assert!(size_of::<ObservationTable>() == 174_328);
    assert!(size_of::<Mutex<Option<Box<ObservationTable>>>>() == 16);
    assert!(
        size_of::<ObservationTable>() as u64
            + crate::specification::ALLOCATION_OVERHEAD
            + size_of::<Mutex<Option<Box<ObservationTable>>>>() as u64
            == BACKUP_CACHE_BYTES
    );
};

impl ObservationTable {
    /// An empty table holding `reservation`, built in its own allocation:
    /// it is too large for a thread's stack.
    fn allocate(reservation: Reservation, hash_seed: [u64; 2]) -> Box<ObservationTable> {
        let mut table = Box::<ObservationTable>::new_zeroed();
        // SAFETY: every field is valid as zeroes but the reservation, which
        // is written here before the table is taken as initialized.
        let mut table = unsafe {
            addr_of_mut!((*table.as_mut_ptr())._reservation).write(reservation);
            table.assume_init()
        };
        table.next_run_id = 1;
        table.hash_seed = hash_seed;
        table.clear();
        table
    }

    /// Forgets every observation. A running verification keeps its claim and
    /// finds its observation gone.
    fn clear(&mut self) {
        for (at, entry) in (0u16..).zip(self.entries.iter_mut()) {
            entry.state = state::EMPTY;
            entry.lru_prev = NIL;
            entry.lru_next = if usize::from(at) + 1 < CAPACITY { at + 1 } else { NIL };
        }
        self.index.fill(NIL);
        (self.len, self.free_head) = (0, 0);
        (self.lru_head, self.lru_tail) = (NIL, NIL);
    }

    /// Where `name` belongs in the index. Keyed, so no chosen names collide.
    fn home(&self, name: &[u8]) -> usize {
        #[expect(deprecated, reason = "the standard library's only hasher that takes its keys")]
        let mut hasher = std::hash::SipHasher::new_with_keys(self.hash_seed[0], self.hash_seed[1]);
        hasher.write(name);
        hasher.finish() as usize % POSITIONS
    }

    /// The index position and entry of `name`, or the free position it would
    /// take.
    fn position(&self, name: &[u8]) -> (usize, Option<u16>) {
        let mut position = self.home(name);
        loop {
            match self.index[position] {
                NIL => return (position, None),
                at if self.entries[usize::from(at)].name() == name => return (position, Some(at)),
                _ => position = (position + 1) % POSITIONS,
            }
        }
    }

    fn find(&self, name: &str) -> Option<u16> {
        self.position(name.as_bytes()).1
    }

    fn unlink(&mut self, at: u16) {
        let (prev, next) = (self.entries[usize::from(at)].lru_prev, self.entries[usize::from(at)].lru_next);
        match prev {
            NIL => self.lru_head = next,
            prev => self.entries[usize::from(prev)].lru_next = next,
        }
        match next {
            NIL => self.lru_tail = prev,
            next => self.entries[usize::from(next)].lru_prev = prev,
        }
    }

    fn link_first(&mut self, at: u16) {
        let head = self.lru_head;
        let entry = &mut self.entries[usize::from(at)];
        (entry.lru_prev, entry.lru_next) = (NIL, head);
        match head {
            NIL => self.lru_tail = at,
            head => self.entries[usize::from(head)].lru_prev = at,
        }
        self.lru_head = at;
    }

    fn touch(&mut self, at: u16) {
        self.unlink(at);
        self.link_first(at);
    }

    /// Forgets the observation of `name`, if there is one.
    fn remove(&mut self, name: &[u8]) {
        let (mut hole, Some(at)) = self.position(name) else {
            return;
        };
        // Whatever a probe reaches across the freed position moves back into
        // it, so no probe ever stops short and no marker is left behind.
        let mut next = hole;
        loop {
            next = (next + 1) % POSITIONS;
            let other = self.index[next];
            if other == NIL {
                break;
            }
            let home = self.home(self.entries[usize::from(other)].name());
            let from = |start: usize| (next + POSITIONS - start) % POSITIONS;
            if from(home) >= from(hole) {
                self.index[hole] = other;
                hole = next;
            }
        }
        self.index[hole] = NIL;
        self.unlink(at);
        let entry = &mut self.entries[usize::from(at)];
        entry.state = state::EMPTY;
        entry.lru_next = self.free_head;
        self.free_head = at;
        self.len -= 1;
    }

    /// An entry for `name`, whose fields its caller writes: its own, a free
    /// one, or that of the least recently used observation. One whose
    /// verification still runs is never given away; `None` if every one is.
    fn entry_for(&mut self, name: &str) -> Option<u16> {
        if name.len() > MAX_NAME_BYTES {
            return None;
        }
        if let Some(at) = self.find(name) {
            self.touch(at);
            return Some(at);
        }
        if self.free_head == NIL {
            let mut oldest = self.lru_tail;
            while oldest != NIL && self.entries[usize::from(oldest)].state == state::VERIFYING {
                oldest = self.entries[usize::from(oldest)].lru_prev;
            }
            let evicted = self.entries.get(usize::from(oldest))?;
            let (len, bytes) = (usize::from(evicted.name_len), evicted.name);
            self.remove(&bytes[..len]);
        }
        let at = self.free_head;
        let (position, _) = self.position(name.as_bytes());
        let entry = &mut self.entries[usize::from(at)];
        self.free_head = entry.lru_next;
        entry.name_len = name.len() as u8;
        entry.name[..name.len()].copy_from_slice(name.as_bytes());
        self.index[position] = at;
        self.link_first(at);
        self.len += 1;
        Some(at)
    }

    /// The entry of the verification `run_id` of `name`, while it is still
    /// the one recorded.
    fn running(&self, name: &str, run_id: u64) -> Option<u16> {
        self.find(name).filter(|at| {
            let entry = &self.entries[usize::from(*at)];
            entry.state == state::VERIFYING && entry.run_id == run_id
        })
    }
}

/// What is known now about one listed Backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing: not verified in this session, or changed or forgotten since.
    Unverified,
    Verifying,
    /// A complete validation found it valid.
    Verified,
    /// A complete validation found it invalid.
    Failed,
    /// Its storage does not identify it well enough to say anything.
    Unavailable,
}

impl Status {
    pub const ALL: [Status; 5] = [Status::Verified, Status::Failed, Status::Unverified, Status::Unavailable, Status::Verifying];

    pub fn name(self) -> &'static str {
        match self {
            Status::Unverified => "unverified",
            Status::Verifying => "verifying",
            Status::Verified => "verified",
            Status::Failed => "failed",
            Status::Unavailable => "unavailable",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observed {
    pub status: Status,
    /// When the validation ended, for a verified or failed Backup.
    pub completed_at_ms: Option<i64>,
    pub error_bits: u16,
}

impl Observed {
    fn only(status: Status) -> Observed {
        Observed { status, completed_at_ms: None, error_bits: 0 }
    }
}

impl Managed {
    /// Gives this authority its cache, once: its bytes are reserved in
    /// `ledger` before anything is allocated. Without one, every Backup is
    /// reported unverified and no explicit verification runs.
    pub fn attach_observations(&self, ledger: &Arc<Ledger>) -> io::Result<()> {
        let mut attached = self.observing();
        if attached.is_some() {
            return Ok(());
        }
        let reservation = ledger
            .reserve(Class::Ordinary, &[(Resource::Reads, Need::new(0, BACKUP_CACHE_BYTES))])
            .map_err(|exhausted| io::Error::other(format!("the Backup observations' fixed capacity is not available: {exhausted}")))?;
        let mut seed = [0u8; 16];
        rustix::rand::getrandom(&mut seed, rustix::rand::GetRandomFlags::empty()).map_err(io::Error::from)?;
        let seed = u128::from_ne_bytes(seed);
        *attached = Some(ObservationTable::allocate(reservation, [seed as u64, (seed >> 64) as u64]));
        Ok(())
    }

    // Every change of the table is complete before anything can panic, so a
    // poisoned lock still guards a consistent one.
    fn observing(&self) -> MutexGuard<'_, Option<Box<ObservationTable>>> {
        self.observations.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The identity of the file `name` that `metadata` describes.
    pub(super) fn identity_of(&self, name: &str, metadata: &fs::Metadata) -> Option<FileIdentity> {
        #[cfg(test)]
        if self.hold.unidentified.lock().unwrap_or_else(PoisonError::into_inner).as_deref() == Some(name) {
            return None;
        }
        #[cfg(not(test))]
        let _ = name;
        FileIdentity::of(metadata)
    }

    /// What is known about the file `name` as it is now, `identity`, in
    /// constant time and without opening it. An observation of an earlier
    /// file of that name is forgotten. `selected` marks a Backup looked at by
    /// itself as recently used; a listing passes every Backup, so it says
    /// nothing about which one is used.
    pub(super) fn observed(&self, name: &str, identity: Option<FileIdentity>, selected: bool) -> Observed {
        let Some(identity) = identity else {
            self.forget(name);
            return Observed::only(Status::Unavailable);
        };
        let mut attached = self.observing();
        let Some(table) = attached.as_deref_mut() else {
            return Observed::only(Status::Unverified);
        };
        let Some(at) = table.find(name) else {
            return Observed::only(Status::Unverified);
        };
        let entry = &table.entries[usize::from(at)];
        if entry.identity != identity || entry.contract_hash != CONTRACT {
            table.remove(name.as_bytes());
            return Observed::only(Status::Unverified);
        }
        let established = |status| Observed { status, completed_at_ms: Some(entry.completed_at_ms), error_bits: entry.error_bits };
        let observed = match (entry.state, entry.unavailable_reason) {
            (state::VERIFYING, 0) => Observed::only(Status::Verifying),
            (state::VERIFIED, 0) => established(Status::Verified),
            (state::FAILED, 0) => established(Status::Failed),
            (state::UNAVAILABLE, _) | (_, 1..) => Observed::only(Status::Unavailable),
            _ => Observed::only(Status::Unverified),
        };
        if selected {
            table.touch(at);
        }
        observed
    }

    /// Forgets what is known about `name`: its file was removed, replaced or
    /// published.
    pub(super) fn forget(&self, name: &str) {
        if let Some(table) = self.observing().as_deref_mut() {
            table.remove(name.as_bytes());
        }
    }

    /// Forgets everything: the application database, which decides which
    /// managed file is the live one, was replaced.
    pub(crate) fn forget_observations(&self) {
        if let Some(table) = self.observing().as_deref_mut() {
            table.clear();
        }
    }

    /// Accepts one explicit verification of `filename`, or says why not.
    pub(super) fn claim_verification(self: &Arc<Managed>, filename: String) -> Result<Claim, NotClaimed> {
        let mut attached = self.observing();
        let Some(table) = attached.as_deref_mut() else {
            return Err(NotClaimed::Unattached);
        };
        if table.active_verifications >= MAX_EXPLICIT_VERIFICATIONS {
            let same = table.find(&filename).is_some_and(|at| table.entries[usize::from(at)].state == state::VERIFYING);
            return Err(if same { NotClaimed::Same } else { NotClaimed::Another });
        }
        let run_id = table.next_run_id;
        table.next_run_id += 1;
        table.active_verifications += 1;
        drop(attached);
        Ok(Claim { managed: Arc::clone(self), run_id, filename })
    }

    /// The observations held and the explicit verifications claimed.
    #[cfg(test)]
    pub(super) fn observations_held(&self) -> (usize, usize) {
        self.observing().as_deref().map_or((0, 0), |table| (usize::from(table.len), usize::from(table.active_verifications)))
    }

    /// Records `name`, as it is now, as verified without validating it.
    #[cfg(test)]
    pub(crate) fn record_verified(self: &Arc<Managed>, name: &str) {
        let identity = FileIdentity::of(&fs::symlink_metadata(self.directory().join(name)).unwrap()).unwrap();
        let claim = self.claim_verification(name.to_owned()).unwrap();
        assert!(claim.begin(identity) && claim.complete(identity, 1, 0));
    }

    /// The explicit verifications ever accepted.
    #[cfg(test)]
    pub(crate) fn observed_verifications(&self) -> u64 {
        self.observing().as_deref().map_or(0, |table| table.next_run_id - 1)
    }
}

/// Why an explicit verification was not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NotClaimed {
    /// This Backup is being verified.
    Same,
    /// As many verifications as may run at once are accepted.
    Another,
    /// The session has no cache.
    Unattached,
}

/// One accepted explicit verification. Dropping it, however its job ended,
/// gives its place back and removes its unfinished observation.
#[derive(Debug)]
pub(super) struct Claim {
    managed: Arc<Managed>,
    run_id: u64,
    filename: String,
}

impl Claim {
    pub(super) fn managed(&self) -> &Managed {
        &self.managed
    }

    pub(super) fn filename(&self) -> &str {
        &self.filename
    }

    /// Records that this verification validates the file `identity` from now
    /// on, in place of whatever was known about it.
    pub(super) fn begin(&self, identity: FileIdentity) -> bool {
        let mut attached = self.managed.observing();
        let Some(table) = attached.as_deref_mut() else {
            return false;
        };
        let Some(at) = table.entry_for(&self.filename) else {
            return false;
        };
        let entry = &mut table.entries[usize::from(at)];
        entry.identity = identity;
        entry.contract_hash = CONTRACT;
        entry.run_id = self.run_id;
        entry.state = state::VERIFYING;
        (entry.completed_at_ms, entry.error_bits, entry.unavailable_reason) = (0, 0, 0);
        true
    }

    /// Records what the validation of `identity` established, unless its
    /// observation was forgotten or taken over since it began; then nothing
    /// is recorded.
    pub(super) fn complete(&self, identity: FileIdentity, completed_at_ms: i64, error_bits: u16) -> bool {
        let mut attached = self.managed.observing();
        let Some(table) = attached.as_deref_mut() else {
            return false;
        };
        let Some(at) = table.running(&self.filename, self.run_id) else {
            return false;
        };
        let entry = &mut table.entries[usize::from(at)];
        if entry.identity != identity {
            return false;
        }
        entry.completed_at_ms = completed_at_ms;
        entry.error_bits = error_bits;
        entry.state = if error_bits == 0 { state::VERIFIED } else { state::FAILED };
        table.touch(at);
        true
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(table) = self.managed.observing().as_deref_mut() {
            if table.running(&self.filename, self.run_id).is_some() {
                table.remove(self.filename.as_bytes());
            }
            table.active_verifications = table.active_verifications.saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(ino: u64) -> FileIdentity {
        FileIdentity::adequate((1, ino), 4096, (1_700_000_000, 5), (1_700_000_000, 6)).unwrap()
    }

    /// An authority over nothing on disk with its cache attached.
    fn attached() -> (Arc<Managed>, Arc<Ledger>) {
        let ledger = Arc::new(Ledger::new(crate::jobs::capacities(&crate::jobs::Limits::production()), || {}));
        let managed = Arc::new(Managed::new(std::path::Path::new("/nowhere"), std::path::Path::new("/nowhere/app.db"), 0));
        managed.attach_observations(&ledger).unwrap();
        (managed, ledger)
    }

    fn record(managed: &Arc<Managed>, name: &str, identity: FileIdentity, errors: u16) {
        let claim = managed.claim_verification(name.to_owned()).unwrap();
        assert!(claim.begin(identity));
        assert!(claim.complete(identity, 7, errors));
    }

    fn status(managed: &Managed, name: &str, identity: FileIdentity) -> Status {
        managed.observed(name, Some(identity), false).status
    }

    /// Checks that the index, both lists and the count describe the same
    /// entries.
    fn consistent(managed: &Managed) {
        let attached = managed.observing();
        let table = attached.as_deref().unwrap();
        let mut linked = Vec::new();
        let (mut at, mut previous) = (table.lru_head, NIL);
        while at != NIL {
            let entry = &table.entries[usize::from(at)];
            assert_eq!(entry.lru_prev, previous);
            assert_ne!(entry.state, state::EMPTY);
            assert_eq!(table.position(entry.name()).1, Some(at), "every entry is reachable");
            linked.push(at);
            (previous, at) = (at, entry.lru_next);
        }
        assert_eq!(table.lru_tail, previous);
        let mut free = table.free_head;
        while free != NIL {
            assert_eq!(table.entries[usize::from(free)].state, state::EMPTY);
            linked.push(free);
            free = table.entries[usize::from(free)].lru_next;
        }
        let indexed = table.index.iter().filter(|at| **at != NIL).count();
        assert_eq!(indexed, usize::from(table.len));
        linked.sort_unstable();
        linked.dedup();
        assert_eq!(linked.len(), CAPACITY, "every entry is in exactly one list");
    }

    #[test]
    fn the_cache_has_its_approved_layout_and_is_reserved_before_it_exists() {
        let sizes = (
            size_of::<FileIdentity>(),
            size_of::<ObservationEntry>(),
            size_of::<ObservationTable>(),
            size_of::<Mutex<Option<Box<ObservationTable>>>>(),
            BACKUP_CACHE_BYTES,
        );
        eprintln!("MR-D06 observation cache: identity {} entry {} table {} holder {} reserved {}", sizes.0, sizes.1, sizes.2, sizes.3, sizes.4);
        assert_eq!(sizes, (48, 336, 174_328, 16, 174_376));
        let (managed, ledger) = attached();
        assert_eq!(ledger.in_use(Resource::Reads), Need::new(0, BACKUP_CACHE_BYTES));
        // Attached once: a second attachment changes and reserves nothing.
        managed.attach_observations(&ledger).unwrap();
        assert_eq!(ledger.in_use(Resource::Reads), Need::new(0, BACKUP_CACHE_BYTES));
        drop(managed);
        assert_eq!(ledger.in_use(Resource::Reads), Need::default());
        // Without its bytes nothing is allocated, and nothing is claimed.
        let none = Arc::new(Ledger::new(crate::jobs::resources::Capacities::new([]), || {}));
        let managed = Arc::new(Managed::new(std::path::Path::new("/nowhere"), std::path::Path::new("/nowhere/app.db"), 0));
        assert!(managed.attach_observations(&none).is_err());
        assert!(managed.observing().is_none());
        assert_eq!(managed.claim_verification("a".to_owned()).unwrap_err(), NotClaimed::Unattached);
        assert_eq!(status(&managed, "a", identity(1)), Status::Unverified);
    }

    #[test]
    fn only_an_adequate_identity_identifies_a_file() {
        let adequate = |object, mtime, ctime| FileIdentity::adequate(object, 1, mtime, ctime).is_some();
        assert!(adequate((0, 1), (0, 0), (0, 0)) && adequate((1, 0), (-5, 999_999_999), (0, 0)));
        assert!(!adequate((0, 0), (0, 0), (0, 0)));
        for invalid in [-1, 1_000_000_000, i64::MAX] {
            assert!(!adequate((1, 1), (0, invalid), (0, 0)), "{invalid}");
            assert!(!adequate((1, 1), (0, 0), (0, invalid)), "{invalid}");
        }
        assert_eq!(FileIdentity::of(&fs::symlink_metadata("/").unwrap()), None, "a directory has none");
    }

    #[test]
    fn every_validation_message_survives_its_bits() {
        for (at, message) in MESSAGES.iter().enumerate() {
            assert_eq!(bits_of(&[*message]), 1 << at);
        }
        let several = [message::INTEGRITY, message::NO_MARKER, message::NEWER, message::UNVALIDATED];
        assert_eq!(errors_of(bits_of(&several)), several);
        assert_eq!(errors_of(bits_of(&MESSAGES)), MESSAGES);
        assert!(errors_of(0).is_empty());
    }

    /// An observation is reused only for the same name, contract and every
    /// field of the identity; anything else forgets it at once.
    #[test]
    fn an_observation_is_reused_only_for_the_same_file() {
        let (managed, _ledger) = attached();
        let file = identity(1);
        let others = [
            FileIdentity { dev: 2, ..file },
            FileIdentity { ino: 2, ..file },
            FileIdentity { size_bytes: 1, ..file },
            FileIdentity { mtime_sec: 1, ..file },
            FileIdentity { mtime_nsec: 1, ..file },
            FileIdentity { ctime_sec: 1, ..file },
            FileIdentity { ctime_nsec: 1, ..file },
        ];
        for other in others {
            record(&managed, "a", file, 0);
            assert_eq!(managed.observed("a", Some(file), true), Observed { status: Status::Verified, completed_at_ms: Some(7), error_bits: 0 });
            assert_eq!(status(&managed, "a", other), Status::Unverified, "{other:?}");
            assert_eq!(status(&managed, "a", file), Status::Unverified, "a stale observation is forgotten on sight");
        }
        record(&managed, "a", file, 0);
        managed.observing().as_deref_mut().unwrap().entries.iter_mut().for_each(|entry| entry.contract_hash ^= 1);
        assert_eq!(status(&managed, "a", file), Status::Unverified);
        record(&managed, "a", file, bits_of(&[message::INTEGRITY]));
        assert_eq!(status(&managed, "a", file), Status::Failed);
        assert_eq!(status(&managed, "b", file), Status::Unverified);
        assert_eq!(managed.observed("a", None, false).status, Status::Unavailable);
        assert_eq!(managed.observations_held(), (0, 0), "an unidentified file keeps no observation");
        consistent(&managed);
    }

    #[test]
    fn the_least_recently_used_observation_is_forgotten_but_never_a_running_one() {
        let (managed, _ledger) = attached();
        let name = |at: usize| format!("backup-{at}");
        // The oldest entry of all belongs to a running verification.
        let running = managed.claim_verification("running".to_owned()).unwrap();
        assert!(running.begin(identity(9_999)));
        let fill = |at: usize| {
            let mut attached = managed.observing();
            let table = attached.as_deref_mut().unwrap();
            let entry = table.entry_for(&name(at)).unwrap();
            let entry = &mut table.entries[usize::from(entry)];
            (entry.identity, entry.contract_hash, entry.state) = (identity(at as u64 + 1), CONTRACT, state::VERIFIED);
        };
        for at in 0..CAPACITY - 1 {
            fill(at);
        }
        assert_eq!(managed.observations_held(), (CAPACITY, 1));
        consistent(&managed);
        // Looking at the oldest by itself keeps it; a listing does not.
        assert_eq!(managed.observed(&name(0), Some(identity(1)), true).status, Status::Verified);
        assert_eq!(managed.observed(&name(1), Some(identity(2)), false).status, Status::Verified);
        fill(CAPACITY);
        assert_eq!(managed.observations_held(), (CAPACITY, 1));
        assert_eq!(status(&managed, "running", identity(9_999)), Status::Verifying);
        assert_eq!(status(&managed, &name(0), identity(1)), Status::Verified);
        assert_eq!(status(&managed, &name(1), identity(2)), Status::Unverified);
        assert_eq!(status(&managed, &name(CAPACITY), identity(CAPACITY as u64 + 1)), Status::Verified);
        consistent(&managed);
        // Removals in an order unrelated to their insertion leave every
        // remaining entry reachable.
        for at in (0..CAPACITY).step_by(3).chain((0..CAPACITY).step_by(2)) {
            managed.forget(&name(at));
            consistent(&managed);
        }
        drop(running);
        managed.forget_observations();
        assert_eq!(managed.observations_held(), (0, 0));
        consistent(&managed);
    }

    /// However a verification ends, its place and its unfinished observation
    /// go with it; it never records over, or removes, another's.
    #[test]
    fn a_claim_ends_with_its_verification() {
        let (managed, _ledger) = attached();
        let file = identity(1);
        let claim = managed.claim_verification("a".to_owned()).unwrap();
        assert_eq!(managed.claim_verification("a".to_owned()).unwrap_err(), NotClaimed::Another, "accepted, not yet running");
        assert!(claim.begin(file));
        assert_eq!(managed.claim_verification("a".to_owned()).unwrap_err(), NotClaimed::Same);
        assert_eq!(managed.claim_verification("b".to_owned()).unwrap_err(), NotClaimed::Another);
        drop(claim);
        assert_eq!((status(&managed, "a", file), managed.observations_held()), (Status::Unverified, (0, 0)));

        // Forgotten while it ran: nothing is recorded.
        let claim = managed.claim_verification("a".to_owned()).unwrap();
        assert!(claim.begin(file));
        managed.forget("a");
        assert!(!claim.complete(file, 7, 0));
        assert_eq!(managed.observations_held(), (0, 1));
        // Everything forgotten: the claim still counts until it ends.
        assert!(claim.begin(file));
        managed.forget_observations();
        assert!(!claim.complete(file, 7, 0));
        assert_eq!(managed.claim_verification("b".to_owned()).unwrap_err(), NotClaimed::Another);
        drop(claim);

        // A newer observation of the name is neither overwritten nor removed.
        let older = managed.claim_verification("a".to_owned()).unwrap();
        assert!(older.begin(file));
        let newer = Claim { managed: Arc::clone(&managed), run_id: 99, filename: "a".to_owned() };
        assert!(newer.begin(file) && newer.complete(file, 8, 0));
        assert!(!older.complete(file, 7, 1));
        drop((older, newer));
        assert_eq!(managed.observed("a", Some(file), false).completed_at_ms, Some(8));
        // Another identity than the one it began with is not recorded.
        let claim = managed.claim_verification("a".to_owned()).unwrap();
        assert!(claim.begin(file));
        assert!(!claim.complete(identity(2), 9, 0));
        drop(claim);
        assert_eq!(managed.observations_held(), (0, 0));
        consistent(&managed);
        // A panicking verification leaves nothing behind either.
        let claim = managed.claim_verification("a".to_owned()).unwrap();
        assert!(claim.begin(file));
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _claim = claim;
            panic!("the verification failed");
        }));
        assert!(panicked.is_err());
        assert_eq!(managed.observations_held(), (0, 0));
    }
}
