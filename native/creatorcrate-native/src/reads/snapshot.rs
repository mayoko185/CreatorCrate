//! The storage of one paged read's result: a complete, ordered result taken
//! from one database snapshot, written once and then delivered page by page
//! after the read's transaction has closed.
//!
//! **Records.** The result is a sequence of compact JSON arrays, each ended
//! by one line feed, which JSON text never holds unescaped, so a page
//! boundary is found without parsing. A record is `[tag, value, ...]`: a
//! small number naming what it is, then its values by position (null, a
//! number or a string), as the read's own documentation lists them. No
//! record exceeds one page ([`MAX_RECORD_BYTES`]).
//!
//! **Continuations.** A string that does not fit the rest of its record is
//! written ahead of it as records of one string each (`["..."]`), split
//! between characters, and its position in the record holds `[n]`: the
//! string is the last `n` strings not yet taken by an earlier position, in
//! order. No string is ever shortened.
//!
//! **Storage.** One allocation of fixed capacity, made before the database
//! is read and refused rather than aborting when it cannot be made. It never
//! grows and is never copied: a result that would pass [`CEILING_BYTES`]
//! ends the read ([`Halt::TooLarge`]). The workspace beyond the ceiling
//! holds the record being written while it is not yet known to fit.

use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::types::ValueRef;

use crate::jobs::resources::{READ_RESULT_BYTES, SNAPSHOT_BYTES, SNAPSHOT_WORKSPACE_BYTES};
use crate::jobs::{Class, Ledger, Need, Reservation, Resource};

/// The most bytes one retained result holds.
pub const CEILING_BYTES: usize = SNAPSHOT_BYTES as usize;
/// The storage's fixed capacity.
pub const CAPACITY_BYTES: usize = CEILING_BYTES + SNAPSHOT_WORKSPACE_BYTES as usize;
/// The page data of one reply: its records, the commas between them and the
/// brackets around them.
pub const PAGE_BYTES: usize = READ_RESULT_BYTES as usize;
/// The most stored bytes one page takes: its last line feed is not written,
/// and its two brackets are.
const PAGE_SPAN: usize = PAGE_BYTES - 1;
/// The longest record, without its line feed.
pub const MAX_RECORD_BYTES: usize = PAGE_SPAN - 1;
/// What every value still to be written after a string can take at most: a
/// comma with a 64-bit integer, a finite double or a continuation count.
const VALUE_ROOM: usize = 26;
const _: () = assert!(MAX_RECORD_BYTES < SNAPSHOT_WORKSPACE_BYTES as usize);

/// The most encoded text of one continuation record, with room for one more
/// character, which is at most six encoded bytes.
const PART: usize = MAX_RECORD_BYTES - 4 - 6;

/// Why a read produced no complete result. Nothing partial is delivered.
#[derive(Debug)]
pub enum Halt {
    /// What the read holds beside its result is not available now.
    Busy,
    /// The result exceeds [`CEILING_BYTES`].
    TooLarge,
    /// The service retired or was suspended while the result was written.
    Stopped,
    /// The read is not one of this database: a stable code and what it says.
    Refused(&'static str, &'static str),
    Database(rusqlite::Error),
}

impl From<rusqlite::Error> for Halt {
    fn from(error: rusqlite::Error) -> Halt {
        Halt::Database(error)
    }
}

/// One value of a record a test writes.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub enum Item<'a> {
    Null,
    Int(i64),
    Text(&'a str),
}

#[cfg(test)]
impl From<i64> for Item<'_> {
    fn from(value: i64) -> Self {
        Item::Int(value)
    }
}

#[cfg(test)]
impl<'a> Item<'a> {
    fn value(self) -> ValueRef<'a> {
        match self {
            Item::Null => ValueRef::Null,
            Item::Int(number) => ValueRef::Integer(number),
            Item::Text(text) => ValueRef::Text(text.as_bytes()),
        }
    }
}

pub struct Snapshot<'a> {
    bytes: Vec<u8>,
    /// Set once the service retires or is suspended; observed between records.
    stopping: &'a AtomicBool,
    /// Where what a read holds beside its result is reserved.
    ledger: Option<&'a Arc<Ledger>>,
}

impl<'a> Snapshot<'a> {
    /// The one allocation a paged read makes for its result; `None` when it
    /// cannot be made.
    pub fn reserve(stopping: &'a AtomicBool) -> Option<Snapshot<'a>> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(CAPACITY_BYTES).ok()?;
        Some(Snapshot { bytes, stopping, ledger: None })
    }

    /// This storage, with the ledger its read reserves what else it holds in.
    pub fn charging(self, ledger: &'a Arc<Ledger>) -> Snapshot<'a> {
        Snapshot { ledger: Some(ledger), ..self }
    }

    /// Reserves `bytes` a read is about to hold beside its result, for as long
    /// as what is returned is kept. Never waits: a read thread that did would
    /// keep the reads behind it waiting too.
    pub fn hold(&self, bytes: u64) -> Result<Option<Reservation>, Halt> {
        let needs = [(Resource::Structures, Need::new(0, bytes))];
        self.ledger.map(|ledger| ledger.reserve(Class::Ordinary, &needs)).transpose().map_err(|_| Halt::Busy)
    }

    /// Ends a read that is stopping, for one that takes long between two
    /// records.
    pub fn proceed(&self) -> Result<(), Halt> {
        if self.stopping.load(Ordering::Acquire) { Err(Halt::Stopped) } else { Ok(()) }
    }

    /// The bytes of the records written.
    pub fn length(&self) -> usize {
        self.bytes.len()
    }

    /// Puts the records written after the first `length` bytes before them,
    /// for a head that is known only once everything it is about is.
    pub fn lead(&mut self, length: usize) {
        self.bytes.rotate_left(length);
    }

    /// Takes back every record written, for a read whose answer turns out to
    /// be another.
    pub fn clear(&mut self) {
        self.bytes.clear();
    }

    /// The finished storage, moved out as it is.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    #[cfg(test)]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Writes the record `[tag, numbers...]`.
    pub fn numbers(&mut self, tag: u8, numbers: &[i64]) -> Result<(), Halt> {
        self.values(tag, numbers.len(), |index| Ok(ValueRef::Integer(numbers[index])))
    }

    #[cfg(test)]
    pub fn record(&mut self, tag: u8, items: &[Item<'_>]) -> Result<(), Halt> {
        self.values(tag, items.len(), |index| Ok(items[index].value()))
    }

    /// Writes the record `[tag, columns...]` of every column of `row`, each
    /// borrowed from SQLite while it is written.
    pub fn row(&mut self, tag: u8, row: &rusqlite::Row<'_>) -> Result<(), Halt> {
        let columns = row.as_ref().column_count();
        self.values(tag, columns, |index| row.get_ref(index))
    }

    /// Writes the record `[tag, values...]` of `count` values.
    pub fn values<'v>(
        &mut self,
        tag: u8,
        count: usize,
        value: impl Fn(usize) -> rusqlite::Result<ValueRef<'v>>,
    ) -> Result<(), Halt> {
        self.proceed()?;
        let mut start = self.bytes.len();
        self.number('[', i64::from(tag))?;
        for index in 0..count {
            match value(index)? {
                ValueRef::Null => self.push(b",null")?,
                ValueRef::Integer(number) => self.number(',', number)?,
                // JSON has no other numbers; the catalogue stores none.
                ValueRef::Real(number) if !number.is_finite() => self.push(b",null")?,
                ValueRef::Real(number) => {
                    self.room(VALUE_ROOM + 1)?;
                    self.push(b",")?;
                    serde_json::to_writer(&mut self.bytes, &number).map_err(|_| Halt::TooLarge)?;
                }
                ValueRef::Text(text) | ValueRef::Blob(text) => {
                    let length = encoded_length(text);
                    let written = self.bytes.len() - start;
                    let rest = (count - index - 1) * VALUE_ROOM;
                    // The comma, two quotes and the closing bracket.
                    if written + length + 4 + rest <= MAX_RECORD_BYTES {
                        self.push(b",\"")?;
                        self.text(text)?;
                        self.push(b"\"")?;
                    } else {
                        let parts = self.continuations(&mut start, text)?;
                        self.push(b",")?;
                        self.number('[', parts)?;
                        self.push(b"]")?;
                    }
                }
            }
        }
        self.push(b"]\n")?;
        debug_assert!(self.bytes.len() - start <= MAX_RECORD_BYTES + 1);
        self.within()
    }

    /// Writes `text` as continuation records ahead of the record begun at
    /// `start`, which moves behind them, and returns how many there are.
    fn continuations(&mut self, start: &mut usize, text: &[u8]) -> Result<i64, Halt> {
        let begun = self.bytes.len() - *start;
        let mut parts = 1;
        self.open_part()?;
        let mut used = 0;
        let mut failed = None;
        pieces(text, |piece| {
            for character in piece.chars() {
                let length = character_length(character);
                if used + length > PART {
                    if let Err(halt) = self.close_part(start, begun).and_then(|()| self.open_part()) {
                        failed = Some(halt);
                        return false;
                    }
                    parts += 1;
                    used = 0;
                }
                if let Err(halt) = self.character(character) {
                    failed = Some(halt);
                    return false;
                }
                used += length;
            }
            true
        });
        if let Some(halt) = failed {
            return Err(halt);
        }
        self.close_part(start, begun)?;
        Ok(parts)
    }

    fn open_part(&mut self) -> Result<(), Halt> {
        self.push(b"[\"")
    }

    /// Ends the continuation record after the begun record (`begun` bytes
    /// from `start`) and exchanges the two in place.
    fn close_part(&mut self, start: &mut usize, begun: usize) -> Result<(), Halt> {
        self.push(b"\"]\n")?;
        self.bytes[*start..].rotate_left(begun);
        *start = self.bytes.len() - begun;
        self.within()
    }

    fn within(&self) -> Result<(), Halt> {
        if self.bytes.len() > CEILING_BYTES { Err(Halt::TooLarge) } else { Ok(()) }
    }

    fn room(&self, more: usize) -> Result<(), Halt> {
        if self.bytes.len() + more > CAPACITY_BYTES { Err(Halt::TooLarge) } else { Ok(()) }
    }

    fn push(&mut self, bytes: &[u8]) -> Result<(), Halt> {
        self.room(bytes.len())?;
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn number(&mut self, before: char, number: i64) -> Result<(), Halt> {
        self.room(VALUE_ROOM)?;
        write!(self.bytes, "{before}{number}").map_err(|_| Halt::TooLarge)
    }

    fn text(&mut self, text: &[u8]) -> Result<(), Halt> {
        let mut failed = None;
        pieces(text, |piece| {
            // Whole runs that need no escape are copied at once.
            let mut run = 0;
            for (at, byte) in piece.bytes().enumerate() {
                if escape_length(byte) == 1 {
                    continue;
                }
                let written = self
                    .push(&piece.as_bytes()[run..at])
                    .and_then(|()| self.character(char::from(byte)));
                if let Err(halt) = written {
                    failed = Some(halt);
                    return false;
                }
                run = at + 1;
            }
            if let Err(halt) = self.push(&piece.as_bytes()[run..]) {
                failed = Some(halt);
                return false;
            }
            true
        });
        failed.map_or(Ok(()), Err)
    }

    fn character(&mut self, character: char) -> Result<(), Halt> {
        match character {
            '"' => self.push(b"\\\""),
            '\\' => self.push(b"\\\\"),
            '\n' => self.push(b"\\n"),
            '\r' => self.push(b"\\r"),
            '\t' => self.push(b"\\t"),
            '\u{0}'..='\u{1f}' => {
                self.room(6)?;
                write!(self.bytes, "\\u{:04x}", u32::from(character)).map_err(|_| Halt::TooLarge)
            }
            other => self.push(other.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
}

/// The stored records of the page starting at `offset`: as many whole records
/// as one page holds, at least one. `offset` is a record's start within
/// `bytes`.
pub fn page(bytes: &[u8], offset: usize) -> &[u8] {
    let limit = bytes.len().min(offset + PAGE_SPAN);
    let end = if limit == bytes.len() {
        limit
    } else {
        // Every record with its line feed fits one page, so one ends here.
        offset + bytes[offset..limit].iter().rposition(|byte| *byte == b'\n').map_or(limit - offset, |at| at + 1)
    };
    &bytes[offset..end]
}

/// `text` as SQLite holds it, given as valid text in order, U+FFFD standing
/// for each ill-formed sequence as better-sqlite3 decodes it. Stops once
/// `each` returns false.
fn pieces(text: &[u8], mut each: impl FnMut(&str) -> bool) {
    for chunk in text.utf8_chunks() {
        if !each(chunk.valid()) || (!chunk.invalid().is_empty() && !each("\u{fffd}")) {
            return;
        }
    }
}

const fn escape_length(byte: u8) -> usize {
    match byte {
        b'"' | b'\\' | b'\n' | b'\r' | b'\t' => 2,
        0..=0x1f => 6,
        _ => 1,
    }
}

fn character_length(character: char) -> usize {
    match u8::try_from(character) {
        Ok(byte) if byte.is_ascii() => escape_length(byte),
        _ => character.len_utf8(),
    }
}

/// The most stored bytes a record of `text` alone takes, however it is
/// continued: each continuation ends at most one character early.
pub fn text_bytes(text: &[u8]) -> usize {
    let length = encoded_length(text);
    length + (length / (PART - 6) + 1) * "[\"\"]\n".len() + "[255,[]]\n".len() + VALUE_ROOM
}

fn encoded_length(text: &[u8]) -> usize {
    let mut length = 0;
    pieces(text, |piece| {
        length += piece.bytes().map(escape_length).sum::<usize>();
        true
    });
    length
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// The values of every record, its continuations joined as a client does.
    pub(super) fn decoded(bytes: &[u8]) -> Vec<Vec<Value>> {
        let mut parts: Vec<String> = Vec::new();
        let mut records = Vec::new();
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            assert!(line.len() <= MAX_RECORD_BYTES + 1, "a record of {} bytes", line.len());
            let Value::Array(values) = serde_json::from_slice(line).unwrap() else { panic!("a record is an array") };
            if let [Value::String(part)] = values.as_slice() {
                parts.push(part.clone());
                continue;
            }
            let mut taken = 0;
            let values = values
                .into_iter()
                .map(|value| match value {
                    Value::Array(count) => {
                        let count = count[0].as_u64().unwrap() as usize;
                        let text = parts[taken..taken + count].concat();
                        taken += count;
                        Value::String(text)
                    }
                    other => other,
                })
                .collect();
            assert_eq!(taken, parts.len(), "every continuation belongs to its record");
            parts.clear();
            records.push(values);
        }
        records
    }

    fn pages(bytes: &[u8]) -> Vec<&[u8]> {
        let (mut offset, mut pages) = (0, Vec::new());
        while offset < bytes.len() {
            let records = page(bytes, offset);
            assert!(!records.is_empty() && records.ends_with(b"\n") && records.len() < PAGE_BYTES);
            offset += records.len();
            pages.push(records);
        }
        pages
    }

    #[test]
    fn records_carry_every_value_exactly() {
        let live = AtomicBool::new(false);
        let mut snapshot = Snapshot::reserve(&live).unwrap();
        let awkward = "a\"b\\c\n\r\t\u{1}\u{1f}é漢🙂\u{2028}";
        snapshot
            .record(7, &[Item::Null, i64::MIN.into(), i64::MAX.into(), Item::Text(awkward), Item::Text(""), 1.into()])
            .unwrap();
        assert_eq!(snapshot.bytes().iter().filter(|byte| **byte == b'\n').count(), 1);
        assert_eq!(
            decoded(snapshot.bytes()),
            [[Value::from(7), Value::Null, i64::MIN.into(), i64::MAX.into(), awkward.into(), "".into(), 1.into()]]
        );
    }

    #[test]
    fn ill_formed_text_is_replaced_as_the_application_replaces_it() {
        let live = AtomicBool::new(false);
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let mut snapshot = Snapshot::reserve(&live).unwrap();
        let mut statement = conn.prepare("SELECT CAST(x'61ff62e282' AS TEXT), 1.5, 2.0, 9e999").unwrap();
        let mut rows = statement.query([]).unwrap();
        snapshot.row(1, rows.next().unwrap().unwrap()).unwrap();
        let expected = String::from_utf8_lossy(&[0x61, 0xff, 0x62, 0xe2, 0x82]).into_owned();
        assert_eq!(decoded(snapshot.bytes())[0][1..], [Value::from(expected), 1.5.into(), 2.0.into(), Value::Null]);
    }

    /// Strings longer than a record, of characters of every encoded length,
    /// are split between characters and joined back exactly, several in one
    /// record, and records and pages keep their bounds.
    #[test]
    fn oversized_strings_continue_between_characters() {
        let live = AtomicBool::new(false);
        for unit in ["x", "é", "漢", "🙂", "\u{1}", "\"", "a漢\u{2}\\🙂"] {
            let mut snapshot = Snapshot::reserve(&live).unwrap();
            let long = unit.repeat(3 * MAX_RECORD_BYTES / unit.len() + 1);
            let near = unit.repeat(MAX_RECORD_BYTES / 6 / unit.len());
            let items = [Item::Int(1), Item::Text(&long), Item::Text("short"), Item::Text(&near), Item::Text(&long), Item::Null];
            snapshot.record(3, &items).unwrap();
            snapshot.record(4, &[Item::Text("after")]).unwrap();
            let records = decoded(snapshot.bytes());
            assert_eq!(records.len(), 2);
            assert_eq!(records[0][1..], [1.into(), long.as_str().into(), "short".into(), near.as_str().into(), long.as_str().into(), Value::Null]);
            assert_eq!(records[1], [Value::from(4), "after".into()]);
            assert_eq!(pages(snapshot.bytes()).concat(), snapshot.bytes());
        }
    }

    /// A record of exactly the longest length is one record and one page;
    /// one byte more continues.
    #[test]
    fn a_record_fills_a_page_exactly_or_continues() {
        let live = AtomicBool::new(false);
        let longest = MAX_RECORD_BYTES - r#"[1,""]"#.len();
        for (length, records) in [(longest, 1), (longest + 1, 3)] {
            let mut snapshot = Snapshot::reserve(&live).unwrap();
            let text = "x".repeat(length);
            snapshot.record(1, &[Item::Text(&text)]).unwrap();
            assert_eq!(snapshot.bytes().iter().filter(|byte| **byte == b'\n').count(), records, "{length}");
            assert_eq!(decoded(snapshot.bytes())[0][1], text.as_str());
        }
    }

    /// The result may fill the ceiling exactly; one byte more ends the read.
    /// Whatever is written, the storage is the one allocation it began with.
    #[test]
    fn the_ceiling_is_exact_and_the_storage_never_grows() {
        let live = AtomicBool::new(false);
        let filler = "x".repeat(MAX_RECORD_BYTES - r#"[1,""]"#.len());
        for over in [0, 1] {
            let (halted, peak, _) = crate::allocations::measure(|| {
                let mut snapshot = Snapshot::reserve(&live).unwrap();
                let storage = snapshot.bytes.as_ptr();
                while CEILING_BYTES - snapshot.bytes.len() > 2 * (MAX_RECORD_BYTES + 1) {
                    snapshot.record(1, &[Item::Text(&filler)]).unwrap();
                }
                let half = (CEILING_BYTES - snapshot.bytes.len()) / 2;
                snapshot.record(1, &[Item::Text(&filler[..half - 7])]).unwrap();
                let left = CEILING_BYTES - snapshot.bytes.len();
                let last = snapshot.record(1, &[Item::Text(&filler[..left - 7 + over])]);
                assert_eq!(snapshot.bytes.as_ptr(), storage);
                assert_eq!(snapshot.bytes.capacity(), CAPACITY_BYTES);
                if over == 0 {
                    assert_eq!(snapshot.bytes.len(), CEILING_BYTES);
                }
                matches!(last, Err(Halt::TooLarge))
            });
            assert_eq!(halted, over == 1);
            assert_eq!(peak as usize, CAPACITY_BYTES, "one allocation of the fixed capacity");
        }
    }

    /// A single string beyond the ceiling ends the read within the storage.
    #[test]
    fn one_unbounded_string_ends_the_read() {
        let live = AtomicBool::new(false);
        let text = "\u{1}".repeat(CEILING_BYTES / 6 + 1);
        let mut snapshot = Snapshot::reserve(&live).unwrap();
        assert!(matches!(snapshot.record(1, &[Item::Text(&text)]), Err(Halt::TooLarge)));
        assert_eq!(snapshot.bytes.capacity(), CAPACITY_BYTES);
    }

    #[test]
    fn retirement_is_observed_between_records() {
        let stopping = AtomicBool::new(false);
        let mut snapshot = Snapshot::reserve(&stopping).unwrap();
        snapshot.record(1, &[]).unwrap();
        stopping.store(true, Ordering::Release);
        assert!(matches!(snapshot.record(1, &[]), Err(Halt::Stopped)));
    }
}
