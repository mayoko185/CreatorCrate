//! Whole Books taken out of the application and brought into it.
//!
//! **Export** ([`export`]) tells everything of the selected Books that an
//! archive holds, in the order of the shelf and of each Book's hierarchy, as
//! one snapshot. A project or an asset is told by what finds it elsewhere (its
//! locator), never by its id; one a revision was connected to that is gone is
//! only counted. A Book whose stored hierarchy, preview or revisions are
//! damaged ends the read with what is wrong ([`export::tag::DAMAGE`]).
//! The image of a cover is not here: only what it is made from.
//!
//! **Import** ([`Write::import_books`]) creates every Book of a submitted
//! plan, or none, in the caller's one transaction. The plan names what is in
//! it by position: a Chapter's Pages, the contents of a Book and its chosen
//! Pages are indices into the Book's own lists. [`Import::of`] checks all of
//! that, and what decides that a cover cannot be linked is read before
//! anything is written. A cover the archive brings itself is named by what it
//! was staged as; its file is in its place before the transaction begins
//! (`crate::covers`).
//!
//! **What an import holds** is counted when it is checked
//! ([`Import::working_bytes`]). The plan stays the text that was delivered
//! and is walked where it is; beside it there are one text being written,
//! the ids and places of one Book, and what is told afterwards. No title of
//! another Book is kept to find a free one ([`WINDOW`]), and no locator to
//! find it again: SQLite looks each up by its index.
//!
//! **What an import tells** ([`Imported`]) repeats nothing of the plan: the
//! ids it created and, for each submitted association in order, one bit.

use std::borrow::Cow;

use base64::Engine as _;
use rusqlite::{OptionalExtension, Statement, params};

use super::PersistenceError;
use super::category::management::{js_trim, utf16_units};
use super::covers::{self, Managed};
use super::creation::{Decided, Refusal};
use super::previews;
use super::records::Write;
use crate::specification::json::Node;
use crate::specification::{ALLOCATION_OVERHEAD, vec as heap_of};

/// The most Books one archive holds.
pub const BOOKS: usize = 256;
/// The most associations one import resolves: with every Book's ids, one bit
/// for each still fits one reply. A manifest of the largest size names fewer
/// than 200,000.
pub const ASSOCIATIONS: usize = 240_000;
/// An asset a plan links as a cover is not one that can be linked now.
pub const COVER_CHANGED: &str = "PROJECT_COVER_CHANGED";

/// The most UTF-16 code units of any title.
const TITLE_UNITS: usize = 200;
/// How many numbered titles one pass over the shelf looks for a free one
/// among.
const WINDOW: i64 = 8192;
/// The longest number a numbered title is recognized by.
const DIGITS: usize = 15;
/// An id with its comma.
const ID_BYTES: usize = 20;
/// What one text takes besides the plan: decoded, bound in SQLite, and in
/// its row.
const TEXT_COPIES: u64 = 3;
/// The prepared statements of an import, their columns and its titles.
const STATEMENTS_BYTES: u64 = 32 * 1024;
/// The objects an outcome is told in, beside its lists and its bits.
const TELLING_BYTES: u64 = 4 * 1024;

/// What an import may hold at once, as far as its plan decides it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    books: usize,
    associations: usize,
    /// The most of one Book.
    pages: usize,
    chapters: usize,
    /// The most of one Page.
    revisions: usize,
    /// The most projects or assets of one Page or revision.
    ids: usize,
    /// The longest text, as it is written in the plan.
    text: usize,
    /// The covers the archive brings itself.
    staged: usize,
}

/// The cover a Book of a plan is given.
#[derive(Clone, Copy)]
enum Cover {
    Asset(i64),
    /// The next of those the archive brings.
    Staged,
}

/// A checked plan: its text and what was counted of it.
#[derive(Debug)]
pub struct Import {
    text: Vec<u8>,
    counts: Counts,
}

/// Where a Page is: the index of its Chapter, if any, and its position there
/// or among the Pages directly in the Book.
type Place = (Option<u32>, u32);

/// A Book of a plan, its parts not yet read.
struct Planned<'a> {
    title: Node<'a>,
    created_at: Node<'a>,
    updated_at: Node<'a>,
    chapters: Node<'a>,
    pages: Node<'a>,
    contents: Node<'a>,
    preview: Node<'a>,
    cover: Option<Node<'a>>,
}

const fn allocated(bytes: usize) -> u64 {
    if bytes == 0 { 0 } else { bytes as u64 + ALLOCATION_OVERHEAD }
}

fn fields<'a, const N: usize>(node: Node<'a>, names: [&'static str; N]) -> Result<[Node<'a>; N], String> {
    let found = node.fields(names);
    let mut present = [node; N];
    for (at, value) in found.into_iter().enumerate() {
        present[at] = value.ok_or_else(|| format!("the plan lacks a \"{}\"", names[at]))?;
    }
    Ok(present)
}

fn text(node: Node<'_>) -> Result<Cow<'_, str>, String> {
    node.text().ok_or_else(|| "the plan has something else than a string for a text".to_owned())
}

fn index(node: Node<'_>, below: usize) -> Result<usize, String> {
    (!node.is_object() && !node.is_array())
        .then(|| node.value().as_u64())
        .flatten()
        .and_then(|index| usize::try_from(index).ok())
        .filter(|index| *index < below)
        .ok_or_else(|| "the plan names something it does not have".to_owned())
}

impl<'a> Planned<'a> {
    fn of(book: Node<'a>) -> Result<Planned<'a>, String> {
        let [title, created_at, updated_at, chapters, pages, contents, preview] =
            fields(book, ["title", "created_at", "updated_at", "chapters", "pages", "contents", "preview"])?;
        if ![chapters, pages, contents].iter().all(Node::is_array) {
            return Err("the plan has something else than a list in a Book".to_owned());
        }
        Ok(Planned { title, created_at, updated_at, chapters, pages, contents, preview, cover: book.fields(["cover"])[0] })
    }

    /// The place of each Page. Every Chapter must be once in the contents,
    /// and every Page once in them or in a Chapter.
    fn places(&self) -> Result<Vec<Place>, String> {
        const NOWHERE: Place = (None, u32::MAX);
        let mut places = vec![NOWHERE; self.pages.elements().count()];
        let mut chapters = vec![false; self.chapters.elements().count()];
        let mut put = |page: Node<'_>, place: Place| {
            let at = index(page, places.len())?;
            if std::mem::replace(&mut places[at], place) == NOWHERE { Ok(()) } else { Err("the plan has a Page in two places".to_owned()) }
        };
        for (chapter, node) in (0..).zip(self.chapters.elements()) {
            let [pages] = fields(node, ["pages"])?;
            for (position, page) in (0..).zip(pages.elements()) {
                put(page, (Some(chapter), position))?;
            }
        }
        let mut direct = 0;
        for entry in self.contents.elements() {
            match entry.fields(["chapter", "page"]) {
                [Some(chapter), None] => {
                    let at = index(chapter, chapters.len())?;
                    if std::mem::replace(&mut chapters[at], true) {
                        return Err("the plan has a Chapter in two places".to_owned());
                    }
                }
                [None, Some(page)] => {
                    put(page, (None, direct))?;
                    direct += 1;
                }
                _ => return Err("the contents of a Book name each a \"chapter\" or a \"page\"".to_owned()),
            }
        }
        if chapters.contains(&false) || places.contains(&NOWHERE) {
            return Err("the plan has a Chapter or a Page in no place".to_owned());
        }
        Ok(places)
    }
}

impl Counts {
    /// A text to be stored, counted.
    fn text<'a>(&mut self, node: Node<'a>) -> Result<Cow<'a, str>, String> {
        self.text = self.text.max(node.len());
        text(node)
    }

    fn title(&mut self, node: Node<'_>) -> Result<(), String> {
        let title = self.text(node)?;
        if js_trim(&title).is_empty() || utf16_units(&title) > TITLE_UNITS {
            return Err("the plan has a title nothing can have".to_owned());
        }
        Ok(())
    }

    /// `YYYY-MM-DD HH:MM:SS`, as SQLite writes a time.
    fn times<const N: usize>(&mut self, nodes: [Node<'_>; N]) -> Result<(), String> {
        for node in nodes {
            let time = self.text(node)?;
            let shaped = time.len() == 19
                && time.bytes().zip(*b"0000-00-00 00:00:00").all(|(byte, like)| if like == b'0' { byte.is_ascii_digit() } else { byte == like });
            if !shaped {
                return Err("the plan has a time that is none".to_owned());
            }
        }
        Ok(())
    }

    /// The associations of a Page or a revision.
    fn associations(&mut self, projects: Node<'_>, assets: Node<'_>) -> Result<(), String> {
        let (mut of_projects, mut of_assets) = (0, 0);
        for slug in projects.elements() {
            self.text(slug)?;
            of_projects += 1;
        }
        for asset in assets.elements() {
            self.locator(asset)?;
            of_assets += 1;
        }
        self.ids = self.ids.max(of_projects).max(of_assets);
        self.associations += of_projects + of_assets;
        Ok(())
    }

    fn locator(&mut self, asset: Node<'_>) -> Result<(), String> {
        for part in locator(asset)? {
            self.text(part)?;
        }
        Ok(())
    }

    fn book(&mut self, book: &Planned<'_>) -> Result<(), String> {
        self.title(book.title)?;
        self.times([book.created_at, book.updated_at])?;
        self.chapters = self.chapters.max(book.chapters.elements().count());
        for chapter in book.chapters.elements() {
            let [title, created_at, updated_at] = fields(chapter, ["title", "created_at", "updated_at"])?;
            self.title(title)?;
            self.times([created_at, updated_at])?;
        }
        let pages = book.places()?.len();
        self.pages = self.pages.max(pages);
        for page in book.pages.elements() {
            let [title, content, created_at, updated_at, projects, assets, revisions] =
                fields(page, ["title", "content", "created_at", "updated_at", "projects", "assets", "revisions"])?;
            self.title(title)?;
            self.text(content)?;
            self.times([created_at, updated_at])?;
            self.associations(projects, assets)?;
            self.revisions = self.revisions.max(revisions.elements().count());
            for revision in revisions.elements() {
                let [title, content, source_updated_at, created_at, projects, assets] =
                    fields(revision, ["title", "content", "source_updated_at", "created_at", "projects", "assets"])?;
                self.title(title)?;
                self.text(content)?;
                self.times([source_updated_at, created_at])?;
                self.associations(projects, assets)?;
            }
        }
        let [mode, count, chosen] = fields(book.preview, ["mode", "random_count", "pages"])?;
        if previews::mode(&text(mode)?).is_none() || count.value().as_i64().and_then(previews::count).is_none() {
            return Err("the plan has preview settings no Book can have".to_owned());
        }
        let mut once = vec![false; pages];
        for page in chosen.elements() {
            if std::mem::replace(&mut once[index(page, pages)?], true) {
                return Err("the plan chooses a Page twice".to_owned());
            }
        }
        match book.cover {
            Some(cover) if cover.is_object() => {
                staged_as(cover)?;
                self.staged += 1;
                Ok(())
            }
            Some(cover) => self.locator(cover),
            None => Ok(()),
        }
    }
}

/// `[<project's slug>, <asset's path>]`.
fn locator(asset: Node<'_>) -> Result<[Node<'_>; 2], String> {
    let mut parts = asset.elements();
    match (parts.next(), parts.next(), parts.next()) {
        (Some(slug), Some(path), None) => Ok([slug, path]),
        _ => Err("the plan names an asset by its project's slug and its path".to_owned()),
    }
}

/// `{ "staged": <what the cover was staged as> }`.
fn staged_as(cover: Node<'_>) -> Result<String, String> {
    cover.fields(["staged"])[0].filter(Node::is_string).and_then(|node| node.string()).ok_or_else(|| "the plan names a cover by nothing".to_owned())
}

impl Import {
    /// What the covers the archive brings were staged as, in the order of
    /// their Books.
    pub fn staged(&self) -> Result<Vec<String>, String> {
        let [books] = fields(Node::root(&self.text), ["books"])?;
        let mut staged = Vec::with_capacity(self.counts.staged);
        for book in books.elements() {
            if let Some(cover) = book.fields(["cover"])[0].filter(Node::is_object) {
                staged.push(staged_as(cover)?);
            }
        }
        Ok(staged)
    }

    /// Whether the archive brings covers of its own.
    pub fn brings_covers(&self) -> bool {
        self.counts.staged > 0
    }

    /// The plan the accepted JSON text `specification` holds as `"books"`,
    /// checked completely. The text itself is given later ([`Import::keep`]).
    pub fn of(specification: &[u8]) -> Result<Import, String> {
        let [books] = fields(Node::root(specification), ["books"])?;
        let mut counts = Counts::default();
        for book in books.elements() {
            counts.books += 1;
            counts.book(&Planned::of(book)?)?;
        }
        if counts.books == 0 || counts.books > BOOKS || counts.associations > ASSOCIATIONS {
            return Err("the plan has no Book, or more than one import takes".to_owned());
        }
        Ok(Import { text: Vec::new(), counts })
    }

    /// Takes the text it was read from, as it is.
    pub fn keep(&mut self, specification: Vec<u8>) {
        self.text = specification;
    }

    /// What the plan takes and what importing it holds beside it at most.
    pub fn working_bytes(&self) -> u64 {
        let Counts { books, pages, chapters, revisions, ids, text, .. } = self.counts;
        let lists = allocated(2 + ID_BYTES * ids);
        heap_of(&self.text)
            + TEXT_COPIES * allocated(text)
            + allocated(books * size_of::<Option<Cover>>())
            + allocated(pages * size_of::<Place>())
            + allocated(chapters)
            + allocated((chapters + pages) * size_of::<i64>())
            + allocated(revisions * size_of::<(Node<'_>, usize)>())
            + allocated(ids * size_of::<i64>())
            + 2 * TEXT_COPIES * lists
            + allocated(self.counts.associations.div_ceil(8))
            + STATEMENTS_BYTES
            + self.told_bytes()
    }

    /// What is told afterwards, as it is kept and once more as it is told.
    pub fn told_bytes(&self) -> u64 {
        let bits = base64::encoded_len(self.counts.associations.div_ceil(8), true).unwrap_or(usize::MAX);
        let book = allocated(4 * size_of::<serde_json::Value>()) as usize + size_of::<serde_json::Value>();
        TELLING_BYTES + allocated(self.counts.books * size_of::<Created>()) + allocated(self.counts.books * book) + 2 * allocated(bits)
    }
}

/// One imported Book.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Created {
    pub id: i64,
    /// The number its title ends with to be another than every other Book's,
    /// or 0.
    pub suffix: i64,
    /// The ids of its first Chapter and Page, if any; every further one is
    /// the next.
    pub chapter: Option<i64>,
    pub page: Option<i64>,
}

/// What an import did.
#[derive(Debug, PartialEq, Eq)]
pub struct Imported {
    /// In the order of the plan.
    pub books: Vec<Created>,
    /// Base64 of a bit for each association of the plan in its order (of a
    /// Page its projects, then its assets, then likewise each revision's),
    /// the lowest of a byte first: set where nothing was found.
    pub unresolved: String,
}

/// The bytes of the longest beginning of `text` of at most `units` UTF-16
/// code units, no character of it divided.
fn beginning(text: &str, units: usize) -> usize {
    let mut taken = 0;
    for (at, character) in text.char_indices() {
        taken += character.len_utf16();
        if taken > units {
            return at;
        }
    }
    text.len()
}

/// A title as every Book but one may have it, and that title numbered.
struct Titles<'t> {
    base: &'t str,
    /// The length of what comes before a number of so many digits.
    stems: [usize; DIGITS + 1],
}

impl<'t> Titles<'t> {
    fn of(submitted: &'t str) -> Titles<'t> {
        let base = js_trim(submitted);
        Titles { base, stems: std::array::from_fn(|digits| beginning(base, TITLE_UNITS - 1 - digits)) }
    }

    fn plain(&self) -> &'t str {
        &self.base[..beginning(self.base, TITLE_UNITS)]
    }

    fn numbered(&self, number: i64) -> String {
        let digits = number.to_string();
        format!("{}-{digits}", &self.base[..self.stems[digits.len().min(DIGITS)]])
    }

    /// The number `title` is this one numbered with, if it is.
    fn number(&self, title: &[u8]) -> Option<i64> {
        let at = title.iter().rposition(|byte| *byte == b'-')?;
        let digits = &title[at + 1..];
        let counted = (1..=DIGITS).contains(&digits.len()) && digits[0] != b'0' && digits.iter().all(u8::is_ascii_digit);
        if !counted || title[..at] != self.base.as_bytes()[..self.stems[digits.len()]] {
            return None;
        }
        std::str::from_utf8(digits).ok()?.parse().ok()
    }
}

/// Finds what the locators of a plan name, and notes which name nothing.
struct Finding<'c> {
    project: Statement<'c>,
    asset: Statement<'c>,
    /// What was found of one list, ascending and each once, as a revision
    /// keeps it.
    ids: Vec<i64>,
    unresolved: Vec<u8>,
}

impl Finding<'_> {
    /// Finds each of `list`, whose first is the association `at`.
    fn list(&mut self, w: &Write<'_>, list: Node<'_>, mut at: usize) -> Result<(), PersistenceError> {
        self.ids.clear();
        for named in list.elements() {
            w.check_interrupted()?;
            let id = if named.is_array() {
                let [slug, path] = locator(named).map_err(PersistenceError::Conflict)?;
                self.asset.query_row([plain(slug)?, plain(path)?], |row| row.get(0)).optional()?
            } else {
                self.project.query_row([plain(named)?], |row| row.get(0)).optional()?
            };
            match id {
                Some(id) => self.ids.push(id),
                None => self.unresolved[at / 8] |= 1 << (at % 8),
            }
            at += 1;
        }
        self.ids.sort_unstable();
        self.ids.dedup();
        Ok(())
    }

    /// What was found last, as a revision keeps it.
    fn write_to(&self, json: &mut String) {
        use std::fmt::Write as _;
        json.clear();
        json.push('[');
        for (at, id) in self.ids.iter().enumerate() {
            let _ = write!(json, "{}{id}", if at == 0 { "" } else { "," });
        }
        json.push(']');
    }
}

/// A text of the checked plan.
fn plain(node: Node<'_>) -> Result<Cow<'_, str>, PersistenceError> {
    text(node).map_err(PersistenceError::Conflict)
}

/// The members of an object of the checked plan.
fn parts<'a, const N: usize>(node: Node<'a>, names: [&'static str; N]) -> Result<[Node<'a>; N], PersistenceError> {
    fields(node, names).map_err(PersistenceError::Conflict)
}

/// How many associations a Page or a revision of the plan has.
fn associated(node: Node<'_>) -> Result<usize, PersistenceError> {
    let [projects, assets] = parts(node, ["projects", "assets"])?;
    Ok(projects.elements().count() + assets.elements().count())
}

/// `id` follows `before` other ids that began with `first`.
fn follows(first: &mut Option<i64>, before: usize, id: i64) -> Result<i64, PersistenceError> {
    if *first.get_or_insert(id) + before as i64 != id {
        return Err(PersistenceError::Conflict("the ids of an imported Book do not follow each other".to_owned()));
    }
    Ok(id)
}

const FIND_ASSET: &str = "FROM assets a JOIN projects p ON p.id = a.project_id WHERE p.slug = ?1 AND a.relative_path = ?2";

impl Write<'_> {
    /// The title an imported Book is given: the submitted one, or its first
    /// numbered form no Book has; and that number, or 0. The shelf is passed
    /// over, never held.
    fn free_title(&self, shelf: &mut Statement<'_>, submitted: &str) -> Result<(String, i64), PersistenceError> {
        let titles = Titles::of(submitted);
        let mut from = 1;
        loop {
            let mut taken = [0u8; WINDOW as usize / 8];
            let mut free = from == 1;
            let mut rows = shelf.query([])?;
            while let Some(row) = rows.next()? {
                self.check_interrupted()?;
                let title = row.get_ref(0)?.as_bytes().unwrap_or_default();
                free = free && title != titles.plain().as_bytes();
                if let Some(at) = titles.number(title).map(|number| number - from)
                    && (0..WINDOW).contains(&at)
                {
                    taken[at as usize / 8] |= 1 << (at % 8);
                }
            }
            if free {
                return Ok((titles.plain().to_owned(), 0));
            }
            if let Some(at) = (0..WINDOW).find(|at| taken[*at as usize / 8] & (1 << (at % 8)) == 0) {
                return Ok((titles.numbered(from + at), from + at));
            }
            from += WINDOW;
        }
    }

    /// The cover the plan gives each Book, or why an asset cannot be linked.
    fn planned_covers(&self, books: Node<'_>, count: usize) -> Result<Decided<Vec<Option<Cover>>>, PersistenceError> {
        let mut covers = Vec::with_capacity(count);
        let select = format!("SELECT a.id, a.is_present = 1, COALESCE(a.extension, ''), COALESCE(a.mime_type, '') {FIND_ASSET}");
        let mut asset = self.conn.prepare(&select)?;
        for book in books.elements() {
            let Some(cover) = book.fields(["cover"])[0] else {
                covers.push(None);
                continue;
            };
            if cover.is_object() {
                covers.push(Some(Cover::Staged));
                continue;
            }
            let [slug, path] = locator(cover).map_err(PersistenceError::Conflict)?;
            let found = asset
                .query_row([plain(slug)?, plain(path)?], |row| {
                    let eligible = covers::eligible(row.get(1)?, row.get_ref(2)?.as_str()?, row.get_ref(3)?.as_str()?);
                    Ok(eligible.is_ok().then_some(row.get::<_, i64>(0)?))
                })
                .optional()?;
            match found.flatten() {
                Some(asset) => covers.push(Some(Cover::Asset(asset))),
                None => return Ok(Err(Refusal::code(COVER_CHANGED))),
            }
        }
        Ok(Ok(covers))
    }

    /// Creates every Book of the plan at the end of the shelf, with all of
    /// its revisions, however many the application keeps otherwise. `images`
    /// are the covers the archive brings, in the order of their Books.
    pub fn import_books(&self, import: &Import, images: &[Managed]) -> Result<Decided<Imported>, PersistenceError> {
        let Counts { books: count, associations, pages, chapters, revisions, ids, staged, .. } = import.counts;
        if images.len() != staged {
            return Err(PersistenceError::Conflict("the covers of the plan are not those that were published".to_owned()));
        }
        let mut images = images.iter();
        let [books] = parts(Node::root(&import.text), ["books"])?;
        let covers = match self.planned_covers(books, count)? {
            Ok(covers) => covers,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let conn = self.conn;
        let mut shelf = conn.prepare("SELECT title FROM books")?;
        let mut add_book = conn.prepare("INSERT INTO books (title, sort_order, created_at, updated_at) VALUES (?1, ?2, ?3, ?4) RETURNING id")?;
        let mut add_chapter =
            conn.prepare("INSERT INTO chapters (book_id, title, sort_order, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id")?;
        let mut add_page = conn.prepare(
            "INSERT INTO notes (book_id, chapter_id, title, content, sort_order, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING id",
        )?;
        let mut add_entry = conn.prepare("INSERT INTO book_contents (book_id, item_type, item_id, sort_order) VALUES (?1, ?2, ?3, ?4)")?;
        let mut add_revision = conn.prepare(
            "INSERT INTO note_revisions (note_id, title, content, project_ids_json, asset_ids_json, source_updated_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        let mut connect = [
            conn.prepare("INSERT INTO note_projects (note_id, project_id) VALUES (?1, ?2)")?,
            conn.prepare("INSERT INTO note_assets (note_id, asset_id) VALUES (?1, ?2)")?,
        ];
        let mut set_previews = conn.prepare("INSERT INTO book_page_preview_settings (book_id, mode, random_count) VALUES (?1, ?2, ?3)")?;
        let mut choose = conn.prepare("INSERT INTO book_page_preview_pages (book_id, page_id) VALUES (?1, ?2)")?;
        let mut finding = Finding {
            project: conn.prepare("SELECT id FROM projects WHERE slug = ?1")?,
            asset: conn.prepare(&format!("SELECT a.id {FIND_ASSET}"))?,
            ids: Vec::with_capacity(ids),
            unresolved: vec![0; associations.div_ceil(8)],
        };
        let mut lists = [String::with_capacity(2 + ID_BYTES * ids), String::with_capacity(2 + ID_BYTES * ids)];
        let mut chapter_ids: Vec<i64> = Vec::with_capacity(chapters);
        let mut page_ids: Vec<i64> = Vec::with_capacity(pages);
        let mut reversed: Vec<(Node<'_>, usize)> = Vec::with_capacity(revisions);
        let mut created = Vec::with_capacity(count);
        let mut position: i64 = conn.query_row("SELECT COALESCE(MAX(sort_order) + 1, 0) FROM books", [], |row| row.get(0))?;
        // The association told next.
        let mut at = 0;

        for (book, cover) in books.elements().zip(&covers) {
            let book = Planned::of(book).map_err(PersistenceError::Conflict)?;
            let places = book.places().map_err(PersistenceError::Conflict)?;
            let (title, suffix) = self.free_title(&mut shelf, &plain(book.title)?)?;
            let id: i64 =
                add_book.query_row(params![title, position, plain(book.created_at)?, plain(book.updated_at)?], |row| row.get(0))?;
            position += 1;
            let mut told = Created { id, suffix, chapter: None, page: None };

            chapter_ids.clear();
            for (order, chapter) in book.chapters.elements().enumerate() {
                self.check_interrupted()?;
                let [title, created_at, updated_at] = parts(chapter, ["title", "created_at", "updated_at"])?;
                let values = params![id, plain(title)?, order as i64, plain(created_at)?, plain(updated_at)?];
                chapter_ids.push(follows(&mut told.chapter, order, add_chapter.query_row(values, |row| row.get(0))?)?);
            }

            page_ids.clear();
            for (order, (page, (chapter, position))) in book.pages.elements().zip(&places).enumerate() {
                self.check_interrupted()?;
                let [title, content, created_at, updated_at, projects, assets, revisions] =
                    parts(page, ["title", "content", "created_at", "updated_at", "projects", "assets", "revisions"])?;
                let chapter = chapter.map(|chapter| chapter_ids[chapter as usize]);
                let values = params![id, chapter, plain(title)?, plain(content)?, position, plain(created_at)?, plain(updated_at)?];
                let page = follows(&mut told.page, order, add_page.query_row(values, |row| row.get(0))?)?;
                page_ids.push(page);
                for (list, connect) in [projects, assets].into_iter().zip(&mut connect) {
                    finding.list(self, list, at)?;
                    at += list.elements().count();
                    for connected in &finding.ids {
                        connect.execute([page, *connected])?;
                    }
                }
                // Revisions are told newest first and shown by descending
                // id, so the oldest is written first.
                reversed.clear();
                for revision in revisions.elements() {
                    reversed.push((revision, at));
                    at += associated(revision)?;
                }
                while let Some((revision, at)) = reversed.pop() {
                    self.check_interrupted()?;
                    let [title, content, source_updated_at, created_at, projects, assets] =
                        parts(revision, ["title", "content", "source_updated_at", "created_at", "projects", "assets"])?;
                    let mut at = at;
                    for (list, json) in [projects, assets].into_iter().zip(&mut lists) {
                        finding.list(self, list, at)?;
                        at += list.elements().count();
                        finding.write_to(json);
                    }
                    let [of_projects, of_assets] = &lists;
                    let times = (plain(source_updated_at)?, plain(created_at)?);
                    add_revision.execute(params![page, plain(title)?, plain(content)?, of_projects, of_assets, times.0, times.1])?;
                }
            }

            for (order, entry) in book.contents.elements().enumerate() {
                let [chapter, page] = entry.fields(["chapter", "page"]);
                let (kind, of, ids) = if chapter.is_some() { ("chapter", chapter, &chapter_ids) } else { ("page", page, &page_ids) };
                let of = of.ok_or_else(|| "the contents name nothing".to_owned()).and_then(|of| index(of, ids.len()));
                add_entry.execute(params![id, kind, ids[of.map_err(PersistenceError::Conflict)?], order as i64])?;
            }

            let [mode, count, chosen] = parts(book.preview, ["mode", "random_count", "pages"])?;
            set_previews.execute(params![id, plain(mode)?, count.value().as_i64()])?;
            for page in chosen.elements() {
                choose.execute([id, page_ids[index(page, page_ids.len()).map_err(PersistenceError::Conflict)?]])?;
            }
            match cover {
                None => {}
                Some(Cover::Asset(asset)) => {
                    self.store_cover(id, *asset)?;
                }
                Some(Cover::Staged) => {
                    let image = images.next().ok_or_else(|| PersistenceError::Conflict("a cover of the plan was not published".to_owned()))?;
                    self.store_managed_cover(id, image)?;
                }
            }
            created.push(told);
        }
        let unresolved = base64::engine::general_purpose::STANDARD.encode(&finding.unresolved);
        Ok(Ok(Imported { books: created, unresolved }))
    }
}

pub mod export;
#[cfg(test)]
pub(crate) mod tests;
