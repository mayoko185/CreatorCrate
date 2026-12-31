//! The tag catalogue, the tags of projects and of assets, and archiving a
//! project: decisions about the application's records alone. None of them
//! reads or needs a project's directory.
//!
//! Each is decided and written in the caller's one transaction, in the
//! application's own order of checks. A tag's normalized name, its lower case,
//! is unique. Replacing the tags of a project or an asset states the complete
//! set; an asset's is refused if the set it was reviewed against ([`review`])
//! is not the one stored.

use base64::Engine as _;
use rusqlite::{OptionalExtension, Statement, params};
use sha2::{Digest as _, Sha256};

use super::creation::{Claims, Decided, Refusal, TagRow};
use super::records::Write;
use super::{PersistenceError, Store, browsing};
use crate::persistence::category::management::{js_trim, utf16_units};
use crate::reads::snapshot::{Halt, Snapshot};

/// The most UTF-16 code units of a tag's name.
const NAME_UNITS: usize = 100;

pub const PROJECT_NOT_FOUND: &str = "project_not_found";
pub const PROJECT_ARCHIVED: &str = "project_archived";
pub const ASSET_NOT_FOUND: &str = "asset_not_found";
pub const TAG_NOT_FOUND: &str = "tag_not_found";
pub const TAG_SET_STALE: &str = "tag_set_stale";
pub const TAG_INVALID: &str = "TAG_INVALID";
pub const TAG_NAME_TAKEN: &str = "TAG_NAME_TAKEN";

/// The records of the tag reads, after the browsing reads' own.
pub mod tag {
    /// The project or asset asked about exists.
    pub const SUBJECT: u8 = 30;
    /// A tag of a project: project id, then the tag as [`super::browsing`] writes one.
    pub const PROJECT_TAG: u8 = 31;
    /// A tag of an asset, likewise.
    pub const ASSET_TAG: u8 = 32;
}

const TAG_COLUMNS: &str = "t.id, t.display_name, t.normalized_name";
const TAG_ORDER: &str = "t.display_name COLLATE NOCASE ASC, t.normalized_name ASC, t.id ASC";

/// A valid tag name: as shown, and as compared.
struct Name {
    display: String,
    normalized: String,
}

impl Name {
    fn new(submitted: &str) -> Decided<Name> {
        let name = js_trim(submitted);
        match utf16_units(name) {
            0 => Err(Refusal::field(TAG_INVALID, "name", "Tag name is required.")),
            units if units > NAME_UNITS => {
                Err(Refusal::field(TAG_INVALID, "name", format!("Tag name must be {NAME_UNITS} characters or fewer.")))
            }
            _ => Ok(Name { display: name.to_owned(), normalized: name.to_lowercase() }),
        }
    }
}

fn tag_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TagRow> {
    Ok(TagRow { id: row.get(0)?, display_name: row.get(1)?, normalized_name: row.get(2)? })
}

/// The tag a statement wrote, or that another tag has its name.
fn named(written: rusqlite::Result<TagRow>) -> Result<Decided<TagRow>, PersistenceError> {
    match written {
        Ok(tag) => Ok(Ok(tag)),
        Err(rusqlite::Error::SqliteFailure(failure, Some(message)))
            if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE && message.contains("tags.normalized_name") =>
        {
            Ok(Err(Refusal::field(TAG_NAME_TAKEN, "name", "A tag with this name already exists.")))
        }
        Err(error) => Err(error.into()),
    }
}

/// How many tags a replacement gave and took.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Replaced {
    pub project: i64,
    pub assigned: i64,
    pub removed: i64,
}

/// A project as archiving left it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedProject {
    pub id: i64,
    pub status: String,
    pub project_type: String,
    pub archived_at: String,
}

/// The witness of the tag set `tags` (ascending, each once) of `asset` in
/// `project`, exactly as the page that showed it made it
/// (`assetTagReviewToken`, src/services/asset-tag-service.js). It is compared,
/// never read.
pub fn review(project: i64, asset: i64, tags: &[i64]) -> String {
    let set = tags.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    let digest = Sha256::digest(format!("creatorcrate.asset-tag-review.v1\0{project}\0{asset}\0{set}"));
    format!("t1.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest))
}

/// The ids `statement` gives for `of`, ascending.
fn ids(statement: &mut Statement<'_>, of: i64) -> rusqlite::Result<Vec<i64>> {
    statement.query_map([of], |row| row.get(0))?.collect()
}

impl Write<'_> {
    /// Creates a tag of the submitted name.
    pub fn create_tag(&self, submitted: &str) -> Result<Decided<TagRow>, PersistenceError> {
        let name = match Name::new(submitted) {
            Ok(name) => name,
            Err(refusal) => return Ok(Err(refusal)),
        };
        named(self.conn.query_row(
            "INSERT INTO tags (display_name, normalized_name) VALUES (?1, ?2) RETURNING id, display_name, normalized_name",
            params![name.display, name.normalized],
            tag_row,
        ))
    }

    /// Records the tag `id` as what the operation of `claims` created.
    pub fn record_created_tag(&self, id: i64, claims: &Claims) -> Result<(), PersistenceError> {
        self.conn.execute(
            "INSERT INTO tag_creation_operations (tag_id, operation_id) VALUES (?1, ?2)",
            params![id, claims.operation_id()],
        )?;
        Ok(())
    }

    /// The first tag, in the catalogue's order, either of whose names is the
    /// submitted one but for case and surrounding white space; created if
    /// there is none. Whether it was created tells the two apart.
    pub fn ensure_tag(&self, submitted: &str) -> Result<Decided<(TagRow, bool)>, PersistenceError> {
        let name = match Name::new(submitted) {
            Ok(name) => name,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let mut statement = self.conn.prepare(&format!("SELECT {TAG_COLUMNS} FROM tags t ORDER BY {TAG_ORDER}"))?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let is = |at| Ok::<_, rusqlite::Error>(js_trim(row.get_ref(at)?.as_str()?).to_lowercase() == name.normalized);
            if is(1)? || is(2)? {
                return Ok(Ok((tag_row(row)?, false)));
            }
        }
        Ok(self.create_tag(submitted)?.map(|tag| (tag, true)))
    }

    /// Renames the tag `id`. Tells whether its shown name changed.
    pub fn rename_tag(&self, id: i64, submitted: &str) -> Result<Decided<(TagRow, bool)>, PersistenceError> {
        let name = match Name::new(submitted) {
            Ok(name) => name,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let changed = self
            .conn
            .query_row("SELECT display_name IS NOT ?1 FROM tags WHERE id = ?2", params![name.display, id], |row| row.get(0))
            .optional()?;
        let Some(changed) = changed else { return Ok(Err(Refusal::code(TAG_NOT_FOUND))) };
        let renamed = named(self.conn.query_row(
            "UPDATE tags SET display_name = ?1, normalized_name = ?2, updated_at = datetime('now') WHERE id = ?3
             RETURNING id, display_name, normalized_name",
            params![name.display, name.normalized, id],
            tag_row,
        ))?;
        Ok(renamed.map(|tag| (tag, changed)))
    }

    /// Deletes the tag `id` with every use of it.
    pub fn delete_tag(&self, id: i64) -> Result<Decided<()>, PersistenceError> {
        Ok(if self.conn.execute("DELETE FROM tags WHERE id = ?1", [id])? == 1 { Ok(()) } else { Err(Refusal::code(TAG_NOT_FOUND)) })
    }

    /// Gives the project exactly the tags `wanted` (each once).
    pub fn replace_project_tags(&self, project: i64, wanted: &[i64]) -> Result<Decided<Replaced>, PersistenceError> {
        if let Some(refusal) = self.closed_project(project)? {
            return Ok(Err(refusal));
        }
        if !self.tags_exist(wanted)? {
            return Ok(Err(Refusal::code(TAG_NOT_FOUND)));
        }
        let current = ids(&mut self.conn.prepare("SELECT tag_id FROM project_tags WHERE project_id = ?1 ORDER BY tag_id")?, project)?;
        self.replace_tags("project_tags", "project_id", project, &current, wanted)
            .map(|(assigned, removed)| Ok(Replaced { project, assigned, removed }))
    }

    /// Gives the asset of the project exactly the tags `wanted` (each once),
    /// if its stored set is still the one `reviewed` witnesses.
    pub fn replace_asset_tags(
        &self,
        project: i64,
        asset: i64,
        wanted: &[i64],
        reviewed: &str,
    ) -> Result<Decided<Replaced>, PersistenceError> {
        if let Some(refusal) = self.closed_project(project)? {
            return Ok(Err(refusal));
        }
        let owned = self
            .conn
            .query_row("SELECT 1 FROM assets WHERE id = ?1 AND project_id = ?2", params![asset, project], |_| Ok(()))
            .optional()?;
        if owned.is_none() {
            return Ok(Err(Refusal::code(ASSET_NOT_FOUND)));
        }
        if !self.tags_exist(wanted)? {
            return Ok(Err(Refusal::code(TAG_NOT_FOUND)));
        }
        let current = ids(&mut self.conn.prepare("SELECT tag_id FROM asset_tags WHERE asset_id = ?1 ORDER BY tag_id")?, asset)?;
        if review(project, asset, &current) != reviewed {
            return Ok(Err(Refusal::code(TAG_SET_STALE)));
        }
        self.replace_tags("asset_tags", "asset_id", asset, &current, wanted)
            .map(|(assigned, removed)| Ok(Replaced { project, assigned, removed }))
    }

    /// Why the records of `project` cannot be changed, if they cannot.
    pub(super) fn closed_project(&self, project: i64) -> Result<Option<Refusal>, PersistenceError> {
        Ok(match self.catalogue_project(project)? {
            None => Some(Refusal::code(PROJECT_NOT_FOUND)),
            Some(found) if found.archived => Some(Refusal::code(PROJECT_ARCHIVED)),
            Some(_) => None,
        })
    }

    pub(super) fn tags_exist(&self, wanted: &[i64]) -> Result<bool, PersistenceError> {
        let mut statement = self.conn.prepare("SELECT 1 FROM tags WHERE id = ?1")?;
        for id in wanted {
            self.check_interrupted()?;
            if !statement.exists([id])? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Writes only the difference: an assignment that stays is not rewritten.
    pub(super) fn replace_tags(
        &self,
        table: &'static str,
        owner: &'static str,
        of: i64,
        current: &[i64],
        wanted: &[i64],
    ) -> Result<(i64, i64), PersistenceError> {
        let mut sorted = wanted.to_vec();
        sorted.sort_unstable();
        let mut remove = self.conn.prepare(&format!("DELETE FROM {table} WHERE {owner} = ?1 AND tag_id = ?2"))?;
        let mut assign = self.conn.prepare(&format!("INSERT INTO {table} ({owner}, tag_id) VALUES (?1, ?2)"))?;
        let (mut assigned, mut removed) = (0, 0);
        for id in current.iter().filter(|id| sorted.binary_search(id).is_err()) {
            self.check_interrupted()?;
            remove.execute(params![of, id])?;
            removed += 1;
        }
        for id in wanted.iter().filter(|id| current.binary_search(id).is_err()) {
            self.check_interrupted()?;
            assign.execute(params![of, id])?;
            assigned += 1;
        }
        Ok((assigned, removed))
    }

    /// Archives the project. Its directory is neither read nor changed, and
    /// may be missing.
    pub fn archive_project(&self, project: i64) -> Result<Decided<ArchivedProject>, PersistenceError> {
        if let Some(refusal) = self.closed_project(project)? {
            return Ok(Err(refusal));
        }
        Ok(Ok(self.conn.query_row(
            "UPDATE projects SET status = 'archived', archived_at = datetime('now'), updated_at = datetime('now')
             WHERE id = ?1 AND archived_at IS NULL RETURNING id, status, project_type, archived_at",
            [project],
            |row| Ok(ArchivedProject { id: row.get(0)?, status: row.get(1)?, project_type: row.get(2)?, archived_at: row.get(3)? }),
        )?))
    }
}

impl Store {
    /// The tag catalogue, or its tag `only`, in the catalogue's order.
    pub fn browse_tags(&self, out: &mut Snapshot<'_>, only: Option<i64>) -> Result<(), Halt> {
        self.rows(
            out,
            browsing::tag::TAG,
            &format!("SELECT {TAG_COLUMNS} FROM tags t WHERE ?1 IS NULL OR t.id = ?1 ORDER BY {TAG_ORDER}"),
            [only],
        )
    }

    /// Whether the project exists, then its tags.
    pub fn browse_project_tags(&self, out: &mut Snapshot<'_>, project: i64) -> Result<(), Halt> {
        self.rows(out, tag::SUBJECT, "SELECT id FROM projects WHERE id = ?1", [project])?;
        self.browse_assigned_tags(out, &[project], &[])
    }

    /// Whether the asset exists, then its tags.
    pub fn browse_asset_tags(&self, out: &mut Snapshot<'_>, asset: i64) -> Result<(), Halt> {
        self.rows(out, tag::SUBJECT, "SELECT id FROM assets WHERE id = ?1", [asset])?;
        self.browse_assigned_tags(out, &[], &[asset])
    }

    /// The tags of each of the projects, then of each of the assets.
    pub fn browse_assigned_tags(&self, out: &mut Snapshot<'_>, projects: &[i64], assets: &[i64]) -> Result<(), Halt> {
        for (kind, table, owner, of) in
            [(tag::PROJECT_TAG, "project_tags", "project_id", projects), (tag::ASSET_TAG, "asset_tags", "asset_id", assets)]
        {
            if of.is_empty() {
                continue;
            }
            self.rows(
                out,
                kind,
                &format!(
                    "SELECT a.{owner}, {TAG_COLUMNS} FROM {table} a JOIN tags t ON t.id = a.tag_id
                     WHERE a.{owner} IN (SELECT value FROM json_each(?1)) ORDER BY a.{owner} ASC, {TAG_ORDER}"
                ),
                [serde_json::Value::from(of).to_string()],
            )?;
        }
        Ok(())
    }

    fn rows(&self, out: &mut Snapshot<'_>, kind: u8, sql: &str, params: impl rusqlite::Params) -> Result<(), Halt> {
        let mut statement = self.conn.prepare(sql)?;
        let mut rows = statement.query(params)?;
        while let Some(row) = rows.next()? {
            out.row(kind, row)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
