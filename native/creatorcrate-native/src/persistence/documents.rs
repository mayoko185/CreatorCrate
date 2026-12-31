//! The selection of a Krita document as a project's primary image or a Book's
//! cover. Whether it holds a merged image its file alone tells, which is read
//! between two decisions (`crate::krita`): [`Store::plan_document`] tells which
//! file that is, and [`Write::select_document`] selects it in one transaction
//! that decides everything again and asks no storage.

use rusqlite::{Connection, OptionalExtension, params};

use super::assets::PATH_BYTES;
use super::covers::{self, ASSET_UNSUPPORTED, Selected, Source};
use super::creation::{Decided, Refusal};
use super::obligations::read_standing;
use super::primary_images;
use super::records::Write;
use super::{PersistenceError, Store};

/// The document is not the one that was read: its file, its record or its
/// project's directory is another.
pub const SOURCE_CHANGED: &str = "SOURCE_CHANGED";

/// What a document is selected as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    PrimaryImage { project: i64, asset: i64 },
    /// Only while the Book has the cover `expected`, if that is told.
    Cover { book: i64, asset: i64, expected: Option<Option<Source>> },
}

impl Selection {
    pub fn asset(&self) -> i64 {
        match self {
            Selection::PrimaryImage { asset, .. } | Selection::Cover { asset, .. } => *asset,
        }
    }
}

/// A document as it is recorded: where its file is, and what proves the
/// directory of its project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    pub project: i64,
    pub path: String,
    pub generation: i64,
    pub directory: String,
    pub owner: String,
}

/// The document `asset`; none where its project has no directory of proven
/// ownership, or it is recorded under a path no file can have.
fn document(conn: &Connection, asset: i64) -> Result<Option<Document>, PersistenceError> {
    let recorded = conn
        .query_row(
            "SELECT project_id, relative_path, source_generation FROM assets WHERE id = ?1 AND octet_length(relative_path) BETWEEN 1 AND ?2",
            params![asset, PATH_BYTES as i64],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((project, path, generation)) = recorded else { return Ok(None) };
    let standing = read_standing(conn, project)?.unwrap_or_default();
    Ok(standing.directory.zip(standing.owner).map(|(directory, owner)| Document { project, path, generation, directory, owner }))
}

/// Whether the asset of `selection` is a document that could be selected so.
fn is_document(conn: &Connection, selection: &Selection) -> Result<Decided<bool>, PersistenceError> {
    Ok(match selection {
        Selection::PrimaryImage { project, asset } => primary_images::candidate(conn, *project, *asset)?,
        Selection::Cover { book, asset, expected } => covers::candidate(conn, *book, *asset, expected.as_ref())?.map(|candidate| candidate.needs_probe),
    })
}

impl Store {
    /// The document `selection` names, or why it cannot be selected so. None
    /// where nothing proves which file it is.
    pub fn plan_document(&self, selection: &Selection) -> Result<Decided<Option<Document>>, PersistenceError> {
        match is_document(&self.conn, selection)? {
            Err(refusal) => Ok(Err(refusal)),
            Ok(false) => Ok(Err(Refusal::code(ASSET_UNSUPPORTED))),
            Ok(true) => document(&self.conn, selection.asset()).map(Ok),
        }
    }

    /// Whether what `selection` asks for is what is recorded now.
    pub fn selects(&self, selection: &Selection) -> Result<bool, PersistenceError> {
        let (select, [owner, asset]) = match selection {
            Selection::PrimaryImage { project, asset } => {
                ("SELECT 1 FROM project_primary_images WHERE project_id = ?1 AND asset_id = ?2 AND provenance = 'manual'", [*project, *asset])
            }
            Selection::Cover { book, asset, .. } => ("SELECT 1 FROM book_primary_images WHERE book_id = ?1 AND asset_id = ?2", [*book, *asset]),
        };
        Ok(self.conn.prepare(select)?.exists([owner, asset])?)
    }
}

impl Write<'_> {
    /// Selects the document that was read as `read` and found to hold a merged
    /// image, if it is still recorded so.
    pub fn select_document(&self, selection: &Selection, read: &Document) -> Result<Decided<Selected>, PersistenceError> {
        match is_document(self.conn, selection)? {
            Err(refusal) => return Ok(Err(refusal)),
            Ok(true) if document(self.conn, selection.asset())?.as_ref() == Some(read) => {}
            Ok(_) => return Ok(Err(Refusal::code(SOURCE_CHANGED))),
        }
        let changed = match selection {
            Selection::PrimaryImage { project, asset } => self.store_primary_image(*project, *asset)?,
            Selection::Cover { book, asset, .. } => self.store_cover(*book, *asset)?,
        };
        Ok(Ok(Selected { changed, project: Some(read.project) }))
    }
}

#[cfg(test)]
mod tests;
