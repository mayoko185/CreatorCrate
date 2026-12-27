//! The application's log (`application_logs`): what is appended to it, how
//! long it is kept, its clearing, and what an operator reads and exports.
//!
//! **Appending** ([`Record`]) is checked here whoever asks: the levels and
//! kinds, the length of every text in UTF-8 as the schema bounds it, what a
//! context may hold and what no record holds ([`safe`]). A project's id is
//! kept as it was, for a project that is gone as well (migration 026).
//!
//! **Retention** is fixed ([`RETENTION_MS`], [`RECORDS`]) and no caller's to
//! choose. One transaction removes at most [`PRUNED`] records, the oldest
//! first and of one instant the lowest id, so that neither a table that grew
//! for years nor its ids are ever held, and other writes run in between.
//!
//! **Clearing** ([`Write::clear_logs`]) removes every record and leaves the one
//! that says so, in one transaction.
//!
//! **Reading.** The log's page is one snapshot: its total, the page there is,
//! its records and the choices of its filters. A filter that was not given is
//! the saved default, an empty one is none, and one that is not known is the
//! default as well; an export refuses that instead, so that a mistake never
//! exports more than was asked for.

pub mod export;
pub mod safe;

use rusqlite::types::ValueRef;
use rusqlite::{OptionalExtension, ToSql, params};

use super::category::management::MAX_SAFE_INTEGER;
use super::creation::Decided;
use super::defaults::logs_in_effect;
use super::records::Write;
use super::{PersistenceError, Store};
use crate::reads::snapshot::{Halt, Snapshot};
use crate::specification::json::Node;
use safe::{REDACTED, Redactor};

/// The records of the log's reads.
pub mod tag {
    /// The page: total, page, pages, then the seven options in effect, in the
    /// order of the page's definitions.
    pub const PAGE: u8 = 22;
    /// A record, newest first: id, time, level, kind, subsystem, event,
    /// message, project, correlation, context.
    pub const RECORD: u8 = 23;
    /// A choice of a filter: the filter, the value.
    pub const CHOICE: u8 = 24;
    /// An export: its bytes, its records, when it was made.
    pub const EXPORT: u8 = 25;
    /// The next bytes of an export, in Base64.
    pub const CHUNK: u8 = 26;
    /// Why there is no export, and the filter it is about.
    pub const REFUSED: u8 = 27;
}

pub const LEVELS: [&str; 5] = ["debug", "error", "fatal", "info", "warn"];
pub const KINDS: [&str; 2] = ["activity", "diagnostic"];
/// The most subsystems a filter offers.
const SUBSYSTEMS: i64 = 100;
/// The longest stored subsystem, and any other stored option of the page.
const OPTION_BYTES: usize = 64;

/// How long a record is kept: 90 days.
pub const RETENTION_MS: i64 = 7_776_000_000;
/// How many records are kept at most.
pub const RECORDS: i64 = 50_000;
/// How many one transaction removes at most.
pub const PRUNED: i64 = 2_000;

/// The latest instant a date of the application can be.
pub const LATEST_MS: i64 = 8_640_000_000_000_000;

const CONTEXT_BYTES: usize = 16_384;
const CONTEXT_DEPTH: usize = 4;
const CONTEXT_ENTRIES: usize = 100;
const TRUNCATED: &str = "[truncated]";
/// The bounds of a record's texts: UTF-16 units kept, UTF-8 bytes admitted.
const MESSAGE: (usize, usize) = (4_096, 4_096);
const SUBSYSTEM: (usize, usize) = (64, 64);
const EVENT: (usize, usize) = (128, 128);
const CORRELATION: (usize, usize) = (128, 128);
const ERROR_NAME: usize = 128;

/// What the storage a context is written in holds: the largest one, and the
/// member with which another is found to be larger.
const CONTEXT_CAPACITY: usize = CONTEXT_BYTES + 8 * 1024;

/// The longest request an append is made of: a context and a message at their
/// largest as JSON, its other texts and its members' names.
pub const REQUEST_BYTES: usize = 28 * 1024;

/// What making a record of a request holds beside the request: what redacting
/// holds, the text at hand as decoded and as stored, the context and the
/// record's other texts. The context takes its place in the record once the
/// text at hand is gone.
pub const PARSING_BYTES: u64 = safe::REDACTOR_BYTES
    + (2 * REQUEST_BYTES + CONTEXT_CAPACITY) as u64
    + 3 * crate::specification::ALLOCATION_OVERHEAD
    + (RECORD_BYTES - CONTEXT_BYTES as u64);
const _: () = assert!(CONTEXT_BYTES <= REQUEST_BYTES);

/// The most a record holds: its texts, each allocated apart.
pub const RECORD_BYTES: u64 = (MESSAGE.1 + SUBSYSTEM.1 + EVENT.1 + CORRELATION.1 + CONTEXT_BYTES) as u64 + 5 * crate::specification::ALLOCATION_OVERHEAD;

/// A record to append, as it is stored.
#[derive(Debug, PartialEq, Eq)]
pub struct Record {
    pub occurred_at_ms: i64,
    pub level: &'static str,
    pub kind: &'static str,
    pub subsystem: String,
    pub event: String,
    pub message: String,
    pub project: Option<i64>,
    pub correlation: Option<String>,
    pub context: String,
}

/// What a context's own entries count against ([`CONTEXT_ENTRIES`]).
struct Context<'r> {
    redactor: &'r mut Redactor,
    /// The text at hand, as it is stored.
    text: String,
    out: String,
    entries: usize,
}

impl Context<'_> {
    /// Writes `text`, which holds no control character, as JSON.
    fn quoted(&mut self, text: &str) {
        self.out.push('"');
        for c in text.chars() {
            if matches!(c, '"' | '\\') {
                self.out.push('\\');
            }
            self.out.push(c);
        }
        self.out.push('"');
    }

    /// Whether the context is larger than any that is stored: what is left of
    /// it is not written, as it is refused.
    fn exceeds(&self) -> bool {
        self.out.len() > CONTEXT_BYTES
    }

    /// The text at hand, or nothing for one that says nothing.
    fn string(&mut self, token: &[u8], units: usize) {
        let mut text = std::mem::take(&mut self.text);
        if !self.redactor.stored(&safe::string(token), units, &mut text) {
            text.clear();
        }
        self.quoted(&text);
        self.text = text;
    }

    fn value(&mut self, value: Node<'_>, depth: usize) {
        if self.entries >= CONTEXT_ENTRIES || depth > CONTEXT_DEPTH {
            return self.quoted(TRUNCATED);
        }
        match value.raw().first() {
            Some(b'"') => self.string(value.raw(), safe::SHOWN_UNITS),
            Some(b'{') => self.members(value, depth, None),
            Some(b'[') => {
                self.out.push('[');
                for (at, element) in value.elements().enumerate() {
                    if self.exceeds() {
                        break;
                    }
                    if at > 0 {
                        self.out.push(',');
                    }
                    if self.entries >= CONTEXT_ENTRIES {
                        self.quoted(TRUNCATED);
                        break;
                    }
                    self.entries += 1;
                    self.value(element, depth + 1);
                }
                self.out.push(']');
            }
            // A number, a boolean or null, as it is written.
            _ => self.out.push_str(&String::from_utf8_lossy(value.raw())),
        }
    }

    /// An object, with `error` for its member of that name.
    fn members(&mut self, object: Node<'_>, depth: usize, error: Option<Node<'_>>) {
        self.out.push('{');
        let mut first = true;
        let mut next = |context: &mut Self, key: &str| {
            if !std::mem::take(&mut first) {
                context.out.push(',');
            }
            context.quoted(key);
            context.out.push(':');
        };
        for member in object.members() {
            if self.exceeds() {
                break;
            }
            if self.entries >= CONTEXT_ENTRIES {
                next(self, "truncated");
                self.quoted(TRUNCATED);
                break;
            }
            self.entries += 1;
            let mut key = String::new();
            if !self.redactor.stored(&safe::string(member.key.raw()), 128, &mut key) {
                continue;
            }
            // What the error takes the place of still counts.
            let replaced = (error.is_some() && key == "error").then_some(self.out.len());
            if replaced.is_none() {
                next(self, &key);
            }
            let raw = member.value.raw();
            let number = raw.first().filter(|byte| byte.is_ascii_digit()).and_then(|_| std::str::from_utf8(raw).ok());
            if self.redactor.sensitive(&key, number) {
                self.quoted(REDACTED);
            } else {
                self.value(member.value, depth + 1);
            }
            if let Some(length) = replaced {
                self.out.truncate(length);
            }
        }
        if let Some(error) = error {
            next(self, "error");
            self.error(error);
        }
        self.out.push('}');
    }

    /// Of an error only its name, its message and its code.
    fn error(&mut self, error: Node<'_>) {
        let [name, message, code] = error.fields(["name", "message", "code"]);
        self.out.push('{');
        for (at, (member, node, units, otherwise)) in
            [("name", name, ERROR_NAME, "Error"), ("message", message, safe::SHOWN_UNITS, "Unknown error")].into_iter().enumerate()
        {
            let mut text = String::new();
            let told = node.filter(Node::is_string).is_some_and(|node| self.redactor.stored(&safe::string(node.raw()), units, &mut text));
            if at > 0 {
                self.out.push(',');
            }
            self.quoted(member);
            self.out.push(':');
            self.quoted(if told { &text } else { otherwise });
        }
        let mut text = String::new();
        if code.filter(Node::is_string).is_some_and(|code| self.redactor.stored(&safe::string(code.raw()), ERROR_NAME, &mut text)) {
            self.out.push_str(",\"code\":");
            self.quoted(&text);
        }
        self.out.push('}');
    }
}

/// `node`, unless it is null.
fn given(node: Option<Node<'_>>) -> Option<Node<'_>> {
    node.filter(|node| node.raw() != b"null")
}

/// The members of an appended record, beside what every request has.
pub const MEMBERS: [&str; 10] =
    ["occurred_at_ms", "level", "kind", "subsystem", "event", "message", "project_id", "correlation_id", "context", "error"];

impl Record {
    /// The record `request`, accepted JSON, asks to append, or what it is
    /// refused for. What it writes meanwhile is `redactor`'s and one text and
    /// one context at most.
    pub fn parse(request: Node<'_>, redactor: &mut Redactor) -> Result<Record, &'static str> {
        let [at, level, kind, subsystem, event, message, project, correlation, context, error] = request.fields(MEMBERS);
        let known = |node: Option<Node<'_>>, names: &[&'static str]| {
            let text = node.and_then(|node| node.text())?;
            names.iter().copied().find(|name| *name == text)
        };
        let integer = |node: Node<'_>| node.value().as_i64().filter(|number| (0..=MAX_SAFE_INTEGER).contains(number));
        let occurred_at_ms = at.and_then(integer).ok_or("\"occurred_at_ms\" must be a time")?;
        let level = known(level, &LEVELS).ok_or("\"level\" is no level")?;
        let kind = known(kind, &KINDS).ok_or("\"kind\" is no kind")?;
        let project = match given(project) {
            None => None,
            Some(node) => Some(integer(node).filter(|id| *id > 0).ok_or("\"project_id\" must be a positive integer or null")?),
        };
        // A text, or nothing for one that says nothing.
        let mut text = |node: Option<Node<'_>>, (units, bytes): (usize, usize), wrong: &'static str| {
            let node = node.filter(Node::is_string).ok_or(wrong)?;
            let mut text = String::new();
            let said = redactor.stored(&safe::string(node.raw()), units, &mut text);
            if text.len() > bytes { Err(wrong) } else { Ok(said.then(|| text.into_boxed_str().into_string())) }
        };
        let mut required = |node, bounds, wrong| text(node, bounds, wrong)?.ok_or(wrong);
        let subsystem = required(subsystem, SUBSYSTEM, "\"subsystem\" says nothing or too much")?;
        let event = required(event, EVENT, "\"event\" says nothing or too much")?;
        let message = required(message, MESSAGE, "\"message\" says nothing or too much")?;
        let correlation = match given(correlation) {
            None => None,
            node => text(node, CORRELATION, "\"correlation_id\" is no text or too long")?,
        };
        let context = match given(context) {
            None => Node::root(b"{}"),
            Some(node) if node.is_object() => node,
            Some(_) => return Err("\"context\" must be an object"),
        };
        let error = match given(error) {
            None => None,
            Some(node) if node.is_object() => Some(node),
            Some(_) => return Err("\"error\" must be an object"),
        };
        let mut writing = Context { redactor, text: String::new(), out: String::with_capacity(CONTEXT_CAPACITY), entries: 0 };
        writing.members(context, 0, error);
        let Context { out: context, .. } = writing;
        if context.len() > CONTEXT_BYTES {
            return Err("\"context\" is too large");
        }
        let context = context.into_boxed_str().into_string();
        Ok(Record { occurred_at_ms, level, kind, subsystem, event, message, project, correlation, context })
    }
}

impl Write<'_> {
    pub fn append_log(&self, record: &Record) -> Result<(), PersistenceError> {
        self.conn
            .prepare(
                "INSERT INTO application_logs (occurred_at_ms, level, kind, subsystem, event, message, project_id, correlation_id, context_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?
            .execute(params![
                record.occurred_at_ms,
                record.level,
                record.kind,
                record.subsystem,
                record.event,
                record.message,
                record.project,
                record.correlation,
                record.context
            ])?;
        Ok(())
    }

    /// Removes at most [`PRUNED`] of the records kept too long as of `now_ms`
    /// or beyond the most that are kept: how many, and whether there may be
    /// more. A record exactly as old as [`RETENTION_MS`] is kept.
    pub fn prune_logs(&self, now_ms: i64) -> Result<(i64, bool), PersistenceError> {
        let removed = |rows: usize| i64::try_from(rows).unwrap_or(i64::MAX);
        let aged = removed(
            self.conn
                .prepare(
                    "DELETE FROM application_logs WHERE id IN (
                       SELECT id FROM application_logs WHERE occurred_at_ms < ?1 ORDER BY occurred_at_ms ASC, id ASC LIMIT ?2)",
                )?
                .execute(params![now_ms - RETENTION_MS, PRUNED])?,
        );
        if aged >= PRUNED {
            return Ok((aged, true));
        }
        // The newest record that is one too many, found along the index.
        let excess = self
            .conn
            .prepare("SELECT occurred_at_ms, id FROM application_logs ORDER BY occurred_at_ms DESC, id DESC LIMIT 1 OFFSET ?1")?
            .query_row([RECORDS], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .optional()?;
        let Some((at, id)) = excess else { return Ok((aged, false)) };
        let left = PRUNED - aged;
        let beyond = removed(
            self.conn
                .prepare(
                    "DELETE FROM application_logs WHERE id IN (
                       SELECT id FROM application_logs WHERE (occurred_at_ms, id) <= (?1, ?2) ORDER BY occurred_at_ms ASC, id ASC LIMIT ?3)",
                )?
                .execute(params![at, id, left])?,
        );
        Ok((aged + beyond, beyond >= left))
    }

    /// Removes every record and appends the one that says how many they were.
    pub fn clear_logs(&self, now_ms: i64) -> Result<Decided<i64>, PersistenceError> {
        let removed = i64::try_from(self.conn.execute("DELETE FROM application_logs", [])?).unwrap_or(i64::MAX);
        self.append_log(&Record {
            occurred_at_ms: now_ms,
            level: "info",
            kind: "activity",
            subsystem: "settings".to_owned(),
            event: "logging.cleared".to_owned(),
            message: "Application logs cleared.".to_owned(),
            project: None,
            correlation: None,
            context: format!("{{\"deletedCount\":{removed}}}"),
        })?;
        Ok(Ok(removed))
    }
}

/// What a page or an export is asked for: each filter as it was given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub level: Option<String>,
    pub kind: Option<String>,
    pub subsystem: Option<String>,
    pub time: Option<String>,
    pub page_size: Option<String>,
    pub page: i64,
}

impl Asked {
    fn option(&self, name: &str) -> Option<&str> {
        match name {
            "level" => &self.level,
            "kind" => &self.kind,
            "subsystem" => &self.subsystem,
            "time" => &self.time,
            "pageSize" => &self.page_size,
            _ => &None,
        }
        .as_deref()
    }
}

/// How long ago a named range begins, and what it is called.
pub fn range(name: &str) -> Option<(i64, &'static str)> {
    const HOUR: i64 = 3_600_000;
    match name {
        "hour" => Some((HOUR, "Last hour")),
        "day" => Some((24 * HOUR, "Last 24 hours")),
        "7d" => Some((7 * 24 * HOUR, "Last 7 days")),
        "30d" => Some((30 * 24 * HOUR, "Last 30 days")),
        _ => None,
    }
}

/// The filters in effect, as statements take them.
struct Filters<'a> {
    values: Vec<(&'static str, &'a dyn ToSql)>,
}

impl Filters<'_> {
    /// The condition they are, its first parameter `?1`.
    fn condition(&self) -> String {
        let terms: Vec<String> = self.values.iter().enumerate().map(|(at, (term, _))| format!("{term} ?{}", at + 1)).collect();
        if terms.is_empty() { String::new() } else { format!("WHERE {}", terms.join(" AND ")) }
    }

    fn parameters(&self) -> Vec<&dyn ToSql> {
        self.values.iter().map(|(_, value)| *value).collect()
    }
}

/// `options` as conditions, those that restrict something.
fn filters<'a>(options: &'a Options, since: &'a Option<i64>) -> Filters<'a> {
    let named: [(&'static str, &String); 3] = [("level =", &options[0]), ("kind =", &options[1]), ("subsystem =", &options[2])];
    let mut values: Vec<(&'static str, &dyn ToSql)> =
        named.into_iter().filter(|(_, value)| !value.is_empty()).map(|(term, value)| (term, value as &dyn ToSql)).collect();
    if let Some(since) = since {
        values.push(("occurred_at_ms >=", since));
    }
    Filters { values }
}

/// The page's options in effect, in the order of its definitions: level,
/// kind, subsystem, time, page size, time zone, automatic refresh.
type Options = [String; 7];

/// The beginning of the range `options` have, if they have one.
fn since(options: &Options, now_ms: i64) -> Option<i64> {
    range(&options[3]).map(|(length, _)| (now_ms - length).max(0))
}

const COLUMNS: &str = "id, occurred_at_ms, level, kind, subsystem, event, message, project_id, correlation_id, context_json";

/// What a page's read holds beside its result: the choices, the options and
/// their statements, and what telling a subsystem apart takes.
pub const PAGE_BYTES: u64 = safe::REDACTOR_BYTES + 2 * (SUBSYSTEMS as u64 * (OPTION_BYTES as u64 + 64)) + 8 * 1024;

impl Store {
    /// The subsystems something was logged for that a page may name.
    fn log_subsystems(&self, redactor: &mut Redactor) -> Result<Vec<String>, Halt> {
        let mut statement =
            self.conn.prepare("SELECT DISTINCT subsystem FROM application_logs WHERE subsystem <> '' ORDER BY subsystem ASC LIMIT ?1")?;
        let mut rows = statement.query([SUBSYSTEMS])?;
        let mut names = Vec::with_capacity(SUBSYSTEMS as usize);
        let mut shown = String::new();
        while let Some(row) = rows.next()? {
            let Ok(name) = row.get_ref(0)?.as_str() else { continue };
            if redactor.shown(name, &mut shown) && shown == name {
                names.push(name.to_owned());
            }
        }
        Ok(names)
    }

    /// The choices of the log's filters, as one page shows them.
    pub fn browse_log_choices(&self, out: &mut Snapshot<'_>) -> Result<(), Halt> {
        let _held = out.hold(PAGE_BYTES)?;
        let mut redactor = Redactor::new().ok_or(Halt::Busy)?;
        let subsystems = self.log_subsystems(&mut redactor)?;
        tell_choices(out, &subsystems)
    }

    /// The log's page as `asked`, as of `now_ms`.
    pub fn browse_logs(&self, out: &mut Snapshot<'_>, asked: &Asked, now_ms: i64) -> Result<(), Halt> {
        let _held = out.hold(PAGE_BYTES)?;
        let mut redactor = Redactor::new().ok_or(Halt::Busy)?;
        let subsystems = self.log_subsystems(&mut redactor)?;
        drop(redactor);
        let options = logs_in_effect(&self.conn, |name| asked.option(name), &subsystems)?;
        let since = since(&options, now_ms);
        let filters = filters(&options, &since);
        let condition = filters.condition();
        let mut parameters = filters.parameters();
        let total: i64 = self
            .conn
            .prepare(&format!("SELECT COUNT(*) FROM application_logs {condition}"))?
            .query_row(parameters.as_slice(), |row| row.get(0))?;
        let size: i64 = options[4].parse().unwrap_or(50);
        let pages = (total.max(1) + size - 1) / size;
        let page = asked.page.clamp(1, pages);
        out.values(tag::PAGE, 3 + options.len(), |at| {
            Ok(match at {
                0 => ValueRef::Integer(total),
                1 => ValueRef::Integer(page),
                2 => ValueRef::Integer(pages),
                at => ValueRef::Text(options[at - 3].as_bytes()),
            })
        })?;
        tell_choices(out, &subsystems)?;
        let skipped = (page - 1) * size;
        let count = parameters.len();
        parameters.extend([&size as &dyn ToSql, &skipped]);
        let mut statement = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM application_logs {condition} ORDER BY occurred_at_ms DESC, id DESC LIMIT ?{} OFFSET ?{}",
            count + 1,
            count + 2
        ))?;
        let mut rows = statement.query(parameters.as_slice())?;
        while let Some(row) = rows.next()? {
            out.row(tag::RECORD, row)?;
        }
        Ok(())
    }
}

fn tell_choices(out: &mut Snapshot<'_>, subsystems: &[String]) -> Result<(), Halt> {
    let every = LEVELS.iter().map(|level| ("level", *level)).chain(KINDS.iter().map(|kind| ("kind", *kind)));
    for (filter, value) in every.chain(subsystems.iter().map(|name| ("subsystem", name.as_str()))) {
        let values = [ValueRef::Text(filter.as_bytes()), ValueRef::Text(value.as_bytes())];
        out.values(tag::CHOICE, values.len(), |at| Ok(values[at]))?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
