//! The Pages of the Notes: their text and connections to projects and assets,
//! the revisions kept of them, where they are and in what order, and the
//! notes a project shows as related to it. Their deletion and its Undo are
//! [`undo`]'s.
//!
//! **Where a Page is.** Directly in a Book, or in one of its Chapters
//! ([`Container`]). `notes.sort_order` is its position there; a Page directly
//! in a Book also has its place among the Book's mixed contents
//! (`super::books`), which is the order shown. The two change together.
//!
//! **Texts** have no small bound, so none is read here to be compared, kept as
//! a revision or restored from one: SQLite does that among its own rows. What
//! a submitted text takes is its request's.
//!
//! **Revisions.** A save that changes something keeps the Page as it was
//! before it, then drops what exceeds the number of revisions to keep. One
//! that changes nothing writes nothing. Restoring a revision is such a save.
//!
//! **Related notes** of a project are those connected to it or to an asset of
//! it, each once: first those given a place of their own for that project
//! (`project_related_note_order`), then the others in the order of the shelf.
//! A place whose Page is no longer related has no effect.
//!
//! Each decision is made and written in the caller's one transaction, in the
//! application's own order of checks and with its messages.

use rusqlite::{Connection, OptionalExtension, params};

use super::books::{self, Item, Ordered, permutes, write_rows};
use super::category::management::{MAX_SAFE_INTEGER, js_trim};
use super::creation::{Claims, Decided, FieldMessage, Refusal};
use super::defaults::Submitted;
use super::records::Write;
use super::settings::{DEFAULT_NOTE_REVISIONS, NOTE_REVISIONS_KEY, revisions};
use super::{PersistenceError, Store};
use crate::reads::snapshot::{Halt, Snapshot};

pub mod undo;

/// The refusals a keyed creation's receipt keeps are among these and those of
/// `super::books`.
pub const NOTE_INVALID: &str = "NOTE_INVALID";
pub const BOOK_CHAPTER_MISMATCH: &str = "BOOK_CHAPTER_MISMATCH";
/// Of the project a note is created for, or whose related notes are ordered.
pub const PROJECT_NOT_FOUND: &str = "PROJECT_NOT_FOUND";
pub const NOTE_NOT_FOUND: &str = "NOTE_NOT_FOUND";
pub const REVISION_NOT_FOUND: &str = "NOTE_REVISION_NOT_FOUND";
pub const REVISION_MALFORMED: &str = "MALFORMED_REVISION";
/// A project or an asset the revision was connected to no longer exists.
pub const REVISION_UNAVAILABLE: &str = "REVISION_ASSOCIATION_UNAVAILABLE";
/// What a Book holds is not in order itself, so no order is given to it.
pub const HIERARCHY_DAMAGED: &str = "HIERARCHY_INTEGRITY";
pub const HIERARCHY_INVALID: &str = "HIERARCHY_INVALID";
/// It is another than the order was made from.
pub const HIERARCHY_STALE: &str = "HIERARCHY_STALE";
pub const RELATED_ORDER_INVALID: &str = "RELATED_NOTES_ORDER_INVALID";
pub const RELATED_ORDER_STALE: &str = "RELATED_NOTES_ORDER_STALE";

/// The records of the Page reads, after the Book reads' own.
pub mod tag {
    /// A Page: id, its Book, its Chapter or null, title, text or null if it
    /// was not asked for, position, created, updated.
    pub const NOTE: u8 = 80;
    /// A project the Page or revision told before is connected to: its id;
    /// of a revision, also whether it exists.
    pub const NOTE_PROJECT: u8 = 81;
    /// Likewise an asset; of a related note, one of that project.
    pub const NOTE_ASSET: u8 = 82;
    /// What the read is about exists: its id.
    pub const FOUND: u8 = 83;
    /// A revision in the list of its Page: id, created.
    pub const REVISION: u8 = 84;
    /// A revision: id, its Page, title, text, the Page's last change it had,
    /// created, whether its connections can be read.
    pub const REVISION_TEXT: u8 = 85;
    /// A place in a Book's hierarchy: `chapter`, `page` (directly in the
    /// Book) or `inner` (in the Chapter told before), and an id.
    pub const PLACE: u8 = 86;
    /// Why the hierarchy cannot be told.
    pub const DAMAGE: u8 = 87;
    /// A deleted Page: the deletion's id, the Page, its Book, its Chapter or
    /// null, created, expires, restored or null, `available`, `restored` or
    /// `expired`, why it cannot be undone or null, title or null.
    pub const DELETION: u8 = 88;
    /// The Page told next is the one this operation created.
    pub const CREATED_BY: u8 = 89;
    /// Whether the related note told before is connected to the project
    /// itself.
    pub const LINKED: u8 = 90;
}

/// A Page without its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub id: i64,
    pub book_id: i64,
    pub chapter_id: Option<i64>,
    pub title: String,
    pub sort_order: i64,
    pub created_at: String,
    pub updated_at: String,
}

const PAGE_COLUMNS: &str = "id, book_id, chapter_id, title, sort_order, created_at, updated_at";
const NOTE_COLUMNS: &str = "n.id, n.book_id, n.chapter_id, n.title, CASE WHEN ?2 THEN n.content END, n.sort_order, n.created_at, n.updated_at";
/// The order of every Page: that of the shelf, of a Book's Chapters among
/// themselves, then the Pages outside any.
const SHELF_ORDER: &str = "b.sort_order, b.id, n.chapter_id IS NULL, c.sort_order, c.id, n.sort_order, n.id";
/// What is related to the project `?1`, in its order.
const RELATED: &str = "FROM (SELECT note_id FROM note_projects WHERE project_id = ?1
          UNION SELECT na.note_id FROM assets a JOIN note_assets na ON na.asset_id = a.id WHERE a.project_id = ?1) AS related
     JOIN notes n ON n.id = related.note_id
     JOIN books b ON b.id = n.book_id
     LEFT JOIN chapters c ON c.id = n.chapter_id
     LEFT JOIN project_related_note_order place ON place.project_id = ?1 AND place.note_id = n.id";
const RELATED_ORDER: &str = "place.sort_order IS NULL, place.sort_order";
/// A Book's hierarchy in order: an entry of its contents, once for each Page
/// of a Chapter, or once.
const HIERARCHY: &str = "SELECT m.item_type, m.item_id, n.id FROM book_contents m
     LEFT JOIN notes n ON m.item_type = 'chapter' AND n.chapter_id = m.item_id
     WHERE m.book_id = ?1 ORDER BY m.sort_order, n.sort_order, n.id";

fn page_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Page> {
    Ok(Page {
        id: row.get(0)?,
        book_id: row.get(1)?,
        chapter_id: row.get(2)?,
        title: row.get(3)?,
        sort_order: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

/// The Page `id` that `operation_id` created, while it exists.
pub(super) fn created_page(conn: &Connection, id: i64, operation_id: &str) -> rusqlite::Result<Option<Page>> {
    conn.query_row(
        &format!(
            "SELECT {PAGE_COLUMNS} FROM notes
             WHERE id = (SELECT note_id FROM note_creation_operations WHERE note_id = ?1 AND operation_id = ?2)"
        ),
        params![id, operation_id],
        page_row,
    )
    .optional()
}

/// What a Page is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    /// Directly.
    Book(i64),
    Chapter(i64),
}

impl Container {
    /// Which Pages are in it, and the id that condition names.
    fn holds(self) -> (&'static str, i64) {
        match self {
            Container::Book(id) => ("book_id = ?1 AND chapter_id IS NULL", id),
            Container::Chapter(id) => ("chapter_id = ?1", id),
        }
    }
}

impl Page {
    pub fn container(&self) -> Container {
        self.chapter_id.map_or(Container::Book(self.book_id), Container::Chapter)
    }
}

/// The ids of projects or assets, as submitted.
#[derive(Debug, PartialEq, Eq)]
pub enum Ids {
    Given(Vec<i64>),
    /// Not a list.
    Unlisted,
    /// A list of something else.
    Malformed,
}

/// What a save submits; what is absent keeps its value.
#[derive(Debug)]
pub struct Change {
    pub title: Option<Submitted>,
    pub content: Option<Submitted>,
    pub projects: Option<Ids>,
    pub assets: Option<Ids>,
}

/// Values a Page is given, checked; what is `None` keeps its value unless
/// `revision` names a revision to take text and connections from.
#[derive(Default)]
struct Values<'a> {
    title: Option<&'a str>,
    content: Option<&'a str>,
    revision: Option<i64>,
    /// JSON arrays of ids.
    projects: Option<String>,
    assets: Option<String>,
}

const NEW_CONTENT: &str = "COALESCE(?3, (SELECT content FROM note_revisions WHERE id = ?4), content)";

/// One kind of connection: its table and column, what it names, and where a
/// revision keeps it.
struct Connected {
    table: &'static str,
    column: &'static str,
    of: &'static str,
    kept: &'static str,
}

const PROJECTS: Connected = Connected { table: "note_projects", column: "project_id", of: "projects", kept: "project_ids_json" };
const ASSETS: Connected = Connected { table: "note_assets", column: "asset_id", of: "assets", kept: "asset_ids_json" };

/// Where a moved Page was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    pub page: Page,
    pub from_book: i64,
    pub from_chapter: Option<i64>,
}

/// A place in a Book's hierarchy; told in order, they are all of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Chapter(i64),
    /// A Page directly in the Book.
    Page(i64),
    /// A Page of the Chapter before it.
    Inner(i64),
}

impl Place {
    fn item(self) -> Item {
        match self {
            Place::Chapter(id) => Item::Chapter(id),
            Place::Page(id) | Place::Inner(id) => Item::Page(id),
        }
    }

    fn name(self) -> (&'static str, i64) {
        match self {
            Place::Chapter(id) => ("chapter", id),
            Place::Page(id) => ("page", id),
            Place::Inner(id) => ("inner", id),
        }
    }
}

/// Each place of the Book's hierarchy in order, until `each` returns false.
fn each_place<E: From<rusqlite::Error>>(conn: &Connection, book: i64, mut each: impl FnMut(Place) -> Result<bool, E>) -> Result<(), E> {
    let mut statement = conn.prepare(HIERARCHY)?;
    let mut rows = statement.query([book])?;
    let mut last = None;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(1)?;
        if row.get_ref(0).map_err(E::from)?.as_str().map_err(rusqlite::Error::from)? != "chapter" {
            if !each(Place::Page(id))? {
                return Ok(());
            }
            continue;
        }
        if last.replace(id) != Some(id) && !each(Place::Chapter(id))? {
            return Ok(());
        }
        if let Some(page) = row.get(2)?
            && !each(Place::Inner(page))?
        {
            return Ok(());
        }
    }
    Ok(())
}

/// Why what the Book holds has no order that could be told or given: it is
/// never repaired by reading or ordering it.
fn damage(conn: &Connection, book: i64) -> rusqlite::Result<Option<&'static str>> {
    let found: i64 = conn.query_row(
        "SELECT CASE
           WHEN EXISTS (SELECT 1 FROM notes n LEFT JOIN chapters c ON c.id = n.chapter_id
                        WHERE n.chapter_id IS NOT NULL AND (n.book_id = ?1 OR c.book_id = ?1) AND c.book_id IS NOT n.book_id) THEN 1
           WHEN EXISTS (SELECT 1 FROM book_contents m WHERE m.book_id = ?1 AND (m.sort_order < 0 OR NOT CASE m.item_type
                          WHEN 'chapter' THEN EXISTS (SELECT 1 FROM chapters c WHERE c.id = m.item_id AND c.book_id = ?1)
                          ELSE EXISTS (SELECT 1 FROM notes n WHERE n.id = m.item_id AND n.book_id = ?1 AND n.chapter_id IS NULL) END)) THEN 2
           WHEN (SELECT COUNT(*) FROM book_contents WHERE book_id = ?1)
                <> (SELECT COUNT(*) FROM chapters WHERE book_id = ?1)
                 + (SELECT COUNT(*) FROM notes WHERE book_id = ?1 AND chapter_id IS NULL) THEN 3
           ELSE 0 END",
        [book],
        |row| row.get(0),
    )?;
    Ok(match found {
        1 => Some("A Page is in a Chapter that is missing or another Book's."),
        2 => Some("The Book's contents name something that is not directly in it."),
        3 => Some("The Book's contents do not name everything directly in it."),
        _ => None,
    })
}

/// Ids as a JSON array, which SQLite reads as rows.
fn id_list(ids: &[i64]) -> String {
    use std::fmt::Write as _;
    let mut list = String::with_capacity(2 + 17 * ids.len());
    list.push('[');
    for (at, id) in ids.iter().enumerate() {
        if at > 0 {
            list.push(',');
        }
        let _ = write!(list, "{id}");
    }
    list.push(']');
    list
}

/// Submitted ids as [`id_list`], or their message.
fn listed(ids: &Ids, field: &str) -> Result<String, String> {
    match ids {
        Ids::Given(ids) => Ok(id_list(ids)),
        Ids::Unlisted => Err(format!("{field} must be an array.")),
        Ids::Malformed => Err(format!("{field} must contain positive integer IDs.")),
    }
}

/// `result`'s value; its message is kept for `field`.
fn checked<T>(result: Result<T, String>, field: &'static str, errors: &mut Vec<FieldMessage>) -> Option<T> {
    result.map_err(|message| errors.push(FieldMessage { field, message })).ok()
}

impl Write<'_> {
    fn page(&self, id: i64) -> Result<Option<Page>, PersistenceError> {
        Ok(self.conn.query_row(&format!("SELECT {PAGE_COLUMNS} FROM notes WHERE id = ?1"), [id], page_row).optional()?)
    }

    /// A message for the first of the listed ids that names nothing.
    fn check_connected(
        &self,
        connected: &Connected,
        ids: Option<&String>,
        (field, label): (&'static str, &str),
        errors: &mut Vec<FieldMessage>,
    ) -> Result<(), PersistenceError> {
        let Some(ids) = ids else { return Ok(()) };
        let missing: Option<i64> = self
            .conn
            .query_row(
                &format!("SELECT value FROM json_each(?1) WHERE value NOT IN (SELECT id FROM {}) ORDER BY key LIMIT 1", connected.of),
                [ids],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = missing {
            errors.push(FieldMessage { field, message: format!("{label} {id} not found.") });
        }
        Ok(())
    }

    fn check_connections(
        &self,
        projects: Option<&String>,
        assets: Option<&String>,
        errors: &mut Vec<FieldMessage>,
    ) -> Result<(), PersistenceError> {
        self.check_connected(&PROJECTS, projects, ("projectIds", "Project"), errors)?;
        self.check_connected(&ASSETS, assets, ("assetIds", "Asset"), errors)
    }

    /// Whether `connected` of the Page is another set than its new one.
    fn reconnects(&self, page: i64, connected: &Connected, ids: Option<&String>, revision: Option<i64>) -> Result<bool, PersistenceError> {
        if ids.is_none() && revision.is_none() {
            return Ok(false);
        }
        let Connected { table, column, kept, .. } = connected;
        let current = format!("SELECT {column} FROM {table} WHERE note_id = ?1");
        let given = format!("SELECT value FROM json_each(COALESCE(?2, (SELECT {kept} FROM note_revisions WHERE id = ?3)))");
        Ok(self.conn.query_row(
            &format!("SELECT EXISTS ({current} EXCEPT {given}) OR EXISTS ({given} EXCEPT {current})"),
            params![page, ids, revision],
            |row| row.get(0),
        )?)
    }

    fn connect(&self, page: i64, connected: &Connected, ids: Option<&String>, revision: Option<i64>) -> Result<(), PersistenceError> {
        if ids.is_none() && revision.is_none() {
            return Ok(());
        }
        let Connected { table, column, kept, .. } = connected;
        let given = format!("SELECT value FROM json_each(COALESCE(?2, (SELECT {kept} FROM note_revisions WHERE id = ?3)))");
        self.conn.execute(&format!("DELETE FROM {table} WHERE note_id = ?1 AND {column} NOT IN ({given})"), params![page, ids, revision])?;
        self.conn.execute(
            &format!("INSERT INTO {table} (note_id, {column}) SELECT ?1, value FROM ({given}) WHERE true ON CONFLICT DO NOTHING"),
            params![page, ids, revision],
        )?;
        Ok(())
    }

    /// How many revisions of a Page are kept.
    fn kept_revisions(&self) -> Result<i64, PersistenceError> {
        let stored: Option<String> =
            self.conn.query_row("SELECT value FROM app_meta WHERE key = ?1", [NOTE_REVISIONS_KEY], |row| row.get(0)).optional()?;
        match stored {
            None => Ok(DEFAULT_NOTE_REVISIONS),
            Some(text) => revisions(&text)
                .ok_or_else(|| PersistenceError::Conflict("the stored number of note revisions to keep is no such number".to_owned())),
        }
    }

    /// The one save of an existing Page (see "Revisions"); whether it changed
    /// anything.
    fn save(&self, page: Page, to: &Values<'_>) -> Result<(Page, bool), PersistenceError> {
        let rewritten: bool = self.conn.query_row(
            &format!("SELECT title IS NOT COALESCE(?2, title) OR content IS NOT {NEW_CONTENT} FROM notes WHERE id = ?1"),
            params![page.id, to.title, to.content, to.revision],
            |row| row.get(0),
        )?;
        let changed = rewritten
            || self.reconnects(page.id, &PROJECTS, to.projects.as_ref(), to.revision)?
            || self.reconnects(page.id, &ASSETS, to.assets.as_ref(), to.revision)?;
        if !changed {
            return Ok((page, false));
        }
        let keep = self.kept_revisions()?;
        self.conn.execute(
            "INSERT INTO note_revisions (note_id, title, content, project_ids_json, asset_ids_json, source_updated_at)
             SELECT id, title, content,
                    (SELECT json_group_array(project_id ORDER BY project_id) FROM note_projects WHERE note_id = ?1),
                    (SELECT json_group_array(asset_id ORDER BY asset_id) FROM note_assets WHERE note_id = ?1),
                    updated_at
             FROM notes WHERE id = ?1",
            [page.id],
        )?;
        let written = self.conn.query_row(
            &format!(
                "UPDATE notes SET title = COALESCE(?2, title), content = {NEW_CONTENT}, updated_at = datetime('now')
                 WHERE id = ?1 RETURNING {PAGE_COLUMNS}"
            ),
            params![page.id, to.title, to.content, to.revision],
            page_row,
        )?;
        self.connect(page.id, &PROJECTS, to.projects.as_ref(), to.revision)?;
        self.connect(page.id, &ASSETS, to.assets.as_ref(), to.revision)?;
        self.conn.execute(
            "DELETE FROM note_revisions WHERE note_id = ?1
               AND id <= (SELECT id FROM note_revisions WHERE note_id = ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
            params![page.id, keep],
        )?;
        Ok((written, true))
    }

    /// Saves what was submitted of the Page `id`.
    pub fn update_page(&self, id: i64, change: &Change) -> Result<Decided<(Page, bool)>, PersistenceError> {
        let mut errors = Vec::new();
        let title = match &change.title {
            None => None,
            submitted => checked(books::retitled("", submitted.as_ref()), "title", &mut errors),
        };
        let content = match &change.content {
            None => None,
            Some(Submitted::One(text)) => Some(text.as_str()),
            Some(_) => checked(Err("Content must be a string.".to_owned()), "content", &mut errors),
        };
        let mut ids = |given: &Option<Ids>, field| given.as_ref().and_then(|ids| checked(listed(ids, field), field, &mut errors));
        let (projects, assets) = (ids(&change.projects, "projectIds"), ids(&change.assets, "assetIds"));
        if errors.is_empty() {
            self.check_connections(projects.as_ref(), assets.as_ref(), &mut errors)?;
        }
        if !errors.is_empty() {
            return Ok(Err(Refusal { code: NOTE_INVALID, fields: errors }));
        }
        let Some(page) = self.page(id)? else { return Ok(Err(Refusal::code(NOTE_NOT_FOUND))) };
        Ok(Ok(self.save(page, &Values { title, content, revision: None, projects, assets })?))
    }

    /// Saves the Page `id` as its revision `revision` has it, if everything
    /// that was connected to it still exists.
    pub fn restore_revision(&self, id: i64, revision: i64) -> Result<Decided<(Page, bool)>, PersistenceError> {
        let Some(page) = self.page(id)? else { return Ok(Err(Refusal::code(NOTE_NOT_FOUND))) };
        let title: Option<String> = self
            .conn
            .query_row("SELECT title FROM note_revisions WHERE note_id = ?1 AND id = ?2", [id, revision], |row| row.get(0))
            .optional()?;
        let Some(title) = title else { return Ok(Err(Refusal::code(REVISION_NOT_FOUND))) };
        if books::title(&title) != Ok(title.as_str()) || js_trim(&title) != title || !readable_connections(self.conn, revision)? {
            return Ok(Err(Refusal::code(REVISION_MALFORMED)));
        }
        let gone: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM json_each(project_ids_json) WHERE value NOT IN (SELECT id FROM projects))
                 OR EXISTS (SELECT 1 FROM json_each(asset_ids_json) WHERE value NOT IN (SELECT id FROM assets))
             FROM note_revisions WHERE id = ?1",
            [revision],
            |row| row.get(0),
        )?;
        if gone {
            return Ok(Err(Refusal::code(REVISION_UNAVAILABLE)));
        }
        Ok(Ok(self.save(page, &Values { title: Some(&title), revision: Some(revision), ..Values::default() })?))
    }

    /// Closes the gaps a Page that left `container` made.
    fn close_gaps(&self, container: Container) -> Result<(), PersistenceError> {
        let (holds, id) = container.holds();
        self.conn.execute(
            &format!(
                "UPDATE notes SET sort_order = placed.at
                 FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY sort_order, id) - 1 AS at FROM notes WHERE {holds}) AS placed
                 WHERE placed.id = notes.id AND placed.at <> notes.sort_order"
            ),
            [id],
        )?;
        Ok(())
    }

    /// The Book of `container`, or its refusal when there is no such thing.
    fn book_of(&self, container: Container) -> Result<Decided<i64>, PersistenceError> {
        Ok(match container {
            Container::Book(id) => self.book(id)?.map(|book| book.id).ok_or_else(|| Refusal::code(books::BOOK_NOT_FOUND)),
            Container::Chapter(id) => self.chapter(id)?.map(|chapter| chapter.book_id).ok_or_else(|| Refusal::code(books::CHAPTER_NOT_FOUND)),
        })
    }

    /// Puts the Page at the end of `to`, a container of `book` it is not in.
    fn relocate(&self, page: &Page, to: Container, book: i64) -> Result<Page, PersistenceError> {
        let (holds, id) = to.holds();
        let moved = self.conn.query_row(
            &format!(
                "UPDATE notes SET book_id = ?2, chapter_id = ?3,
                        sort_order = (SELECT COALESCE(MAX(sort_order) + 1, 0) FROM notes WHERE {holds})
                 WHERE id = ?4 RETURNING {PAGE_COLUMNS}"
            ),
            params![id, book, if let Container::Chapter(id) = to { Some(id) } else { None }, page.id],
            page_row,
        )?;
        self.close_gaps(page.container())?;
        if page.chapter_id.is_none() {
            self.take_out(page.book_id, Item::Page(page.id))?;
        }
        if let Container::Book(book) = to {
            self.place_last(book, Item::Page(page.id))?;
        }
        Ok(moved)
    }

    /// Moves the Page `id` to the end of `to`; where it already is, it stays.
    pub fn move_page(&self, id: i64, to: Container) -> Result<Decided<Moved>, PersistenceError> {
        let Some(page) = self.page(id)? else { return Ok(Err(Refusal::code(NOTE_NOT_FOUND))) };
        let book = match self.book_of(to)? {
            Ok(book) => book,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let (from_book, from_chapter) = (page.book_id, page.chapter_id);
        let page = if page.container() == to { page } else { self.relocate(&page, to, book)? };
        Ok(Ok(Moved { page, from_book, from_chapter }))
    }

    /// Orders the Pages of `container` among themselves.
    pub fn reorder_pages(&self, container: Container, ordered: &[i64]) -> Result<Decided<Ordered>, PersistenceError> {
        if let Err(refusal) = self.book_of(container)? {
            return Ok(Err(refusal));
        }
        let (holds, id) = container.holds();
        let current = self.current_order(ordered, &format!("SELECT id FROM notes WHERE {holds} ORDER BY sort_order, id"), [id], |row| row.get(0))?;
        let Some(current) = current.filter(|current| permutes(ordered, current)) else {
            let message = match container {
                Container::Book(_) => "Note order must contain every current direct Book Page exactly once.",
                Container::Chapter(_) => "Note order must contain every current note exactly once.",
            };
            return Ok(Err(Refusal::field(books::ORDER_INVALID, "orderedIds", message)));
        };
        self.place_pages(ordered.iter().copied().enumerate())?;
        Ok(Ok(Ordered { count: ordered.len() as i64, changed: current != ordered }))
    }

    fn place_pages(&self, placed: impl Iterator<Item = (usize, i64)>) -> Result<(), PersistenceError> {
        let mut position = self.conn.prepare("UPDATE notes SET sort_order = ?1 WHERE id = ?2")?;
        for (at, id) in placed {
            self.check_interrupted()?;
            position.execute(params![at as i64, id])?;
        }
        Ok(())
    }

    /// Whether the Book's hierarchy is exactly `places`.
    fn has_hierarchy(&self, book: i64, places: &[Place]) -> Result<bool, PersistenceError> {
        let (mut rest, mut same) = (places.iter(), true);
        each_place::<PersistenceError>(self.conn, book, |place| {
            same = rest.next() == Some(&place);
            Ok(same)
        })?;
        Ok(same && rest.next().is_none())
    }

    /// Gives everything in the Book the order `target`, made from `expected`:
    /// its contents, the Pages of its Chapters, and which of both holds a
    /// Page. Whether that is another order.
    pub fn reorder_hierarchy(&self, book: i64, expected: &[Place], target: &[Place]) -> Result<Decided<bool>, PersistenceError> {
        if self.book(book)?.is_none() {
            return Ok(Err(Refusal::code(books::BOOK_NOT_FOUND)));
        }
        if let Some(damage) = damage(self.conn, book)? {
            return Ok(Err(Refusal::field(HIERARCHY_DAMAGED, "hierarchy", damage)));
        }
        if !self.has_hierarchy(book, expected)? {
            let message = "Book hierarchy changed. Reload before changing its order.";
            return Ok(Err(Refusal::field(HIERARCHY_STALE, "hierarchy", message)));
        }
        let items = |places: &[Place]| places.iter().map(|place| place.item()).collect::<Vec<_>>();
        if !permutes(&items(target), &items(expected)) || matches!(target.first(), Some(Place::Inner(_))) {
            let message = "Target must contain every current Chapter and Page exactly once and nothing else.";
            return Ok(Err(Refusal::field(HIERARCHY_INVALID, "hierarchy", message)));
        }
        if target == expected {
            return Ok(Ok(false));
        }
        // Every Page first goes where it will be, in the order of their ids.
        for ((id, before), (_, after)) in containers(book, expected).into_iter().zip(containers(book, target)) {
            self.check_interrupted()?;
            if before != after {
                let page = self.page(id)?.ok_or_else(|| PersistenceError::Conflict(format!("Page {id} is not there to be moved")))?;
                self.relocate(&page, after, book)?;
            }
        }
        self.place_contents(book, target.iter().filter(|place| !matches!(place, Place::Inner(_))).map(|place| place.item()))?;
        let mut at = 0;
        self.place_pages(target.iter().filter_map(|place| match place {
            Place::Chapter(_) => {
                at = 0;
                None
            }
            Place::Page(_) => None,
            Place::Inner(id) => {
                at += 1;
                Some((at - 1, *id))
            }
        }))?;
        if damage(self.conn, book)?.is_some() || !self.has_hierarchy(book, target)? {
            return Err(PersistenceError::Conflict(format!("the stored hierarchy of Book {book} is not the one it was given")));
        }
        Ok(Ok(true))
    }

    /// Gives every note related to the project a place in the order `ordered`,
    /// made from `expected`; places of others are gone.
    pub fn reorder_related(&self, project: i64, expected: &[i64], ordered: &[i64]) -> Result<Decided<Ordered>, PersistenceError> {
        if !self.project_exists(project)? {
            return Ok(Err(Refusal::code(PROJECT_NOT_FOUND)));
        }
        let select = format!("SELECT n.id {RELATED} ORDER BY {RELATED_ORDER}, {SHELF_ORDER}");
        let current = |like: &[i64]| self.current_order(like, &select, [project], |row| row.get::<_, i64>(0));
        if current(expected)?.as_deref() != Some(expected) {
            return Ok(Err(Refusal::code(RELATED_ORDER_STALE)));
        }
        if !permutes(ordered, expected) {
            let message = "Note order must contain every related Note exactly once.";
            return Ok(Err(Refusal::field(RELATED_ORDER_INVALID, "orderedNoteIds", message)));
        }
        self.conn.execute("DELETE FROM project_related_note_order WHERE project_id = ?1", [project])?;
        let mut place = self.conn.prepare("INSERT INTO project_related_note_order (project_id, note_id, sort_order) VALUES (?1, ?2, ?3)")?;
        for (at, id) in ordered.iter().enumerate() {
            self.check_interrupted()?;
            place.execute(params![project, id, at as i64])?;
        }
        if current(ordered)?.as_deref() != Some(ordered) {
            return Err(PersistenceError::Conflict(format!("the stored order of the notes of project {project} is not the one it was given")));
        }
        Ok(Ok(Ordered { count: ordered.len() as i64, changed: ordered != expected }))
    }

    /// Adds a Page at the end of `container`, for a keyed creation.
    pub fn add_page(
        &self,
        container: Container,
        submitted: &str,
        content: &str,
        projects: &[i64],
        assets: &[i64],
    ) -> Result<Decided<Page>, PersistenceError> {
        let title = match books::title(submitted) {
            Ok(title) => title,
            Err(message) => return Ok(Err(Refusal::field(NOTE_INVALID, "title", message))),
        };
        let book = match self.book_of(container)? {
            Ok(book) => book,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let (projects, assets) = (id_list(projects), id_list(assets));
        let mut errors = Vec::new();
        self.check_connections(Some(&projects), Some(&assets), &mut errors)?;
        if !errors.is_empty() {
            return Ok(Err(Refusal { code: NOTE_INVALID, fields: errors }));
        }
        let (holds, id) = container.holds();
        let page = self.conn.query_row(
            &format!(
                "INSERT INTO notes (book_id, chapter_id, title, content, sort_order)
                 VALUES (?2, ?3, ?4, ?5, (SELECT COALESCE(MAX(sort_order) + 1, 0) FROM notes WHERE {holds}))
                 RETURNING {PAGE_COLUMNS}"
            ),
            params![id, book, if let Container::Chapter(id) = container { Some(id) } else { None }, title, content],
            page_row,
        )?;
        if let Container::Book(book) = container {
            self.place_last(book, Item::Page(page.id))?;
        }
        self.connect(page.id, &PROJECTS, Some(&projects), None)?;
        self.connect(page.id, &ASSETS, Some(&assets), None)?;
        Ok(Ok(page))
    }

    /// Adds a Page for the project `host`, connected to it and to assets of
    /// its own, for a keyed creation. With both a Book and a Chapter, the
    /// Chapter is the Book's.
    pub fn add_project_page(
        &self,
        host: i64,
        (book, chapter): (Option<i64>, Option<i64>),
        title: &str,
        content: &str,
        assets: &[i64],
    ) -> Result<Decided<Page>, PersistenceError> {
        if !self.project_exists(host)? {
            return Ok(Err(Refusal::code(PROJECT_NOT_FOUND)));
        }
        let foreign: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM assets WHERE id IN (SELECT value FROM json_each(?1)) AND project_id <> ?2 ORDER BY id LIMIT 1",
                params![id_list(assets), host],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = foreign {
            return Ok(Err(Refusal::field(NOTE_INVALID, "assetIds", format!("Asset {id} does not belong to this project."))));
        }
        let container = match (book, chapter) {
            (Some(book), Some(chapter)) => {
                if let Err(message) = books::title(title) {
                    return Ok(Err(Refusal::field(NOTE_INVALID, "title", message)));
                }
                if self.book(book)?.is_none() {
                    return Ok(Err(Refusal::code(books::BOOK_NOT_FOUND)));
                }
                match self.chapter(chapter)? {
                    None => return Ok(Err(Refusal::code(books::CHAPTER_NOT_FOUND))),
                    Some(found) if found.book_id != book => {
                        let message = format!("Chapter {chapter} belongs to Book {}, not Book {book}.", found.book_id);
                        return Ok(Err(Refusal::field(BOOK_CHAPTER_MISMATCH, "chapterId", message)));
                    }
                    Some(_) => Container::Chapter(chapter),
                }
            }
            (_, Some(chapter)) => Container::Chapter(chapter),
            (Some(book), None) => Container::Book(book),
            (None, None) => return Err(PersistenceError::Conflict("a note is created in a Book or a Chapter".to_owned())),
        };
        self.add_page(container, title, content, &[host], assets)
    }

    /// Records the Page `id` as what the operation of `claims` created.
    pub fn record_created_page(&self, id: i64, claims: &Claims) -> Result<(), PersistenceError> {
        self.conn
            .execute("INSERT INTO note_creation_operations (note_id, operation_id) VALUES (?1, ?2)", params![id, claims.operation_id()])?;
        Ok(())
    }
}

/// Whether what the revision keeps of its connections is two lists of ids, no
/// id twice in one. Every revision is written with them ascending, but older
/// ones hold them in the order they were connected in, which says nothing.
fn readable_connections(conn: &Connection, revision: i64) -> rusqlite::Result<bool> {
    let readable = |kept: &str| {
        format!(
            "CASE WHEN json_valid({kept}) THEN json_type({kept}) = 'array' AND NOT EXISTS (
               SELECT 1 FROM (SELECT type, value, LAG(value, 1, 0) OVER (ORDER BY value) AS before FROM json_each({kept}))
               WHERE type <> 'integer' OR value <= before OR value > {MAX_SAFE_INTEGER}) ELSE 0 END"
        )
    };
    conn.query_row(
        &format!("SELECT {} AND {} FROM note_revisions WHERE id = ?1", readable("project_ids_json"), readable("asset_ids_json")),
        [revision],
        |row| row.get(0),
    )
}

/// What holds each Page of `places`, by the Pages' ids.
fn containers(book: i64, places: &[Place]) -> Vec<(i64, Container)> {
    let mut within = Container::Book(book);
    let mut held = Vec::with_capacity(places.len());
    for place in places {
        match place {
            Place::Chapter(id) => within = Container::Chapter(*id),
            Place::Page(id) => held.push((*id, Container::Book(book))),
            Place::Inner(id) => held.push((*id, within)),
        }
    }
    held.sort_unstable_by_key(|(id, _)| *id);
    held
}

/// Which Pages a read lists.
#[derive(Clone, Copy, Debug)]
pub enum Listed {
    /// Every one, in the order of the shelf.
    All,
    Of(Container),
    /// Those of the Book and of its Chapters, by id.
    Within(i64),
}

impl Store {
    fn found(&self, out: &mut Snapshot<'_>, table: &str, id: i64) -> Result<bool, Halt> {
        let found: bool = self.conn.query_row(&format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE id = ?1)"), [id], |row| row.get(0))?;
        if found {
            out.numbers(tag::FOUND, &[id])?;
        }
        Ok(found)
    }

    fn browse_connections(&self, out: &mut Snapshot<'_>, page: i64) -> Result<(), Halt> {
        for (kind, connected) in [(tag::NOTE_PROJECT, PROJECTS), (tag::NOTE_ASSET, ASSETS)] {
            let Connected { table, column, .. } = connected;
            write_rows(out, kind, &mut self.conn.prepare(&format!("SELECT {column} FROM {table} WHERE note_id = ?1 ORDER BY {column}"))?, [page])?;
        }
        Ok(())
    }

    /// One Page with its text and connections.
    pub fn browse_page(&self, out: &mut Snapshot<'_>, page: i64) -> Result<(), Halt> {
        write_rows(out, tag::NOTE, &mut self.conn.prepare(&format!("SELECT {NOTE_COLUMNS} FROM notes n WHERE n.id = ?1"))?, params![page, true])?;
        self.browse_connections(out, page)
    }

    /// Pages, with their texts if `texts`, after what they are in, if that
    /// was named and exists.
    pub fn browse_pages(&self, out: &mut Snapshot<'_>, listed: Listed, texts: bool) -> Result<(), Halt> {
        let (table, id, rest) = match listed {
            Listed::All => {
                let select = format!(
                    "SELECT {NOTE_COLUMNS} FROM notes n JOIN books b ON b.id = n.book_id LEFT JOIN chapters c ON c.id = n.chapter_id
                     WHERE ?1 IS NULL ORDER BY {SHELF_ORDER}"
                );
                return write_rows(out, tag::NOTE, &mut self.conn.prepare(&select)?, params![None::<i64>, texts]);
            }
            Listed::Of(Container::Chapter(id)) => ("chapters", id, "n.chapter_id = ?1 ORDER BY n.sort_order, n.id"),
            Listed::Of(Container::Book(id)) => ("books", id, "n.book_id = ?1 AND n.chapter_id IS NULL ORDER BY n.sort_order, n.id"),
            Listed::Within(id) => ("books", id, "n.book_id = ?1 ORDER BY n.id"),
        };
        if !self.found(out, table, id)? {
            return Ok(());
        }
        write_rows(out, tag::NOTE, &mut self.conn.prepare(&format!("SELECT {NOTE_COLUMNS} FROM notes n WHERE {rest}"))?, params![id, texts])
    }

    /// The Book's hierarchy, as an order is made from it and compared with it.
    pub fn browse_hierarchy(&self, out: &mut Snapshot<'_>, book: i64) -> Result<(), Halt> {
        use rusqlite::types::ValueRef;
        if !self.found(out, "books", book)? {
            return Ok(());
        }
        if let Some(damage) = damage(&self.conn, book)? {
            return out.values(tag::DAMAGE, 1, |_| Ok(ValueRef::Text(damage.as_bytes())));
        }
        each_place::<Halt>(&self.conn, book, |place| {
            let (name, id) = place.name();
            out.values(tag::PLACE, 2, |at| Ok(if at == 0 { ValueRef::Text(name.as_bytes()) } else { ValueRef::Integer(id) }))?;
            Ok(true)
        })
    }

    /// The notes related to the project in their order, each with whether it
    /// is connected to the project itself and to which of its assets.
    pub fn browse_related(&self, out: &mut Snapshot<'_>, project: i64, texts: bool) -> Result<(), Halt> {
        if !self.found(out, "projects", project)? {
            return Ok(());
        }
        let mut linked = self.conn.prepare("SELECT EXISTS (SELECT 1 FROM note_projects WHERE note_id = ?1 AND project_id = ?2)")?;
        let mut assets = self.conn.prepare(
            "SELECT na.asset_id FROM note_assets na JOIN assets a ON a.id = na.asset_id
             WHERE na.note_id = ?1 AND a.project_id = ?2 ORDER BY na.asset_id",
        )?;
        let mut notes = self.conn.prepare(&format!("SELECT {NOTE_COLUMNS} {RELATED} ORDER BY {RELATED_ORDER}, {SHELF_ORDER}"))?;
        let mut rows = notes.query(params![project, texts])?;
        while let Some(row) = rows.next()? {
            out.row(tag::NOTE, row)?;
            let id: i64 = row.get(0)?;
            write_rows(out, tag::LINKED, &mut linked, [id, project])?;
            write_rows(out, tag::NOTE_ASSET, &mut assets, [id, project])?;
        }
        Ok(())
    }

    /// The Page's revisions, newest first, without what they keep.
    pub fn browse_revisions(&self, out: &mut Snapshot<'_>, page: i64) -> Result<(), Halt> {
        if !self.found(out, "notes", page)? {
            return Ok(());
        }
        let mut revisions = self.conn.prepare("SELECT id, created_at FROM note_revisions WHERE note_id = ?1 ORDER BY id DESC")?;
        write_rows(out, tag::REVISION, &mut revisions, [page])
    }

    /// One revision of the Page, and which of its connections still exist.
    pub fn browse_revision(&self, out: &mut Snapshot<'_>, page: i64, revision: i64) -> Result<(), Halt> {
        let of_page = "FROM note_revisions WHERE note_id = ?1 AND id = ?2";
        let exists: bool = self.conn.query_row(&format!("SELECT EXISTS (SELECT 1 {of_page})"), [page, revision], |row| row.get(0))?;
        if !self.found(out, "notes", page)? || !exists {
            return Ok(());
        }
        let readable = readable_connections(&self.conn, revision)?;
        let select = format!("SELECT id, note_id, title, content, source_updated_at, created_at, ?3 {of_page}");
        write_rows(out, tag::REVISION_TEXT, &mut self.conn.prepare(&select)?, params![page, revision, readable])?;
        if !readable {
            return Ok(());
        }
        for (kind, connected) in [(tag::NOTE_PROJECT, PROJECTS), (tag::NOTE_ASSET, ASSETS)] {
            let Connected { of, kept, .. } = connected;
            let select = format!(
                "SELECT e.value, EXISTS (SELECT 1 FROM {of} t WHERE t.id = e.value)
                 FROM note_revisions r, json_each(r.{kept}) e WHERE r.id = ?1 ORDER BY e.key"
            );
            write_rows(out, kind, &mut self.conn.prepare(&select)?, [revision])?;
        }
        Ok(())
    }

    /// The Pages the operations created that still exist, without their
    /// texts, with their connections.
    pub fn browse_created_pages(&self, out: &mut Snapshot<'_>, operations: &[String]) -> Result<(), Halt> {
        let select = format!("SELECT {NOTE_COLUMNS} FROM notes n WHERE n.id = (SELECT note_id FROM note_creation_operations WHERE operation_id = ?1)");
        let mut created = self.conn.prepare(&select)?;
        let mut operation = self.conn.prepare("SELECT ?1 WHERE EXISTS (SELECT 1 FROM note_creation_operations WHERE operation_id = ?1)")?;
        for id in operations {
            write_rows(out, tag::CREATED_BY, &mut operation, [id])?;
            let mut rows = created.query(params![id, false])?;
            if let Some(row) = rows.next()? {
                out.row(tag::NOTE, row)?;
                self.browse_connections(out, row.get(0)?)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
