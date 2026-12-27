//! Which Pages a Book's own page previews (`book_page_preview_settings`,
//! `book_page_preview_pages`): some at random, or those chosen. A Book without
//! a row has the defaults, which are told and never written.
//!
//! The Book Defaults form also saves how every Book shows its navigation, a
//! page default of the application. Both are checked before either is written,
//! and both are written in the caller's one transaction or neither is.

use rusqlite::params;

use super::books::{BOOK_NOT_FOUND, tag, write_rows};
use super::creation::{Decided, FieldMessage, Refusal};
use super::defaults::{Page, Values};
use super::records::Write;
use super::{PersistenceError, Store};
use crate::reads::snapshot::{Halt, Snapshot};

pub const INVALID: &str = "BOOK_PREVIEW_INVALID";
/// A chosen Page is not one of the Book's.
pub const PAGE_NOT_IN_BOOK: &str = "PAGE_NOT_IN_BOOK";

const DEFAULT_MODE: &str = "random";
const DEFAULT_COUNT: i64 = 5;
const MOST: i64 = 25;

/// `mode` as it is stored, if it is one.
pub fn mode(submitted: &str) -> Option<&'static str> {
    ["random", "selected"].into_iter().find(|mode| *mode == submitted)
}

/// How many Pages a Book may preview at random.
pub fn count(submitted: i64) -> Option<i64> {
    (1..=MOST).contains(&submitted).then_some(submitted)
}

/// Submitted settings: `None` for what no Book can have.
#[derive(Debug, PartialEq, Eq)]
pub struct Previews {
    pub mode: Option<&'static str>,
    pub random_count: Option<i64>,
    /// Ascending, each once.
    pub pages: Option<Vec<i64>>,
}

impl Write<'_> {
    /// The complete settings of `submitted`, if the Book can have them.
    /// Writes nothing.
    fn checked_previews<'p>(
        &self,
        book: i64,
        submitted: &'p Previews,
    ) -> Result<Decided<(&'static str, i64, &'p [i64])>, PersistenceError> {
        if self.book(book)?.is_none() {
            return Ok(Err(Refusal::code(BOOK_NOT_FOUND)));
        }
        let Previews { mode: Some(mode), random_count: Some(count), pages: Some(pages) } = submitted else {
            let mut refusal = Refusal::code(INVALID);
            for (missing, field, message) in [
                (submitted.mode.is_none(), "mode", "Mode must be random or selected."),
                (submitted.random_count.is_none(), "randomCount", "Random count must be an integer from 1 through 25."),
                (submitted.pages.is_none(), "selectedPageIds", "Selected Page IDs must be positive integers."),
            ] {
                if missing {
                    refusal.fields.push(FieldMessage { field, message: message.to_owned() });
                }
            }
            return Ok(Err(refusal));
        };
        let mut of_book = self.conn.prepare("SELECT 1 FROM notes WHERE id = ?1 AND book_id = ?2")?;
        for page in pages {
            self.check_interrupted()?;
            if !of_book.exists([*page, book])? {
                let message = "Every selected Page must belong to this Book.";
                return Ok(Err(Refusal::field(PAGE_NOT_IN_BOOK, "selectedPageIds", message)));
            }
        }
        Ok(Ok((mode, *count, pages)))
    }

    fn store_previews(&self, book: i64, (mode, count, pages): (&str, i64, &[i64])) -> Result<(), PersistenceError> {
        self.conn.execute(
            "INSERT INTO book_page_preview_settings (book_id, mode, random_count) VALUES (?1, ?2, ?3)
             ON CONFLICT(book_id) DO UPDATE SET mode = excluded.mode, random_count = excluded.random_count, updated_at = datetime('now')",
            params![book, mode, count],
        )?;
        self.conn.execute("DELETE FROM book_page_preview_pages WHERE book_id = ?1", [book])?;
        let mut choose = self.conn.prepare("INSERT INTO book_page_preview_pages (book_id, page_id) VALUES (?1, ?2)")?;
        for page in pages {
            self.check_interrupted()?;
            choose.execute([book, *page])?;
        }
        Ok(())
    }

    /// Gives the Book exactly the submitted settings.
    pub fn replace_previews(&self, book: i64, submitted: &Previews) -> Result<Decided<()>, PersistenceError> {
        match self.checked_previews(book, submitted)? {
            Ok(checked) => self.store_previews(book, checked).map(Ok),
            Err(refusal) => Ok(Err(refusal)),
        }
    }

    /// Saves the navigation every Book shows and the Book's own previews.
    pub fn save_book_defaults(
        &self,
        book: i64,
        navigation: &Values,
        submitted: &Previews,
    ) -> Result<Decided<()>, PersistenceError> {
        let navigation = match self.checked(Page::BookDetail, navigation, false)? {
            Ok(navigation) => navigation,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let checked = match self.checked_previews(book, submitted)? {
            Ok(checked) => checked,
            Err(refusal) => return Ok(Err(refusal)),
        };
        self.store_page(Page::BookDetail, &navigation)?;
        self.store_previews(book, checked).map(Ok)
    }
}

impl Store {
    /// The settings of a Book ([`tag::PREVIEW`]), then its chosen Pages, as
    /// far as they are still its own. Nothing without the Book.
    pub fn browse_previews(&self, out: &mut Snapshot<'_>, book: i64) -> Result<(), Halt> {
        let mut settings = self.conn.prepare(
            "SELECT COALESCE(s.mode, ?2), COALESCE(s.random_count, ?3)
             FROM books b LEFT JOIN book_page_preview_settings s ON s.book_id = b.id WHERE b.id = ?1",
        )?;
        write_rows(out, tag::PREVIEW, &mut settings, params![book, DEFAULT_MODE, DEFAULT_COUNT])?;
        let mut chosen = self.conn.prepare(
            "SELECT p.page_id FROM book_page_preview_pages p JOIN notes n ON n.id = p.page_id AND n.book_id = p.book_id
             WHERE p.book_id = ?1 AND EXISTS (SELECT 1 FROM book_page_preview_settings s WHERE s.book_id = ?1)
             ORDER BY p.page_id",
        )?;
        write_rows(out, tag::PREVIEW_PAGE, &mut chosen, [book])
    }
}

#[cfg(test)]
mod tests;
