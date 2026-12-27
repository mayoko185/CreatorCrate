//! The deletion of a Page and its Undo (`note_deletion_snapshots`).
//!
//! **The snapshot** is everything the deletion takes with the Page, and how
//! what was around it stood before and after, as one JSON text: its row and
//! raw revisions, its connections, the identity of its keyed creation, when
//! its Book and Chapter were created, the order of its siblings and of its
//! Book's contents, and the Book's preview selection. It is made, kept, read
//! and compared here alone and leaves no other way than by the restoring
//! transaction. Snapshots this application made before are read as they are:
//! the text is exactly what `JSON.stringify` wrote of the same rows.
//!
//! **Its size** has no small bound, as a Page may keep any number of
//! revisions. So a deletion or a restoration first measures it in a
//! transaction of its own, reserves [`working_bytes`] and only then acts,
//! within what it reserved: what has outgrown that since is measured again
//! ([`Attempt::Outgrown`]), before anything is written. The text is written
//! once, into storage that never grows, and is read as SQLite holds it.
//!
//! **Undo** is the requester's own for [`WINDOW_MS`]. It restores the Page
//! completely, under its old id and times, or refuses and leaves the
//! opportunity: only while everything the snapshot names is as the deletion
//! left it. SQLite never gives an id again (`AUTOINCREMENT`), so restoring one
//! takes none from a later Page. A place the Page had among a project's
//! related notes went with it and is not restored.
//!
//! **Expired** snapshots are cleared, and old receipts removed, by the next
//! change of any Page ([`Write::clear_expired_deletions`]), never by a read;
//! what is still there cannot be restored.

use std::ffi::c_int;

use rusqlite::types::ValueRef;
use rusqlite::{OptionalExtension, Statement, ffi, params};

use super::super::records::Write;
use super::super::{PersistenceError, Store, now_ms};
use super::{Container, NOTE_NOT_FOUND, Page, tag};
use crate::persistence::books::Item;
use crate::persistence::creation::{Decided, Refusal};
use crate::reads::snapshot::{Halt, Snapshot};
use crate::specification::json::{self, Node};

/// How long a deletion can be undone, and how long its receipt tells of it.
pub const WINDOW_MS: i64 = 10 * 60 * 1000;
const RECEIPT_MS: i64 = 24 * 60 * 60 * 1000;
const VERSION: i64 = 1;
/// The most deletions one listing tells.
pub const LIST_LIMIT: i64 = 10;

pub const UNAVAILABLE: &str = "UNDO_UNAVAILABLE";
pub const EXPIRED: &str = "UNDO_EXPIRED";
pub const ALREADY_RESTORED: &str = "UNDO_ALREADY_RESTORED";
pub const DELETION_ID_CONFLICT: &str = "UNDO_DELETION_ID_CONFLICT";
pub const PARENT_MISSING: &str = "UNDO_PARENT_MISSING";
pub const PARENT_CHANGED: &str = "UNDO_PARENT_CHANGED";
pub const ID_CONFLICT: &str = "UNDO_ID_CONFLICT";
pub const ASSOCIATION_MISSING: &str = "UNDO_ASSOCIATION_MISSING";
pub const ORDER_CHANGED: &str = "UNDO_ORDER_CHANGED";
pub const PREVIEW_CHANGED: &str = "UNDO_PREVIEW_CHANGED";
/// The snapshot could never be held, so the Page is not deleted.
pub const TOO_LARGE: &str = "UNDO_SNAPSHOT_TOO_LARGE";

/// What a snapshot takes at most while it is stored or restored, for each
/// byte of its text: first the text here and bound in SQLite; then, the one
/// here gone, SQLite's alone, five times it: the text as bound, its row, and
/// the JSON SQLite checks, with a copy of the text and storage that doubles
/// as it grows.
const COPIES: u64 = 6;
/// What follows the Page's own rows beside their orders and the selection.
const FRAME_BYTES: u64 = 256;
/// The start of a snapshot that has the Page's title in it: 200 units, each
/// written in at most six bytes, after three ids.
const HEAD_BYTES: usize = 4096;

/// What a snapshot of `text` bytes takes ([`COPIES`]).
pub const fn working_bytes(text: u64) -> u64 {
    text.saturating_mul(COPIES)
}

/// A deletion as its form names it, and the owner of the request.
#[derive(Debug)]
pub struct Named {
    pub deletion: String,
    pub owner_key: String,
}

/// One to undo, with what its token was verified for.
#[derive(Debug)]
pub struct Undoing {
    pub named: Named,
    pub page: i64,
    pub expires_at: i64,
}

#[derive(Debug)]
pub struct Deleted {
    pub page: Page,
    /// When the deletion was made and until when it can be undone.
    pub recoverable: Option<(i64, i64)>,
}

#[derive(Debug)]
pub struct Restored {
    pub page: i64,
    pub book: i64,
    pub chapter: Option<i64>,
    pub at: i64,
}

/// What an attempt within a measured size did.
#[derive(Debug)]
pub enum Attempt<T> {
    Decided(T),
    /// Nothing: the snapshot is larger than measured.
    Outgrown,
}

/// Whether `text` is an id or an owner key: 64 lowercase hexadecimal digits.
pub fn identity(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Where a snapshot's text goes.
enum Sink<'a> {
    Count(u64),
    /// Storage of a fixed capacity; `true` once something did not fit it.
    Fill(Vec<u8>, bool),
    /// What it must be, as far as it is not told yet; `false` once it differs.
    Match(&'a [u8], bool),
}

impl Sink<'_> {
    fn put(&mut self, bytes: &[u8]) {
        match self {
            Sink::Count(total) => *total += bytes.len() as u64,
            Sink::Fill(text, full) => {
                *full = *full || text.capacity() - text.len() < bytes.len();
                if !*full {
                    text.extend_from_slice(bytes);
                }
            }
            Sink::Match(expected, same) => match expected.strip_prefix(bytes) {
                Some(rest) => *expected = rest,
                None => *same = false,
            },
        }
    }

    fn number(&mut self, number: i64) {
        use std::io::Write as _;
        let mut digits = [0u8; 20];
        let mut rest = &mut digits[..];
        let _ = write!(rest, "{number}");
        let left = rest.len();
        self.put(&digits[..20 - left]);
    }

    /// A JSON string of `text`, U+FFFD standing for what is no UTF-8, as the
    /// application reads it.
    fn text(&mut self, text: &[u8]) {
        self.put(b"\"");
        for chunk in text.utf8_chunks() {
            let valid = chunk.valid().as_bytes();
            let mut run = 0;
            for (at, byte) in valid.iter().enumerate() {
                let short: &[u8] = match byte {
                    b'"' => b"\\\"",
                    b'\\' => b"\\\\",
                    b'\n' => b"\\n",
                    b'\r' => b"\\r",
                    b'\t' => b"\\t",
                    0x08 => b"\\b",
                    0x0c => b"\\f",
                    0..=0x1f => b"",
                    _ => continue,
                };
                self.put(&valid[run..at]);
                run = at + 1;
                if short.is_empty() {
                    const DIGITS: &[u8; 16] = b"0123456789abcdef";
                    self.put(&[b'\\', b'u', b'0', b'0', DIGITS[usize::from(byte >> 4)], DIGITS[usize::from(byte & 15)]]);
                } else {
                    self.put(short);
                }
            }
            self.put(&valid[run..]);
            if !chunk.invalid().is_empty() {
                self.put("\u{fffd}".as_bytes());
            }
        }
        self.put(b"\"");
    }

    fn value(&mut self, value: ValueRef<'_>) -> Result<(), PersistenceError> {
        match value {
            ValueRef::Null => self.put(b"null"),
            ValueRef::Integer(number) => self.number(number),
            ValueRef::Text(text) => self.text(text),
            ValueRef::Real(_) | ValueRef::Blob(_) => {
                return Err(PersistenceError::Conflict("a Page's row holds a value no Page has".to_owned()));
            }
        }
        Ok(())
    }

    /// Whether everything fit, or was what it must be.
    fn holds(&self) -> bool {
        match self {
            Sink::Count(_) => true,
            Sink::Fill(_, full) => !full,
            Sink::Match(rest, same) => *same && rest.is_empty(),
        }
    }
}

/// How a list writes a row.
#[derive(Clone, Copy)]
enum As<'n> {
    /// An object of these members, one for each column.
    Object(&'n [&'n str]),
    /// Its one value.
    Value,
}

const NOTE: [&str; 8] = ["id", "book_id", "chapter_id", "title", "content", "sort_order", "created_at", "updated_at"];
const REVISION: [&str; 8] = ["id", "note_id", "title", "content", "project_ids_json", "asset_ids_json", "source_updated_at", "created_at"];
const CONTENTS: [&str; 4] = ["book_id", "item_type", "item_id", "sort_order"];

/// Why a stored snapshot cannot be used: it is not one this application wrote.
fn malformed() -> PersistenceError {
    PersistenceError::Conflict("the deletion's snapshot is not one that can be read".to_owned())
}

fn member<'a>(node: Node<'a>, name: &str) -> Result<Node<'a>, PersistenceError> {
    node.fields([name])[0].ok_or_else(malformed)
}

fn number(node: Node<'_>) -> Result<i64, PersistenceError> {
    node.value().as_i64().ok_or_else(malformed)
}

/// A member's value as SQLite takes it, borrowed as far as it can be.
fn bindable(node: Node<'_>) -> Result<rusqlite::types::ToSqlOutput<'_>, PersistenceError> {
    use rusqlite::types::{ToSqlOutput, Value};
    use std::borrow::Cow;
    Ok(match node.text() {
        Some(Cow::Borrowed(text)) => ToSqlOutput::Borrowed(ValueRef::Text(text.as_bytes())),
        Some(Cow::Owned(text)) => ToSqlOutput::Owned(Value::Text(text)),
        None if node.raw() == b"null" => ToSqlOutput::Owned(Value::Null),
        None => ToSqlOutput::Owned(Value::Integer(number(node)?)),
    })
}

/// The text of a list, which SQLite reads as rows.
fn raw<'a>(node: &Node<'a>) -> Result<&'a str, PersistenceError> {
    std::str::from_utf8(node.raw()).map_err(|_| malformed())
}

impl Write<'_> {
    /// Writes the rows `statement` gives of `of` as a JSON array.
    fn list(&self, out: &mut Sink<'_>, statement: &mut Statement<'_>, of: impl rusqlite::Params, each: As<'_>) -> Result<(), PersistenceError> {
        let mut rows = statement.query(of)?;
        let mut before: &[u8] = b"";
        out.put(b"[");
        while let Some(row) = rows.next()? {
            self.check_interrupted()?;
            out.put(before);
            before = b",";
            match each {
                As::Value => out.value(row.get_ref(0)?)?,
                As::Object(names) => object(out, row, names)?,
            }
        }
        out.put(b"]");
        Ok(())
    }

    /// Everything that is the Page's own; whether it exists.
    fn graph(&self, out: &mut Sink<'_>, page: i64) -> Result<bool, PersistenceError> {
        let mut note = self.conn.prepare(&format!("SELECT {} FROM notes WHERE id = ?1", NOTE.join(", ")))?;
        let mut rows = note.query([page])?;
        let Some(row) = rows.next()? else { return Ok(false) };
        out.put(b"{\"note\":");
        object(out, row, &NOTE)?;
        out.put(b",\"revisions\":");
        let select = format!("SELECT {} FROM note_revisions WHERE note_id = ?1 ORDER BY id", REVISION.join(", "));
        self.list(out, &mut self.conn.prepare(&select)?, [page], As::Object(&REVISION))?;
        out.put(b",\"projectIds\":");
        self.list(out, &mut self.conn.prepare("SELECT project_id FROM note_projects WHERE note_id = ?1 ORDER BY project_id")?, [page], As::Value)?;
        out.put(b",\"assetIds\":");
        self.list(out, &mut self.conn.prepare("SELECT asset_id FROM note_assets WHERE note_id = ?1 ORDER BY asset_id")?, [page], As::Value)?;
        let created: Option<String> =
            self.conn.query_row("SELECT operation_id FROM note_creation_operations WHERE note_id = ?1", [page], |row| row.get(0)).optional()?;
        if let Some(operation) = created {
            out.put(b",\"creationOperationId\":");
            out.text(operation.as_bytes());
        }
        out.put(b"}");
        Ok(true)
    }

    /// The order of the Pages in `container`.
    fn siblings(&self, out: &mut Sink<'_>, container: Container) -> Result<(), PersistenceError> {
        let (holds, id) = container.holds();
        let select = format!("SELECT id, sort_order FROM notes WHERE {holds} ORDER BY sort_order, id");
        self.list(out, &mut self.conn.prepare(&select)?, [id], As::Object(&["id", "sort_order"]))
    }

    /// The Book's contents, of which only a Page directly in it is one.
    fn contents(&self, out: &mut Sink<'_>, container: Container) -> Result<(), PersistenceError> {
        let Container::Book(book) = container else {
            out.put(b"null");
            return Ok(());
        };
        let select = format!("SELECT {} FROM book_contents WHERE book_id = ?1 ORDER BY sort_order", CONTENTS.join(", "));
        self.list(out, &mut self.conn.prepare(&select)?, [book], As::Object(&CONTENTS))
    }

    /// Which Pages the Book's preview shows.
    fn selection(&self, out: &mut Sink<'_>, book: i64) -> Result<(), PersistenceError> {
        let mode: Option<String> =
            self.conn.query_row("SELECT mode FROM book_page_preview_settings WHERE book_id = ?1", [book], |row| row.get(0)).optional()?;
        out.put(b"{\"mode\":");
        match mode {
            Some(mode) => out.text(mode.as_bytes()),
            None => out.put(b"null"),
        }
        out.put(b",\"selectedPageIds\":");
        self.list(out, &mut self.conn.prepare("SELECT page_id FROM book_page_preview_pages WHERE book_id = ?1 ORDER BY page_id")?, [book], As::Value)?;
        out.put(b"}");
        Ok(())
    }

    fn selected(&self, book: i64, page: i64) -> Result<bool, PersistenceError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM book_page_preview_pages WHERE book_id = ?1 AND page_id = ?2)",
            [book, page],
            |row| row.get(0),
        )?)
    }

    /// The order around the Page.
    fn around(&self, out: &mut Sink<'_>, container: Container) -> Result<(), PersistenceError> {
        out.put(b"\"pageOrder\":");
        self.siblings(out, container)?;
        out.put(b",\"bookContents\":");
        self.contents(out, container)
    }

    /// The snapshot as far as it tells of what is before the deletion.
    fn before(&self, out: &mut Sink<'_>, page: &Page) -> Result<(), PersistenceError> {
        let created = |table: &str, id: i64| -> Result<Option<String>, PersistenceError> {
            Ok(self.conn.query_row(&format!("SELECT created_at FROM {table} WHERE id = ?1"), [id], |row| row.get(0)).optional()?)
        };
        out.put(b"{\"graph\":");
        self.graph(out, page.id)?;
        out.put(b",\"parent\":{\"bookCreatedAt\":");
        let conflict = || PersistenceError::Conflict(format!("Page {} is not where it says", page.id));
        out.text(created("books", page.book_id)?.ok_or_else(conflict)?.as_bytes());
        out.put(b",\"chapterCreatedAt\":");
        match page.chapter_id {
            None => out.put(b"null"),
            Some(chapter) => {
                if self.chapter(chapter)?.is_none_or(|chapter| chapter.book_id != page.book_id) {
                    return Err(conflict());
                }
                out.text(created("chapters", chapter)?.ok_or_else(conflict)?.as_bytes());
            }
        }
        out.put(b"},\"before\":{");
        self.around(out, page.container())?;
        out.put(b",\"pageSelected\":");
        out.put(if self.selected(page.book_id, page.id)? { b"true" } else { b"false" });
        out.put(b"}");
        Ok(())
    }

    /// The most bytes what [`Write::before`] leaves out can take: the orders
    /// have one entry less and no larger number than before.
    fn rest(&self, page: &Page) -> Result<u64, PersistenceError> {
        let mut count = Sink::Count(FRAME_BYTES);
        self.around(&mut count, page.container())?;
        self.selection(&mut count, page.book_id)?;
        let Sink::Count(bytes) = count else { return Ok(u64::MAX) };
        Ok(bytes)
    }

    /// The size of the snapshot the deletion of `page` would keep; 0 when
    /// there is no such Page.
    pub fn deletion_bytes(&self, page: i64) -> Result<u64, PersistenceError> {
        let Some(page) = self.page(page)? else { return Ok(0) };
        let mut count = Sink::Count(self.rest(&page)?);
        self.before(&mut count, &page)?;
        let Sink::Count(bytes) = count else { return Ok(u64::MAX) };
        Ok(bytes)
    }

    fn remove(&self, page: &Page) -> Result<(), PersistenceError> {
        self.conn.execute("DELETE FROM notes WHERE id = ?1", [page.id])?;
        self.close_gaps(page.container())?;
        if page.chapter_id.is_none() {
            self.take_out(page.book_id, Item::Page(page.id))?;
        }
        Ok(())
    }

    /// Deletes the Page for good, with everything of its own.
    pub fn delete_page(&self, page: i64) -> Result<Decided<Deleted>, PersistenceError> {
        let Some(page) = self.page(page)? else { return Ok(Err(Refusal::code(NOTE_NOT_FOUND))) };
        self.remove(&page)?;
        Ok(Ok(Deleted { page, recoverable: None }))
    }

    /// Deletes the Page and keeps its snapshot, of at most `measured` bytes.
    pub fn delete_page_with_undo(&self, page: i64, named: &Named, measured: u64) -> Result<Attempt<Decided<Deleted>>, PersistenceError> {
        let taken: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM note_deletion_snapshots WHERE id = ?1)",
            [&named.deletion],
            |row| row.get(0),
        )?;
        if taken {
            return Ok(Attempt::Decided(Err(Refusal::code(DELETION_ID_CONFLICT))));
        }
        let Some(page) = self.page(page)? else { return Ok(Attempt::Decided(Err(Refusal::code(NOTE_NOT_FOUND)))) };
        let mut text = Vec::new();
        let room = usize::try_from(measured).unwrap_or(usize::MAX);
        text.try_reserve_exact(room).map_err(|_| PersistenceError::Conflict("the snapshot's storage cannot be allocated".to_owned()))?;
        let mut out = Sink::Fill(text, false);
        self.before(&mut out, &page)?;
        let rest = self.rest(&page)?;
        if !matches!(&out, Sink::Fill(text, false) if (text.len() as u64).saturating_add(rest) <= measured) {
            return Ok(Attempt::Outgrown);
        }
        self.remove(&page)?;
        out.put(b",\"after\":{");
        self.around(&mut out, page.container())?;
        out.put(b",\"preview\":");
        self.selection(&mut out, page.book_id)?;
        out.put(b"}}");
        let Sink::Fill(text, false) = out else {
            return Err(PersistenceError::Conflict("the snapshot is larger than it was measured".to_owned()));
        };
        let created_at = now_ms();
        let expires_at = created_at + WINDOW_MS;
        let mut insert = self.conn.prepare(
            "INSERT INTO note_deletion_snapshots
               (id, owner_key, note_id, book_id, chapter_id, created_at, expires_at, snapshot_version, snapshot_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        insert.raw_bind_parameter(1, &named.deletion)?;
        insert.raw_bind_parameter(2, &named.owner_key)?;
        for (at, number) in [Some(page.id), Some(page.book_id), page.chapter_id, Some(created_at), Some(expires_at), Some(VERSION)].into_iter().enumerate() {
            insert.raw_bind_parameter(3 + at, number)?;
        }
        insert.raw_bind_parameter(9, std::str::from_utf8(&text).map_err(|_| malformed())?)?;
        // SQLite has its own now, and will need the room.
        drop(text);
        insert.raw_execute()?;
        Ok(Attempt::Decided(Ok(Deleted { page, recoverable: Some((created_at, expires_at)) })))
    }

    /// The size of the snapshot `undoing` would restore; 0 when there is none.
    pub fn restoration_bytes(&self, undoing: &Undoing) -> Result<u64, PersistenceError> {
        let bytes: Option<i64> = self
            .conn
            .query_row(
                "SELECT COALESCE(octet_length(snapshot_json), 0) FROM note_deletion_snapshots WHERE id = ?1 AND owner_key = ?2",
                [&undoing.named.deletion, &undoing.named.owner_key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(bytes.unwrap_or(0).unsigned_abs())
    }

    /// Restores a deleted Page completely from its snapshot, of at most
    /// `measured` bytes, or refuses.
    pub fn restore_page(&self, undoing: &Undoing, measured: u64) -> Result<Attempt<Decided<Restored>>, PersistenceError> {
        let refused = |code| Ok(Attempt::Decided(Err(Refusal::code(code))));
        let deletion = &undoing.named.deletion;
        // Decided under the transaction's lock, at one instant.
        let at = now_ms();
        let receipt = self
            .conn
            .query_row(
                "SELECT note_id, expires_at, restored_at IS NOT NULL, snapshot_version, octet_length(snapshot_json)
                 FROM note_deletion_snapshots WHERE id = ?1 AND owner_key = ?2",
                [deletion, &undoing.named.owner_key],
                |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, bool>(2)?, row.get::<_, i64>(3)?, row.get::<_, Option<i64>>(4)?))
                },
            )
            .optional()?;
        let Some((page, expires_at, restored, version, bytes)) = receipt else { return refused(UNAVAILABLE) };
        if (page, expires_at) != (undoing.page, undoing.expires_at) {
            return refused(UNAVAILABLE);
        }
        if restored {
            return refused(ALREADY_RESTORED);
        }
        let bytes = match bytes {
            Some(bytes) if at < expires_at => bytes,
            _ => return refused(EXPIRED),
        };
        if version != VERSION {
            return refused(UNAVAILABLE);
        }
        if bytes.unsigned_abs() > measured {
            return Ok(Attempt::Outgrown);
        }
        let mut stored = self.conn.prepare("SELECT snapshot_json FROM note_deletion_snapshots WHERE id = ?1")?;
        let mut rows = stored.query([deletion])?;
        let row = rows.next()?.ok_or_else(malformed)?;
        let ValueRef::Text(text) = row.get_ref(0)? else { return Err(malformed()) };
        let restored = match self.restore(text)? {
            Ok(restored) => restored,
            Err(refusal) => return Ok(Attempt::Decided(Err(refusal))),
        };
        if restored.page != page {
            return Err(malformed());
        }
        drop(rows);
        let consumed = self.conn.execute(
            "UPDATE note_deletion_snapshots SET restored_at = ?2, snapshot_json = NULL WHERE id = ?1 AND restored_at IS NULL",
            params![deletion, at],
        )?;
        if consumed != 1 {
            return Err(PersistenceError::Conflict("the deletion was already undone".to_owned()));
        }
        Ok(Attempt::Decided(Ok(Restored { at, ..restored })))
    }

    fn restore(&self, text: &[u8]) -> Result<Decided<Restored>, PersistenceError> {
        json::validate(text, &|| self.check_interrupted().is_err()).map_err(|_| malformed())?;
        let named = Node::root(text).fields(["graph", "parent", "before", "after"]);
        let [Some(graph), Some(parent), Some(before), Some(after)] = named else { return Err(malformed()) };
        let [Some(note), Some(revisions), Some(projects), Some(assets), created] =
            graph.fields(["note", "revisions", "projectIds", "assetIds", "creationOperationId"])
        else {
            return Err(malformed());
        };
        let created = created.map(|node| node.string().ok_or_else(malformed)).transpose()?;
        let page = number(member(note, "id")?)?;
        let book = number(member(note, "book_id")?)?;
        let chapter = member(note, "chapter_id")?;
        let chapter = if chapter.raw() == b"null" { None } else { Some(number(chapter)?) };
        let container = chapter.map_or(Container::Book(book), Container::Chapter);
        if let Some(refusal) = self.not_restorable(page, book, container, parent, &revisions, [&projects, &assets], created.as_deref())? {
            return Ok(Err(refusal));
        }
        let (orders, contents) = (member(before, "pageOrder")?, member(before, "bookContents")?);
        let selected = member(before, "pageSelected")?.raw() == b"true";
        let same = |expected: Node<'_>, write: &dyn Fn(&mut Sink<'_>) -> Result<(), PersistenceError>| -> Result<bool, PersistenceError> {
            let mut out = Sink::Match(expected.raw(), true);
            write(&mut out)?;
            Ok(out.holds())
        };
        if !same(member(after, "pageOrder")?, &|out| self.siblings(out, container))?
            || !same(member(after, "bookContents")?, &|out| self.contents(out, container))?
        {
            return Ok(Err(Refusal::code(ORDER_CHANGED)));
        }
        // A Page that was not selected takes no part in the preview, so a
        // later change of that stands in the way only of a selection.
        if selected && !same(member(after, "preview")?, &|out| self.selection(out, book))? {
            return Ok(Err(Refusal::code(PREVIEW_CHANGED)));
        }

        self.reinsert("notes", &NOTE, [note])?;
        self.reinsert("note_revisions", &REVISION, revisions.elements())?;
        for (table, column, ids) in [("note_projects", "project_id", &projects), ("note_assets", "asset_id", &assets)] {
            let connect = format!("INSERT INTO {table} (note_id, {column}) SELECT ?1, value FROM json_each(?2)");
            self.conn.execute(&connect, params![page, raw(ids)?])?;
        }
        if let Some(operation) = &created {
            self.conn.execute("INSERT INTO note_creation_operations (note_id, operation_id) VALUES (?1, ?2)", params![page, operation])?;
        }
        let mut position = self.conn.prepare("UPDATE notes SET sort_order = ?2 WHERE id = ?1")?;
        for entry in orders.elements() {
            self.check_interrupted()?;
            position.execute([number(member(entry, "id")?)?, number(member(entry, "sort_order")?)?])?;
        }
        if contents.is_array() {
            self.replace_contents(book, contents)?;
        }
        if selected {
            self.conn.execute("INSERT INTO book_page_preview_pages (book_id, page_id) VALUES (?1, ?2)", [book, page])?;
        }
        let whole = same(graph, &|out| self.graph(out, page).map(|_| ()))?
            && same(orders, &|out| self.siblings(out, container))?
            && same(contents, &|out| self.contents(out, container))?
            && self.selected(book, page)? == selected;
        if !whole {
            return Err(PersistenceError::Conflict(format!("the restored Page {page} is not the one that was deleted")));
        }
        Ok(Ok(Restored { page, book, chapter, at: 0 }))
    }

    /// Why the Page cannot be what it was again.
    #[expect(clippy::too_many_arguments, reason = "the parts of one snapshot, each read once")]
    fn not_restorable(
        &self,
        page: i64,
        book: i64,
        container: Container,
        parent: Node<'_>,
        revisions: &Node<'_>,
        connected: [&Node<'_>; 2],
        created: Option<&str>,
    ) -> Result<Option<Refusal>, PersistenceError> {
        let refused = |code| Ok(Some(Refusal::code(code)));
        // A record's time tells it from another under its id.
        let created_at = member(parent, "bookCreatedAt")?.string().ok_or_else(malformed)?;
        if self.book(book)?.is_none_or(|found| found.created_at != created_at) {
            return refused(PARENT_MISSING);
        }
        if let Container::Chapter(chapter) = container {
            let created_at = member(parent, "chapterCreatedAt")?.string().ok_or_else(malformed)?;
            if self.chapter(chapter)?.is_none_or(|found| found.book_id != book || found.created_at != created_at) {
                return refused(PARENT_CHANGED);
            }
        }
        let mut taken = self.conn.prepare("SELECT EXISTS (SELECT 1 FROM note_revisions WHERE id = ?1)")?;
        let mut occupied = self.page(page)?.is_some();
        for revision in revisions.elements() {
            if occupied {
                break;
            }
            self.check_interrupted()?;
            occupied = taken.query_row([number(member(revision, "id")?)?], |row| row.get(0))?;
        }
        if let Some(operation) = created {
            occupied = occupied
                || self.conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM note_creation_operations WHERE operation_id = ?1)",
                    [operation],
                    |row| row.get::<_, bool>(0),
                )?;
        }
        if occupied {
            return refused(ID_CONFLICT);
        }
        for (table, ids) in ["projects", "assets"].into_iter().zip(connected) {
            let gone: bool = self.conn.query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM json_each(?1) WHERE value NOT IN (SELECT id FROM {table}))"),
                [raw(ids)?],
                |row| row.get(0),
            )?;
            if gone {
                return refused(ASSOCIATION_MISSING);
            }
        }
        Ok(None)
    }

    /// Inserts the rows `rows` tells of, each column a member of its name.
    fn reinsert<'a>(&self, table: &str, columns: &[&'static str; 8], rows: impl IntoIterator<Item = Node<'a>>) -> Result<(), PersistenceError> {
        let insert = format!("INSERT INTO {table} ({}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)", columns.join(", "));
        let mut insert = self.conn.prepare(&insert)?;
        for row in rows {
            self.check_interrupted()?;
            for (at, value) in row.fields(*columns).into_iter().enumerate() {
                insert.raw_bind_parameter(at + 1, bindable(value.ok_or_else(malformed)?)?)?;
            }
            insert.raw_execute()?;
        }
        Ok(())
    }

    /// Gives the Book's contents the entries and positions of `entries`,
    /// which name everything it holds now.
    fn replace_contents(&self, book: i64, entries: Node<'_>) -> Result<(), PersistenceError> {
        let mut last = 0;
        for entry in entries.elements() {
            last = last.max(number(member(entry, "sort_order")?)?);
        }
        // A position is unique at every single step.
        self.conn.execute(
            "UPDATE book_contents
             SET sort_order = sort_order + 1 + MAX(?2, (SELECT MAX(sort_order) FROM book_contents WHERE book_id = ?1))
             WHERE book_id = ?1",
            [book, last],
        )?;
        let mut place = self.conn.prepare(
            "INSERT INTO book_contents (book_id, item_type, item_id, sort_order) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (book_id, item_type, item_id) DO UPDATE SET sort_order = excluded.sort_order",
        )?;
        for entry in entries.elements() {
            self.check_interrupted()?;
            let [Some(kind), Some(id), Some(at)] = entry.fields(["item_type", "item_id", "sort_order"]) else { return Err(malformed()) };
            place.execute(params![book, kind.string().ok_or_else(malformed)?, number(id)?, number(at)?])?;
        }
        Ok(())
    }

    /// Clears the snapshots that can no longer be used and removes old
    /// receipts. Its failure undoes only itself.
    pub fn clear_expired_deletions(&self) {
        let at = now_ms();
        if self.conn.execute_batch("SAVEPOINT expired_deletions").is_err() {
            return;
        }
        let cleared = self
            .conn
            .execute("UPDATE note_deletion_snapshots SET snapshot_json = NULL WHERE expires_at <= ?1 AND typeof(snapshot_json) <> 'null'", [at])
            .and_then(|_| self.conn.execute("DELETE FROM note_deletion_snapshots WHERE expires_at <= ?1", [at - RECEIPT_MS]));
        let end = if cleared.is_ok() { "RELEASE expired_deletions" } else { "ROLLBACK TO expired_deletions; RELEASE expired_deletions" };
        let _ = self.conn.execute_batch(end);
    }
}

fn object(out: &mut Sink<'_>, row: &rusqlite::Row<'_>, names: &[&str]) -> Result<(), PersistenceError> {
    for (at, name) in names.iter().enumerate() {
        out.put(if at == 0 { b"{\"" } else { b",\"" });
        out.put(name.as_bytes());
        out.put(b"\":");
        out.value(row.get_ref(at)?)?;
    }
    out.put(b"}");
    Ok(())
}

/// The title in the beginning of a snapshot; `None` if it is not there whole.
fn title_in(head: &[u8]) -> Option<String> {
    const NAME: &[u8] = b"\"title\":\"";
    let from = head.windows(NAME.len()).position(|window| window == NAME)? + NAME.len() - 1;
    let mut escaped = false;
    let end = head[from + 1..].iter().position(|byte| {
        let ends = !escaped && *byte == b'"';
        escaped = !escaped && *byte == b'\\';
        ends
    })?;
    serde_json::from_slice(&head[from..from + end + 2]).ok()
}

impl Store {
    /// The first bytes of the snapshot in row `row`, without reading the rest
    /// of it, which every function of SQL would.
    fn snapshot_head(&self, row: i64) -> Option<Vec<u8>> {
        let mut blob = std::ptr::null_mut();
        let (schema, table, column) = (c"main", c"note_deletion_snapshots", c"snapshot_json");
        // SAFETY: the connection is open and used by this thread alone; the
        // names are NUL-terminated and live through the call; on success the
        // handle is closed below, once, before anything else is done with it.
        unsafe {
            let opened = ffi::sqlite3_blob_open(self.conn.handle(), schema.as_ptr(), table.as_ptr(), column.as_ptr(), row, 0, &raw mut blob);
            if opened != ffi::SQLITE_OK {
                ffi::sqlite3_blob_close(blob);
                return None;
            }
            let bytes = usize::try_from(ffi::sqlite3_blob_bytes(blob)).unwrap_or(0).min(HEAD_BYTES);
            let mut head = vec![0u8; bytes];
            let read = ffi::sqlite3_blob_read(blob, head.as_mut_ptr().cast(), bytes as c_int, 0);
            ffi::sqlite3_blob_close(blob);
            (read == ffi::SQLITE_OK).then_some(head)
        }
    }

    /// Writes the receipts `select` gives (their rowid first) as records,
    /// each with its Page's title if `titled`.
    fn write_deletions(&self, out: &mut Snapshot<'_>, select: &str, of: impl rusqlite::Params, titled: bool) -> Result<(), Halt> {
        let mut statement = self.conn.prepare(select)?;
        let columns = statement.column_count() - 1;
        let mut rows = statement.query(of)?;
        while let Some(row) = rows.next()? {
            let title = if titled { self.snapshot_head(row.get(0)?).as_deref().and_then(title_in) } else { None };
            out.values(tag::DELETION, columns + 1, |at| {
                if at < columns {
                    return row.get_ref(at + 1);
                }
                Ok(title.as_ref().map_or(ValueRef::Null, |title| ValueRef::Text(title.as_bytes())))
            })?;
        }
        Ok(())
    }

    /// One of the owner's deletions, of any state. Read-only.
    pub fn browse_deletion(&self, out: &mut Snapshot<'_>, named: &Named) -> Result<(), Halt> {
        let select = format!("{} WHERE id = ?2 AND owner_key = ?3", receipts());
        self.write_deletions(out, &select, params![now_ms(), named.deletion, named.owner_key], false)
    }

    /// The owner's deletions out of `parent` that can be undone, newest
    /// first, and one more than [`LIST_LIMIT`] if there are more. Read-only.
    pub fn browse_deletions(&self, out: &mut Snapshot<'_>, owner_key: &str, parent: Container) -> Result<(), Halt> {
        let (within, id) = match parent {
            Container::Book(id) => ("book_id = ?3 AND chapter_id IS NULL", id),
            Container::Chapter(id) => ("chapter_id = ?3", id),
        };
        let select = format!(
            "{} WHERE owner_key = ?2 AND {within} AND restored_at IS NULL AND typeof(snapshot_json) <> 'null' AND expires_at > ?1
               AND snapshot_version = {VERSION} ORDER BY created_at DESC, rowid DESC LIMIT {}",
            receipts(),
            LIST_LIMIT + 1
        );
        self.write_deletions(out, &select, params![now_ms(), owner_key, id], true)
    }
}

/// The columns of a receipt ([`tag::DELETION`]) at the instant `?1`.
fn receipts() -> String {
    format!(
        "SELECT rowid, id, note_id, book_id, chapter_id, created_at, expires_at, restored_at,
                CASE WHEN restored_at IS NOT NULL THEN 'restored' WHEN expires_at <= ?1 THEN 'expired' ELSE 'available' END,
                CASE WHEN restored_at IS NOT NULL THEN '{ALREADY_RESTORED}' WHEN expires_at <= ?1 THEN '{EXPIRED}'
                     WHEN snapshot_version <> {VERSION} THEN '{UNAVAILABLE}' WHEN typeof(snapshot_json) = 'null' THEN '{EXPIRED}' END
         FROM note_deletion_snapshots"
    )
}

#[cfg(test)]
mod tests;
