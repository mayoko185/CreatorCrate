//! The Books of the Notes shelf, their Chapters and the order of what a Book
//! holds directly: its Chapters and the Pages outside any Chapter, mixed.
//!
//! **Orders.** Three are stored: that of the shelf (`books.sort_order`), that
//! of a Book's Chapters among themselves (`chapters.sort_order`) and that of
//! its contents (`book_contents`, whose positions are unique in a Book).
//! Something new is last. A deletion closes the gaps, and an order given anew
//! must name everything it orders, once each.
//!
//! **What holds what.** A Book is deleted only while it holds nothing, and a
//! Chapter only without Pages. What belongs to a deleted record alone (a
//! Book's cover selection and Page previews, the identity of a keyed creation)
//! goes with it. A Chapter and its entry in the contents are written and
//! deleted together.
//!
//! **Pages** are changed by `super::notes`. A read here tells which ones a
//! Book holds and where, without their texts, which have no small bound. The
//! texts a page shows are asked for by id.
//!
//! Each decision is made and written in the caller's one transaction, in the
//! application's own order of checks and with its messages.

use rusqlite::{OptionalExtension, Statement, params};

use super::category::management::{js_trim, utf16_units};
use super::creation::{Claims, Decided, Refusal};
use super::defaults::Submitted;
use super::records::Write;
use super::{PersistenceError, Store};
use crate::reads::snapshot::{Halt, Snapshot};

/// The most UTF-16 code units of a Book's or a Chapter's title.
const TITLE_UNITS: usize = 200;

/// The refusals a keyed creation's receipt keeps are among these.
pub const BOOK_INVALID: &str = "BOOK_INVALID";
pub const CHAPTER_INVALID: &str = "CHAPTER_INVALID";
pub const BOOK_NOT_FOUND: &str = "BOOK_NOT_FOUND";
pub const CHAPTER_NOT_FOUND: &str = "CHAPTER_NOT_FOUND";
pub const BOOK_NOT_EMPTY: &str = "BOOK_NOT_EMPTY";
pub const CHAPTER_NOT_EMPTY: &str = "CHAPTER_NOT_EMPTY";
/// An order that does not name everything it orders, once each.
pub const ORDER_INVALID: &str = "ORDER_INVALID";

/// The records of the Book reads, after the processing reads' own.
pub mod tag {
    /// A Book: id, title, position, created, updated.
    pub const BOOK: u8 = 70;
    /// A Chapter: id, its Book, title, position among the Chapters, created,
    /// updated.
    pub const CHAPTER: u8 = 71;
    /// A Page without its text: id, its Book, its Chapter or null, title,
    /// position in the Chapter, created, updated.
    pub const PAGE: u8 = 72;
    /// An entry of a Book's contents: `chapter` or `page`, its id, its
    /// position. The Chapter with its Pages, or the Page, follows while it
    /// exists.
    pub const ENTRY: u8 = 73;
    /// How many of a Book's Chapters and Pages have no place in what its
    /// contents tell.
    pub const UNPLACED: u8 = 74;
    /// A Page's text: its id, the text.
    pub const TEXT: u8 = 75;
    /// A Book's cover: the Book, then its asset's id or null and its managed
    /// image's or null, then of the asset its project, path, filename,
    /// extension, media type, presence, size, last change, animation and
    /// source generation.
    pub const COVER: u8 = 76;
    /// What a Book previews: mode, count.
    pub const PREVIEW: u8 = 77;
    /// A Page chosen for that: its id.
    pub const PREVIEW_PAGE: u8 = 78;
    /// A managed image: id, storage key, namespace, media type, size, width,
    /// height, digest, created.
    pub const MANAGED: u8 = 79;
    /// What a locator of a cover names: an asset's id or null, and the code of
    /// why it cannot be a cover, or null.
    pub const LINK: u8 = 91;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Book {
    pub id: i64,
    pub title: String,
    pub sort_order: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chapter {
    pub id: i64,
    pub book_id: i64,
    pub title: String,
    pub sort_order: i64,
    pub created_at: String,
    pub updated_at: String,
}

pub(super) const BOOK_COLUMNS: &str = "id, title, sort_order, created_at, updated_at";
const CHAPTER_COLUMNS: &str = "id, book_id, title, sort_order, created_at, updated_at";
const PAGE_COLUMNS: &str = "id, book_id, chapter_id, title, sort_order, created_at, updated_at";

pub(super) fn book_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Book> {
    Ok(Book { id: row.get(0)?, title: row.get(1)?, sort_order: row.get(2)?, created_at: row.get(3)?, updated_at: row.get(4)? })
}

fn chapter_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Chapter> {
    Ok(Chapter {
        id: row.get(0)?,
        book_id: row.get(1)?,
        title: row.get(2)?,
        sort_order: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
    })
}

/// The Book `id` that `operation_id` created, while it exists.
pub(super) fn created_book(conn: &rusqlite::Connection, id: i64, operation_id: &str) -> rusqlite::Result<Option<Book>> {
    conn.query_row(
        &format!(
            "SELECT {BOOK_COLUMNS} FROM books
             WHERE id = (SELECT book_id FROM book_creation_operations WHERE book_id = ?1 AND operation_id = ?2)"
        ),
        params![id, operation_id],
        book_row,
    )
    .optional()
}

/// Likewise a Chapter.
pub(super) fn created_chapter(conn: &rusqlite::Connection, id: i64, operation_id: &str) -> rusqlite::Result<Option<Chapter>> {
    conn.query_row(
        &format!(
            "SELECT {CHAPTER_COLUMNS} FROM chapters
             WHERE id = (SELECT chapter_id FROM chapter_creation_operations WHERE chapter_id = ?1 AND operation_id = ?2)"
        ),
        params![id, operation_id],
        chapter_row,
    )
    .optional()
}

/// What a Book holds directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Item {
    Chapter(i64),
    Page(i64),
}

impl Item {
    /// Its type and id, as the contents store them.
    fn stored(self) -> (&'static str, i64) {
        match self {
            Item::Chapter(id) => ("chapter", id),
            Item::Page(id) => ("page", id),
        }
    }

    fn at(row: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
        let id = row.get(1)?;
        Ok(if row.get_ref(0)?.as_str()? == "chapter" { Item::Chapter(id) } else { Item::Page(id) })
    }
}

/// How many things an order was given to, and whether it is another than
/// before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ordered {
    pub count: i64,
    pub changed: bool,
}

/// A title as it is stored, or its message.
pub(super) fn title(submitted: &str) -> Result<&str, String> {
    let title = js_trim(submitted);
    match utf16_units(title) {
        0 => Err("Title is required.".to_owned()),
        units if units > TITLE_UNITS => Err(format!("Title must be {TITLE_UNITS} characters or fewer.")),
        _ => Ok(title),
    }
}

/// The title a record is given instead of `stored`: its own when none was
/// submitted.
pub(super) fn retitled<'a>(stored: &'a str, submitted: Option<&'a Submitted>) -> Result<&'a str, String> {
    match submitted {
        None => Ok(stored),
        Some(Submitted::One(text)) => title(text),
        Some(_) => Err("Title must be a string.".to_owned()),
    }
}

/// Whether `ordered` names exactly what `current` does, once each; `current`
/// names nothing twice.
pub(super) fn permutes<T: Copy + Ord>(ordered: &[T], current: &[T]) -> bool {
    let sorted = |items: &[T]| {
        let mut items = items.to_vec();
        items.sort_unstable();
        items
    };
    sorted(ordered) == sorted(current)
}

impl Write<'_> {
    pub(super) fn book(&self, id: i64) -> Result<Option<Book>, PersistenceError> {
        Ok(self.conn.query_row(&format!("SELECT {BOOK_COLUMNS} FROM books WHERE id = ?1"), [id], book_row).optional()?)
    }

    pub(super) fn chapter(&self, id: i64) -> Result<Option<Chapter>, PersistenceError> {
        Ok(self.conn.query_row(&format!("SELECT {CHAPTER_COLUMNS} FROM chapters WHERE id = ?1"), [id], chapter_row).optional()?)
    }

    /// The current order of what `select` gives of `of`, if it has as many
    /// things as `ordered` names: the storage is never larger than that.
    pub(super) fn current_order<T>(
        &self,
        ordered: &[T],
        select: &str,
        of: impl rusqlite::Params,
        item: impl Fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Option<Vec<T>>, PersistenceError> {
        let mut statement = self.conn.prepare(select)?;
        let mut rows = statement.query(of)?;
        let mut current = Vec::with_capacity(ordered.len());
        while let Some(row) = rows.next()? {
            if current.len() == ordered.len() {
                return Ok(None);
            }
            current.push(item(row)?);
        }
        Ok((current.len() == ordered.len()).then_some(current))
    }

    /// Adds a Book at the end of the shelf, for a keyed creation.
    pub fn add_book(&self, submitted: &str) -> Result<Decided<Book>, PersistenceError> {
        let title = match title(submitted) {
            Ok(title) => title,
            Err(message) => return Ok(Err(Refusal::field(BOOK_INVALID, "title", message))),
        };
        Ok(Ok(self.conn.query_row(
            &format!(
                "INSERT INTO books (title, sort_order) VALUES (?1, (SELECT COALESCE(MAX(sort_order) + 1, 0) FROM books))
                 RETURNING {BOOK_COLUMNS}"
            ),
            [title],
            book_row,
        )?))
    }

    /// Records the Book `id` as what the operation of `claims` created.
    pub fn record_created_book(&self, id: i64, claims: &Claims) -> Result<(), PersistenceError> {
        self.conn
            .execute("INSERT INTO book_creation_operations (book_id, operation_id) VALUES (?1, ?2)", params![id, claims.operation_id()])?;
        Ok(())
    }

    /// Gives the Book `id` the submitted title; whether it had another before.
    pub fn update_book(&self, id: i64, submitted: Option<&Submitted>) -> Result<Decided<(Book, bool)>, PersistenceError> {
        let Some(book) = self.book(id)? else { return Ok(Err(Refusal::code(BOOK_NOT_FOUND))) };
        let title = match retitled(&book.title, submitted) {
            Ok(title) => title,
            Err(message) => return Ok(Err(Refusal::field(BOOK_INVALID, "title", message))),
        };
        let written = self.conn.query_row(
            &format!("UPDATE books SET title = ?2, updated_at = datetime('now') WHERE id = ?1 RETURNING {BOOK_COLUMNS}"),
            params![id, title],
            book_row,
        )?;
        let changed = written.title != book.title;
        Ok(Ok((written, changed)))
    }

    /// Orders the shelf as `ordered` lists its Books.
    pub fn reorder_books(&self, ordered: &[i64]) -> Result<Decided<Ordered>, PersistenceError> {
        let current = self.current_order(ordered, "SELECT id FROM books ORDER BY sort_order, id", [], |row| row.get(0))?;
        let Some(current) = current.filter(|current| permutes(ordered, current)) else {
            return Ok(Err(Refusal::field(ORDER_INVALID, "orderedIds", "Book order must contain every current book exactly once.")));
        };
        let mut position = self.conn.prepare("UPDATE books SET sort_order = ?1 WHERE id = ?2")?;
        for (at, id) in ordered.iter().enumerate() {
            self.check_interrupted()?;
            position.execute(params![at as i64, id])?;
        }
        Ok(Ok(Ordered { count: ordered.len() as i64, changed: current != ordered }))
    }

    /// Deletes the Book `id`, which must hold nothing.
    pub fn delete_book(&self, id: i64) -> Result<Decided<Book>, PersistenceError> {
        let Some(book) = self.book(id)? else { return Ok(Err(Refusal::code(BOOK_NOT_FOUND))) };
        let holds: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM chapters WHERE book_id = ?1) OR EXISTS (SELECT 1 FROM notes WHERE book_id = ?1)
                 OR EXISTS (SELECT 1 FROM book_contents WHERE book_id = ?1)",
            [id],
            |row| row.get(0),
        )?;
        if holds {
            return Ok(Err(Refusal::code(BOOK_NOT_EMPTY)));
        }
        self.conn.execute("DELETE FROM books WHERE id = ?1", [id])?;
        self.conn.execute(
            "UPDATE books SET sort_order = placed.at
             FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY sort_order, id) - 1 AS at FROM books) AS placed
             WHERE placed.id = books.id AND placed.at <> books.sort_order",
            [],
        )?;
        Ok(Ok(book))
    }

    /// Adds a Chapter to the Book, after its other Chapters and at the end of
    /// its contents, for a keyed creation.
    pub fn add_chapter(&self, book: i64, submitted: &str) -> Result<Decided<Chapter>, PersistenceError> {
        let title = match title(submitted) {
            Ok(title) => title,
            Err(message) => return Ok(Err(Refusal::field(CHAPTER_INVALID, "title", message))),
        };
        if self.book(book)?.is_none() {
            return Ok(Err(Refusal::code(BOOK_NOT_FOUND)));
        }
        let chapter = self.conn.query_row(
            &format!(
                "INSERT INTO chapters (book_id, title, sort_order)
                 VALUES (?1, ?2, (SELECT COALESCE(MAX(sort_order) + 1, 0) FROM chapters WHERE book_id = ?1))
                 RETURNING {CHAPTER_COLUMNS}"
            ),
            params![book, title],
            chapter_row,
        )?;
        self.place_last(book, Item::Chapter(chapter.id))?;
        Ok(Ok(chapter))
    }

    /// Records the Chapter `id` as what the operation of `claims` created.
    pub fn record_created_chapter(&self, id: i64, claims: &Claims) -> Result<(), PersistenceError> {
        self.conn.execute(
            "INSERT INTO chapter_creation_operations (chapter_id, operation_id) VALUES (?1, ?2)",
            params![id, claims.operation_id()],
        )?;
        Ok(())
    }

    /// Gives the Chapter `id` the submitted title; whether it had another
    /// before.
    pub fn update_chapter(&self, id: i64, submitted: Option<&Submitted>) -> Result<Decided<(Chapter, bool)>, PersistenceError> {
        let Some(chapter) = self.chapter(id)? else { return Ok(Err(Refusal::code(CHAPTER_NOT_FOUND))) };
        let title = match retitled(&chapter.title, submitted) {
            Ok(title) => title,
            Err(message) => return Ok(Err(Refusal::field(CHAPTER_INVALID, "title", message))),
        };
        let written = self.conn.query_row(
            &format!("UPDATE chapters SET title = ?2, updated_at = datetime('now') WHERE id = ?1 RETURNING {CHAPTER_COLUMNS}"),
            params![id, title],
            chapter_row,
        )?;
        let changed = written.title != chapter.title;
        Ok(Ok((written, changed)))
    }

    /// Orders the Chapters of the Book among themselves; its contents keep
    /// their own order.
    pub fn reorder_chapters(&self, book: i64, ordered: &[i64]) -> Result<Decided<Ordered>, PersistenceError> {
        if self.book(book)?.is_none() {
            return Ok(Err(Refusal::code(BOOK_NOT_FOUND)));
        }
        let current =
            self.current_order(ordered, "SELECT id FROM chapters WHERE book_id = ?1 ORDER BY sort_order, id", [book], |row| row.get(0))?;
        let Some(current) = current.filter(|current| permutes(ordered, current)) else {
            let message = "Chapter order must contain every current chapter exactly once.";
            return Ok(Err(Refusal::field(ORDER_INVALID, "orderedIds", message)));
        };
        let mut position = self.conn.prepare("UPDATE chapters SET sort_order = ?1 WHERE id = ?2")?;
        for (at, id) in ordered.iter().enumerate() {
            self.check_interrupted()?;
            position.execute(params![at as i64, id])?;
        }
        Ok(Ok(Ordered { count: ordered.len() as i64, changed: current != ordered }))
    }

    /// Deletes the Chapter `id`, which must have no Page, with its entry in
    /// its Book's contents.
    pub fn delete_chapter(&self, id: i64) -> Result<Decided<Chapter>, PersistenceError> {
        let Some(chapter) = self.chapter(id)? else { return Ok(Err(Refusal::code(CHAPTER_NOT_FOUND))) };
        let holds: bool = self.conn.query_row("SELECT EXISTS (SELECT 1 FROM notes WHERE chapter_id = ?1)", [id], |row| row.get(0))?;
        if holds {
            return Ok(Err(Refusal::code(CHAPTER_NOT_EMPTY)));
        }
        let book = chapter.book_id;
        self.conn.execute("DELETE FROM chapters WHERE id = ?1", [id])?;
        self.conn.execute(
            "UPDATE chapters SET sort_order = placed.at
             FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY sort_order, id) - 1 AS at FROM chapters WHERE book_id = ?1) AS placed
             WHERE placed.id = chapters.id AND placed.at <> chapters.sort_order",
            [book],
        )?;
        self.take_out(book, Item::Chapter(id))?;
        Ok(Ok(chapter))
    }

    /// Adds `item` at the end of the Book's contents.
    pub(super) fn place_last(&self, book: i64, item: Item) -> Result<(), PersistenceError> {
        let (kind, id) = item.stored();
        self.conn.execute(
            "INSERT INTO book_contents (book_id, item_type, item_id, sort_order)
             VALUES (?1, ?2, ?3, (SELECT COALESCE(MAX(sort_order) + 1, 0) FROM book_contents WHERE book_id = ?1))",
            params![book, kind, id],
        )?;
        Ok(())
    }

    /// Takes `item`, which they must hold, out of the Book's contents.
    pub(super) fn take_out(&self, book: i64, item: Item) -> Result<(), PersistenceError> {
        let (kind, id) = item.stored();
        let removed = self
            .conn
            .execute("DELETE FROM book_contents WHERE book_id = ?1 AND item_type = ?2 AND item_id = ?3", params![book, kind, id])?;
        if removed != 1 {
            return Err(PersistenceError::Conflict(format!("the contents of Book {book} do not hold its {kind} {id}")));
        }
        self.clear_positions(book)?;
        self.conn.execute(
            "UPDATE book_contents SET sort_order = placed.at
             FROM (SELECT item_type, item_id, ROW_NUMBER() OVER (ORDER BY sort_order) - 1 AS at
                   FROM book_contents WHERE book_id = ?1) AS placed
             WHERE book_contents.book_id = ?1 AND placed.item_type = book_contents.item_type AND placed.item_id = book_contents.item_id",
            [book],
        )?;
        Ok(())
    }

    /// Moves the Book's contents, in their order, beyond every position they
    /// are about to be given: a position is unique at every single step.
    fn clear_positions(&self, book: i64) -> Result<(), PersistenceError> {
        self.conn.execute(
            "UPDATE book_contents SET sort_order = sort_order + (SELECT MAX(sort_order) + COUNT(*) + 1 FROM book_contents WHERE book_id = ?1)
             WHERE book_id = ?1",
            [book],
        )?;
        Ok(())
    }

    /// Orders everything the Book holds directly.
    pub fn reorder_contents(&self, book: i64, ordered: &[Item]) -> Result<Decided<Ordered>, PersistenceError> {
        if self.book(book)?.is_none() {
            return Ok(Err(Refusal::code(BOOK_NOT_FOUND)));
        }
        let select = "SELECT item_type, item_id FROM book_contents WHERE book_id = ?1 ORDER BY sort_order";
        let current = self.current_order(ordered, select, [book], Item::at)?;
        let Some(current) = current.filter(|current| permutes(ordered, current)) else {
            let message = "Book content order must contain every current item exactly once.";
            return Ok(Err(Refusal::field(ORDER_INVALID, "orderedItems", message)));
        };
        self.place_contents(book, ordered.iter().copied())?;
        Ok(Ok(Ordered { count: ordered.len() as i64, changed: current != ordered }))
    }

    /// Gives the Book's contents the order of `items`, which name all of them.
    pub(super) fn place_contents(&self, book: i64, items: impl Iterator<Item = Item>) -> Result<(), PersistenceError> {
        self.clear_positions(book)?;
        let mut position =
            self.conn.prepare("UPDATE book_contents SET sort_order = ?1 WHERE book_id = ?2 AND item_type = ?3 AND item_id = ?4")?;
        for (at, item) in items.enumerate() {
            self.check_interrupted()?;
            let (kind, id) = item.stored();
            position.execute(params![at as i64, book, kind, id])?;
        }
        Ok(())
    }
}

/// Writes every row `statement` gives of `of` as a record.
pub(super) fn write_rows(out: &mut Snapshot<'_>, tag: u8, statement: &mut Statement<'_>, of: impl rusqlite::Params) -> Result<(), Halt> {
    let mut rows = statement.query(of)?;
    while let Some(row) = rows.next()? {
        out.row(tag, row)?;
    }
    Ok(())
}

impl Store {
    fn chapters_of_book(&self) -> rusqlite::Result<Statement<'_>> {
        self.conn.prepare(&format!("SELECT {CHAPTER_COLUMNS} FROM chapters WHERE book_id = ?1 ORDER BY sort_order, id"))
    }

    fn book_by_id(&self) -> rusqlite::Result<Statement<'_>> {
        self.conn.prepare(&format!("SELECT {BOOK_COLUMNS} FROM books WHERE id = ?1"))
    }

    fn chapter_by_id(&self) -> rusqlite::Result<Statement<'_>> {
        self.conn.prepare(&format!("SELECT {CHAPTER_COLUMNS} FROM chapters WHERE id = ?1"))
    }

    /// The Books of the shelf in their order, with `chapters` each followed
    /// by its own.
    pub fn browse_books(&self, out: &mut Snapshot<'_>, chapters: bool) -> Result<(), Halt> {
        let mut statement = self.conn.prepare(&format!("SELECT {BOOK_COLUMNS} FROM books ORDER BY sort_order, id"))?;
        if !chapters {
            return write_rows(out, tag::BOOK, &mut statement, []);
        }
        let mut chapters = self.chapters_of_book()?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            out.row(tag::BOOK, row)?;
            write_rows(out, tag::CHAPTER, &mut chapters, [row.get::<_, i64>(0)?])?;
        }
        Ok(())
    }

    /// One Book, with `chapters` followed by its own.
    pub fn browse_book(&self, out: &mut Snapshot<'_>, book: i64, chapters: bool) -> Result<(), Halt> {
        write_rows(out, tag::BOOK, &mut self.book_by_id()?, [book])?;
        if chapters { write_rows(out, tag::CHAPTER, &mut self.chapters_of_book()?, [book]) } else { Ok(()) }
    }

    /// One Chapter, then its Book.
    pub fn browse_chapter(&self, out: &mut Snapshot<'_>, chapter: i64) -> Result<(), Halt> {
        write_rows(out, tag::CHAPTER, &mut self.chapter_by_id()?, [chapter])?;
        let select = format!("SELECT {BOOK_COLUMNS} FROM books WHERE id = (SELECT book_id FROM chapters WHERE id = ?1)");
        write_rows(out, tag::BOOK, &mut self.conn.prepare(&select)?, [chapter])
    }

    /// One Book and everything in it, in order (see [`tag::ENTRY`]).
    pub fn browse_contents(&self, out: &mut Snapshot<'_>, book: i64) -> Result<(), Halt> {
        write_rows(out, tag::BOOK, &mut self.book_by_id()?, [book])?;
        let mut chapter = self.chapter_by_id()?;
        let mut pages = self.conn.prepare(&format!("SELECT {PAGE_COLUMNS} FROM notes WHERE chapter_id = ?1 ORDER BY sort_order, id"))?;
        let mut page = self.conn.prepare(&format!("SELECT {PAGE_COLUMNS} FROM notes WHERE id = ?1"))?;
        let mut statement =
            self.conn.prepare("SELECT item_type, item_id, sort_order FROM book_contents WHERE book_id = ?1 ORDER BY sort_order")?;
        let mut rows = statement.query([book])?;
        while let Some(row) = rows.next()? {
            out.row(tag::ENTRY, row)?;
            match Item::at(row)? {
                Item::Chapter(id) => {
                    write_rows(out, tag::CHAPTER, &mut chapter, [id])?;
                    write_rows(out, tag::PAGE, &mut pages, [id])?;
                }
                Item::Page(id) => write_rows(out, tag::PAGE, &mut page, [id])?,
            }
        }
        // A Chapter or a direct Page the contents do not list, and a Page of
        // another Book's Chapter or in a Chapter of this Book it is not of.
        let unplaced = self.conn.query_row(
            "SELECT (SELECT COUNT(*) FROM chapters c WHERE c.book_id = ?1 AND NOT EXISTS (
                        SELECT 1 FROM book_contents m WHERE m.book_id = ?1 AND m.item_type = 'chapter' AND m.item_id = c.id))
                  + (SELECT COUNT(*) FROM notes n WHERE n.book_id = ?1 AND n.chapter_id IS NULL AND NOT EXISTS (
                        SELECT 1 FROM book_contents m WHERE m.book_id = ?1 AND m.item_type = 'page' AND m.item_id = n.id))
                  + (SELECT COUNT(*) FROM notes n JOIN chapters c ON c.id = n.chapter_id
                        WHERE (n.book_id = ?1 OR c.book_id = ?1) AND n.book_id <> c.book_id)",
            [book],
            |row| row.get(0),
        )?;
        out.numbers(tag::UNPLACED, &[unplaced])
    }

    /// The texts of those of `pages` the Book holds.
    pub fn browse_page_texts(&self, out: &mut Snapshot<'_>, book: i64, pages: &[i64]) -> Result<(), Halt> {
        let mut text = self.conn.prepare("SELECT id, content FROM notes WHERE id = ?1 AND book_id = ?2")?;
        for page in pages {
            write_rows(out, tag::TEXT, &mut text, [*page, book])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
