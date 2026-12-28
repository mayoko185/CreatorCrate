//! What one scan holds in memory, in storage reserved before it is
//! allocated.
//!
//! A scan's working memory grows by whole chunks of the ordinary structure
//! capacity (`Resource::Structures`), each reserved first and each its own
//! allocation. Nothing is ever moved into a larger one, so a scan never holds
//! more than it reserved, not even while it grows. What does not fit ends the
//! scan ([`Full`]); its reservation is given back whole when the scan is
//! dropped, however it ended.

use crate::durable::Names;
use crate::jobs::Execution;
use crate::jobs::resources::{Class, Exhausted, Need, Reservation, Resource};

/// What a scan's working memory grows by.
pub(crate) const CHUNK_BYTES: usize = 1 << 20;
/// The most chunks one scan holds.
pub(crate) const MAX_CHUNKS: usize = 32;

/// The scan's own bound or the session's structure capacity was reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Full {
    /// The scan holds the most a scan may.
    Scan,
    /// The session has no more to give now.
    Session,
    /// The chunk was reserved and could not be allocated.
    Memory,
}

/// Where a scan's chunks are reserved.
pub(crate) trait Capacity {
    fn chunks(&self, chunks: usize) -> Result<Reservation, Exhausted>;
}

fn needs(chunks: usize) -> [(Resource, Need); 1] {
    [(Resource::Structures, Need::new(0, (chunks * CHUNK_BYTES) as u64))]
}

impl Capacity for Execution<'_> {
    fn chunks(&self, chunks: usize) -> Result<Reservation, Exhausted> {
        self.reserve(Class::Ordinary, &needs(chunks))
    }
}

#[cfg(test)]
impl Capacity for std::sync::Arc<crate::jobs::resources::Ledger> {
    fn chunks(&self, chunks: usize) -> Result<Reservation, Exhausted> {
        self.reserve(Class::Ordinary, &needs(chunks))
    }
}

/// The chunks a scan reserved.
#[derive(Default)]
pub(crate) struct Budget {
    held: Option<Reservation>,
    chunks: usize,
}

impl Budget {
    #[cfg(test)]
    pub(crate) fn chunks(&self) -> usize {
        self.chunks
    }

    /// Reserves `chunks` more.
    pub(crate) fn grow(&mut self, capacity: &dyn Capacity, chunks: usize) -> Result<(), Full> {
        if self.chunks + chunks > MAX_CHUNKS {
            return Err(Full::Scan);
        }
        let more = capacity.chunks(chunks).map_err(|_| Full::Session)?;
        match self.held.as_mut() {
            Some(held) => held.merge(more).map_err(|_| Full::Session)?,
            None => self.held = Some(more),
        }
        self.chunks += chunks;
        Ok(())
    }
}

/// An entry of the project by the place of its path in the set's text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub(crate) struct Found {
    path_offset: u32,
    path_len: u16,
    pub(crate) flags: u16,
    pub(crate) file_size: i64,
    pub(crate) file_mtime_ms: i64,
}

const _: () = assert!(size_of::<Found>() == 24);

/// What the enumeration reported, not looked at yet.
pub(crate) const LISTED: u16 = 1;
pub(crate) const DIRECTORY: u16 = 1 << 1;
/// Gone once it was looked at, so nothing is established about it.
pub(crate) const VANISHED: u16 = 1 << 2;
/// Not an entry the index holds.
pub(crate) const IGNORED: u16 = 1 << 3;
/// Whether it is animated is known, and whether it is.
pub(crate) const ANIMATION: u16 = 1 << 4;
pub(crate) const ANIMATED: u16 = 1 << 5;
/// Of a recorded file a scan would change ([`super::verify`]): observed again
/// while nothing else changed the database.
pub(crate) const CONFIRMED: u16 = 1 << 6;
/// Protected when it was to be observed again.
pub(crate) const HELD: u16 = 1 << 7;
/// Of a file to be observed again: no row recorded it when the scan compared
/// what it found with the catalogue.
pub(crate) const UNRECORDED: u16 = 1 << 9;

impl Found {
    /// Whether it is a file as the index holds one.
    pub(crate) fn is_file(&self) -> bool {
        self.flags & (LISTED | DIRECTORY | VANISHED | IGNORED) == 0
    }

    pub(crate) fn animated(&self) -> Option<bool> {
        (self.flags & ANIMATION != 0).then_some(self.flags & ANIMATED != 0)
    }

    pub(crate) fn set_animated(&mut self, animated: Option<bool>) {
        self.flags &= !(ANIMATION | ANIMATED);
        self.flags |= match animated {
            None => 0,
            Some(false) => ANIMATION,
            Some(true) => ANIMATION | ANIMATED,
        };
    }
}

const FOUND_PER_CHUNK: usize = CHUNK_BYTES / size_of::<Found>();

/// A length of a [`Set`], to return to; by default that of an empty one.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Mark {
    found: usize,
    text: usize,
}

impl Mark {
    /// How many entries there were.
    pub(crate) fn entries(self) -> usize {
        self.found
    }
}

/// Entries and the text of their paths, each in chunks of its own. A path
/// lies whole in one chunk, so its bytes are contiguous.
pub(crate) struct Set {
    found: Vec<Vec<Found>>,
    text: Vec<Vec<u8>>,
    len: usize,
}

impl Set {
    pub(crate) fn new() -> Result<Set, Full> {
        let mut set = Set { found: Vec::new(), text: Vec::new(), len: 0 };
        set.found.try_reserve_exact(MAX_CHUNKS).map_err(|_| Full::Memory)?;
        set.text.try_reserve_exact(MAX_CHUNKS).map_err(|_| Full::Memory)?;
        Ok(set)
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn get(&self, index: usize) -> &Found {
        &self.found[index / FOUND_PER_CHUNK][index % FOUND_PER_CHUNK]
    }

    pub(crate) fn get_mut(&mut self, index: usize) -> &mut Found {
        &mut self.found[index / FOUND_PER_CHUNK][index % FOUND_PER_CHUNK]
    }

    pub(crate) fn path(&self, found: &Found) -> &str {
        let offset = found.path_offset as usize;
        let start = offset % CHUNK_BYTES;
        let bytes = &self.text[offset / CHUNK_BYTES][start..start + usize::from(found.path_len)];
        // Every path is written from text (`Set::push`).
        std::str::from_utf8(bytes).unwrap_or_default()
    }

    /// Adds the entry `name` of the directory at `parent`, whose path is
    /// already in the set, or of the root.
    pub(crate) fn push_child(
        &mut self,
        parent: Option<usize>,
        name: &str,
        flags: u16,
        budget: &mut Budget,
        capacity: &dyn Capacity,
    ) -> Result<(), Full> {
        let parent = parent.map(|parent| *self.get(parent));
        let prefix = parent.map_or(0, |parent| usize::from(parent.path_len) + 1);
        let chunk = self.place(prefix + name.len(), budget, capacity)?;
        let start = self.text[chunk].len();
        if let Some(parent) = parent {
            let offset = parent.path_offset as usize;
            let (from, at) = (offset / CHUNK_BYTES, offset % CHUNK_BYTES);
            for index in at..at + usize::from(parent.path_len) {
                let byte = self.text[from][index];
                self.text[chunk].push(byte);
            }
            self.text[chunk].push(b'/');
        }
        self.text[chunk].extend_from_slice(name.as_bytes());
        self.add(chunk, start, flags, budget, capacity)
    }

    /// Adds an entry at `path`.
    pub(crate) fn push(&mut self, path: &str, flags: u16, size: i64, budget: &mut Budget, capacity: &dyn Capacity) -> Result<(), Full> {
        let chunk = self.place(path.len(), budget, capacity)?;
        let start = self.text[chunk].len();
        self.text[chunk].extend_from_slice(path.as_bytes());
        self.add(chunk, start, flags, budget, capacity)?;
        let last = self.len - 1;
        self.get_mut(last).file_size = size;
        Ok(())
    }

    /// The chunk text was last added to. Those after it are empty, kept from
    /// what was forgotten.
    fn writing(&self) -> usize {
        self.text.iter().rposition(|chunk| !chunk.is_empty()).unwrap_or(0)
    }

    /// The chunk that `len` more bytes of text go into.
    fn place(&mut self, len: usize, budget: &mut Budget, capacity: &dyn Capacity) -> Result<usize, Full> {
        if len > usize::from(u16::MAX) {
            return Err(Full::Scan);
        }
        let mut place = self.writing();
        if self.text.get(place).is_some_and(|chunk| chunk.len() + len > CHUNK_BYTES) {
            place += 1;
        }
        if place == self.text.len() {
            budget.grow(capacity, 1)?;
            let mut chunk = Vec::new();
            chunk.try_reserve_exact(CHUNK_BYTES).map_err(|_| Full::Memory)?;
            self.text.push(chunk);
        }
        Ok(place)
    }

    fn add(&mut self, chunk: usize, start: usize, flags: u16, budget: &mut Budget, capacity: &dyn Capacity) -> Result<(), Full> {
        if self.len == self.found.len() * FOUND_PER_CHUNK {
            budget.grow(capacity, 1)?;
            let mut more = Vec::new();
            more.try_reserve_exact(FOUND_PER_CHUNK).map_err(|_| Full::Memory)?;
            self.found.push(more);
        }
        let path_len = self.text[chunk].len() - start;
        self.found[self.len / FOUND_PER_CHUNK].push(Found {
            path_offset: (chunk * CHUNK_BYTES + start) as u32,
            path_len: path_len as u16,
            flags,
            ..Found::default()
        });
        self.len += 1;
        Ok(())
    }

    pub(crate) fn mark(&self) -> Mark {
        let writing = self.writing();
        let text = self.text.get(writing).map_or(0, |chunk| writing * CHUNK_BYTES + chunk.len());
        Mark { found: self.len, text }
    }

    /// Forgets what was added since `mark`. Its chunks stay for what follows.
    pub(crate) fn truncate(&mut self, mark: Mark) {
        for (index, chunk) in self.found.iter_mut().enumerate() {
            chunk.truncate(mark.found.saturating_sub(index * FOUND_PER_CHUNK));
        }
        self.len = mark.found;
        for (index, chunk) in self.text.iter_mut().enumerate() {
            chunk.truncate(mark.text.saturating_sub(index * CHUNK_BYTES));
        }
    }

    /// Orders the entries of each chunk by path, in place, for [`Set::merge`]
    /// and [`Set::find`]. An index then no longer names what it did.
    pub(crate) fn sort(&mut self) {
        let text = &self.text;
        let bytes = |found: &Found| {
            let offset = found.path_offset as usize;
            let start = offset % CHUNK_BYTES;
            &text[offset / CHUNK_BYTES][start..start + usize::from(found.path_len)]
        };
        for chunk in &mut self.found {
            chunk.sort_unstable_by(|a, b| bytes(a).cmp(bytes(b)));
        }
    }

    /// Every entry of a sorted set by the order of the paths' bytes, holding
    /// one position per chunk.
    pub(crate) fn merge(&self) -> Merge<'_> {
        Merge { set: self, next: [0; MAX_CHUNKS] }
    }

    /// Where the entry at `path` is in a sorted set.
    pub(crate) fn find(&self, path: &str) -> Option<usize> {
        self.found.iter().enumerate().find_map(|(index, chunk)| {
            let at = chunk.binary_search_by(|found| self.path(found).as_bytes().cmp(path.as_bytes())).ok()?;
            Some(index * FOUND_PER_CHUNK + at)
        })
    }

    /// The bytes in use, as opposed to reserved.
    #[cfg(test)]
    pub(crate) fn used_bytes(&self) -> usize {
        self.len * size_of::<Found>() + self.text.iter().map(Vec::len).sum::<usize>()
    }
}

pub(crate) struct Merge<'s> {
    set: &'s Set,
    next: [usize; MAX_CHUNKS],
}

impl<'s> Iterator for Merge<'s> {
    type Item = (&'s str, &'s Found);

    fn next(&mut self) -> Option<Self::Item> {
        let mut least: Option<(usize, &'s str, &'s Found)> = None;
        for (index, chunk) in self.set.found.iter().enumerate() {
            let Some(found) = chunk.get(self.next[index]) else { continue };
            let path = self.set.path(found);
            if least.is_none_or(|(_, other, _)| path.as_bytes() < other.as_bytes()) {
                least = Some((index, path, found));
            }
        }
        let (index, path, found) = least?;
        self.next[index] += 1;
        Some((path, found))
    }
}

/// The set of paths does not fit its storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Outgrown;

/// Paths, compared as `names` says, in storage allocated once: whether any of
/// them is another path, contains it or lies beneath it.
pub(crate) struct Paths {
    names: Names,
    /// Each key ended by a NUL.
    text: Vec<u8>,
    starts: Vec<u32>,
    sorted: bool,
    key: String,
}

impl Paths {
    /// Room for `bytes` in all.
    pub(crate) fn within(names: Names, bytes: usize) -> Result<Paths, Full> {
        let (mut text, mut starts) = (Vec::new(), Vec::new());
        // A quarter for the places of keys of 12 bytes and more on average.
        text.try_reserve_exact(bytes - bytes / 4).map_err(|_| Full::Memory)?;
        starts.try_reserve_exact(bytes / 4 / size_of::<u32>()).map_err(|_| Full::Memory)?;
        Ok(Paths { names, text, starts, sorted: true, key: String::new() })
    }

    pub(crate) fn clear(&mut self) {
        self.text.clear();
        self.starts.clear();
        self.sorted = true;
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    pub(crate) fn add(&mut self, path: &str) -> Result<(), Outgrown> {
        let mut key = std::mem::take(&mut self.key);
        self.names.key_into(path, &mut key);
        let fits = self.text.capacity() - self.text.len() > key.len() && self.starts.len() < self.starts.capacity();
        if fits {
            self.starts.push(self.text.len() as u32);
            self.text.extend_from_slice(key.as_bytes());
            self.text.push(0);
            self.sorted = false;
        }
        self.key = key;
        if fits { Ok(()) } else { Err(Outgrown) }
    }

    /// Makes what was added answer [`Paths::touches`].
    pub(crate) fn seal(&mut self) {
        let text = &self.text;
        self.starts.sort_unstable_by(|a, b| key_at(text, *a).cmp(key_at(text, *b)));
        self.sorted = true;
    }

    /// Whether `path` is one of them, contains one or lies beneath one, on
    /// whole components. `key` is only scratch storage.
    pub(crate) fn touches(&self, path: &str, key: &mut String) -> bool {
        debug_assert!(self.sorted, "asked before it was sealed");
        if self.starts.is_empty() {
            return false;
        }
        self.names.key_into(path, key);
        let key = key.as_bytes();
        // The empty path is the whole root.
        if key.is_empty() || key_at(&self.text, self.starts[0]).is_empty() {
            return true;
        }
        let holds = |wanted: &[u8]| self.starts.binary_search_by(|start| key_at(&self.text, *start).cmp(wanted)).is_ok();
        let above = key.iter().enumerate().filter(|(_, byte)| **byte == b'/').map(|(at, _)| &key[..at]);
        if holds(key) || above.into_iter().any(holds) {
            return true;
        }
        let beneath = self
            .starts
            .partition_point(|start| key_at(&self.text, *start).iter().lt(key.iter().chain(std::iter::once(&b'/'))));
        self.starts.get(beneath).is_some_and(|start| {
            key_at(&self.text, *start).strip_prefix(key).is_some_and(|rest| rest.first() == Some(&b'/'))
        })
    }
}

fn key_at(text: &[u8], start: u32) -> &[u8] {
    let rest = &text[start as usize..];
    let end = rest.iter().position(|byte| *byte == 0).unwrap_or(rest.len());
    &rest[..end]
}
