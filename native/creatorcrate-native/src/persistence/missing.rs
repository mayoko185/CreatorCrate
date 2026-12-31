//! Removing the records of a project's missing assets: of every asset a scan
//! marked missing, unless a published release has it, or a native operation or
//! the recovery evidence of an outgoing processing writer still protects its
//! path. It concerns the database alone: no file is looked for, and none is
//! deleted.
//!
//! **One decision.** What is missing, published and protected is read in the
//! transaction that deletes. Native operations and the outgoing writers alike
//! record what they protect in that database before they touch a file, so no
//! protection can begin between the reading and the deletion. A scan that
//! reconciles meanwhile finds other rows than it compared and compares them
//! again (`scan`). What goes with a record (its tags, its place in unpublished
//! releases, in notes and as an image of its project or a Book) goes by the
//! schema's own references. One statement reads every record and one deletes
//! them all: one for each record would hold the write lock half as long again.
//!
//! **Protection.** A protected path protects itself, all beneath it and each
//! directory above it, names compared as native admission compares them by
//! default ([`Names::Folded`]), and every sigma as one letter wherever it
//! stands. Evidence protects until it is dispensable, all three of its paths:
//! recovery may yet put a file back at any of them. A protected record is no
//! candidate: it is neither removed nor counted.
//!
//! **Size.** Neither the records nor the protected paths have a small bound,
//! so what the removal holds is measured first ([`Write::missing_bytes`]) and
//! the removal refuses to exceed it.
//!
//! **What it tells** ([`Removed`]) is how many records it removed and how many
//! a published release kept, with their ids as long as both lists fit one
//! reply.

use std::borrow::Cow;
use std::fmt::Write as _;

use base64::Engine as _;
use rusqlite::{Row, params};

use super::PersistenceError;
use super::creation::Decided;
use super::notes::undo::Attempt;
use super::records::Write;
use super::scan::PENDING_ITEMS;
use crate::durable::Names;
use crate::scan::set::Paths;
use crate::specification::ALLOCATION_OVERHEAD;

/// The most bytes the ids take together before they are told as text, which
/// takes a third more: a reply holds them beside everything else it tells.
pub const IDS_BYTES: usize = 42 * 1024;
const _: () = assert!(encoded(IDS_BYTES) + 4 * 1024 <= crate::protocol::MAX_MESSAGE_BYTES as u64);
/// The most bytes one id takes there.
const ID_BYTES: u64 = 10;
/// One id of those that stay, as text with its comma.
const TEXT_BYTES: u64 = 20;
/// The statements, and the objects the outcome is told in.
const FIXED_BYTES: u64 = 16 * 1024;
/// By how much the records and the protected paths may grow after they were
/// measured.
const SLACK: u64 = 64 * 1024;

const fn allocated(bytes: u64) -> u64 {
    bytes + ALLOCATION_OVERHEAD
}

/// Two lists of `bytes` in all as text, each padded for itself.
const fn encoded(bytes: usize) -> u64 {
    bytes.div_ceil(3) as u64 * 4 + 4
}

/// Assets, by how many they are and, if they can be told, which: each id as
/// the difference from the one before (the first from 0), its sign in the
/// lowest bit, seven bits to a byte with the least first, in base64.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    pub count: u64,
    pub ids: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Removed {
    pub removed: Listed,
    /// Kept, as a published release has them.
    pub published: Listed,
}

impl Removed {
    /// What it takes, as it is kept and once more as it is told.
    pub fn told_bytes(&self) -> u64 {
        let list = |listed: &Listed| 2 * allocated(listed.ids.as_ref().map_or(0, |ids| ids.capacity() as u64));
        FIXED_BYTES / 4 + list(&self.removed) + list(&self.published)
    }
}

/// A list as it is made, in storage allocated once.
pub(super) struct Ids {
    count: u64,
    last: i64,
    bytes: Vec<u8>,
    /// An id did not fit any more, so the list is told as none.
    full: bool,
}

impl Ids {
    pub(super) fn within(bytes: usize) -> Ids {
        Ids { count: 0, last: 0, bytes: Vec::with_capacity(bytes), full: false }
    }

    pub(super) fn add(&mut self, id: i64) {
        self.count += 1;
        let difference = id.wrapping_sub(self.last);
        self.last = id;
        let mut rest = ((difference << 1) ^ (difference >> 63)) as u64;
        loop {
            self.full |= self.bytes.len() == self.bytes.capacity();
            if self.full {
                return;
            }
            let low = (rest & 0x7f) as u8;
            rest >>= 7;
            self.bytes.push(if rest == 0 { low } else { low | 0x80 });
            if rest == 0 {
                return;
            }
        }
    }

    /// The list by itself, with its ids if all of them fit.
    pub(super) fn alone(self) -> Listed {
        let fit = !self.full;
        self.listed(fit)
    }

    fn listed(self, fit: bool) -> Listed {
        let text = || base64::engine::general_purpose::STANDARD.encode(&self.bytes);
        Listed { count: self.count, ids: fit.then(text) }
    }
}

/// `path` with every sigma alike, which lowercase tells apart at a word's end.
fn alike(path: &str) -> Cow<'_, str> {
    if path.contains(['\u{3a3}', '\u{3c2}']) { path.replace(['\u{3a3}', '\u{3c2}'], "\u{3c3}").into() } else { path.into() }
}

/// A count or a sum of lengths.
fn number(row: &Row<'_>, column: usize) -> rusqlite::Result<u64> {
    Ok(row.get::<_, i64>(column)?.unsigned_abs())
}

/// The paths protected in project `?1`, up to three in a row: those of native
/// work under label `?2` and those of the outgoing writers' evidence, which is
/// of the projects' root alone.
pub(super) fn protected_paths() -> String {
    format!(
        "SELECT item.path AS first, item.source_path AS second, NULL AS third FROM {PENDING_ITEMS}
         UNION ALL
         SELECT artifact_path, source_path, destination_path
         FROM processing_recovery_evidence WHERE project_id = ?1 AND lifecycle <> 'dispensable'"
    )
}

/// What a removal reads.
struct Size {
    missing: u64,
    longest: u64,
    /// How many paths are protected, and their bytes.
    protected: u64,
    protected_bytes: u64,
}

impl Size {
    /// The storage that holds every protected path: a path is stored in at
    /// most one and a half times its bytes and one more, in three quarters of
    /// this, and found in a sixteenth ([`Paths::within`]).
    fn held_bytes(&self) -> u64 {
        4 * self.protected_bytes + 16 * self.protected + 64
    }

    fn list_bytes(&self) -> usize {
        usize::try_from(ID_BYTES * self.missing).map_or(IDS_BYTES, |bytes| bytes.min(IDS_BYTES))
    }

    /// Everything the removal holds at its largest.
    fn bytes(&self) -> u64 {
        let lists = self.list_bytes();
        FIXED_BYTES
            + self.held_bytes() + 2 * ALLOCATION_OVERHEAD
            // Those that stay, in storage that may have grown to twice them
            // from half of it, and bound in SQLite.
            + 4 * allocated(TEXT_BYTES * self.missing + 2)
            // The keys of a protected path and of a record's, in storage that
            // may have grown to twice them, one name of them and a copy.
            + 4 * allocated(3 * self.longest)
            + 2 * allocated(lists as u64 + 1)
            + 2 * (encoded(lists) + 2 * ALLOCATION_OVERHEAD)
    }
}

/// A project's missing assets, each with whether a published release has it:
/// in the order they went missing, the latest first, as the index holds them,
/// so that nothing is sorted.
const MISSING: &str = "SELECT id, relative_path, EXISTS (
         SELECT 1 FROM release_assets AS member JOIN releases AS published ON published.id = member.release_id
         WHERE member.asset_id = asset.id AND published.published_date IS NOT NULL)
     FROM assets AS asset INDEXED BY idx_assets_missing
     WHERE project_id = ?1 AND is_present = 0 ORDER BY missing_since DESC, id DESC";

impl Write<'_> {
    fn missing_size(&self, project: i64, root_label: &str) -> Result<Size, PersistenceError> {
        let (missing, longest): (u64, u64) = self.conn.query_row(
            "SELECT count(*), coalesce(max(length(CAST(relative_path AS BLOB))), 0) FROM assets WHERE project_id = ?1 AND is_present = 0",
            [project],
            |row| Ok((number(row, 0)?, number(row, 1)?)),
        )?;
        Ok(self.conn.query_row(
            &format!(
                "SELECT count(first) + count(second) + count(third), coalesce(sum(a + b + c), 0), coalesce(max(max(a, b, c)), 0) FROM (
                     SELECT first, second, third, coalesce(length(CAST(first AS BLOB)), 0) AS a,
                         coalesce(length(CAST(second AS BLOB)), 0) AS b, coalesce(length(CAST(third AS BLOB)), 0) AS c
                     FROM ({}))",
                protected_paths()
            ),
            params![project, root_label],
            |row| {
                Ok(Size {
                    missing,
                    longest: longest.max(number(row, 2)?),
                    protected: number(row, 0)?,
                    protected_bytes: number(row, 1)?,
                })
            },
        )?)
    }

    /// What removing the records of the project's missing assets may hold.
    pub fn missing_bytes(&self, project: i64, root_label: &str) -> Result<u64, PersistenceError> {
        Ok(self.missing_size(project, root_label)?.bytes() + SLACK)
    }

    /// Removes the records of the project's missing assets, holding at most
    /// `measured` bytes; its files are recorded under `root_label`.
    pub fn remove_missing(&self, project: i64, root_label: &str, measured: u64) -> Result<Attempt<Decided<Removed>>, PersistenceError> {
        if let Some(refusal) = self.closed_project(project)? {
            return Ok(Attempt::Decided(Err(refusal)));
        }
        let size = self.missing_size(project, root_label)?;
        if size.bytes() > measured {
            return Ok(Attempt::Outgrown);
        }
        let Ok(mut held) = Paths::within(Names::Folded, usize::try_from(size.held_bytes()).unwrap_or(usize::MAX)) else {
            return Err(PersistenceError::Conflict("the paths protected in the project cannot be held".to_owned()));
        };
        if size.missing > 0 {
            let mut protected = self.conn.prepare(&protected_paths())?;
            let mut rows = protected.query(params![project, root_label])?;
            while let Some(row) = rows.next()? {
                for column in 0..3 {
                    if let Some(path) = row.get_ref(column)?.as_str_or_null().map_err(rusqlite::Error::from)?
                        && held.add(&alike(path)).is_err()
                    {
                        return Ok(Attempt::Outgrown);
                    }
                }
            }
            held.seal();
        }

        let (mut removed, mut published) = (Ids::within(size.list_bytes()), Ids::within(size.list_bytes()));
        let (mut key, mut staying) = (String::new(), String::from("["));
        {
            let mut missing = self.conn.prepare(MISSING)?;
            let mut rows = missing.query([project])?;
            while let Some(row) = rows.next()? {
                self.check_interrupted()?;
                let id: i64 = row.get(0)?;
                let path = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
                let protected = held.touches(&alike(path), &mut key);
                if !protected && !row.get::<_, bool>(2)? {
                    removed.add(id);
                    continue;
                }
                if !protected {
                    published.add(id);
                }
                if staying.len() > 1 {
                    staying.push(',');
                }
                // Writing to a text cannot fail.
                let _ = write!(staying, "{id}");
            }
        }
        staying.push(']');
        let deleted = self.conn.execute(
            "DELETE FROM assets WHERE project_id = ?1 AND is_present = 0 AND id NOT IN (SELECT value FROM json_each(?2))",
            params![project, staying],
        )?;
        if deleted as u64 != removed.count {
            return Err(PersistenceError::Conflict(format!("{deleted} records of missing assets were removed, not {}", removed.count)));
        }
        let fit = !removed.full && !published.full && removed.bytes.len() + published.bytes.len() <= IDS_BYTES;
        Ok(Attempt::Decided(Ok(Removed { removed: removed.listed(fit), published: published.listed(fit) })))
    }
}

#[cfg(test)]
mod tests;
