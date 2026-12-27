//! The stored release notification settings: what the application keeps in
//! `app_meta` under [`SETTINGS_KEY`], how a stored document is read, which
//! preferences can be saved and with what message another is refused, and what
//! saving them activates.
//!
//! The one implementation for live notifications and for Restore: a document
//! means the same to both.

use std::fmt;

use rusqlite::types::{Type, ValueRef};
use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::{Map, Value, json};

use super::super::storage_class;
use super::Reason;
use crate::specification::ALLOCATION_OVERHEAD;
use crate::specification::json::{self as spec, Node};

pub(crate) const SETTINGS_KEY: &str = "release_notifications.settings";
/// The channels, in the application's order.
pub(crate) const CHANNELS: [&str; 4] = ["email", "ntfy", "gotify", "webhook"];
const DAY: i64 = 24 * 60;
/// `RELEASE_NOTIFICATION_TIMING_LIMITS`.
const LEAD: (i64, i64) = (1, 30 * DAY);
const GRACE: (i64, i64) = (0, 30 * DAY);
const INTERVAL: (i64, i64) = (60, 30 * DAY);
const MAX_SAFE: i64 = (1 << 53) - 1;
const EMAIL_MAX_UTF16: usize = 254;
/// The most fields one refusal names.
pub(crate) const FIELDS: usize = 10;

/// `name`'s place among [`CHANNELS`].
pub(crate) fn channel(name: &str) -> Option<usize> {
    CHANNELS.iter().position(|known| *known == name)
}

/// The normalized settings (`normalizeStoredReleaseNotificationSettings`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Settings {
    pub(crate) enabled: bool,
    pub(crate) channels: Vec<&'static str>,
    pub(crate) email: Option<String>,
    pub(crate) date_only_time: String,
    pub(crate) advance: (bool, i64),
    pub(crate) scheduled: bool,
    pub(crate) overdue: (bool, i64),
    pub(crate) repeat: (bool, i64),
    /// `activation`: the global instant and each channel's generation
    /// and instant, in channel order.
    pub(crate) activated_at: Option<String>,
    pub(crate) activation: Vec<(i64, Option<String>)>,
}

impl Settings {
    pub(crate) fn defaults() -> Settings {
        Settings {
            enabled: false,
            channels: Vec::new(),
            email: None,
            date_only_time: "09:00".to_owned(),
            advance: (false, DAY),
            scheduled: true,
            overdue: (true, 60),
            repeat: (false, DAY),
            activated_at: None,
            activation: vec![(0, None); CHANNELS.len()],
        }
    }

    /// `isChannelActive`.
    pub(crate) fn active(&self, channel: &str) -> bool {
        self.enabled && self.channels.contains(&channel)
    }

    /// The stored document, keys in the application's order
    /// (`{ version, ...preferences, activation }`).
    pub(crate) fn document(&self) -> Value {
        let mut channels = Map::new();
        for (channel, (generation, at)) in CHANNELS.iter().zip(&self.activation) {
            channels.insert((*channel).to_owned(), json!({ "generation": generation, "activatedAt": at }));
        }
        let mut document = Map::new();
        document.insert("version".into(), json!(1));
        document.insert("enabled".into(), json!(self.enabled));
        document.insert("enabledChannels".into(), json!(self.channels));
        document.insert("emailRecipient".into(), json!(self.email));
        document.insert("dateOnlyTime".into(), json!(self.date_only_time));
        document.insert("advance".into(), json!({ "enabled": self.advance.0, "leadMinutes": self.advance.1 }));
        document.insert("scheduled".into(), json!({ "enabled": self.scheduled }));
        document.insert("overdue".into(), json!({ "enabled": self.overdue.0, "graceMinutes": self.overdue.1 }));
        document.insert("overdueRepeat".into(), json!({ "enabled": self.repeat.0, "intervalMinutes": self.repeat.1 }));
        document.insert("activation".into(), json!({ "activatedAt": self.activated_at, "channels": Value::Object(channels) }));
        Value::Object(document)
    }
}

/// JavaScript's `\s` (WhiteSpace and LineTerminator), which `trim` also
/// removes.
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

/// `^[^\s@]+@[^\s@]+$`.
fn email_shaped(text: &str) -> bool {
    let Some((local, domain)) = text.split_once('@') else { return false };
    let part = |part: &str| !part.is_empty() && !part.chars().any(|c| js_space(c) || c == '@');
    part(local) && part(domain)
}

/// `^(?:[01]\d|2[0-3]):[0-5]\d$`.
pub(crate) fn hh_mm(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 5
        && bytes[2] == b':'
        && matches!((bytes[0], bytes[1]), (b'0' | b'1', b'0'..=b'9') | (b'2', b'0'..=b'3'))
        && (b'0'..=b'5').contains(&bytes[3])
        && bytes[4].is_ascii_digit()
}

/// `parseInteger`: a safe integer, or a canonical decimal string of one.
fn integer(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => {
            let float = number.as_f64()?;
            (float.fract() == 0.0 && float.abs() <= MAX_SAFE as f64).then_some(float as i64)
        }
        Value::String(text) => {
            let canonical = text == "0" || (text.as_bytes().first().is_some_and(|b| (b'1'..=b'9').contains(b)) && text.bytes().all(|b| b.is_ascii_digit()));
            if !canonical {
                return None;
            }
            text.parse::<f64>().ok().filter(|v| *v <= MAX_SAFE as f64).map(|v| v as i64)
        }
        _ => None,
    }
}

fn minutes(value: Option<&Value>, (min, max): (i64, i64)) -> Option<i64> {
    integer(value).filter(|v| (min..=max).contains(v))
}

/// A member's value as a parsed tree holds a leaf (a container stands in
/// as an empty one of its kind, which no leaf reading below accepts).
fn leaf(node: Option<Node<'_>>) -> Option<Value> {
    node.map(|node| node.value())
}

/// The last member `name` of `section`, if that is an object.
fn member<'a>(section: Option<Node<'a>>, name: &str) -> Option<Node<'a>> {
    let [member] = section.filter(Node::is_object)?.fields([name]);
    member
}

fn boolean(section: Option<Node<'_>>) -> Option<bool> {
    leaf(member(section, "enabled"))?.as_bool()
}

fn is_null(node: Node<'_>) -> bool {
    node.raw() == b"null"
}
/// A text member's problem, told by the field it is of.
type Report<'a> = &'a mut dyn FnMut(&'static str, fmt::Arguments<'_>);

fn flag(section: Option<Node<'_>>, field: &'static str, report: Report<'_>) -> bool {
    boolean(section).unwrap_or_else(|| {
        report(field, format_args!("Must be true or false."));
        false
    })
}

fn within(section: Option<Node<'_>>, name: &str, field: &'static str, limits: (i64, i64), report: Report<'_>) -> i64 {
    minutes(leaf(member(section, name)).as_ref(), limits).unwrap_or_else(|| {
        report(field, format_args!("Must be a whole number of minutes from {} to {}.", limits.0, limits.1));
        limits.1
    })
}

/// The channels `listed` selects, by their place, each at most once.
fn selected(listed: Option<Node<'_>>, report: Report<'_>) -> [bool; CHANNELS.len()] {
    let mut refuse = |message| {
        report("enabledChannels", format_args!("{message}"));
        [false; CHANNELS.len()]
    };
    let Some(listed) = listed.filter(Node::is_array) else { return refuse("Channels must be a list.") };
    let mut selected = [false; CHANNELS.len()];
    for named in listed.elements() {
        match named.text().and_then(|name| channel(&name)) {
            None => return refuse("Unknown notification channel."),
            Some(index) if std::mem::replace(&mut selected[index], true) => {
                return refuse("Each notification channel may be selected once.");
            }
            Some(_) => {}
        }
    }
    selected
}

/// `validateReleaseNotificationPreferences` of the document `input`, with
/// every problem of it told to `report`. What it returns is only of use where
/// there is none.
fn check(input: Node<'_>, report: Report<'_>) -> Settings {
    let [enabled, listed, email, date_only_time, advance, scheduled, overdue, repeat] = input.fields([
        "enabled",
        "enabledChannels",
        "emailRecipient",
        "dateOnlyTime",
        "advance",
        "scheduled",
        "overdue",
        "overdueRepeat",
    ]);
    let mut settings = Settings::defaults();
    settings.enabled = leaf(enabled).and_then(|value| value.as_bool()).unwrap_or_else(|| {
        report("enabled", format_args!("Must be true or false."));
        false
    });
    let mut listable = true;
    let chosen = selected(listed, &mut |field, message| {
        listable = false;
        report(field, message);
    });
    settings.channels = CHANNELS.iter().zip(chosen).filter(|(_, on)| *on).map(|(channel, _)| *channel).collect();
    settings.email = match email {
        None => None,
        Some(node) if is_null(node) => None,
        Some(node) => match node.text() {
            Some(text) => {
                let trimmed = text.trim_matches(js_space);
                if !trimmed.is_empty() && (!email_shaped(trimmed) || trimmed.encode_utf16().count() > EMAIL_MAX_UTF16) {
                    report("emailRecipient", format_args!("Enter a valid email address."));
                    None
                } else {
                    (!trimmed.is_empty()).then(|| trimmed.to_owned())
                }
            }
            None => {
                report("emailRecipient", format_args!("Enter a valid email address."));
                None
            }
        },
    };
    match date_only_time.and_then(|node| node.text()).filter(|time| hh_mm(time)) {
        Some(time) => settings.date_only_time = time.into_owned(),
        None => report("dateOnlyTime", format_args!("Date-only notification time must be HH:MM.")),
    }
    settings.advance = (flag(advance, "advance.enabled", report), within(advance, "leadMinutes", "advance.leadMinutes", LEAD, report));
    settings.scheduled = flag(scheduled, "scheduled.enabled", report);
    settings.overdue = (flag(overdue, "overdue.enabled", report), within(overdue, "graceMinutes", "overdue.graceMinutes", GRACE, report));
    settings.repeat =
        (flag(repeat, "overdueRepeat.enabled", report), within(repeat, "intervalMinutes", "overdueRepeat.intervalMinutes", INTERVAL, report));
    if settings.enabled && settings.channels.is_empty() && listable {
        report("enabledChannels", format_args!("Select at least one channel to enable release notifications."));
    }
    // A zero-grace overdue notice would fire at the same instant as the
    // scheduled notice, sending two messages for one moment.
    if settings.scheduled && settings.overdue == (true, 0) {
        report("overdue.graceMinutes", format_args!("Overdue grace must be above zero while the scheduled notification is enabled."));
    }
    if settings.repeat.0 && !settings.overdue.0 {
        report("overdueRepeat.enabled", format_args!("Repeat overdue reminders require overdue reminders."));
    }
    settings
}

/// The preferences of the stored document `input`, `None` where any of them
/// is not one that can be saved.
fn preferences(input: Node<'_>) -> Option<Settings> {
    let mut sound = true;
    let settings = check(input, &mut |_, _| sound = false);
    sound.then_some(settings)
}

/// Submitted preferences: as they would be saved, and why they cannot be.
#[derive(Debug, PartialEq)]
pub(crate) struct Submitted {
    pub(crate) settings: Settings,
    /// Each problem's field and message, in the order they are found.
    pub(crate) problems: Vec<(&'static str, String)>,
    /// The known channels named, however often and whatever else is.
    pub(crate) named: [bool; CHANNELS.len()],
}

impl Submitted {
    /// Of an accepted document. What it says of an activation is ignored: that
    /// follows from saving.
    pub(crate) fn read(input: Node<'_>) -> Submitted {
        let mut problems = Vec::with_capacity(FIELDS);
        if !input.is_object() {
            problems.push(("settings", "Settings must be an object.".to_owned()));
            return Submitted { settings: Settings::defaults(), problems, named: [false; CHANNELS.len()] };
        }
        let settings = check(input, &mut |field, message| problems.push((field, message.to_string())));
        let mut named = [false; CHANNELS.len()];
        let [listed] = input.fields(["enabledChannels"]);
        for index in listed.into_iter().flat_map(|listed| listed.elements()).filter_map(|node| channel(&node.text()?)) {
            named[index] = true;
        }
        Submitted { settings, problems, named }
    }

    /// Whether saving over `previous` turns notifications on or, while they
    /// are on, chooses other channels: only then must a chosen one be ready.
    pub(crate) fn needs_ready_channel(&self, previous: &Settings) -> bool {
        let same = CHANNELS.iter().zip(self.named).all(|(channel, on)| previous.channels.contains(channel) == on);
        self.settings.enabled && self.named.contains(&true) && !(previous.enabled && same)
    }
}

/// What saving settings over others stops, for what is still unsent.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Stopped {
    pub(crate) channels: Vec<&'static str>,
    /// Whether notifications as a whole were turned off.
    pub(crate) globally: bool,
    pub(crate) reasons: Vec<Reason>,
}

impl Settings {
    /// These preferences as they are saved over `previous` at `now`: a channel
    /// that becomes active starts a new generation from now on, and turning
    /// notifications on starts the global baseline anew, so that nothing due
    /// before either is ever sent.
    pub(crate) fn saved_over(mut self, previous: &Settings, now: &str) -> (Settings, Stopped) {
        self.activated_at = if self.enabled && !previous.enabled { Some(now.to_owned()) } else { previous.activated_at.clone() };
        self.activation = previous.activation.clone();
        let mut stopped = Stopped { globally: previous.enabled && !self.enabled, ..Stopped::default() };
        for (index, channel) in CHANNELS.into_iter().enumerate() {
            match (previous.active(channel), self.active(channel)) {
                (false, true) => self.activation[index] = (previous.activation[index].0 + 1, Some(now.to_owned())),
                (true, false) => stopped.channels.push(channel),
                _ => {}
            }
        }
        stopped.reasons = Reason::EVERY.into_iter().filter(|reason| previous.sends(*reason) && !self.sends(*reason)).collect();
        (self, stopped)
    }

    /// Whether notices of `reason` are sent; repeats also need the overdue one.
    pub(crate) fn sends(&self, reason: Reason) -> bool {
        match reason {
            Reason::Advance => self.advance.0,
            Reason::Scheduled => self.scheduled,
            Reason::Overdue => self.overdue.0,
            Reason::Repeat => self.overdue.0 && self.repeat.0,
        }
    }
}

/// `isIsoTimestamp`: a UTC instant as `Date#toISOString()` writes it,
/// whose fields round-trip.
pub(super) fn iso(text: &str) -> bool {
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| bytes.get(range.clone()).is_some_and(|part| part.iter().all(u8::is_ascii_digit));
    if bytes.len() < 20 || !digits(0..4) || bytes[4] != b'-' || !digits(5..7) || bytes[7] != b'-' || !digits(8..10) || bytes[10] != b'T' {
        return false;
    }
    if !digits(11..13) || bytes[13] != b':' || !digits(14..16) || bytes[16] != b':' || !digits(17..19) {
        return false;
    }
    let rest = &bytes[19..];
    let fraction_ok = match rest {
        [b'Z'] => true,
        [b'.', fraction @ .., b'Z'] => (1..=3).contains(&fraction.len()) && fraction.iter().all(u8::is_ascii_digit),
        _ => false,
    };
    if !fraction_ok {
        return false;
    }
    let number = |range: std::ops::Range<usize>| text[range].parse::<i64>().unwrap_or(-1);
    let (year, month, day, hour, minute, second) = (number(0..4), number(5..7), number(8..10), number(11..13), number(14..16), number(17..19));
    // The parsed UTC fields must round-trip: 24:00 parses as the next
    // day's midnight and impossible days are normalized away, so
    // neither does.
    if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][(month - 1) as usize];
    (1..=days).contains(&day)
}

/// `normalizeActivation`.
fn activation(value: Option<Node<'_>>) -> Option<(Option<String>, Vec<(i64, Option<String>)>)> {
    let activation = value.filter(Node::is_object)?;
    let [channels, activated_at] = activation.fields(["channels", "activatedAt"]);
    let channels = channels.filter(Node::is_object)?;
    let at = |value: Option<Node<'_>>| -> Option<Option<String>> {
        let value = value?;
        if is_null(value) {
            return Some(None);
        }
        let text = value.text()?;
        iso(&text).then(|| Some(text.into_owned()))
    };
    let activated_at = at(activated_at)?;
    let mut entries = Vec::with_capacity(CHANNELS.len());
    for entry in channels.fields(CHANNELS) {
        let [generation, entry_at] = entry.filter(Node::is_object)?.fields(["generation", "activatedAt"]);
        let generation = match leaf(generation)? {
            Value::Number(number) => {
                let float = number.as_f64()?;
                if float.fract() != 0.0 || !(0.0..=MAX_SAFE as f64).contains(&float) {
                    return None;
                }
                float as i64
            }
            _ => return None,
        };
        let entry_at = at(entry_at)?;
        if (generation == 0) != entry_at.is_none() {
            return None;
        }
        entries.push((generation, entry_at));
    }
    Some((activated_at, entries))
}

/// `normalizeStoredReleaseNotificationSettings`: a stored document that
/// no longer validates is read as the disabled defaults.
///
/// The document is read in place, never as a generic tree: exactly the
/// text a `serde_json::Value` parse accepts is accepted
/// ([`spec::validate`]), and each member is located as a parsed object
/// holds it (its last one) and decoded only when read, so every value
/// means what it means in a parsed tree. What this holds beside the text
/// is bounded by [`demand`]'s per-byte terms.
pub(crate) fn normalize(stored: Option<&str>) -> Settings {
    let Some(text) = stored else { return Settings::defaults() };
    if spec::validate(text.as_bytes(), &|| false).is_err() {
        return Settings::defaults();
    }
    let document = Node::root(text.as_bytes());
    if !document.is_object() {
        return Settings::defaults();
    }
    let [version, activation_node] = document.fields(["version", "activation"]);
    // `document.version !== 1`: only the number 1 (1.0 parses as it).
    if leaf(version).and_then(|value| value.as_f64()) != Some(1.0) {
        return Settings::defaults();
    }
    let Some(mut settings) = preferences(document) else { return Settings::defaults() };
    let Some((activated_at, entries)) = activation(activation_node) else { return Settings::defaults() };
    settings.activated_at = activated_at;
    settings.activation = entries;
    settings
}

/// The generic-tree reading of a stored document that the in-place
/// reading replaced, kept unchanged as its differential oracle.
#[cfg(test)]
pub(crate) mod tree {
    use super::*;
    use std::collections::BTreeSet;

    fn boolean(section: Option<&Value>) -> Option<bool> {
        section?.as_object()?.get("enabled")?.as_bool()
    }

    fn preferences(input: &Map<String, Value>) -> Option<Settings> {
        let enabled = input.get("enabled").and_then(Value::as_bool);
        let channels = {
            let Value::Array(listed) = input.get("enabledChannels")? else { return None };
            let mut selected = BTreeSet::new();
            for channel in listed {
                let name = channel.as_str().filter(|name| CHANNELS.contains(name))?;
                if !selected.insert(name.to_owned()) {
                    return None;
                }
            }
            CHANNELS.iter().copied().filter(|channel| selected.contains(*channel)).collect::<Vec<_>>()
        };
        let email = match input.get("emailRecipient") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => {
                let trimmed = text.trim_matches(js_space);
                if trimmed.is_empty() {
                    None
                } else if !email_shaped(trimmed) || trimmed.encode_utf16().count() > EMAIL_MAX_UTF16 {
                    return None;
                } else {
                    Some(trimmed.to_owned())
                }
            }
            Some(_) => return None,
        };
        let date_only_time = input.get("dateOnlyTime").and_then(Value::as_str).filter(|time| hh_mm(time))?.to_owned();
        let section = |name: &str| input.get(name);
        let field = |name: &str, field: &str| input.get(name).and_then(Value::as_object).and_then(|object| object.get(field));
        let advance = (boolean(section("advance"))?, minutes(field("advance", "leadMinutes"), LEAD)?);
        let scheduled = boolean(section("scheduled"))?;
        let overdue = (boolean(section("overdue"))?, minutes(field("overdue", "graceMinutes"), GRACE)?);
        let repeat = (boolean(section("overdueRepeat"))?, minutes(field("overdueRepeat", "intervalMinutes"), INTERVAL)?);
        let enabled = enabled?;
        if enabled && channels.is_empty() {
            return None;
        }
        if scheduled && overdue.0 && overdue.1 == 0 {
            return None;
        }
        if repeat.0 && !overdue.0 {
            return None;
        }
        let mut settings = Settings::defaults();
        settings.enabled = enabled;
        settings.channels = channels;
        settings.email = email;
        settings.date_only_time = date_only_time;
        settings.advance = advance;
        settings.scheduled = scheduled;
        settings.overdue = overdue;
        settings.repeat = repeat;
        Some(settings)
    }

    fn activation(value: Option<&Value>) -> Option<(Option<String>, Vec<(i64, Option<String>)>)> {
        let activation = value?.as_object()?;
        let channels = activation.get("channels")?.as_object()?;
        let at = |value: Option<&Value>| -> Option<Option<String>> {
            match value {
                Some(Value::Null) => Some(None),
                Some(Value::String(text)) if iso(text) => Some(Some(text.clone())),
                _ => None,
            }
        };
        let activated_at = at(activation.get("activatedAt"))?;
        let mut entries = Vec::with_capacity(CHANNELS.len());
        for channel in CHANNELS {
            let entry = channels.get(channel)?.as_object()?;
            let generation = match entry.get("generation")? {
                Value::Number(number) => {
                    let float = number.as_f64()?;
                    if float.fract() != 0.0 || !(0.0..=MAX_SAFE as f64).contains(&float) {
                        return None;
                    }
                    float as i64
                }
                _ => return None,
            };
            let entry_at = at(entry.get("activatedAt"))?;
            if (generation == 0) != entry_at.is_none() {
                return None;
            }
            entries.push((generation, entry_at));
        }
        Some((activated_at, entries))
    }

    pub(crate) fn normalize(stored: Option<&str>) -> Settings {
        let document = stored.and_then(|text| serde_json::from_str::<Value>(text).ok());
        let Some(Value::Object(document)) = document else { return Settings::defaults() };
        if document.get("version").and_then(Value::as_f64) != Some(1.0) {
            return Settings::defaults();
        }
        let Some(mut settings) = preferences(&document) else { return Settings::defaults() };
        let Some((activated_at, entries)) = activation(document.get("activation")) else { return Settings::defaults() };
        settings.activated_at = activated_at;
        settings.activation = entries;
        settings
    }

    /// The document a normalized setting is written back as.
    pub(crate) fn document(settings: &Settings) -> String {
        settings.document().to_string()
    }
}

/// The stored settings document's length in bytes, measured without
/// reading it: 0 when there is no TEXT document.
pub(crate) fn stored_bytes(conn: &Connection) -> rusqlite::Result<u64> {
    conn.query_row(
        "SELECT CASE WHEN typeof(value) = 'text' THEN octet_length(value) ELSE 0 END FROM main.app_meta WHERE key = ?1",
        [SETTINGS_KEY],
        |row| row.get::<_, i64>(0),
    )
    .optional()
    .map(|bytes| bytes.map_or(0, |bytes| u64::try_from(bytes).unwrap_or(0)))
}

/// The most the transformation's notification part holds besides the
/// job's own structure, for a stored settings document of `stored`
/// bytes, reserved before the document is read:
///
/// - four bytes per stored byte: SQLite's own copy of the value (an
///   overflow value is assembled whole before it is handed over), and,
///   one at a time, the syntax pass's scratch buffer or one decoded string
///   beside the scratch it is decoded through, each at most three times
///   the length (a growing buffer is charged its old and new block at
///   once), each with its allocation overhead;
/// - [`WORKING_BYTES`] for everything whose size does not depend on a
///   stored value's length.
pub(crate) fn demand(stored: u64) -> u64 {
    stored.saturating_mul(4).saturating_add(4 * ALLOCATION_OVERHEAD).saturating_add(WORKING_BYTES)
}

/// What the notification part holds at most independently of any stored
/// value's length: the normalized settings (an email of at most 254
/// UTF-16 units), the document written back and its text, the batch and
/// its release cache, the statements and their texts, and one schedule
/// fingerprint's texts under a zone of at most
/// `super::schedule::MAX_ZONE_BYTES`. Measured with every stored value at
/// its limit by `the_notification_working_set_stays_within_its_reservation`.
pub(crate) const WORKING_BYTES: u64 = 32 << 10;
/// The stored settings, normalized where SQLite holds the document: it is
/// read only if it is at most `covered` bytes, the length its reservation
/// was made for, and it is never copied; `None` for a longer one. A value that
/// is not text is refused, as reading it as text always was.
pub(crate) fn stored(conn: &Connection, covered: u64) -> rusqlite::Result<Option<Settings>> {
    document(conn, SETTINGS_KEY, covered, normalize)
}

/// The text stored under `key`, if it is at most `covered` bytes, as `read`
/// reads it where SQLite holds it; `None` for a longer one.
pub(crate) fn document<T>(conn: &Connection, key: &str, covered: u64, read: impl Fn(Option<&str>) -> T) -> rusqlite::Result<Option<T>> {
    conn.query_row(
        "SELECT typeof(value), CASE WHEN typeof(value) = 'text' AND octet_length(value) <= ?2 THEN value END
         FROM main.app_meta WHERE key = ?1",
        params![key, i64::try_from(covered).unwrap_or(i64::MAX)],
        |row| match storage_class(row.get_ref(0)?) {
            Type::Null => Ok(Some(read(None))),
            Type::Text => match row.get_ref(1)? {
                ValueRef::Text(bytes) => std::str::from_utf8(bytes).map(|text| Some(read(Some(text)))).map_err(|e| rusqlite::Error::Utf8Error(1, e)),
                _ => Ok(None),
            },
            kind => Err(rusqlite::Error::InvalidColumnType(1, "value".to_owned(), kind)),
        },
    )
    .optional()
    .map(|found| found.unwrap_or_else(|| Some(read(None))))
}
