//! The Restore-specific changes of a private staged database (DBF-L4 WP4):
//! the four inseparable Restore transactions the application performed on
//! a staged Restore (`src/services/backup-service.js`
//! `prepareStagedRestore`), carried over with their exact current
//! semantics, and the workspace compatibility of the staged database with
//! the installation's reserved native workspace (L4-DEC-WORKSPACE).
//!
//! Every function here runs on the private stage, inside the caller's one
//! transaction, with the live database attached read-only as `live`.
//!
//! **Stored values.** A value of a Backup is never assumed to respect the
//! limits its producers apply now. Nothing here extracts a stored TEXT or
//! BLOB value into the process unless its size is known first and covered:
//! `typeof()` and `octet_length()` of a column never read its content (an
//! overflow value included), so a value is selected only when it is short
//! enough to matter, or, for the one stored settings document, when the
//! reservation the preparation made for its measured length covers it.
//! Record comparisons are made by SQLite itself and never extracted.

use rusqlite::types::{Type, ValueRef};
use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use crate::persistence::{GENERATION_KEY, WORKSPACE_TOKEN_KEY};
use crate::specification::ALLOCATION_OVERHEAD;
use crate::specification::json::{self as spec, Node};

/// `GENERATED_IMAGE_PUBLICATION_LIFECYCLE_KEY`.
const LIFECYCLE_KEY: &str = "images.publication_lifecycle.v1";
/// `BACKFILL_OUTCOMES`, in the application's order.
const BACKFILL_OUTCOMES: [&str; 11] = [
    "imported",
    "alreadyPublished",
    "recoveryPending",
    "gone",
    "missing",
    "malformed",
    "unreadable",
    "invalid",
    "incomplete",
    "stale",
    "unnormalizable",
];

/// `resetGeneratedImagePublicationsForRestore`: every committed publication,
/// derivative and intent is removed and the database is marked for
/// regeneration (`regenerationRecord('restore', now)`), never for the legacy
/// cache import. The generated cache directories are not touched.
pub(super) fn reset_generated_images(conn: &Connection, now: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM generated_image_derivatives", [])?;
    conn.execute("DELETE FROM generated_image_publications", [])?;
    conn.execute("DELETE FROM generated_image_publication_intents", [])?;
    let counts: Map<String, Value> = BACKFILL_OUTCOMES.iter().map(|outcome| ((*outcome).to_owned(), json!(0))).collect();
    let mut record = Map::new();
    record.insert("version".into(), json!(1));
    record.insert("mode".into(), json!("restore"));
    record.insert("phase".into(), json!("completed"));
    record.insert("cursor".into(), json!(0));
    record.insert("upperBound".into(), json!(0));
    record.insert("repairRequired".into(), json!(true));
    record.insert("counts".into(), Value::Object(counts));
    record.insert("updatedAt".into(), json!(now));
    set_meta(conn, LIFECYCLE_KEY, &Value::Object(record).to_string())
}

/// `invalidateNoteDeletionSnapshotsForRestore`: every page deletion Undo
/// opportunity of the restored copy is removed.
pub(super) fn invalidate_note_deletion_snapshots(conn: &Connection) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM note_deletion_snapshots", [])
}

/// `rotateCreationGenerationForRestore`, with the fresh generation chosen
/// by the caller: the stage's generation `previous` is replaced by
/// `generation` only where it is still `previous`. Historical operation
/// records keep the generation they were issued in.
pub(super) fn rotate_generation(conn: &Connection, previous: &str, generation: &str) -> Result<(), String> {
    let changed = conn
        .execute("UPDATE app_meta SET value = ?1 WHERE key = ?2 AND value = ?3", params![generation, GENERATION_KEY, previous])
        .map_err(|e| format!("the creation generation cannot be rotated: {e}"))?;
    if changed == 1 { Ok(()) } else { Err("the creation generation could not be rotated".to_owned()) }
}

/// `appMetaRepository.setValue`.
fn set_meta(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO app_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map(|_| ())
}

/// The storage class `typeof()` names.
fn storage(named: ValueRef<'_>) -> Type {
    match named {
        ValueRef::Text(b"integer") => Type::Integer,
        ValueRef::Text(b"real") => Type::Real,
        ValueRef::Text(b"text") => Type::Text,
        ValueRef::Text(b"blob") => Type::Blob,
        _ => Type::Null,
    }
}

/// An `app_meta` value, extracted only as TEXT of at most a given length.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Meta {
    Absent,
    Null,
    Text(String),
    /// TEXT longer than the limit: known by its length, never read.
    Long,
    /// Another storage class, which reading the value as text refuses.
    Other(Type),
}

impl Meta {
    /// The refusal reading a value of storage class `kind` as text gives.
    pub(super) fn refusal(kind: Type) -> rusqlite::Error {
        rusqlite::Error::InvalidColumnType(1, "value".to_owned(), kind)
    }
}

/// The database of a connection an `app_meta` value is read from: the
/// connection's own (the stage, or a database opened alone) or the live
/// database attached beside the stage.
#[derive(Clone, Copy)]
pub(super) enum Schema {
    Main,
    Live,
}

/// `key`'s value in `schema`'s `app_meta`, loaded only when it is TEXT of at
/// most `limit` octets: its storage class and length are known first, from
/// the record alone.
pub(super) fn bounded_meta(conn: &Connection, schema: Schema, key: &str, limit: usize) -> rusqlite::Result<Meta> {
    let sql = match schema {
        Schema::Main => {
            "SELECT typeof(value), CASE WHEN typeof(value) = 'text' AND octet_length(value) <= ?2 THEN value END
             FROM main.app_meta WHERE key = ?1"
        }
        Schema::Live => {
            "SELECT typeof(value), CASE WHEN typeof(value) = 'text' AND octet_length(value) <= ?2 THEN value END
             FROM live.app_meta WHERE key = ?1"
        }
    };
    conn.query_row(
        sql,
        params![key, i64::try_from(limit).unwrap_or(i64::MAX)],
        |row| {
            Ok(match storage(row.get_ref(0)?) {
                Type::Null => Meta::Null,
                Type::Text => match row.get_ref(1)? {
                    ValueRef::Text(bytes) => Meta::Text(std::str::from_utf8(bytes).map_err(|e| rusqlite::Error::Utf8Error(1, e))?.to_owned()),
                    _ => Meta::Long,
                },
                kind => Meta::Other(kind),
            })
        },
    )
    .optional()
    .map(|meta| meta.unwrap_or(Meta::Absent))
}

pub(super) mod notifications {
    //! `disableReleaseNotificationsForRestore`
    //! (`src/services/release-notification-restore.js`): an enabled
    //! notification configuration is saved disabled exactly as the user's own
    //! disable saves it (`updateSettings`, which cancels the unsent work of
    //! every channel it deactivates with `notifications_disabled`), keeping
    //! every preference, and then every unsent delivery left is cancelled
    //! with the stale reason the application gives it
    //! (`invalidateStaleDeliveries({ destinations: {} })`).

    use super::*;

    unsafe extern "C" {
        /// POSIX `tzset`, which the `libc` crate does not bind for this target.
        fn tzset();
    }

    pub(crate) const SETTINGS_KEY: &str = "release_notifications.settings";
    const CHANNELS: [&str; 4] = ["email", "ntfy", "gotify", "webhook"];
    const DAY: i64 = 24 * 60;
    /// `RELEASE_NOTIFICATION_TIMING_LIMITS`.
    const LEAD: (i64, i64) = (1, 30 * DAY);
    const GRACE: (i64, i64) = (0, 30 * DAY);
    const INTERVAL: (i64, i64) = (60, 30 * DAY);
    const MAX_SAFE: i64 = (1 << 53) - 1;
    const EMAIL_MAX_UTF16: usize = 254;
    /// `UNSENT`.
    const UNSENT: &str = "state IN ('pending', 'sending')";
    /// `ARCHIVED_PROJECT_STATUS` (`src/data/project-repository.js`).
    const ARCHIVED_PROJECT_STATUS: &str = "archived";

    /// What the transformation did: whether it saved the configuration
    /// disabled, and how many unsent deliveries it cancelled in all.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Disabled {
        pub(crate) disabled: bool,
        pub(crate) cancelled: usize,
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
        fn defaults() -> Settings {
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
        fn active(&self, channel: &str) -> bool {
            self.enabled && self.channels.contains(&channel)
        }

        /// The stored document, keys in the application's order
        /// (`{ version, ...preferences, activation }`).
        fn document(&self) -> Value {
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

    /// `validateReleaseNotificationPreferences` of the stored document
    /// `input`, `None` where it throws.
    fn preferences(input: Node<'_>) -> Option<Settings> {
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
        let enabled = leaf(enabled).and_then(|value| value.as_bool());
        let channels = {
            let listed = listed.filter(Node::is_array)?;
            let mut selected = [false; CHANNELS.len()];
            for channel in listed.elements() {
                let name = channel.text()?;
                let index = CHANNELS.iter().position(|known| *known == name)?;
                if std::mem::replace(&mut selected[index], true) {
                    return None;
                }
            }
            CHANNELS.iter().zip(selected).filter(|(_, on)| *on).map(|(channel, _)| *channel).collect::<Vec<_>>()
        };
        let email = match email {
            None => None,
            Some(node) if is_null(node) => None,
            Some(node) if node.is_string() => {
                let text = node.text()?;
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
        let date_only_time = date_only_time.and_then(|node| node.text()).filter(|time| hh_mm(time))?.into_owned();
        let advance = (boolean(advance)?, minutes(leaf(member(advance, "leadMinutes")).as_ref(), LEAD)?);
        let scheduled = boolean(scheduled)?;
        let overdue = (boolean(overdue)?, minutes(leaf(member(overdue, "graceMinutes")).as_ref(), GRACE)?);
        let repeat = (boolean(repeat)?, minutes(leaf(member(repeat, "intervalMinutes")).as_ref(), INTERVAL)?);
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

    /// `isIsoTimestamp`: a UTC instant as `Date#toISOString()` writes it,
    /// whose fields round-trip.
    fn iso(text: &str) -> bool {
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
    /// `crate::restore::MAX_ZONE_BYTES`. Measured with every stored value at
    /// its limit by `the_notification_working_set_stays_within_its_reservation`.
    pub(crate) const WORKING_BYTES: u64 = 32 << 10;

    fn exceeds() -> rusqlite::Error {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_TOOBIG),
            Some("the stored release notification settings are longer than the preparation reserved for them".to_owned()),
        )
    }

    /// The stored settings, normalized where SQLite holds the document: it is
    /// read only if it is at most `covered` bytes, the length its reservation
    /// was made for, and it is never copied. A value that is not text is
    /// refused, as reading it as text always was.
    fn stored_settings(conn: &Connection, covered: u64) -> rusqlite::Result<Settings> {
        conn.query_row(
            "SELECT typeof(value), CASE WHEN typeof(value) = 'text' AND octet_length(value) <= ?2 THEN value END
             FROM main.app_meta WHERE key = ?1",
            params![SETTINGS_KEY, i64::try_from(covered).unwrap_or(i64::MAX)],
            |row| match storage(row.get_ref(0)?) {
                Type::Null => Ok(Settings::defaults()),
                Type::Text => match row.get_ref(1)? {
                    ValueRef::Text(bytes) => std::str::from_utf8(bytes).map(|text| normalize(Some(text))).map_err(|e| rusqlite::Error::Utf8Error(1, e)),
                    _ => Err(exceeds()),
                },
                kind => Err(Meta::refusal(kind)),
            },
        )
        .optional()
        .map(|settings| settings.unwrap_or_else(Settings::defaults))
    }

    fn cancel_set(conn: &Connection, filter: &str, values: &[&dyn rusqlite::ToSql]) -> rusqlite::Result<usize> {
        conn.execute(
            &format!(
                "UPDATE release_notification_deliveries
                 SET state = 'cancelled', failure_code = ?1, next_attempt_at = NULL,
                     claim_token = NULL, claim_expires_at = NULL, updated_at = ?2
                 WHERE {filter} AND {UNSENT}"
            ),
            values,
        )
    }

    /// The zone name a schedule is fingerprinted under when the Restore's
    /// client names none. The application's own name is its runtime's
    /// (`Intl.DateTimeFormat().resolvedOptions().timeZone`, ICU), which its
    /// Settings Restore names in the preparation (`time_zone`); this
    /// approximation is only for a client that does not: `TZ` when set,
    /// otherwise the zone `/etc/localtime` links to, the UTC aliases named
    /// `UTC`, and `UTC` when neither names one.
    pub(crate) fn zone_name() -> String {
        let named = std::env::var("TZ")
            .ok()
            .filter(|tz| !tz.is_empty())
            .map(|tz| tz.trim_start_matches(':').to_owned())
            .or_else(|| std::fs::read_link("/etc/localtime").ok().map(|link| link.to_string_lossy().into_owned()));
        let name = named
            .map(|name| match name.split_once("zoneinfo/") {
                Some((_, zone)) => zone.to_owned(),
                None => name,
            })
            .unwrap_or_else(|| "UTC".to_owned());
        const UTC: [&str; 16] = [
            "UTC", "Etc/UTC", "Etc/UCT", "UCT", "Etc/Universal", "Universal", "Etc/Zulu", "Zulu", "GMT", "Etc/GMT", "GMT0", "Etc/GMT0",
            "Etc/GMT+0", "Etc/GMT-0", "Etc/Greenwich", "Greenwich",
        ];
        if UTC.contains(&name.as_str()) || name.is_empty() { "UTC".to_owned() } else { name }
    }

    /// Days since 1970-01-01 of a proleptic Gregorian date; a day outside
    /// its month carries over, as `MakeDay` does.
    fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
        let year = if month <= 2 { year - 1 } else { year };
        let era = year.div_euclid(400);
        let of_era = year - era * 400;
        let of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5;
        let of_era_days = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
        era * 146_097 + of_era_days - 719_468 + (day - 1)
    }

    /// The proleptic Gregorian date of days since 1970-01-01.
    fn civil_from_days(days: i64) -> (i64, i64, i64) {
        let days = days + 719_468;
        let era = days.div_euclid(146_097);
        let of_era = days - era * 146_097;
        let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
        let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_index = (5 * of_year + 2) / 153;
        let day = of_year - (153 * month_index + 2) / 5 + 1;
        let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
        (year_of_era + era * 400 + i64::from(month <= 2), month, day)
    }

    /// The process zone's UTC offset, in seconds, at `instant`, from the C
    /// library's zone rules.
    fn offset(instant: i64) -> Option<i64> {
        let instant: libc::time_t = instant;
        // SAFETY: localtime_r is given a valid time and an exclusively owned
        // structure.
        unsafe {
            let mut local: libc::tm = std::mem::zeroed();
            if libc::localtime_r(&instant, &mut local).is_null() { None } else { Some(i64::from(local.tm_gmtoff)) }
        }
    }

    /// `resolveLocalWallClockOnDate(...) !== null`: whether the wall-clock
    /// minute resolves on its own local calendar date in the server's zone,
    /// as ECMAScript's `new Date(year, month - 1, day, hour, minute)`
    /// resolves it (`UTC(t)`): of two possible instants the earlier; in a
    /// gap, the offset before the transition, which moves it forward. The
    /// zone's offsets are the C library's (`localtime_r`), so the answer
    /// follows the system zone rules, which agree with the runtime's bundled
    /// ones wherever both hold the same rules.
    fn keeps_local_date(year: i32, month: i32, day: i32, hour: i32, minute: i32) -> bool {
        // `new Date(year, ...)` takes years 0 to 99 as 1900 to 1999, so such a
        // date never resolves on itself.
        if year < 100 {
            return false;
        }
        // SAFETY: tzset has no preconditions.
        unsafe { tzset() };
        const DAY_SECONDS: i64 = 86_400;
        let wall = days_from_civil(i64::from(year), i64::from(month), i64::from(day)) * DAY_SECONDS
            + i64::from(hour) * 3600
            + i64::from(minute) * 60;
        let (Some(before), Some(after)) = (offset(wall - DAY_SECONDS), offset(wall + DAY_SECONDS)) else { return false };
        let possible = [wall - before, wall - after].into_iter().filter(|instant| offset(*instant) == Some(wall - instant)).min();
        let instant = possible.unwrap_or(wall - before);
        let Some(local) = offset(instant) else { return false };
        civil_from_days((instant + local).div_euclid(DAY_SECONDS)) == (i64::from(year), i64::from(month), i64::from(day))
    }

    /// `resolveReleaseSchedule(release, settings)?.fingerprint`.
    pub(crate) fn fingerprint(planned_date: Option<&str>, planned_time: Option<&str>, date_only_time: &str, zone: &str) -> Option<String> {
        let date = planned_date?;
        let bytes = date.as_bytes();
        let shaped = bytes.len() == 10
            && bytes[4] == b'-'
            && bytes[7] == b'-'
            && [0..4, 5..7, 8..10].into_iter().all(|range| bytes[range].iter().all(u8::is_ascii_digit));
        if !shaped {
            return None;
        }
        let planned = planned_time.filter(|time| !time.is_empty());
        if planned.is_some_and(|time| !hh_mm(time)) {
            return None;
        }
        let effective = planned.unwrap_or(date_only_time);
        let number = |text: &str| text.parse::<i32>().ok();
        let (year, month, day) = (number(&date[0..4])?, number(&date[5..7])?, number(&date[8..10])?);
        let (hour, minute) = (number(&effective[0..2])?, number(&effective[3..5])?);
        // Months and days out of range are normalized by `new Date` onto
        // another date, which the same-date check refuses.
        if !(1..=12).contains(&month) || !keeps_local_date(year, month, day, hour, minute) {
            return None;
        }
        let parts = json!(["schedule.v1", date, planned, effective, zone]);
        Some(Sha256::digest(parts.to_string().as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect())
    }

    /// A computed schedule fingerprint's length (64 hexadecimal digits): a
    /// stored one of any other length never equals it, so it is never read.
    const FINGERPRINT_BYTES: usize = 64;

    /// A release's standing and schedule as [`stale_reason`] classifies it.
    /// A planned date or time is selected only at a length that can resolve
    /// (`YYYY-MM-DD`; empty or `HH:MM`), and a project status only at the
    /// length of `archived`: anything longer or shorter cannot resolve or
    /// match, and is known by its length alone, never read.
    const RELEASE: &str = "SELECT typeof(r.planned_date),
             CASE WHEN typeof(r.planned_date) = 'text' AND octet_length(r.planned_date) = 10 THEN r.planned_date END,
             typeof(r.planned_time),
             CASE WHEN typeof(r.planned_time) = 'text' AND octet_length(r.planned_time) <= 5 THEN r.planned_time END,
             typeof(r.published_date) <> 'null', typeof(r.archived_at) <> 'null',
             typeof(p.status),
             CASE WHEN typeof(p.status) = 'text' AND octet_length(p.status) = 8 THEN p.status END,
             typeof(p.archived_at) <> 'null'
         FROM releases r JOIN projects p ON p.id = r.project_id WHERE r.id = ?1";

    /// A TEXT column of a row selected as its `typeof` at `kind` and, when
    /// short enough to matter, its value at `value`.
    enum Short<'a> {
        Null,
        Text(&'a str),
        /// TEXT of a length that cannot resolve or match: never read.
        Other,
    }

    /// Any storage class but NULL and TEXT is refused, as reading the column
    /// as text always was.
    fn short<'a>(row: &'a rusqlite::Row<'_>, kind: usize, value: usize) -> rusqlite::Result<Short<'a>> {
        match storage(row.get_ref(kind)?) {
            Type::Null => Ok(Short::Null),
            Type::Text => match row.get_ref(value)? {
                ValueRef::Text(bytes) => std::str::from_utf8(bytes).map(Short::Text).map_err(|e| rusqlite::Error::Utf8Error(value, e)),
                _ => Ok(Short::Other),
            },
            other => Err(rusqlite::Error::InvalidColumnType(value, "value".to_owned(), other)),
        }
    }

    /// `findStaleDeliveryReason` under disabled settings and no ready
    /// destination: the first reason of the release's own standing, then a
    /// changed schedule, and otherwise `notifications_disabled`. A schedule
    /// fingerprint that is not TEXT of [`FINGERPRINT_BYTES`] (`schedule`
    /// `None`) never equals the current one.
    fn stale_reason(
        release_statement: &mut rusqlite::Statement<'_>,
        release: i64,
        schedule: Option<&[u8; FINGERPRINT_BYTES]>,
        settings: &Settings,
        zone: &str,
    ) -> rusqlite::Result<&'static str> {
        debug_assert_eq!(ARCHIVED_PROJECT_STATUS.len(), 8);
        let reason = release_statement
            .query_row([release], |row| {
                let (date, time) = (short(row, 0, 1)?, short(row, 2, 3)?);
                let (published, archived) = (row.get::<_, bool>(4)?, row.get::<_, bool>(5)?);
                let (status, project_archived) = (short(row, 6, 7)?, row.get::<_, bool>(8)?);
                if published {
                    return Ok("release_published");
                }
                if archived {
                    return Ok("release_archived");
                }
                if project_archived || matches!(status, Short::Text(status) if status == ARCHIVED_PROJECT_STATUS) {
                    return Ok("project_archived");
                }
                let current = match (date, time) {
                    (Short::Text(date), Short::Null) => fingerprint(Some(date), None, &settings.date_only_time, zone),
                    (Short::Text(date), Short::Text(time)) => fingerprint(Some(date), Some(time), &settings.date_only_time, zone),
                    // No date, or a date or time that cannot resolve.
                    _ => None,
                };
                match (current, schedule) {
                    (Some(current), Some(stored)) if current.as_bytes() == stored.as_slice() => Ok("notifications_disabled"),
                    _ => Ok("schedule_changed"),
                }
            })
            .optional()?;
        Ok(reason.unwrap_or("release_missing"))
    }

    /// Unsent deliveries classified and cancelled per batch: the processing
    /// holds at most this many at once, however many there are.
    pub(crate) const BATCH: usize = 64;

    /// Disables the stage's release notifications for Restore at `now`,
    /// with schedules fingerprinted under `zone`; the stored settings
    /// document is read only if it is at most `covered` bytes, the length
    /// the caller's reservation ([`demand`]) covers. Every unsent delivery is
    /// classified and cancelled in batches of [`BATCH`], in row order: each
    /// cancelled delivery leaves the unsent set, so the next batch is the
    /// next one. A reason depends only on the release, the settings and the
    /// zone, which the transaction does not change meanwhile, so the reasons,
    /// like every cancelled delivery's state, are those of classifying every
    /// delivery first, in whatever order. A batch entry is fixed in size:
    /// the delivery is named by its row, and only a fingerprint that could
    /// equal the current one is read.
    pub(crate) fn disable(conn: &Connection, now: &str, zone: &str, covered: u64) -> rusqlite::Result<Disabled> {
        let mut settings = stored_settings(conn, covered)?;
        let mut cancelled = 0;
        let mut disabled = false;
        if settings.enabled {
            let deactivated: Vec<&'static str> = CHANNELS.iter().copied().filter(|channel| settings.active(channel)).collect();
            settings.enabled = false;
            set_meta(conn, SETTINGS_KEY, &settings.document().to_string())?;
            for channel in deactivated {
                cancelled += cancel_set(conn, "channel = ?3", &[&"notifications_disabled", &now, &channel])?;
            }
            disabled = true;
        }
        let mut statement = conn.prepare(&format!(
            "SELECT d.rowid, o.release_id,
                 CASE WHEN typeof(o.schedule_fingerprint) = 'text' AND octet_length(o.schedule_fingerprint) = {FINGERPRINT_BYTES}
                      THEN o.schedule_fingerprint END
             FROM release_notification_deliveries d
             JOIN release_notification_occurrences o ON o.event_id = d.event_id
             WHERE d.{UNSENT}
             ORDER BY d.rowid
             LIMIT {BATCH}"
        ))?;
        let mut release_statement = conn.prepare(RELEASE)?;
        let mut batch: Vec<(i64, i64, Option<[u8; FINGERPRINT_BYTES]>)> = Vec::with_capacity(BATCH);
        let mut releases: Vec<(i64, &'static str)> = Vec::with_capacity(BATCH);
        loop {
            batch.clear();
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let schedule = match row.get_ref(2)? {
                    ValueRef::Text(bytes) => <[u8; FINGERPRINT_BYTES]>::try_from(bytes).ok(),
                    _ => None,
                };
                batch.push((row.get(0)?, row.get(1)?, schedule));
            }
            drop(rows);
            if batch.is_empty() {
                break;
            }
            releases.clear();
            let mut progressed = 0;
            for (delivery, release, schedule) in batch.drain(..) {
                // Every reason but the schedule's depends on the release alone.
                let known = releases.iter().find(|(id, _)| *id == release).map(|(_, reason)| *reason);
                let reason = match known {
                    Some(reason) if reason != "schedule_changed" && reason != "notifications_disabled" => reason,
                    _ => {
                        let reason = stale_reason(&mut release_statement, release, schedule.as_ref(), &settings, zone)?;
                        releases.push((release, reason));
                        reason
                    }
                };
                progressed += cancel_set(conn, "rowid = ?3", &[&reason, &now, &delivery])?;
            }
            if progressed == 0 {
                // Unreachable while each listed delivery is unsent; never
                // loop on one that could not be cancelled.
                return Err(rusqlite::Error::ToSqlConversionFailure("an unsent delivery could not be cancelled".into()));
            }
            cancelled += progressed;
        }
        Ok(Disabled { disabled, cancelled })
    }
}

pub(super) mod workspace {
    //! Workspace compatibility of a staged database (L4-DEC-WORKSPACE, the
    //! approved scenarios A to L, bounded by L4-R3), decided only from the
    //! existing native authorities: the ownership token each database holds,
    //! the reserved workspace's marker and entries, and the native operation
    //! records of both databases. Nothing is cleared, restamped, merged,
    //! relocated or removed; the only binding change is scenario F's
    //! staged-only transfer of the current verified token.

    use super::*;

    const OPERATION: &str = "operation_id, generation, label, project_id, root_label, private_dir, phase, registration_round,
         permit_token, registration_context, outcome, acknowledged_at, created_at, updated_at, origin, legacy";
    const ITEM: &str = "ordinal, effect, path, source_path, state, stage_name, stage_length, retained_slot, retained_kind,
         pending, registered_round, detail, registration_context, legacy";
    /// The most of an operation's identifier a refusal names.
    const ID_BYTES: usize = 256;
    /// A stage-only operation's retention slots, in ordinal order: a slot of
    /// TEXT or BLOB is selected only at a length a workspace entry's name can
    /// have (`NAME_MAX`, 255 bytes); a longer one names nothing a workspace
    /// can hold.
    const SLOTS: &str = "SELECT typeof(i.retained_slot),
             CASE WHEN typeof(i.retained_slot) IN ('integer', 'real') OR octet_length(i.retained_slot) <= 255
                  THEN i.retained_slot END
         FROM main.native_operation_items AS i
         WHERE i.operation_id = (SELECT operation_id FROM main.native_operations WHERE rowid = ?1)
         ORDER BY i.ordinal";

    /// The most bytes each compared column of a native operation can hold
    /// under the native schema's CHECK constraints (`schema/effects.sql`): a
    /// bound in characters is taken at four bytes a character, an integer at
    /// its longest text (20 bytes).
    pub(crate) const OPERATION_BOUNDS: [(&str, u64); 16] = [
        ("operation_id", 32),
        ("generation", 32),
        ("label", 200 * 4),
        ("project_id", 20),
        ("root_label", 64 * 4),
        ("private_dir", 4096 * 4),
        ("phase", 11),
        ("registration_round", 20),
        ("permit_token", 32),
        ("registration_context", 65536),
        ("outcome", 64 * 4),
        ("acknowledged_at", 20),
        ("created_at", 20),
        ("updated_at", 20),
        ("origin", 6),
        ("legacy", 2048),
    ];
    /// The same for the columns of an item, its operation's identifier
    /// included.
    pub(crate) const ITEM_BOUNDS: [(&str, u64); 15] = [
        ("operation_id", 32),
        ("ordinal", 20),
        ("effect", 16),
        ("path", 4096 * 4),
        ("source_path", 4096 * 4),
        ("state", 11),
        ("stage_name", 255 * 4),
        ("stage_length", 20),
        ("retained_slot", 255 * 4),
        ("retained_kind", 9),
        ("pending", 1),
        ("registered_round", 20),
        ("detail", 1024),
        ("registration_context", 16384),
        ("legacy", 2048),
    ];

    const fn total(bounds: &[(&str, u64)]) -> u64 {
        let (mut total, mut i) = (0, 0);
        while i < bounds.len() {
            total += bounds[i].1;
            i += 1;
        }
        total
    }

    /// The most bytes a record the native schema admits holds in all its
    /// columns together: 85,493 for an operation, 54,393 for an item.
    pub(crate) const OPERATION_ROW_BYTES: u64 = total(&OPERATION_BOUNDS);
    pub(crate) const ITEM_ROW_BYTES: u64 = total(&ITEM_BOUNDS);
    const _: () = assert!(OPERATION_ROW_BYTES == 85_493 && ITEM_ROW_BYTES == 54_393);

    /// What SQLite holds at most of compared values: a live and a staged
    /// operation and, within them, a live and a staged item, each column's
    /// value loaded at most once into its own buffer. A value is loaded only
    /// to be compared with one of the same storage class and length, and only
    /// once no record of either database is longer than the schema admits.
    pub(crate) const COMPARED_BYTES: u64 =
        2 * (OPERATION_ROW_BYTES + ITEM_ROW_BYTES) + 2 * (OPERATION_BOUNDS.len() + ITEM_BOUNDS.len()) as u64 * ALLOCATION_OVERHEAD;

    /// What one comparison holds at most besides the job's other texts: its
    /// statement texts while they are built and prepared, a reported
    /// identifier (at most [`ID_BYTES`], as text), a retention slot's name
    /// (at most 255 bytes, as text) and the first unknown entry's name, all
    /// measured by `a_comparison_stays_within_its_working_set`; and the
    /// compared values SQLite loads ([`COMPARED_BYTES`]).
    pub(crate) const COMPARISON_BYTES: u64 = (48 << 10) + COMPARED_BYTES;

    /// Whether `schema` holds a native record longer than the native schema
    /// admits, decided from the stored lengths alone (SQLite reads no value
    /// to measure it): its comparison is never covered.
    fn oversized(conn: &Connection, schema: &str) -> rusqlite::Result<bool> {
        let length = |bounds: &[(&str, u64)]| bounds.iter().map(|(column, _)| format!("coalesce(octet_length({column}), 0)")).collect::<Vec<_>>().join(" + ");
        conn.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM {schema}.native_operations WHERE {operation} > ?1)
                     OR EXISTS (SELECT 1 FROM {schema}.native_operation_items WHERE {item} > ?2)",
                operation = length(&OPERATION_BOUNDS),
                item = length(&ITEM_BOUNDS),
            ),
            [OPERATION_ROW_BYTES as i64, ITEM_ROW_BYTES as i64],
            |row| row.get(0),
        )
    }

    fn uncovered() -> rusqlite::Error {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_TOOBIG),
            Some("a native operation record is longer than the native schema admits; its comparison is not covered".to_owned()),
        )
    }

    /// Whether `schema` of `conn` has the native operation schema; one that
    /// has not has no records.
    fn native(conn: &Connection, schema: &str) -> rusqlite::Result<bool> {
        conn.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM {schema}.sqlite_master WHERE type = 'table' AND name = 'native_operations')"),
            [],
            |row| row.get(0),
        )
    }

    /// Every column of `columns` of rows `a` and `b` holds the identical
    /// stored value: the same storage class and the same value, bytewise for
    /// TEXT and BLOB (NULL only to NULL, TEXT never to BLOB, an integer never
    /// to a text). Decided by SQLite, in the order written: the storage class
    /// and length first, from the record alone, so that SQLite loads a value
    /// only to compare it with one of the same class and length.
    fn identical(a: &str, b: &str, columns: &str) -> String {
        let mut predicate = String::new();
        for column in columns.split(',').map(str::trim) {
            if !predicate.is_empty() {
                predicate.push_str(" AND ");
            }
            predicate.push_str(&format!(
                "typeof({a}.{column}) = typeof({b}.{column}) AND octet_length({a}.{column}) IS octet_length({b}.{column})
                 AND {a}.{column} IS {b}.{column} COLLATE BINARY"
            ));
        }
        predicate
    }

    /// Live operation `l` and staged operation `s` of the same identifier are
    /// both unsettled and held identically: every column, and the same items
    /// (as many, each identical to the one of its ordinal, which the
    /// primary key makes unique).
    fn held_identically() -> String {
        format!(
            "l.phase IS NOT 'settled' AND s.phase IS NOT 'settled' AND {operations}
             AND (SELECT count(*) FROM live.native_operation_items WHERE operation_id = l.operation_id)
                 = (SELECT count(*) FROM main.native_operation_items WHERE operation_id = s.operation_id)
             AND NOT EXISTS (SELECT 1 FROM live.native_operation_items AS li WHERE li.operation_id = l.operation_id
                 AND NOT EXISTS (SELECT 1 FROM main.native_operation_items AS si
                     WHERE si.operation_id = s.operation_id AND {items}))",
            operations = identical("l", "s", OPERATION),
            items = identical("li", "si", ITEM),
        )
    }

    /// An identifier as a refusal names it, from at most [`ID_BYTES`] of it.
    fn reported(value: ValueRef<'_>) -> String {
        match value {
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            ValueRef::Integer(v) => v.to_string(),
            ValueRef::Real(v) => v.to_string(),
            ValueRef::Null => String::new(),
        }
    }

    /// Whether stage-only operation (row) `operation` names a retained
    /// original `workspace` no longer holds, its slots looked up one at a
    /// time; `Err` when the workspace cannot be inspected.
    fn retained_missing(slots: &mut rusqlite::Statement<'_>, operation: i64, workspace: &dyn Entries) -> rusqlite::Result<std::io::Result<bool>> {
        let mut rows = slots.query([operation])?;
        while let Some(item) = rows.next()? {
            let name: std::borrow::Cow<'_, str> = match (storage(item.get_ref(0)?), item.get_ref(1)?) {
                (Type::Null, _) => continue,
                (_, ValueRef::Integer(v)) => v.to_string().into(),
                (_, ValueRef::Real(v)) => v.to_string().into(),
                (_, ValueRef::Text(bytes) | ValueRef::Blob(bytes)) => String::from_utf8_lossy(bytes),
                // Longer than any directory entry's name: nothing holds it.
                (_, ValueRef::Null) => return Ok(Ok(true)),
            };
            if !plain_entry(&name) {
                return Ok(Ok(true));
            }
            match workspace.holds(&name) {
                Ok(true) => {}
                Ok(false) => return Ok(Ok(true)),
                Err(e) => return Ok(Err(e)),
            }
        }
        Ok(Ok(false))
    }

    /// Why a staged database is not workspace compatible.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum Incompatible {
        /// H: another workspace's token.
        OtherWorkspace,
        /// I: a malformed token, or a workspace whose marker does not hold
        /// the current token.
        Ownership(&'static str),
        /// G: a pre-binding database whose native operations used a workspace.
        PreBindingDependent,
        /// C: a later unsettled operation the stage omits or holds otherwise.
        Omitted(String),
        /// D: the stage's unsettled operation is settled, or recorded
        /// otherwise, in the current database.
        Historical(String),
        /// K: the stage's operation names a retained original the workspace
        /// no longer holds.
        RetainedMissing(String),
        /// L: a workspace entry no record of the stage names.
        Unknown(String),
        /// L: storage that could not be inspected.
        Inaccessible(String),
    }

    impl Incompatible {
        pub(crate) fn code(&self) -> &'static str {
            match self {
                Incompatible::OtherWorkspace => "other_workspace",
                Incompatible::Ownership(_) => "workspace_ownership",
                Incompatible::PreBindingDependent => "prebinding_dependent",
                Incompatible::Omitted(_) => "unsettled_omitted",
                Incompatible::Historical(_) => "historical_conflict",
                Incompatible::RetainedMissing(_) => "retained_missing",
                Incompatible::Unknown(_) => "unknown_workspace_entry",
                Incompatible::Inaccessible(_) => "workspace_inaccessible",
            }
        }

        pub(crate) fn detail(&self) -> String {
            match self {
                Incompatible::OtherWorkspace => "the Backup is bound to another native workspace".to_owned(),
                Incompatible::Ownership(why) => format!("the workspace ownership cannot be established: {why}"),
                Incompatible::PreBindingDependent => "the Backup holds no workspace token but native operations that used a workspace".to_owned(),
                Incompatible::Omitted(id) => format!("the Backup omits or differs on the unsettled native operation {id}"),
                Incompatible::Historical(id) => format!("the Backup's unsettled native operation {id} has incompatible later evidence"),
                Incompatible::RetainedMissing(id) => format!("a retained original of the Backup's native operation {id} is no longer held"),
                Incompatible::Unknown(name) => format!("the native workspace holds an entry no record of the Backup names ({name})"),
                Incompatible::Inaccessible(why) => format!("the native workspace cannot be inspected: {why}"),
            }
        }
    }

    /// How the stage is bound.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Binding {
        /// A to D: the stage holds the current token.
        Matching,
        /// F: a pre-binding stage, given the current verified token.
        Transferred,
    }

    impl Binding {
        pub(crate) fn name(self) -> &'static str {
            match self {
                Binding::Matching => "matching",
                Binding::Transferred => "transferred",
            }
        }
    }

    fn token_shaped(token: &str) -> bool {
        token.len() == 64 && token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }

    /// Binds the stage to the installation's workspace whose verified token
    /// is `current`: a stage holding it is matching; a pre-binding stage with
    /// no native operation of `root_label` is given it (F); anything else is
    /// refused (G, H, I).
    pub(crate) fn bind(stage: &Connection, current: &str, root_label: &str) -> Result<Binding, Incompatible> {
        // Only a token that can equal the current one or be well formed is
        // read; any other length is malformed whatever it holds.
        let held = bounded_meta(stage, Schema::Main, WORKSPACE_TOKEN_KEY, current.len().max(64)).map_err(|e| Incompatible::Inaccessible(e.to_string()))?;
        match held {
            Meta::Text(token) if token == current => Ok(Binding::Matching),
            Meta::Text(token) if !token_shaped(&token) => Err(Incompatible::Ownership("the Backup's workspace token is malformed")),
            Meta::Text(_) => Err(Incompatible::OtherWorkspace),
            Meta::Long => Err(Incompatible::Ownership("the Backup's workspace token is malformed")),
            Meta::Other(kind) => Err(Incompatible::Inaccessible(Meta::refusal(kind).to_string())),
            Meta::Absent | Meta::Null => {
                let dependent: bool = stage
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM main.native_operations WHERE origin = 'native' AND root_label = ?1)",
                        [root_label],
                        |row| row.get(0),
                    )
                    .map_err(|e| Incompatible::Inaccessible(e.to_string()))?;
                if dependent {
                    return Err(Incompatible::PreBindingDependent);
                }
                stage
                    .execute("INSERT INTO main.app_meta (key, value) VALUES (?1, ?2)", params![WORKSPACE_TOKEN_KEY, current])
                    .map_err(|e| Incompatible::Inaccessible(e.to_string()))?;
                Ok(Binding::Transferred)
            }
        }
    }

    /// The reserved workspace as the comparison examines it: whether it holds
    /// an entry of a name, and each of its entries but the ownership marker,
    /// visited one at a time in no particular order. Nothing proportional to
    /// the workspace is held to answer either.
    pub(crate) trait Entries {
        fn holds(&self, name: &str) -> std::io::Result<bool>;
        fn visit(&self, each: &mut dyn FnMut(&str) -> std::io::Result<()>) -> std::io::Result<()>;
    }

    impl Entries for cap_std::fs::Dir {
        fn holds(&self, name: &str) -> std::io::Result<bool> {
            match self.symlink_metadata(name) {
                Ok(_) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e),
            }
        }

        fn visit(&self, each: &mut dyn FnMut(&str) -> std::io::Result<()>) -> std::io::Result<()> {
            for entry in self.entries()? {
                let name = entry?.file_name();
                let name = name.to_str().ok_or_else(|| std::io::Error::other("a workspace entry's name is not UTF-8"))?;
                if name != crate::recovery::job::WORKSPACE_MARKER {
                    each(name)?;
                }
            }
            Ok(())
        }
    }

    /// Whether `name` can be a workspace entry other than the marker: one
    /// plain path component. No other name is ever held, so it is never
    /// looked up.
    fn plain_entry(name: &str) -> bool {
        !name.is_empty() && name != "." && name != ".." && name != crate::recovery::job::WORKSPACE_MARKER && !name.contains(['/', '\0'])
    }

    /// Whether an unsettled operation of the stage names `name`, as its
    /// private directory or as an item's retention slot.
    const NAMED: &str = "SELECT EXISTS (SELECT 1 FROM main.native_operations
                                   WHERE phase IS NOT 'settled' AND CAST(private_dir AS TEXT) = ?1)
                         OR EXISTS (SELECT 1 FROM main.native_operation_items AS i
                                    JOIN main.native_operations AS o ON o.operation_id = i.operation_id
                                    WHERE o.phase IS NOT 'settled' AND CAST(i.retained_slot AS TEXT) = ?1)";

    /// Compares the native operation records of the stage (`main`) with
    /// those of the live database (attached as `live`), in the connection's
    /// current transaction: every unsettled operation of the live database
    /// must be held identically by the stage (A, B, C), and every unsettled
    /// operation of the stage not held identically by the live database must
    /// be unknown to it (D) and keep its retained originals (J, K). With the
    /// reserved `workspace`, once relevant physical issue has stopped, every
    /// entry must be one the stage's unsettled records name (L). The first
    /// violation of the first of those three rules is reported, in
    /// identifier order then entry-name order.
    ///
    /// Both databases' records are compared by SQLite, in identifier order
    /// (the primary key's), each operation looked up in the other database
    /// by its identifier and its items by their ordinals: no record value is
    /// extracted into this process, and SQLite loads only values of records
    /// the native schema admits ([`COMPARED_BYTES`]); a database holding a
    /// longer record is refused (`SQLITE_TOOBIG`) before any is compared. The
    /// workspace is visited one entry at a time, each looked up in the stage:
    /// nothing proportional to the records or to the workspace is held but
    /// the first unknown entry's name.
    pub(crate) fn compare(conn: &Connection, workspace: Option<&dyn Entries>) -> rusqlite::Result<Result<(), Incompatible>> {
        let inaccessible = |e: std::io::Error| Incompatible::Inaccessible(e.to_string());
        let (live_native, staged_native) = (native(conn, "live")?, native(conn, "main")?);
        if (live_native && oversized(conn, "live")?) || (staged_native && oversized(conn, "main")?) {
            return Err(uncovered());
        }
        // C: the first unsettled operation of the live database the stage
        // does not hold identically.
        if live_native {
            let held = if staged_native {
                format!("EXISTS (SELECT 1 FROM main.native_operations AS s WHERE s.operation_id = l.operation_id AND {})", held_identically())
            } else {
                "0".to_owned()
            };
            let omitted = conn
                .query_row(
                    &format!(
                        "SELECT substr(CAST(l.operation_id AS BLOB), 1, {ID_BYTES}) FROM live.native_operations AS l
                         WHERE l.phase IS NOT 'settled' AND NOT {held} ORDER BY l.operation_id LIMIT 1"
                    ),
                    [],
                    |row| Ok(reported(row.get_ref(0)?)),
                )
                .optional()?;
            if let Some(id) = omitted {
                return Ok(Err(Incompatible::Omitted(id)));
            }
        }
        // D, J, K: each unsettled operation of the stage the live database
        // does not hold identically, in order, until one the live database
        // knows (D) or one whose retained original is gone (K).
        if staged_native {
            let (known, held) = if live_native {
                (
                    "EXISTS (SELECT 1 FROM live.native_operations AS l WHERE l.operation_id = s.operation_id)".to_owned(),
                    format!("EXISTS (SELECT 1 FROM live.native_operations AS l WHERE l.operation_id = s.operation_id AND {})", held_identically()),
                )
            } else {
                ("0".to_owned(), "0".to_owned())
            };
            let mut later = conn.prepare(&format!(
                "SELECT substr(CAST(s.operation_id AS BLOB), 1, {ID_BYTES}), {known}, s.rowid FROM main.native_operations AS s
                 WHERE s.phase IS NOT 'settled' AND NOT {held} ORDER BY s.operation_id"
            ))?;
            drop((known, held));
            let mut slots = workspace.is_some().then(|| conn.prepare(SLOTS)).transpose()?;
            let mut rows = later.query([])?;
            while let Some(row) = rows.next()? {
                if row.get::<_, bool>(1)? {
                    return Ok(Err(Incompatible::Historical(reported(row.get_ref(0)?))));
                }
                if let (Some(workspace), Some(slots)) = (workspace, slots.as_mut()) {
                    match retained_missing(slots, row.get(2)?, workspace)? {
                        Ok(false) => {}
                        Ok(true) => return Ok(Err(Incompatible::RetainedMissing(reported(row.get_ref(0)?)))),
                        Err(e) => return Ok(Err(inaccessible(e))),
                    }
                }
            }
        }
        let Some(workspace) = workspace else {
            return Ok(Ok(()));
        };
        let mut named = staged_native.then(|| conn.prepare(NAMED)).transpose()?;
        let mut first: Option<String> = None;
        let mut failure: Option<rusqlite::Error> = None;
        let visited = workspace.visit(&mut |name| {
            if first.as_deref().is_some_and(|first| first <= name) {
                return Ok(());
            }
            let known = match named.as_mut() {
                Some(statement) => match statement.query_row([name], |row| row.get::<_, bool>(0)) {
                    Ok(known) => known,
                    Err(e) => {
                        failure = Some(e);
                        return Err(std::io::Error::other("the stage's records cannot be read"));
                    }
                },
                None => false,
            };
            if !known {
                first = Some(name.to_owned());
            }
            Ok(())
        });
        if let Some(e) = failure {
            return Err(e);
        }
        if let Err(e) = visited {
            return Ok(Err(inaccessible(e)));
        }
        Ok(first.map_or(Ok(()), |name| Err(Incompatible::Unknown(name))))
    }
}
