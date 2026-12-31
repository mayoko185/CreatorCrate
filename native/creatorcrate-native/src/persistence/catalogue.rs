//! The few application catalogue rows a generated-output or category-deletion
//! admission reads (WP3-D1, WP3-D5): fixed, parameterized reads of `assets`,
//! `generated_artifacts`, `watermarks` and `project_asset_categories`, of
//! the category references recorded in unsettled native operations, and of
//! the recovery evidence of the outgoing processing writers, issued only inside the generation-guarded admission transaction so that the
//! decision and the admission it authorizes see the same rows. Nothing here
//! writes the catalogue: the native registration transactions do
//! (`super::generated`, `super::category`). What the rows authorize is
//! decided by the caller (`crate::generated`, `crate::category`), not here.
//!
//! [`Write::pending_category_deletion`] reads any capture recording a
//! category context, identified or not: where the evidence is malformed, the
//! category stays protected, which only refuses outputs requiring it.

use rusqlite::{OptionalExtension, params};

use super::PersistenceError;
use super::records::{OperationId, Write};
use crate::durable::{Names, Relation, relation};

/// An `assets` row as far as generated-output authorization reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogueAsset {
    pub id: i64,
    pub relative_path: String,
    pub extension: String,
    pub generated_by: Option<String>,
    pub generated_source_asset_id: Option<i64>,
    pub generated_source_relative_path: Option<String>,
    pub generated_mode: Option<String>,
    pub generated_variant: Option<String>,
    pub generated_output_sha256: Option<String>,
    pub generated_watermark_id: Option<i64>,
    pub generated_output_provenance: Option<String>,
    pub category_id: Option<i64>,
    pub nested_path: String,
    /// Whether the registration can advance the row's source generation:
    /// the Node.js registration updates an owned row only while
    /// `source_generation < Number.MAX_SAFE_INTEGER`, and this is that same
    /// SQL comparison. The generation's value itself authorizes nothing.
    pub generation_advances: bool,
}

/// A `projects` row as far as a revalidation of an authorization's project
/// reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogueProject {
    pub directory: Option<String>,
    pub archived: bool,
}

/// A `project_asset_categories` row as far as generated-output authorization
/// reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogueCategory {
    pub directory_slug: String,
    pub enabled: bool,
}

/// A `generated_artifacts` row as far as generated-output authorization
/// reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogueArtifact {
    pub id: i64,
    pub kind: String,
    pub generated_by: String,
    pub sha256: String,
    pub generated_watermark_id: Option<i64>,
    pub output_provenance: Option<String>,
}

const ASSET_COLUMNS: &str = "id, relative_path, extension, generated_by, generated_source_asset_id,
    generated_source_relative_path, generated_mode, generated_variant, generated_output_sha256,
    generated_watermark_id, generated_output_provenance, category_id, nested_path,
    source_generation < 9007199254740991";

fn asset_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CatalogueAsset> {
    Ok(CatalogueAsset {
        id: row.get(0)?,
        relative_path: row.get(1)?,
        extension: row.get(2)?,
        generated_by: row.get(3)?,
        generated_source_asset_id: row.get(4)?,
        generated_source_relative_path: row.get(5)?,
        generated_mode: row.get(6)?,
        generated_variant: row.get(7)?,
        generated_output_sha256: row.get(8)?,
        generated_watermark_id: row.get(9)?,
        generated_output_provenance: row.get(10)?,
        category_id: row.get(11)?,
        nested_path: row.get(12)?,
        generation_advances: row.get(13)?,
    })
}

impl Write<'_> {
    /// The asset row at exactly `path` of `project_id`, under the catalogue's
    /// own `(project_id, relative_path)` uniqueness.
    pub fn catalogue_asset_at(
        &self,
        project_id: i64,
        path: &str,
    ) -> Result<Option<CatalogueAsset>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {ASSET_COLUMNS} FROM assets WHERE project_id = ?1 AND relative_path = ?2"),
                params![project_id, path],
                asset_row,
            )
            .optional()?)
    }

    /// The asset row `id` of `project_id`.
    pub fn catalogue_asset(
        &self,
        project_id: i64,
        id: i64,
    ) -> Result<Option<CatalogueAsset>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {ASSET_COLUMNS} FROM assets WHERE project_id = ?1 AND id = ?2"),
                params![project_id, id],
                asset_row,
            )
            .optional()?)
    }

    /// The lookup an accepted operation's selection is revalidated with at
    /// its execution (EA-16R): one statement, prepared once for the whole
    /// selection however many assets it names.
    pub fn catalogue_selected_assets(&self) -> Result<SelectedAssets<'_>, PersistenceError> {
        Ok(SelectedAssets {
            statement: self
                .conn
                .prepare("SELECT relative_path, is_present = 1 FROM assets WHERE project_id = ?1 AND id = ?2")?,
        })
    }
}

/// The prepared selection lookup ([`Write::catalogue_selected_assets`]).
pub struct SelectedAssets<'w> {
    statement: rusqlite::Statement<'w>,
}

impl SelectedAssets<'_> {
    /// The relative path and presence of asset `id` of `project_id`: `None`
    /// once no such row is in the project.
    pub fn get(&mut self, project_id: i64, id: i64) -> Result<Option<(String, bool)>, PersistenceError> {
        Ok(self
            .statement
            .query_row(params![project_id, id], |row| {
                Ok((row.get(0)?, row.get::<_, Option<bool>>(1)?.unwrap_or(false)))
            })
            .optional()?)
    }
}

impl Write<'_> {

    /// Whether an asset row `id` exists in any project: the existing
    /// Watermark ownership treats a recorded source that no longer exists
    /// anywhere as compatible with a requested source.
    pub fn catalogue_asset_exists(&self, id: i64) -> Result<bool, PersistenceError> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM assets WHERE id = ?1", [id], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// The `projects` row `project_id` as an authorization's project facts
    /// are revalidated against it: its directory and whether it is archived
    /// (`archived_at` set or status `archived`, as the Node.js catalogue
    /// takes either). `None` once the row is gone.
    pub fn catalogue_project(&self, project_id: i64) -> Result<Option<CatalogueProject>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT project_dir, archived_at IS NOT NULL OR status = 'archived' FROM projects WHERE id = ?1",
                [project_id],
                |row| {
                    Ok(CatalogueProject {
                        directory: row.get(0)?,
                        archived: row.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    /// The generated artifact at exactly `path` of `project_id`.
    pub fn catalogue_artifact_at(
        &self,
        project_id: i64,
        path: &str,
    ) -> Result<Option<CatalogueArtifact>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, kind, generated_by, sha256, generated_watermark_id, output_provenance
                 FROM generated_artifacts WHERE project_id = ?1 AND relative_path = ?2",
                params![project_id, path],
                |row| {
                    Ok(CatalogueArtifact {
                        id: row.get(0)?,
                        kind: row.get(1)?,
                        generated_by: row.get(2)?,
                        sha256: row.get(3)?,
                        generated_watermark_id: row.get(4)?,
                        output_provenance: row.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// Whether the registry row the job was planned with still exists: its
    /// numeric identifier together with its storage key, which is unique. A
    /// numeric identifier can be reused after a deletion, but by a row with
    /// another key (an upload's is UUID-based; a discovered Watermark's is
    /// derived from its discovered path, and its row is kept while its file
    /// is missing), so a reused identifier does not match.
    pub fn watermark_identity_exists(
        &self,
        id: i64,
        storage_key: &str,
    ) -> Result<bool, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM watermarks WHERE id = ?1 AND storage_key = ?2",
                params![id, storage_key],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// How many `assets` rows of `project_id` reference category `id`,
    /// present or missing.
    pub fn category_asset_count(&self, project_id: i64, id: i64) -> Result<i64, PersistenceError> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM assets WHERE project_id = ?1 AND category_id = ?2",
            params![project_id, id],
            |row| row.get(0),
        )?)
    }

    /// How many admitted outputs of this database generation's other
    /// unsettled native operations of `project_id` require category `id` for
    /// their registration and are not registered yet: a pending publication
    /// or replacement whose recorded authorization names the category
    /// (`$.authorization.watermark.category`) and whose round, if any, has no
    /// committed receipt. A merely planned output is not pending, a
    /// committed one is an ordinary `assets` reference, and an operation of
    /// another generation can never register here. `except` is the asking
    /// operation itself.
    pub fn pending_category_references(
        &self,
        project_id: i64,
        id: i64,
        except: &OperationId,
    ) -> Result<i64, PersistenceError> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM native_operation_items AS item
             JOIN native_operations AS operation ON operation.operation_id = item.operation_id
             WHERE operation.project_id = ?1 AND operation.generation = ?2
               AND operation.origin = 'native' AND operation.phase <> 'settled'
               AND item.operation_id <> ?4 AND item.pending = 1
               AND item.effect IN ('publish', 'replace')
               AND CASE WHEN json_valid(item.registration_context)
                   THEN json_extract(item.registration_context, '$.authorization.watermark.category')
                   END = ?3
               AND NOT EXISTS (
                   SELECT 1 FROM native_registration_receipts AS receipt
                   WHERE receipt.operation_id = item.operation_id
                     AND receipt.registration_round = item.registered_round)",
            params![project_id, self.generation, id, except.as_str()],
            |row| row.get(0),
        )?)
    }

    /// Whether an unsettled native category deletion of `project_id` holds
    /// category `id`: its capture of the category directory is pending
    /// (`$.category_deletion.category_id` of the capture's recorded context),
    /// in any database generation, as its physical protection applies in any.
    pub fn pending_category_deletion(&self, project_id: i64, id: i64) -> Result<bool, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM native_operation_items AS item
                 JOIN native_operations AS operation ON operation.operation_id = item.operation_id
                 WHERE operation.project_id = ?1 AND operation.origin = 'native'
                   AND operation.phase <> 'settled'
                   AND item.effect = 'capture' AND item.pending = 1
                   AND CASE WHEN json_valid(item.registration_context)
                       THEN json_extract(item.registration_context, '$.category_deletion.category_id')
                       END = ?2
                 LIMIT 1",
                params![project_id, id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Whether `meets` holds of any path the active recovery evidence of an
    /// outgoing processing writer in `project_id` names: where its artifact
    /// is, was taken from or is to be. Evidence that is `dispensable` belongs
    /// to a mutation already resolved.
    pub fn recovery_evidence_meets(&self, project_id: i64, meets: impl Fn(&str) -> bool) -> Result<bool, PersistenceError> {
        let mut evidence = self.conn.prepare(
            "SELECT artifact_path, source_path, destination_path FROM processing_recovery_evidence
             WHERE project_id = ?1 AND lifecycle <> 'dispensable'",
        )?;
        let mut rows = evidence.query([project_id])?;
        while let Some(row) = rows.next()? {
            for column in 0..3 {
                if row.get_ref(column)?.as_str_or_null().map_err(rusqlite::Error::from)?.is_some_and(&meets) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Whether active recovery evidence of an outgoing processing writer in
    /// `project_id` names the category directory `slug` or anything beneath
    /// it, names compared folded: as the writer left it
    /// ([`Write::recovery_evidence_meets`]), or since it was adopted, as the
    /// pending items of the operation that took it over (`recovery::legacy`).
    pub fn recovery_evidence_within(&self, project_id: i64, slug: &str) -> Result<bool, PersistenceError> {
        let within = |path: &str| relation(slug, path, Names::Folded) != Relation::Unrelated;
        if self.recovery_evidence_meets(project_id, within)? {
            return Ok(true);
        }
        let mut adopted = self.conn.prepare(
            "SELECT item.path, item.source_path FROM native_operation_items AS item
             JOIN native_operations AS operation ON operation.operation_id = item.operation_id
             WHERE operation.project_id = ?1 AND operation.origin = 'legacy' AND operation.phase <> 'settled' AND item.pending = 1",
        )?;
        let mut rows = adopted.query([project_id])?;
        while let Some(row) = rows.next()? {
            for column in 0..2 {
                if row.get_ref(column)?.as_str_or_null().map_err(rusqlite::Error::from)?.is_some_and(within) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Category `id` of `project_id`, if it exists.
    pub fn catalogue_category(
        &self,
        project_id: i64,
        id: i64,
    ) -> Result<Option<CatalogueCategory>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT directory_slug, enabled FROM project_asset_categories WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
                |row| {
                    Ok(CatalogueCategory {
                        directory_slug: row.get(0)?,
                        enabled: row.get(1)?,
                    })
                },
            )
            .optional()?)
    }
}
