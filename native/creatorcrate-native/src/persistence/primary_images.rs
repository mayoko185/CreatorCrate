//! The primary image of a project (`project_primary_images`): one of its own
//! assets, chosen by hand or by a scan, or none. It is only ever a reference:
//! selecting or clearing it writes and deletes no file.
//!
//! As with a Book's cover (`covers`), what is decided here is decided by what
//! the database records of the asset. A Krita document is selected only if it
//! holds a merged image, which only its file tells, so its selection is
//! refused here ([`NEEDS_PROBE`]) and made once its file was read
//! (`super::documents`).

use rusqlite::{Connection, OptionalExtension, params};

use super::browsing::{SLIDE_COLUMNS, rows, tag};
use super::covers::{ASSET_NOT_FOUND, NEEDS_PROBE, STALE_CLEAR, Selected, eligible};
use super::creation::{Decided, Refusal};
use super::obligations::read_standing;
use super::records::Write;
use super::tagging::{PROJECT_ARCHIVED, PROJECT_NOT_FOUND};
use super::{PersistenceError, Store};
use crate::reads::snapshot::{Halt, Snapshot};

/// Whether `asset` can become the primary image of `project`: so only its file
/// tells the rest, or not.
pub(super) fn candidate(conn: &Connection, project: i64, asset: i64) -> Result<Decided<bool>, PersistenceError> {
    match read_standing(conn, project)? {
        None => return Ok(Err(Refusal::code(PROJECT_NOT_FOUND))),
        Some(standing) if standing.archived => return Ok(Err(Refusal::code(PROJECT_ARCHIVED))),
        Some(_) => {}
    }
    let recorded = conn
        .query_row(
            "SELECT is_present = 1, COALESCE(extension, ''), COALESCE(mime_type, '') FROM assets WHERE id = ?1 AND project_id = ?2",
            params![asset, project],
            |row| Ok(eligible(row.get(0)?, row.get_ref(1)?.as_str()?, row.get_ref(2)?.as_str()?)),
        )
        .optional()?;
    Ok(match recorded {
        None => Err(Refusal::code(ASSET_NOT_FOUND)),
        Some(Ok(())) => Ok(false),
        Some(Err(NEEDS_PROBE)) => Ok(true),
        Some(Err(code)) => Err(Refusal::code(code)),
    })
}

impl Write<'_> {
    /// Makes `asset` the project's primary image, chosen by hand.
    pub fn select_primary_image(&self, project: i64, asset: i64) -> Result<Decided<Selected>, PersistenceError> {
        match candidate(self.conn, project, asset)? {
            Err(refusal) => Ok(Err(refusal)),
            Ok(true) => Ok(Err(Refusal::code(NEEDS_PROBE))),
            Ok(false) => Ok(Ok(Selected { changed: self.store_primary_image(project, asset)?, project: Some(project) })),
        }
    }

    /// Whether the project had another selection. One a scan made becomes the
    /// user's own, which is a change although the image stays.
    pub(super) fn store_primary_image(&self, project: i64, asset: i64) -> Result<bool, PersistenceError> {
        let written = self.conn.execute(
            "INSERT INTO project_primary_images (project_id, asset_id, provenance) VALUES (?1, ?2, 'manual')
             ON CONFLICT(project_id) DO UPDATE SET asset_id = excluded.asset_id, provenance = excluded.provenance
             WHERE asset_id <> excluded.asset_id OR provenance <> excluded.provenance",
            params![project, asset],
        )?;
        Ok(written > 0)
    }

    /// Leaves the project without a primary image, only while it is `asset`.
    pub fn clear_primary_image(&self, project: i64, asset: i64) -> Result<Decided<Selected>, PersistenceError> {
        if let Some(refusal) = self.closed_project(project)? {
            return Ok(Err(refusal));
        }
        let cleared = self
            .conn
            .execute("DELETE FROM project_primary_images WHERE project_id = ?1 AND asset_id = ?2", params![project, asset])?;
        if cleared == 0 {
            return Ok(Err(Refusal::code(STALE_CLEAR)));
        }
        Ok(Ok(Selected { changed: true, project: Some(project) }))
    }
}

impl Store {
    /// The primary image of a project that exists, one [`tag::PRIMARY`], null
    /// but for the project's id when it has none.
    pub fn browse_primary_image(&self, out: &mut Snapshot<'_>, project: i64) -> Result<(), Halt> {
        let mut selected = self.conn.prepare(&format!(
            "SELECT p.id, i.asset_id, i.provenance, {SLIDE_COLUMNS} FROM projects p \
             LEFT JOIN project_primary_images i ON i.project_id = p.id \
             LEFT JOIN assets a ON a.id = i.asset_id WHERE p.id = ?1"
        ))?;
        rows(out, tag::PRIMARY, &mut selected, [project])
    }
}

#[cfg(test)]
mod tests;
