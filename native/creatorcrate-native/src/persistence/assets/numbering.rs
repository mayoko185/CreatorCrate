//! What the database holds of an Auto Rename: the files of one category, or the
//! selected ones of it, are numbered in the order the user reviewed.
//!
//! **An ordinary renaming.** Once every file has its new name
//! ([`crate::assets::numbering`]), what is admitted and registered is a batch
//! ([`super::batch`]) of those whose name changes. Only what it is decided from
//! is this module's.
//!
//! **What the records say of a review** ([`Numbering::records`]) is what the
//! names depend on: the project, its directory and ownership, the category, and
//! which assets it has under which paths. The size, time, generation and
//! animation an asset is recorded with are no part of it. The application
//! brings those up to date by itself while it shows a file, so they change
//! without anything having happened to the file; the file itself is looked at
//! instead.

use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest as _, Sha256};

use super::batch::{AskedBatch, Batched, Member, PlannedBatch};
use super::{PATH_BYTES, PROJECT_ARCHIVED, PROJECT_NOT_FOUND, unusable};
use crate::persistence::category::management::validate_directory_slug;
use crate::persistence::creation::{Decided, Refusal};
use crate::persistence::obligations::read_standing;
use crate::persistence::{PersistenceError, Store};
use crate::scan::walk::name_of;
use crate::specification::ALLOCATION_OVERHEAD;
use crate::text::nfc;

pub const CATEGORY_INVALID: &str = "CATEGORY_INVALID";
pub const CATEGORY_DISABLED: &str = "CATEGORY_DISABLED";
pub const CATEGORY_EMPTY: &str = "CATEGORY_EMPTY";
/// The order does not name every asset of the category exactly once, or an
/// asset is selected that is none of them.
pub const ORDER_INVALID: &str = "ORDER_INVALID";
/// What was reviewed is not what is there now.
pub const STALE_PLAN: &str = "STALE_PLAN";

/// The code of an asset of the category that is not among the selected.
pub const UNSELECTED: &str = "unselected";
pub const MISSING: &str = "missing";

#[derive(Debug, PartialEq, Eq)]
pub struct AskedNumbering {
    pub category: i64,
    /// Whose files alone are renamed; none: all of the category.
    pub selected: Option<Vec<i64>>,
    /// The signature of the review that is applied.
    pub reviewed: Option<String>,
}

impl AskedNumbering {
    /// What the job holds of `count` assets beside what any renaming does,
    /// `recorded` being the bytes of the paths and names they are recorded
    /// under.
    pub(super) fn held_bytes(&self, count: u64, recorded: u64) -> u64 {
        // Composed and in lower case, a text takes at most four and a half times
        // its bytes, and a name that was found usable at most twice its limit.
        let each = 2 * super::NAME_BYTES as u64 + 4 * ALLOCATION_OVERHEAD + 192;
        5 * recorded + count * each
    }
}

/// What an Auto Rename was decided from.
#[derive(Debug)]
pub struct Numbering {
    category: i64,
    /// The category's assets, in the order they are numbered in.
    order: Vec<i64>,
    /// Whether only selected files are renamed, all of them though they may be.
    pub selecting: bool,
    /// What every new name begins with; none where the project's slug cannot
    /// be part of a name.
    pub stem: Option<String>,
    /// What the records said, told by one digest.
    pub records: [u8; 32],
}

/// Everything a review depends on, one text or number after another.
pub struct Written(Sha256);

impl Written {
    pub fn new(domain: &str) -> Written {
        let mut written = Written(Sha256::new());
        written.text(domain);
        written
    }

    pub fn number(&mut self, number: i128) {
        self.0.update(number.to_le_bytes());
    }

    pub fn text(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        self.number(bytes.len() as i128);
        self.0.update(bytes);
    }

    pub fn end(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

/// Whether a project's slug can be part of a name: words of letters and digits,
/// joined by one hyphen or underscore each.
fn slug_component(slug: &str) -> bool {
    slug.split(['-', '_']).all(|word| !word.is_empty() && word.chars().all(char::is_alphanumeric))
}

/// What the records say now.
struct Recorded {
    /// The project's directory and the token of its established ownership.
    directory: Option<String>,
    owner: Option<String>,
    stem: Option<String>,
    records: [u8; 32],
    /// The order names every asset of the category exactly once.
    complete: bool,
}

/// Reads what the numbering of `order` depends on, and hands `each` every asset
/// of it with whether it is present, in that order. An `order` that is not
/// `complete` is read only as far as that takes to tell.
fn recorded(
    conn: &Connection,
    (project, category): (i64, i64),
    order: &[i64],
    mut each: impl FnMut(i64, String, bool),
) -> Result<Decided<Recorded>, PersistenceError> {
    let refuse = |code| Ok(Err(Refusal::code(code)));
    let Some(standing) = read_standing(conn, project)? else { return refuse(PROJECT_NOT_FOUND) };
    if standing.archived {
        return refuse(PROJECT_ARCHIVED);
    }
    let of_project: Option<String> = conn.query_row("SELECT slug FROM projects WHERE id = ?1", [project], |row| row.get(0))?;
    let found: Option<(String, String, i64, bool)> = conn
        .query_row(
            "SELECT display_name, directory_slug, display_order, enabled = 1 FROM project_asset_categories WHERE project_id = ?1 AND id = ?2",
            [project, category],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((name, slug, place, enabled)) = found else { return refuse(CATEGORY_INVALID) };
    if !enabled {
        return refuse(CATEGORY_DISABLED);
    }
    if validate_directory_slug(&slug).is_some() || unusable(&slug) {
        return refuse(CATEGORY_INVALID);
    }
    let count: i64 =
        conn.query_row("SELECT count(*) FROM assets WHERE project_id = ?1 AND category_id = ?2", [project, category], |row| row.get(0))?;
    if count == 0 {
        return refuse(CATEGORY_EMPTY);
    }
    let mut written = Written::new("creatorcrate.auto-rename-records.v1");
    written.number(project.into());
    for text in [&of_project, &standing.directory, &standing.owner] {
        written.number(text.is_some().into());
        written.text(text.as_deref().unwrap_or_default());
    }
    written.number(category.into());
    written.text(&name);
    written.text(&slug);
    written.number(place.into());
    written.number(count.into());
    let mut complete = order.len() as i64 == count;
    let mut find = conn.prepare(
        "SELECT CASE WHEN octet_length(relative_path) <= ?4 THEN relative_path ELSE '' END, filename, coalesce(nested_path, ''), is_present = 1
         FROM assets WHERE id = ?1 AND project_id = ?2 AND category_id = ?3",
    )?;
    for asset in order.iter().take_while(|_| complete) {
        let mut rows = find.query(params![asset, project, category, PATH_BYTES as i64])?;
        let Some(row) = rows.next()? else {
            complete = false;
            break;
        };
        let (path, present): (String, bool) = (row.get(0)?, row.get(3)?);
        if path.is_empty() {
            return Err(PersistenceError::Conflict("an asset is recorded under a path no file can have".to_owned()));
        }
        written.number((*asset).into());
        written.text(&path);
        for column in [1, 2] {
            written.text(row.get_ref(column)?.as_str().map_err(rusqlite::Error::from)?);
        }
        written.number(present.into());
        each(*asset, path, present);
    }
    let of_project = of_project.map(|slug| nfc(&slug).into_owned()).filter(|slug| slug_component(slug));
    Ok(Ok(Recorded {
        directory: standing.directory,
        owner: standing.owner,
        stem: of_project.map(|of_project| format!("{of_project}-{slug}-")),
        records: written.end(),
        complete,
    }))
}

/// Decides the numbering `asked` as far as the records tell it. The new names
/// depend on which files are there, so its members have none yet.
pub(super) fn plan(conn: &Connection, asked: &AskedBatch, numbering: &AskedNumbering) -> Result<Decided<PlannedBatch>, PersistenceError> {
    let count = asked.assets.len();
    let mut ids = asked.assets.clone();
    ids.sort_unstable();
    let distinct = !ids.windows(2).any(|pair| pair[0] == pair[1]);
    let mut selected = numbering.selected.clone();
    if let Some(selected) = &mut selected {
        selected.sort_unstable();
    }
    let chosen = selected.as_ref().is_none_or(|selected| {
        !selected.is_empty() && !selected.windows(2).any(|pair| pair[0] == pair[1]) && selected.iter().all(|asset| ids.binary_search(asset).is_ok())
    });
    drop(ids);
    let mut members = Vec::with_capacity(count);
    let mut codes = Vec::with_capacity(count);
    // One that is named twice is not looked for twice.
    let order: &[i64] = if distinct { &asked.assets } else { &[] };
    let read = recorded(conn, (asked.project, numbering.category), order, |asset, from, present| {
        codes.push(if selected.as_ref().is_some_and(|selected| selected.binary_search(&asset).is_err()) {
            Some(UNSELECTED)
        } else {
            (!present).then_some(MISSING)
        });
        members.push(Member::numbered(asset, from, numbering.category));
    })?;
    let Recorded { directory, owner, stem, records, complete } = match read {
        Ok(read) => read,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let Some(directory) = directory else { return Ok(Ok(PlannedBatch::Unowned { directory: false })) };
    let Some(owner) = owner else { return Ok(Ok(PlannedBatch::Unowned { directory: true })) };
    if !complete || !chosen {
        return Ok(Ok(PlannedBatch::Refused { directory, owner, code: ORDER_INVALID }));
    }
    let numbering = Numbering { category: numbering.category, order: asked.assets.clone(), selecting: selected.is_some(), stem, records };
    Ok(Ok(PlannedBatch::Numbered { directory, owner, members, codes, numbering }))
}

/// Whether `name` may begin as `stem` does, so that nothing else has to be
/// compared any further.
pub fn begins(name: &str, stem: &str) -> bool {
    match name.as_bytes().get(..stem.len()) {
        Some(beginning) if name.is_ascii() => beginning.eq_ignore_ascii_case(stem.as_bytes()),
        // Its bytes tell nothing before it is composed.
        _ => !name.is_ascii(),
    }
}

impl Numbering {
    /// Whether the records still say what `batch`, which is numbered so, was
    /// reviewed with, and no other asset is recorded under one of its new
    /// names in any case.
    pub(super) fn holds(&self, conn: &Connection, batch: &Batched) -> Result<bool, PersistenceError> {
        match recorded(conn, (batch.project, self.category), &self.order, |_, _, _| {})? {
            Ok(now) if now.complete && now.records == self.records => {}
            _ => return Ok(false),
        }
        let mut free = true;
        names(conn, batch.project, |asset, path| {
            if self.stem.as_ref().is_some_and(|stem| begins(name_of(path), stem)) && !batch.has(asset) {
                free &= !batch.run(path, false, |_, new| new);
            }
        })?;
        Ok(free)
    }
}

/// Hands `each` every asset of `project` and the path it is recorded under.
fn names(conn: &Connection, project: i64, mut each: impl FnMut(i64, &str)) -> Result<(), PersistenceError> {
    let mut paths = conn.prepare("SELECT id, relative_path FROM assets WHERE project_id = ?1")?;
    let mut rows = paths.query([project])?;
    while let Some(row) = rows.next()? {
        each(row.get(0)?, row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?);
    }
    Ok(())
}

impl Store {
    /// Hands `each` every asset of `project` and the path it is recorded under.
    pub fn asset_names(&self, project: i64, each: impl FnMut(i64, &str)) -> Result<(), PersistenceError> {
        names(&self.conn, project, each)
    }
}
