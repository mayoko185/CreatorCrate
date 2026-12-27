//! The read of an export (`catalogue_book_export`): what is told, and how it
//! is found. Every value is written as SQLite gives it, so nothing of a Book
//! is held here.

use rusqlite::types::ValueRef;
use rusqlite::{Connection, Statement};

use super::super::Store;
use super::super::books::write_rows;
use super::super::category::management::MAX_SAFE_INTEGER;
use crate::reads::snapshot::{Halt, Snapshot};

/// The records, after those of the Page reads.
pub mod tag {
    /// How many of the Books asked for exist: told first.
    pub const EXISTING: u8 = 100;
    /// A Book: id, title, created, updated. What follows is its own.
    pub const BOOK: u8 = 101;
    /// A Chapter, in the order of the Chapters: id, title, created, updated.
    pub const CHAPTER: u8 = 102;
    /// An entry of the contents, in their order: `chapter` or `page`, its id.
    /// Its Pages follow.
    pub const ENTRY: u8 = 103;
    /// A Page: id, title, text, created, updated.
    pub const PAGE: u8 = 104;
    /// A revision of the Page before, newest first: title, text, the Page's
    /// last change it had, created.
    pub const REVISION: u8 = 105;
    /// A project the Page or revision before is connected to: slug, title,
    /// type.
    pub const PROJECT: u8 = 106;
    /// Likewise an asset: path, filename, extension and media type, then its
    /// project as above.
    pub const ASSET: u8 = 107;
    /// How many projects and assets the revision before was connected to
    /// that are gone, if any.
    pub const GONE: u8 = 108;
    /// The Book's preview settings, if it has its own: mode, count.
    pub const PREVIEW: u8 = 109;
    /// A chosen Page: its id.
    pub const CHOSEN: u8 = 110;
    /// The Book's cover: a managed image's id and media type or nulls; an
    /// asset's id, project, size, change and presence or nulls; then the
    /// asset as [`ASSET`].
    pub const COVER: u8 = 111;
    /// Why the Book cannot be told, as the last record: `contents`, `pages`,
    /// `projects`, `assets` or `preview`.
    pub const DAMAGE: u8 = 112;
}

const PAGE: &str = "id, title, content, created_at, updated_at";
const PROJECT: &str = "p.slug, p.title, p.project_type";
const ASSET: &str = "a.relative_path, a.filename, a.extension, a.mime_type, p.slug, p.title, p.project_type";

/// An entry without its Chapter or direct Page, or one of these without an
/// entry.
const CONTENTS_DAMAGED: &str = "SELECT
    EXISTS (SELECT 1 FROM chapters c WHERE c.book_id = ?1 AND NOT EXISTS (
        SELECT 1 FROM book_contents e WHERE e.book_id = ?1 AND e.item_type = 'chapter' AND e.item_id = c.id))
    OR EXISTS (SELECT 1 FROM notes n WHERE n.book_id = ?1 AND n.chapter_id IS NULL AND NOT EXISTS (
        SELECT 1 FROM book_contents e WHERE e.book_id = ?1 AND e.item_type = 'page' AND e.item_id = n.id))
    OR EXISTS (SELECT 1 FROM book_contents e WHERE e.book_id = ?1 AND NOT CASE e.item_type
        WHEN 'chapter' THEN EXISTS (SELECT 1 FROM chapters c WHERE c.id = e.item_id AND c.book_id = ?1)
        ELSE EXISTS (SELECT 1 FROM notes n WHERE n.id = e.item_id AND n.book_id = ?1 AND n.chapter_id IS NULL) END)";
/// A Page in a Chapter that is not the Book's.
const PAGES_DAMAGED: &str = "SELECT EXISTS (SELECT 1 FROM notes n WHERE n.book_id = ?1 AND n.chapter_id IS NOT NULL
    AND NOT EXISTS (SELECT 1 FROM chapters c WHERE c.id = n.chapter_id AND c.book_id = ?1))";
const PREVIEW_DAMAGED: &str = "SELECT EXISTS (SELECT 1 FROM book_page_preview_pages c WHERE c.book_id = ?1
    AND NOT EXISTS (SELECT 1 FROM notes n WHERE n.id = c.page_id AND n.book_id = ?1))";

/// What a revision keeps of the projects, or of the assets, it was connected
/// to: a list of ids, in no order and maybe repeated.
struct Kept<'c> {
    readable: Statement<'c>,
    found: Statement<'c>,
    gone: Statement<'c>,
}

impl<'c> Kept<'c> {
    fn of(conn: &'c Connection, column: &str, table: &str, found: &str) -> rusqlite::Result<Kept<'c>> {
        let ids = format!("(SELECT DISTINCT e.value AS id FROM note_revisions r, json_each(r.{column}) e WHERE r.id = ?1) k");
        Ok(Kept {
            readable: conn.prepare(&format!(
                "SELECT CASE WHEN json_valid({column}) THEN json_type({column}) = 'array' AND NOT EXISTS (
                     SELECT 1 FROM json_each({column}) WHERE type <> 'integer' OR value NOT BETWEEN 1 AND {MAX_SAFE_INTEGER}) ELSE 0 END
                 FROM note_revisions WHERE id = ?1"
            ))?,
            found: conn.prepare(&format!("SELECT {found} JOIN {ids} ON k.id = {} ORDER BY k.id", if table == "projects" { "p.id" } else { "a.id" }))?,
            gone: conn.prepare(&format!("SELECT COUNT(*) FROM {ids} WHERE NOT EXISTS (SELECT 1 FROM {table} t WHERE t.id = k.id)"))?,
        })
    }
}

/// Whether everything asked for could be told, or what is damaged.
type Told = Result<Result<(), &'static str>, Halt>;

/// What tells a Page.
struct Pages<'c> {
    projects: Statement<'c>,
    assets: Statement<'c>,
    revisions: Statement<'c>,
    kept: [(Kept<'c>, u8, &'static str); 2],
}

impl<'c> Pages<'c> {
    fn of(conn: &'c Connection) -> rusqlite::Result<Pages<'c>> {
        let project = format!("{PROJECT} FROM projects p");
        let asset = format!("{ASSET} FROM assets a JOIN projects p ON p.id = a.project_id");
        Ok(Pages {
            projects: conn
                .prepare(&format!("SELECT {project} JOIN note_projects l ON l.project_id = p.id WHERE l.note_id = ?1 ORDER BY p.id"))?,
            assets: conn.prepare(&format!("SELECT {asset} JOIN note_assets l ON l.asset_id = a.id WHERE l.note_id = ?1 ORDER BY a.id"))?,
            revisions: conn
                .prepare("SELECT title, content, source_updated_at, created_at, id FROM note_revisions WHERE note_id = ?1 ORDER BY id DESC")?,
            kept: [
                (Kept::of(conn, "project_ids_json", "projects", &project)?, tag::PROJECT, "projects"),
                (Kept::of(conn, "asset_ids_json", "assets", &asset)?, tag::ASSET, "assets"),
            ],
        })
    }

    /// The Page `row`, its connections and its revisions with theirs.
    fn tell(&mut self, out: &mut Snapshot<'_>, row: &rusqlite::Row<'_>) -> Told {
        out.row(tag::PAGE, row)?;
        let page: i64 = row.get(0)?;
        write_rows(out, tag::PROJECT, &mut self.projects, [page])?;
        write_rows(out, tag::ASSET, &mut self.assets, [page])?;
        let mut revisions = self.revisions.query([page])?;
        while let Some(row) = revisions.next()? {
            out.values(tag::REVISION, 4, |column| row.get_ref(column))?;
            let revision: i64 = row.get(4)?;
            let mut gone = [0; 2];
            for ((kept, kind, damage), gone) in self.kept.iter_mut().zip(&mut gone) {
                if !kept.readable.query_row([revision], |row| row.get(0))? {
                    return Ok(Err(*damage));
                }
                write_rows(out, *kind, &mut kept.found, [revision])?;
                *gone = kept.gone.query_row([revision], |row| row.get(0))?;
            }
            if gone != [0; 2] {
                out.numbers(tag::GONE, &gone)?;
            }
        }
        Ok(Ok(()))
    }
}

impl Store {
    /// Those of `books` that exist, in the order of the shelf, whole.
    pub fn browse_export(&self, out: &mut Snapshot<'_>, books: &[i64]) -> Result<(), Halt> {
        let conn = &self.conn;
        let asked = serde_json::Value::from(books).to_string();
        let among = "FROM books WHERE id IN (SELECT value FROM json_each(?1))";
        let existing = conn.query_row(&format!("SELECT COUNT(*) {among}"), [&asked], |row| row.get(0))?;
        out.numbers(tag::EXISTING, &[existing])?;

        let mut pages = Pages::of(conn)?;
        let mut contents_damaged = conn.prepare(CONTENTS_DAMAGED)?;
        let mut pages_damaged = conn.prepare(PAGES_DAMAGED)?;
        let mut preview_damaged = conn.prepare(PREVIEW_DAMAGED)?;
        let mut chapters = conn.prepare("SELECT id, title, created_at, updated_at FROM chapters WHERE book_id = ?1 ORDER BY sort_order, id")?;
        let mut contents = conn.prepare("SELECT item_type, item_id FROM book_contents WHERE book_id = ?1 ORDER BY sort_order")?;
        let mut of_chapter = conn.prepare(&format!("SELECT {PAGE} FROM notes WHERE book_id = ?1 AND chapter_id = ?2 ORDER BY sort_order, id"))?;
        let mut direct = conn.prepare(&format!("SELECT {PAGE} FROM notes WHERE book_id = ?1 AND id = ?2"))?;
        let mut preview = conn.prepare("SELECT mode, random_count FROM book_page_preview_settings WHERE book_id = ?1")?;
        let mut chosen = conn.prepare("SELECT page_id FROM book_page_preview_pages WHERE book_id = ?1 ORDER BY page_id")?;
        let mut cover = conn.prepare(&format!(
            "SELECT s.managed_asset_id, m.mime_type, s.asset_id, a.project_id, a.size_bytes, a.modified_at, a.is_present, {ASSET}
             FROM book_primary_images s LEFT JOIN managed_assets m ON m.id = s.managed_asset_id
                  LEFT JOIN assets a ON a.id = s.asset_id LEFT JOIN projects p ON p.id = a.project_id
             WHERE s.book_id = ?1"
        ))?;

        let mut shelf = conn.prepare(&format!("SELECT id, title, created_at, updated_at {among} ORDER BY sort_order, id"))?;
        let mut rows = shelf.query([&asked])?;
        while let Some(row) = rows.next()? {
            out.row(tag::BOOK, row)?;
            let book: i64 = row.get(0)?;
            let mut damaged = |statement: &mut Statement<'_>, what: &'static str| -> Result<bool, Halt> {
                let damaged: bool = statement.query_row([book], |row| row.get(0))?;
                if damaged {
                    damage(out, what)?;
                }
                Ok(damaged)
            };
            if damaged(&mut contents_damaged, "contents")? || damaged(&mut pages_damaged, "pages")? {
                return Ok(());
            }
            write_rows(out, tag::CHAPTER, &mut chapters, [book])?;
            let mut entries = contents.query([book])?;
            while let Some(entry) = entries.next()? {
                out.row(tag::ENTRY, entry)?;
                let within = if entry.get_ref(0)? == ValueRef::Text(b"chapter") { &mut of_chapter } else { &mut direct };
                let mut of_entry = within.query([book, entry.get(1)?])?;
                while let Some(page) = of_entry.next()? {
                    if let Err(what) = pages.tell(out, page)? {
                        return damage(out, what);
                    }
                }
            }
            write_rows(out, tag::PREVIEW, &mut preview, [book])?;
            if preview_damaged.query_row([book], |row| row.get(0))? {
                return damage(out, "preview");
            }
            write_rows(out, tag::CHOSEN, &mut chosen, [book])?;
            write_rows(out, tag::COVER, &mut cover, [book])?;
        }
        Ok(())
    }
}

fn damage(out: &mut Snapshot<'_>, what: &str) -> Result<(), Halt> {
    out.values(tag::DAMAGE, 1, |_| Ok(what.into()))
}
