//! The export of the application's log: one text file of every record that
//! matches, newest first, as an operator reviews it before sharing it.
//!
//! **One snapshot, once.** The count that may refuse the export, the range its
//! head names and its records are read in the read's one transaction. The
//! text is written as it is read, a chunk at a time and in Base64, so that it
//! is never held as a text beside its result; a line is redacted
//! ([`super::safe`]) before it is written. How long it is, which its reader
//! has to know first, is known last, so that record is written last and moved
//! to the front of the finished result.
//!
//! **Bounds.** More than [`RECORDS`] records, or a text longer than [`BYTES`],
//! are refused, each as what it is, and nothing is told of the export then.
//! They bound the text itself: a record's spaces are not exported, so a log
//! whose stored records are larger than a result may well be an export that is
//! not. The result of the longest one is [`RESULT_BYTES`].
//!
//! **What it holds** beside the result is reserved before it is read
//! ([`WORKING_BYTES`]) and does not grow with the log.

use base64::Engine as _;
use rusqlite::types::ValueRef;

use super::safe::{self, MASKING_BYTES, REDACTED, REDACTOR_BYTES, Redactor, SHOWN_UNITS, TEXT_BYTES};
use super::{Asked, KINDS, LATEST_MS, LEVELS, Options, filters, range, since, tag};
use crate::authentication::security::js_number;
use crate::authentication::service::iso_timestamp;
use crate::persistence::Store;
use crate::persistence::defaults::logs_in_effect;
use crate::reads::snapshot::{CEILING_BYTES, Halt, Snapshot};
use crate::specification::ALLOCATION_OVERHEAD;
use crate::specification::json::Node;

/// The most records of one export.
pub const RECORDS: i64 = 50_000;
/// The most bytes of one export: 20 MiB.
pub const BYTES: usize = 20 * 1024 * 1024;
/// The bytes of every chunk but the last, and what they take in Base64.
pub const CHUNK_BYTES: usize = 24 * 1024;
const ENCODED_BYTES: usize = CHUNK_BYTES / 3 * 4;
/// The most a stored result of an export takes: its chunks, each a record of
/// its own, and its head.
pub const RESULT_BYTES: usize = {
    let whole = BYTES / CHUNK_BYTES;
    let rest = BYTES % CHUNK_BYTES;
    whole * (ENCODED_BYTES + CHUNK_FRAME) + rest.div_ceil(3) * 4 + CHUNK_FRAME + HEAD_BYTES
};
const CHUNK_FRAME: usize = "[26,\"\"]\n".len();
const HEAD_BYTES: usize = "[25,20971520,50000,\"+275760-09-13T00:00:00.000Z\"]\n".len();
const _: () = assert!(RESULT_BYTES <= 27_969_030 && RESULT_BYTES < CEILING_BYTES);

/// What an export holds beside its result: what redacting holds, the label and
/// the value at hand as stored, as shown and as decoded, a chunk in both its
/// forms, its choices and its statements.
pub const WORKING_BYTES: u64 = REDACTOR_BYTES
    + MASKING_BYTES
    + 5 * (TEXT_BYTES as u64 + ALLOCATION_OVERHEAD)
    + (CHUNK_BYTES + ENCODED_BYTES) as u64
    + 2 * ALLOCATION_OVERHEAD
    + 16 * 1024;
const _: () = assert!(WORKING_BYTES <= 262_144);

const TITLE: &str = "CreatorCrate Logs Export";
const RULE: &str = "========================";
const SEPARATOR: &str = "------------------------------------------------------------------------";
const NOTICE: &str = "PRIVACY NOTICE
Credentials, tokens, API keys, credential-bearing URLs, email addresses, file paths,
stack traces, and known sensitive fields were redacted on a best-effort basis.
Automatic redaction cannot recognize every sensitive value.
Review this file before sharing it.
";
/// What stands for a text that says nothing.
const NOTHING: &str = "\u{2014}";
const CONTEXT_ENTRIES: usize = 100;
const CONTEXT_DEPTH: usize = 4;
/// The most containers one context can be within: each takes a byte of it.
const NESTED: usize = 16_384;

pub const TOO_MANY: &str = "EXPORT_LIMIT_EXCEEDED";
pub const TOO_LARGE: &str = "EXPORT_TOO_LARGE";
pub const UNSUPPORTED: &str = "INVALID_EXPORT_FILTER";

/// Why an export ended before it was complete.
enum Ended {
    /// It would be longer than [`BYTES`].
    TooLarge,
    Halted(Halt),
}

impl From<Halt> for Ended {
    fn from(halt: Halt) -> Ended {
        Ended::Halted(halt)
    }
}

impl From<rusqlite::Error> for Ended {
    fn from(error: rusqlite::Error) -> Ended {
        Ended::Halted(Halt::Database(error))
    }
}

/// The export's text on its way into the result.
struct Chunks<'o, 's> {
    out: &'o mut Snapshot<'s>,
    raw: Vec<u8>,
    encoded: Vec<u8>,
    written: usize,
    most: usize,
}

impl<'o, 's> Chunks<'o, 's> {
    fn new(out: &'o mut Snapshot<'s>, most: usize) -> Result<Chunks<'o, 's>, Halt> {
        let (mut raw, mut encoded) = (Vec::new(), Vec::new());
        raw.try_reserve_exact(CHUNK_BYTES).map_err(|_| Halt::Busy)?;
        encoded.try_reserve_exact(ENCODED_BYTES).map_err(|_| Halt::Busy)?;
        encoded.resize(ENCODED_BYTES, 0);
        Ok(Chunks { out, raw, encoded, written: 0, most })
    }

    fn text(&mut self, text: &str) -> Result<(), Ended> {
        let mut bytes = text.as_bytes();
        self.written += bytes.len();
        if self.written > self.most {
            return Err(Ended::TooLarge);
        }
        while !bytes.is_empty() {
            let (now, later) = bytes.split_at(bytes.len().min(CHUNK_BYTES - self.raw.len()));
            self.raw.extend_from_slice(now);
            bytes = later;
            if self.raw.len() == CHUNK_BYTES {
                self.chunk()?;
            }
        }
        Ok(())
    }

    fn texts(&mut self, texts: &[&str]) -> Result<(), Ended> {
        texts.iter().try_for_each(|text| self.text(text))
    }

    fn chunk(&mut self) -> Result<(), Halt> {
        if self.raw.is_empty() {
            return Ok(());
        }
        // The storage has the length of the longest chunk's.
        let length = base64::engine::general_purpose::STANDARD.encode_slice(&self.raw, &mut self.encoded).map_err(|_| Halt::TooLarge)?;
        self.raw.clear();
        self.out.values(tag::CHUNK, 1, |_| Ok(ValueRef::Text(&self.encoded[..length])))
    }
}

/// Whether `text` is one JSON value, as the application's parser accepts it,
/// however deep it is.
fn accepted(text: &[u8]) -> bool {
    // For each container the text is within, whether it is an object.
    let mut objects = [0u64; NESTED / 64];
    let mut depth = 0;
    let mut at = 0;
    let space = |at: &mut usize| {
        while matches!(text.get(*at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            *at += 1;
        }
    };
    let string = |at: &mut usize| -> bool {
        if text.get(*at) != Some(&b'"') {
            return false;
        }
        *at += 1;
        loop {
            match text.get(*at) {
                None | Some(0..=0x1f) => return false,
                Some(b'"') => {
                    *at += 1;
                    return true;
                }
                Some(b'\\') => match text.get(*at + 1) {
                    Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => *at += 2,
                    Some(b'u') if text.get(*at + 2..*at + 6).is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)) => *at += 6,
                    _ => return false,
                },
                Some(_) => *at += 1,
            }
        }
    };
    let digits = |at: &mut usize| {
        let from = *at;
        while text.get(*at).is_some_and(u8::is_ascii_digit) {
            *at += 1;
        }
        *at > from
    };
    // After a member's name comes its value; after a value, what follows it.
    loop {
        space(&mut at);
        match text.get(at) {
            Some(open @ (b'{' | b'[')) => {
                let object = *open == b'{';
                at += 1;
                space(&mut at);
                if text.get(at) == Some(if object { &b'}' } else { &b']' }) {
                    at += 1;
                } else {
                    if depth == NESTED {
                        return false;
                    }
                    let bit = 1 << (depth % 64);
                    if object { objects[depth / 64] |= bit } else { objects[depth / 64] &= !bit }
                    depth += 1;
                    if object {
                        if !string(&mut at) {
                            return false;
                        }
                        space(&mut at);
                        if text.get(at) != Some(&b':') {
                            return false;
                        }
                        at += 1;
                    }
                    continue;
                }
            }
            Some(b'"') => {
                if !string(&mut at) {
                    return false;
                }
            }
            Some(b'-' | b'0'..=b'9') => {
                at += usize::from(text[at] == b'-');
                if text.get(at) == Some(&b'0') {
                    at += 1;
                } else if !digits(&mut at) {
                    return false;
                }
                if text.get(at) == Some(&b'.') {
                    at += 1;
                    if !digits(&mut at) {
                        return false;
                    }
                }
                if matches!(text.get(at), Some(b'e' | b'E')) {
                    at += 1;
                    at += usize::from(matches!(text.get(at), Some(b'+' | b'-')));
                    if !digits(&mut at) {
                        return false;
                    }
                }
            }
            _ => match [&b"true"[..], b"false", b"null"].into_iter().find(|word| text[at.min(text.len())..].starts_with(word)) {
                Some(word) => at += word.len(),
                None => return false,
            },
        }
        // A value ended, and every container that ends with it.
        loop {
            space(&mut at);
            if depth == 0 {
                return at == text.len();
            }
            let object = objects[(depth - 1) / 64] & (1 << ((depth - 1) % 64)) != 0;
            match text.get(at) {
                Some(b',') => {
                    at += 1;
                    if object {
                        space(&mut at);
                        if !string(&mut at) {
                            return false;
                        }
                        space(&mut at);
                        if text.get(at) != Some(&b':') {
                            return false;
                        }
                        at += 1;
                    }
                    break;
                }
                Some(b'}') if object => {
                    at += 1;
                    depth -= 1;
                }
                Some(b']') if !object => {
                    at += 1;
                    depth -= 1;
                }
                _ => return false,
            }
        }
    }
}

/// What writing the records takes, used again for each.
struct Writer {
    redactor: Redactor,
    /// The label of the value at hand, as it is stored: its keys and places.
    label: String,
    shown: String,
    value: String,
    entries: usize,
}

impl Writer {
    /// `text` as it is exported, or `otherwise` where it says nothing.
    fn line<'w>(&'w mut self, text: Option<&str>, otherwise: &str) -> &'w mut String {
        if !text.is_some_and(|text| self.redactor.shown(text, &mut self.value)) {
            self.value.clear();
            self.value.push_str(otherwise);
        }
        self.redactor.exported(&mut self.value);
        &mut self.value
    }

    fn entry(&mut self, chunks: &mut Chunks<'_, '_>) -> Result<(), Ended> {
        self.redactor.labelled(&self.label, &mut self.shown);
        if safe::unexported(&self.shown) {
            self.value.clear();
            self.value.push_str(REDACTED);
        } else {
            self.redactor.exported(&mut self.value);
        }
        self.redactor.exported(&mut self.shown);
        if self.entries == 0 {
            chunks.text("Context:\n")?;
        }
        self.entries += 1;
        chunks.texts(&["  ", &self.shown, ": ", if self.value.is_empty() { "(empty)" } else { &self.value }, "\n"])
    }

    /// The value `node` at the label at hand, `depth` within its context.
    fn visit(&mut self, chunks: &mut Chunks<'_, '_>, node: Node<'_>, depth: usize) -> Result<(), Ended> {
        if self.entries >= CONTEXT_ENTRIES {
            return Ok(());
        }
        let raw = node.raw();
        let kind = raw.first().copied().unwrap_or_default();
        let number = matches!(kind, b'-' | b'0'..=b'9').then(|| std::str::from_utf8(raw).unwrap_or_default());
        self.value.clear();
        if self.redactor.withheld(&self.label, number) {
            self.value.push_str(REDACTED);
            return self.entry(chunks);
        }
        match kind {
            b'"' => {
                self.redactor.shown(&safe::string(raw), &mut self.value);
            }
            b'{' | b'[' if depth >= CONTEXT_DEPTH => self.value.push_str("[truncated]"),
            b'{' => {
                let length = self.label.len();
                for member in node.members() {
                    self.label.push('.');
                    self.label.push_str(&safe::string(member.key.raw()));
                    self.visit(chunks, member.value, depth + 1)?;
                    self.label.truncate(length);
                }
                return Ok(());
            }
            b'[' => {
                let length = self.label.len();
                for (at, element) in node.elements().enumerate() {
                    self.label.push('[');
                    self.label.push_str(&at.to_string());
                    self.label.push(']');
                    self.visit(chunks, element, depth + 1)?;
                    self.label.truncate(length);
                }
                return Ok(());
            }
            _ => match number {
                Some(number) => match number.parse::<f64>() {
                    Ok(number) if number.is_finite() => self.value.push_str(&js_number(number)),
                    _ => self.value.push_str("[invalid number]"),
                },
                None => self.value.push_str(&String::from_utf8_lossy(raw)),
            },
        }
        self.entry(chunks)
    }

    fn record(&mut self, chunks: &mut Chunks<'_, '_>, row: &rusqlite::Row<'_>, position: i64) -> Result<(), Ended> {
        // Ill-formed text is read as the application reads it.
        let text = |column: usize| -> rusqlite::Result<Option<String>> {
            Ok(match row.get_ref(column)? {
                ValueRef::Text(text) => Some(String::from_utf8_lossy(text).into_owned()),
                _ => None,
            })
        };
        let at = row.get_ref(1)?.as_i64().ok().and_then(iso_timestamp);
        if position > 1 {
            chunks.text("\n")?;
        }
        let level = self.line(text(2)?.as_deref(), NOTHING).to_uppercase();
        chunks.texts(&[SEPARATOR, "\n#", &position.to_string(), "  ", at.as_deref().unwrap_or("Unknown time"), "  ", &level, "\n"])?;
        for (column, name) in [(3, "Kind: "), (4, "Subsystem: "), (5, "Event: "), (6, "Message: ")] {
            let line = self.line(text(column)?.as_deref(), NOTHING);
            chunks.texts(&[name, line, "\n"])?;
        }
        let safe_integer = |number: &i64| number.unsigned_abs() <= 9_007_199_254_740_991;
        let id = row.get_ref(0)?.as_i64().ok().filter(safe_integer).map_or_else(|| "unavailable".to_owned(), |id| id.to_string());
        chunks.texts(&["Entry ID: ", &id, "\n"])?;
        if let Some(correlation) = text(8)? {
            let line = self.line(Some(&correlation), "");
            if !line.is_empty() {
                chunks.texts(&["Correlation ID: ", line, "\n"])?;
            }
        }
        if let Some(project) = row.get_ref(7)?.as_i64().ok().filter(|id| *id > 0).filter(safe_integer) {
            chunks.texts(&["Project ID: ", &project.to_string(), "\n"])?;
        }
        if let ValueRef::Text(context) = row.get_ref(9)?
            && accepted(context)
        {
            self.entries = 0;
            for member in Node::root(context).members() {
                self.label.clear();
                self.label.push_str(&safe::string(member.key.raw()));
                self.visit(chunks, member.value, 0)?;
            }
        }
        Ok(())
    }
}

impl Store {
    /// The export as `asked`, as of `now_ms`.
    pub fn browse_log_export(&self, out: &mut Snapshot<'_>, asked: &Asked, now_ms: i64) -> Result<(), Halt> {
        self.export_logs(out, asked, now_ms, BYTES)
    }

    pub(super) fn export_logs(&self, out: &mut Snapshot<'_>, asked: &Asked, now_ms: i64, most: usize) -> Result<(), Halt> {
        let _held = out.hold(WORKING_BYTES)?;
        let mut redactor = Redactor::exporting().ok_or(Halt::Busy)?;
        let subsystems = self.log_subsystems(&mut redactor)?;
        let given = |given: &Option<String>, known: &dyn Fn(&str) -> bool| given.as_deref().is_none_or(|value| value.is_empty() || known(value));
        let unsupported = [
            ("level", given(&asked.level, &|value| LEVELS.contains(&value))),
            ("kind", given(&asked.kind, &|value| KINDS.contains(&value))),
            ("subsystem", given(&asked.subsystem, &|value| subsystems.iter().any(|name| name == value))),
            ("time", given(&asked.time, &|value| range(value).is_some())),
        ]
        .into_iter()
        .find(|(_, supported)| !supported);
        if let Some((filter, _)) = unsupported {
            return refuse(out, UNSUPPORTED, Some(filter));
        }
        let options = logs_in_effect(&self.conn, |name| asked.option(name), &subsystems)?;
        match self.write_export(out, redactor, &options, now_ms, most) {
            Ok(()) => Ok(()),
            Err(Ended::TooLarge) => refuse(out, TOO_LARGE, None),
            Err(Ended::Halted(halt)) => Err(halt),
        }
    }

    fn write_export(&self, out: &mut Snapshot<'_>, redactor: Redactor, options: &Options, now_ms: i64, most: usize) -> Result<(), Ended> {
        let since = since(options, now_ms);
        let filters = filters(options, &since);
        let (condition, parameters) = (filters.condition(), filters.parameters());
        let count: i64 = self
            .conn
            .prepare(&format!("SELECT COUNT(*) FROM (SELECT 1 FROM application_logs {condition} LIMIT {})", RECORDS + 1))?
            .query_row(parameters.as_slice(), |row| row.get(0))?;
        if count > RECORDS {
            return Ok(refuse(out, TOO_MANY, None)?);
        }
        let dated = if condition.is_empty() { "WHERE" } else { "AND" };
        let (oldest, newest): (Option<i64>, Option<i64>) = self
            .conn
            .prepare(&format!(
                "SELECT MIN(occurred_at_ms), MAX(occurred_at_ms) FROM application_logs {condition} {dated} occurred_at_ms <= {LATEST_MS}"
            ))?
            .query_row(parameters.as_slice(), |row| Ok((row.get(0)?, row.get(1)?)))?;
        let buffer = || {
            let mut buffer = String::new();
            buffer.try_reserve_exact(TEXT_BYTES).map_err(|_| Halt::Busy)?;
            Ok::<_, Halt>(buffer)
        };
        let mut writer = Writer { redactor, label: buffer()?, shown: buffer()?, value: buffer()?, entries: 0 };
        let generated = iso_timestamp(now_ms).unwrap_or_default();
        let mut chunks = Chunks::new(out, most)?;
        chunks.texts(&[TITLE, "\n", RULE, "\n\nGenerated (UTC): ", &generated, "\nFilters:\n"])?;
        for (option, name, every) in [(0, "Level", "Any level"), (1, "Kind", "Any kind"), (2, "Subsystem", "Any subsystem")] {
            chunks.texts(&["  ", name, ": "])?;
            if options[option].is_empty() {
                chunks.texts(&[every, " (not filtered)\n"])?;
            } else {
                chunks.texts(&[writer.line(Some(&options[option]), NOTHING), "\n"])?;
            }
        }
        match (range(&options[3]), since) {
            (Some((_, name)), Some(since)) => chunks.texts(&[
                "  Time range: ",
                name,
                " (entries at or after ",
                &iso_timestamp(since).unwrap_or_default(),
                ")\n",
            ])?,
            _ => chunks.text("  Time range: Any time (not filtered)\n")?,
        }
        chunks.texts(&["Entries exported: ", &count.to_string(), "\nTimestamp range (UTC): "])?;
        match (oldest.and_then(iso_timestamp), newest.and_then(iso_timestamp)) {
            (Some(oldest), Some(newest)) => chunks.texts(&[&oldest, " to ", &newest])?,
            _ => chunks.text("no entries")?,
        }
        chunks.texts(&["\nOrder: newest first\n\n", NOTICE, "\n"])?;
        if count == 0 {
            chunks.text("No log entries matched the selected filters.\n")?;
        }
        let mut statement = self.conn.prepare(&format!(
            "SELECT {} FROM application_logs {condition} ORDER BY occurred_at_ms DESC, id DESC",
            super::COLUMNS
        ))?;
        let mut rows = statement.query(parameters.as_slice())?;
        let mut position = 0;
        while let Some(row) = rows.next()? {
            chunks.out.proceed()?;
            position += 1;
            writer.record(&mut chunks, row, position)?;
        }
        if position > 0 {
            chunks.texts(&["\n", SEPARATOR, "\nEnd of export.\n"])?;
        }
        chunks.chunk()?;
        let written = chunks.written as i64;
        let chunked = out.length();
        let head = [ValueRef::Integer(written), ValueRef::Integer(position), ValueRef::Text(generated.as_bytes())];
        out.values(tag::EXPORT, head.len(), |at| Ok(head[at]))?;
        out.lead(chunked);
        Ok(())
    }
}

/// Tells why there is no export, and nothing else.
fn refuse(out: &mut Snapshot<'_>, code: &str, filter: Option<&str>) -> Result<(), Halt> {
    out.clear();
    let filter = filter.map_or(ValueRef::Null, |filter| ValueRef::Text(filter.as_bytes()));
    out.values(tag::REFUSED, 2, |at| Ok(if at == 0 { ValueRef::Text(code.as_bytes()) } else { filter }))
}

const _: () = assert!(SHOWN_UNITS * 3 < TEXT_BYTES);

#[cfg(test)]
mod tests;
