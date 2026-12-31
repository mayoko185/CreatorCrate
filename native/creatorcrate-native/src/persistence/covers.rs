//! The cover a Book has (`book_primary_images`): an asset of any project, an
//! image the application manages itself, or none.
//!
//! What is decided here is decided by the database alone. An asset is
//! selected by what is recorded of it: that it is there, and that its
//! extension and media type are together those of an image. A Krita document
//! is a cover only if it holds a merged image, which only its file tells, so
//! its selection is refused here ([`NEEDS_PROBE`]) and made once its file was
//! read (`super::documents`). A managed image is recorded only in the transaction that makes it the cover of
//! a Book, once its file is in its place (`crate::covers`); clearing or
//! replacing the selection of one deletes nothing of it.

use rusqlite::{Connection, OptionalExtension, params};

use super::books::{BOOK_COLUMNS, BOOK_INVALID, BOOK_NOT_FOUND, Book, book_row, retitled, tag, write_rows};
use super::creation::{Decided, Refusal};
use super::defaults::Submitted;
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

/// A managed image as it is recorded: its file is published and does not change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Managed {
    pub id: String,
    /// Where its file is beneath the managed root.
    pub storage_key: String,
    pub media_type: &'static str,
    pub size: i64,
    pub width: i64,
    pub height: i64,
    pub sha256: String,
}

/// A Book saved together with a managed image as its cover.
#[derive(Debug, PartialEq, Eq)]
pub struct Saved {
    pub book: Book,
    /// Whether its title is another than before.
    pub retitled: bool,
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

/// The cover `book` has.
fn cover_of(conn: &Connection, book: i64) -> Result<Option<Source>, PersistenceError> {
    let select = "SELECT asset_id, managed_asset_id FROM book_primary_images WHERE book_id = ?1";
    let row = |row: &rusqlite::Row<'_>| match row.get(0)? {
        Some(asset) => Ok(Source::Asset(asset)),
        None => row.get(1).map(Source::Managed),
    };
    Ok(conn.query_row(select, [book], row).optional()?)
}

/// An asset that can be a cover as far as its record tells.
pub(super) struct Candidate {
    project: i64,
    /// Only its file tells the rest.
    pub(super) needs_probe: bool,
}

/// Whether `asset` can become the cover of `book`, whose cover is `expected` if
/// that is told.
pub(super) fn candidate(conn: &Connection, book: i64, asset: i64, expected: Option<&Option<Source>>) -> Result<Decided<Candidate>, PersistenceError> {
    if !conn.prepare("SELECT 1 FROM books WHERE id = ?1")?.exists([book])? {
        return Ok(Err(Refusal::code(BOOK_NOT_FOUND)));
    }
    if let Some(expected) = expected
        && *expected != cover_of(conn, book)?
    {
        return Ok(Err(Refusal::code(STALE_SOURCE)));
    }
    let recorded = conn
        .query_row("SELECT project_id, is_present = 1, COALESCE(extension, ''), COALESCE(mime_type, '') FROM assets WHERE id = ?1", [asset], |row| {
            Ok((row.get(0)?, eligible(row.get(1)?, row.get_ref(2)?.as_str()?, row.get_ref(3)?.as_str()?)))
        })
        .optional()?;
    Ok(match recorded {
        None => Err(Refusal::code(ASSET_NOT_FOUND)),
        Some((project, Ok(()))) => Ok(Candidate { project, needs_probe: false }),
        Some((project, Err(NEEDS_PROBE))) => Ok(Candidate { project, needs_probe: true }),
        Some((_, Err(code))) => Err(Refusal::code(code)),
    })
}

impl Write<'_> {
    fn cover(&self, book: i64) -> Result<Option<Source>, PersistenceError> {
        cover_of(self.conn, book)
    }

    /// Makes `asset` the Book's cover, only while its cover is `expected` if
    /// that is told.
    pub fn select_cover(&self, book: i64, asset: i64, expected: Option<&Option<Source>>) -> Result<Decided<Selected>, PersistenceError> {
        match candidate(self.conn, book, asset, expected)? {
            Err(refusal) => Ok(Err(refusal)),
            Ok(Candidate { needs_probe: true, .. }) => Ok(Err(Refusal::code(NEEDS_PROBE))),
            Ok(Candidate { project, .. }) => Ok(Ok(Selected { changed: self.store_cover(book, asset)?, project: Some(project) })),
        }
    }

    /// Records `image` and makes it the cover of `book`.
    pub(super) fn store_managed_cover(&self, book: i64, image: &Managed) -> Result<(), PersistenceError> {
        let Managed { id, storage_key, media_type, size, width, height, sha256 } = image;
        self.conn.execute(
            "INSERT INTO managed_assets (id, storage_key, namespace, mime_type, size_bytes, width, height, sha256)
             VALUES (?1, ?2, 'book-covers', ?3, ?4, ?5, ?6, ?7)",
            params![id, storage_key, media_type, size, width, height, sha256],
        )?;
        self.conn.execute(
            "INSERT INTO book_primary_images (book_id, asset_id, managed_asset_id) VALUES (?1, NULL, ?2)
             ON CONFLICT(book_id) DO UPDATE SET asset_id = NULL, managed_asset_id = excluded.managed_asset_id",
            params![book, id],
        )?;
        Ok(())
    }

    /// Adds a Book at the end of the shelf with `image` as its cover.
    pub fn add_covered_book(&self, title: &str, image: &Managed) -> Result<Decided<Saved>, PersistenceError> {
        let book = match self.add_book(title)? {
            Ok(book) => book,
            Err(refusal) => return Ok(Err(refusal)),
        };
        self.store_managed_cover(book.id, image)?;
        Ok(Ok(Saved { book, retitled: true }))
    }

    /// Gives the Book `id` the submitted title and `image` as its cover, only
    /// while its cover is `expected`.
    pub fn update_covered_book(
        &self,
        id: i64,
        title: Option<&Submitted>,
        expected: &Option<Source>,
        image: &Managed,
    ) -> Result<Decided<Saved>, PersistenceError> {
        // A refusal commits what was written before it, so everything that
        // may refuse is decided first.
        let Some(book) = self.book(id)? else { return Ok(Err(Refusal::code(BOOK_NOT_FOUND))) };
        if let Err(message) = retitled(&book.title, title) {
            return Ok(Err(Refusal::field(BOOK_INVALID, "title", message)));
        }
        if self.cover(id)? != *expected {
            return Ok(Err(Refusal::code(STALE_SOURCE)));
        }
        let (book, retitled) = match self.update_book(id, title)? {
            Ok(saved) => saved,
            Err(refusal) => return Ok(Err(refusal)),
        };
        self.store_managed_cover(id, image)?;
        Ok(Ok(Saved { book, retitled }))
    }

    /// Whether the Book had another cover. A managed image it had stays
    /// recorded, and its file where it is.
    pub(super) fn store_cover(&self, book: i64, asset: i64) -> Result<bool, PersistenceError> {
        let changed = self.cover(book)? != Some(Source::Asset(asset));
        self.conn.execute(
            "INSERT INTO book_primary_images (book_id, asset_id, managed_asset_id) VALUES (?1, ?2, NULL)
             ON CONFLICT(book_id) DO UPDATE SET asset_id = excluded.asset_id, managed_asset_id = NULL",
            params![book, asset],
        )?;
        Ok(changed)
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
    /// Whether the managed image `id` is recorded.
    pub fn records_managed(&self, id: &str) -> Result<bool, PersistenceError> {
        Ok(self.conn.query_row("SELECT EXISTS (SELECT 1 FROM managed_assets WHERE id = ?1)", [id], |row| row.get(0))?)
    }

    /// The Book whose cover is the managed image `id`.
    pub fn covered_book(&self, id: &str) -> Result<Option<Book>, PersistenceError> {
        let select = format!("SELECT {BOOK_COLUMNS} FROM books WHERE id = (SELECT book_id FROM book_primary_images WHERE managed_asset_id = ?1)");
        Ok(self.conn.query_row(&select, [id], book_row).optional()?)
    }

    /// The managed image `id` as it is recorded ([`tag::MANAGED`]).
    pub fn browse_managed(&self, out: &mut Snapshot<'_>, id: &str) -> Result<(), Halt> {
        let mut managed = self
            .conn
            .prepare("SELECT id, storage_key, namespace, mime_type, size_bytes, width, height, sha256, created_at FROM managed_assets WHERE id = ?1")?;
        write_rows(out, tag::MANAGED, &mut managed, [id])
    }

    /// The asset at `path` in the project named `slug`, and why it cannot be a
    /// cover, if it cannot ([`tag::LINK`]); nothing without either.
    pub fn browse_link(&self, out: &mut Snapshot<'_>, slug: &str, path: &str) -> Result<(), Halt> {
        let recorded = self
            .conn
            .query_row(
                "SELECT p.id, a.id, a.is_present = 1, COALESCE(a.extension, ''), COALESCE(a.mime_type, '')
                 FROM projects p LEFT JOIN assets a ON a.project_id = p.id AND a.relative_path = ?2 WHERE p.slug = ?1",
                [slug, path],
                |row| {
                    let Some(asset) = row.get::<_, Option<i64>>(1)? else { return Ok((None, Some(ASSET_NOT_FOUND))) };
                    Ok((Some(asset), eligible(row.get(2)?, row.get_ref(3)?.as_str()?, row.get_ref(4)?.as_str()?).err()))
                },
            )
            .optional()?;
        let Some((asset, refusal)) = recorded else { return Ok(()) };
        out.values(tag::LINK, 2, |index| {
            Ok(match (index, asset, refusal) {
                (0, Some(asset), _) => rusqlite::types::ValueRef::Integer(asset),
                (1, _, Some(code)) => rusqlite::types::ValueRef::Text(code.as_bytes()),
                _ => rusqlite::types::ValueRef::Null,
            })
        })
    }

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
