//! The cover a Book has (`book_primary_images`): an asset of any project, an
//! image the application manages itself, or none.
//!
//! What is decided here is decided by the database alone. An asset is
//! selected by what is recorded of it: that it is there, and that its
//! extension and media type are together those of an image. A Krita document
//! is a cover only if it holds a merged image, which only its file tells, so
//! its selection is refused ([`NEEDS_PROBE`]) and left to whoever reads it. A
//! managed image is never selected here, as it is stored together with its
//! file; clearing or replacing the selection of one deletes nothing of it.

use rusqlite::{OptionalExtension, params};

use super::books::{BOOK_NOT_FOUND, tag, write_rows};
use super::creation::{Decided, Refusal};
use super::records::Write;
use super::{PersistenceError, Store};
use crate::reads::snapshot::{Halt, Snapshot};

pub const ASSET_NOT_FOUND: &str = "ASSET_NOT_FOUND";
pub const ASSET_MISSING: &str = "ASSET_MISSING";
pub const ASSET_UNSUPPORTED: &str = "ASSET_UNSUPPORTED";
/// Only the asset's file tells whether it can be a cover.
pub const NEEDS_PROBE: &str = "ASSET_NEEDS_PROBE";
/// The Book has another cover than the requester saw.
pub const STALE_SOURCE: &str = "STALE_SOURCE";
pub const STALE_CLEAR: &str = "STALE_CLEAR";

/// What a cover is made from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Asset(i64),
    Managed(String),
}

/// A selection as it was made or cleared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selected {
    /// Whether the Book has another cover than before.
    pub changed: bool,
    /// The project of the asset selected.
    pub project: Option<i64>,
}

/// Whether an asset recorded so can be a cover, or why not.
pub(super) fn eligible(present: bool, extension: &str, media_type: &str) -> Result<(), &'static str> {
    const IMAGES: [(&str, &str); 5] =
        [("png", "image/png"), ("jpg", "image/jpeg"), ("jpeg", "image/jpeg"), ("webp", "image/webp"), ("gif", "image/gif")];
    let is = |(known, of): &(&str, &str)| extension.eq_ignore_ascii_case(known) && media_type.eq_ignore_ascii_case(of);
    if !present {
        Err(ASSET_MISSING)
    } else if IMAGES.iter().any(is) {
        Ok(())
    } else if is(&("kra", "application/x-krita")) {
        Err(NEEDS_PROBE)
    } else {
        Err(ASSET_UNSUPPORTED)
    }
}

impl Write<'_> {
    fn cover(&self, book: i64) -> Result<Option<Source>, PersistenceError> {
        let select = "SELECT asset_id, managed_asset_id FROM book_primary_images WHERE book_id = ?1";
        let row = |row: &rusqlite::Row<'_>| match row.get(0)? {
            Some(asset) => Ok(Source::Asset(asset)),
            None => row.get(1).map(Source::Managed),
        };
        Ok(self.conn.query_row(select, [book], row).optional()?)
    }

    /// Makes `asset` the Book's cover, only while its cover is `expected` if
    /// that is told.
    pub fn select_cover(&self, book: i64, asset: i64, expected: Option<&Option<Source>>) -> Result<Decided<Selected>, PersistenceError> {
        if self.book(book)?.is_none() {
            return Ok(Err(Refusal::code(BOOK_NOT_FOUND)));
        }
        let current = self.cover(book)?;
        if expected.is_some_and(|expected| *expected != current) {
            return Ok(Err(Refusal::code(STALE_SOURCE)));
        }
        let recorded = self
            .conn
            .query_row("SELECT project_id, is_present = 1, COALESCE(extension, ''), COALESCE(mime_type, '') FROM assets WHERE id = ?1", [asset], |row| {
                Ok((row.get(0)?, eligible(row.get(1)?, row.get_ref(2)?.as_str()?, row.get_ref(3)?.as_str()?)))
            })
            .optional()?;
        let project = match recorded {
            None => return Ok(Err(Refusal::code(ASSET_NOT_FOUND))),
            Some((_, Err(code))) => return Ok(Err(Refusal::code(code))),
            Some((project, Ok(()))) => project,
        };
        self.store_cover(book, asset)?;
        Ok(Ok(Selected { changed: current != Some(Source::Asset(asset)), project: Some(project) }))
    }

    pub(super) fn store_cover(&self, book: i64, asset: i64) -> Result<(), PersistenceError> {
        self.conn.execute(
            "INSERT INTO book_primary_images (book_id, asset_id, managed_asset_id) VALUES (?1, ?2, NULL)
             ON CONFLICT(book_id) DO UPDATE SET asset_id = excluded.asset_id, managed_asset_id = NULL",
            params![book, asset],
        )?;
        Ok(())
    }

    /// Leaves the Book without a cover, only while its cover is `expected`.
    pub fn clear_cover(&self, book: i64, expected: Option<&Source>) -> Result<Decided<Selected>, PersistenceError> {
        if self.book(book)?.is_none() {
            return Ok(Err(Refusal::code(BOOK_NOT_FOUND)));
        }
        if self.cover(book)?.as_ref() != expected {
            return Ok(Err(Refusal::code(STALE_CLEAR)));
        }
        let cleared = self.conn.execute("DELETE FROM book_primary_images WHERE book_id = ?1", [book])?;
        Ok(Ok(Selected { changed: cleared > 0, project: None }))
    }
}

impl Store {
    /// Each of `books` that exists with its cover ([`tag::COVER`]).
    pub fn browse_covers(&self, out: &mut Snapshot<'_>, books: &[i64]) -> Result<(), Halt> {
        let mut cover = self.conn.prepare(
            "SELECT b.id, s.asset_id, s.managed_asset_id, a.project_id, a.relative_path, a.filename, a.extension, a.mime_type,
                    a.is_present, a.size_bytes, a.modified_at, a.source_animated, a.source_generation
             FROM books b LEFT JOIN book_primary_images s ON s.book_id = b.id LEFT JOIN assets a ON a.id = s.asset_id
             WHERE b.id = ?1",
        )?;
        for book in books {
            write_rows(out, tag::COVER, &mut cover, [book])?;
        }
        Ok(())
    }

    /// The Books whose cover is `asset`, in the order of the shelf.
    pub fn browse_covered(&self, out: &mut Snapshot<'_>, asset: i64) -> Result<(), Halt> {
        let mut covered = self.conn.prepare(
            "SELECT b.id, b.title, b.sort_order, b.created_at, b.updated_at
             FROM book_primary_images s JOIN books b ON b.id = s.book_id WHERE s.asset_id = ?1 ORDER BY b.sort_order, b.id",
        )?;
        write_rows(out, tag::BOOK, &mut covered, [asset])
    }
}

#[cfg(test)]
mod tests;
