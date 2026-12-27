//! Release notifications as the database keeps them: the settings, the
//! occurrences of releases' notices, their one delivery per channel, the
//! destination each channel had last and its latest result.
//!
//! What is decided here is everything but the sending: which notice of a
//! release is due ([`schedule`]), for which channels, who may send it now,
//! whether it still should be, and what becomes of it afterwards. The network
//! is the transports' alone, and nothing here waits for it: each function is
//! part of one short transaction, a claim lasts [`LEASE_MS`], and what a
//! crash leaves claimed is claimed again after that.
//!
//! **Destinations** are opaque: the digest a transport makes of where it sends
//! to. Neither an address, a token nor a provider's answer is ever stored.
//!
//! **Generations.** Whoever settles or relies on a claim names the database
//! generation it was made in. After a Restore that is another, so nothing
//! claimed before settles anything after, even where the restored database has
//! the very same delivery and claim.

pub(crate) mod schedule;
pub(crate) mod settings;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::Value;

use self::schedule::{Destinations, Due, Expiring, Looked, Queued, RELEASE, Rules, Schedule, Scope, UNSENT};
pub(crate) use self::schedule::Reason;
use self::settings::{CHANNELS, SETTINGS_KEY, Settings, Submitted};
use super::creation::{Decided, FieldMessage, Refusal};
use super::notes::undo::Attempt;
use super::records::Write;
use super::settings::random_id;
use super::{PersistenceError, Store};
use crate::authentication::service::iso_timestamp;
use crate::reads::snapshot::{CEILING_BYTES, Halt, Snapshot, text_bytes};
use crate::specification::json::{self as spec, Node};

/// The latest result of each channel, for the Settings page.
pub(crate) const RESULTS_KEY: &str = "release_notifications.recent_results";

/// Preferences that cannot be saved, by field.
pub const INVALID: &str = "RELEASE_NOTIFICATIONS_INVALID";
/// None of the channels chosen can send anything.
pub const NOT_READY: &str = "RELEASE_NOTIFICATIONS_NOT_READY";
/// The database is another than the one the request was about.
pub const STALE_GENERATION: &str = "stale_generation";

/// Attempts of one delivery.
const MAX_ATTEMPTS: i64 = 5;
/// The wait after the first, second, ... failed attempt, in minutes; the last
/// is also the longest a provider may ask for.
const RETRY_MINUTES: [i64; 4] = [1, 5, 15, 60];
pub(crate) const LEASE_MS: i64 = 5 * 60_000;
/// Deliveries claimed at once, for one channel: sent one after another, each
/// within its transport's timeout, all of them end well within the lease.
pub(crate) const CLAIMS: usize = 5;
/// Releases of one page of the sweep.
pub(crate) const PAGE: usize = 500;
/// Releases one pass takes of each expiring phase, and in all.
pub(crate) const URGENT: usize = 100;
/// The longest payload that is delivered with its claim's last check; a longer
/// one is read in pages before it.
pub(crate) const INLINE_BYTES: u64 = 16 * 1024;
/// A payload of at most this many bytes can always be read, however it is
/// escaped.
const PLAIN_BYTES: u64 = CEILING_BYTES as u64 / 7;
/// Payloads longer than that looked at for one page of claims.
const LONG_LOOKED_AT: usize = 64;

/// The records of the notification reads, after those of the releases.
pub mod tag {
    /// The settings, as their stored document, and the database generation.
    pub const SETTINGS: u8 = 170;
    /// A channel's latest result: channel, instant, kind, state, code, next
    /// attempt.
    pub const RESULT: u8 = 171;
    /// The schedule of a release planned for tomorrow without a time: date,
    /// instant in milliseconds.
    pub const EXAMPLE: u8 = 172;
    /// What a delivery cycle goes by: database generation, whether
    /// notifications are on, the email recipient, the zone name accepted.
    pub const CONFIGURATION: u8 = 173;
    /// The payload of a claimed delivery.
    pub const PAYLOAD: u8 = 174;
}

/// What a request's texts and stored values measure, before any is read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Measured {
    /// The settings document, or that of the latest results.
    pub(crate) document: u64,
    /// The titles of a release and its project together.
    pub(crate) titles: u64,
    /// A stored payload that has to be read to be judged.
    pub(crate) payload: u64,
}

impl Measured {
    /// What reading and writing all of it holds at most, `base` being the
    /// length of the base URL: for the document [`settings::demand`]; for a
    /// payload that is made, its texts escaped (six bytes for one), as text,
    /// bound and stored, each with what growing it takes, and SQLite's own of
    /// the titles; for one that is read SQLite's own.
    pub(crate) fn bytes(self, base: u64) -> u64 {
        let made = if self.titles == 0 { 0 } else { 6 * self.titles + base + PAYLOAD_FIXED_BYTES };
        settings::demand(self.document).saturating_add(5 * made).saturating_add(2 * self.titles).saturating_add(2 * self.payload)
    }
}

/// A payload's own names, instants, fingerprint-sized texts and zone.
const PAYLOAD_FIXED_BYTES: u64 = 2048;

/// A claimed delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Claim {
    pub(crate) delivery: String,
    pub(crate) token: String,
    pub(crate) attempt: i64,
    /// Whether the payload comes with the claim's last check.
    pub(crate) inline: bool,
}

/// One page of claims.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Claims {
    pub(crate) claims: Vec<Claim>,
    /// Due deliveries that needed no claim any more.
    pub(crate) cleared: i64,
    /// Whether more may be due behind this page.
    pub(crate) more: bool,
    /// Due deliveries left as they are because no reply could ever carry their
    /// payload.
    pub(crate) undeliverable: i64,
}

/// What a pass over releases made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Materialized {
    pub(crate) created: i64,
    pub(crate) scanned: i64,
    /// Whether notices that will not wait may remain.
    pub(crate) more: bool,
    /// The release the next page starts after; 0 from the first again.
    pub(crate) next: i64,
    /// Releases without a notice because no reply could ever carry it.
    pub(crate) undeliverable: i64,
}

/// What settling the destinations did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reconciled {
    /// Deliveries cancelled for each channel, whose destination is another.
    pub(crate) cancelled: [usize; CHANNELS.len()],
    /// Claims given back that nothing was sent for.
    pub(crate) returned: usize,
}

/// The last check of a claim before it is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Checked {
    /// To be sent now; with the payload, if it comes with this.
    Valid(Option<String>),
    /// Not to be sent, and whether that cancelled it.
    Refused(&'static str, bool),
}

/// How sending ended, as a transport reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    Accepted,
    /// It may be tried again, no sooner than the provider asked.
    Transient { retry_after_ms: Option<i64> },
    Permanent,
}

impl Sent {
    pub(crate) fn parse(outcome: &str, retry_after_ms: Option<i64>) -> Option<Sent> {
        match outcome {
            "accepted" => Some(Sent::Accepted),
            "transient_failure" => Some(Sent::Transient { retry_after_ms: retry_after_ms.filter(|ms| *ms > 0) }),
            "permanent_failure" => Some(Sent::Permanent),
            _ => None,
        }
    }
}

/// What a finished attempt left the delivery as, or that the claim was no
/// longer the one that decides it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Completed {
    pub(crate) applied: bool,
    pub(crate) state: Option<&'static str>,
    pub(crate) next_attempt_at: Option<String>,
}

/// Where a request for work of its own is about: the zone its releases'
/// schedules are named under, the ready destinations and the base of its
/// links.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Runtime<'a> {
    pub(crate) zone: &'a str,
    pub(crate) destinations: &'a Destinations,
    pub(crate) base: Option<&'a str>,
}

/// The delay after `attempts` failed ones, or `None` after the last.
fn retry_ms(attempts: i64, retry_after_ms: Option<i64>) -> Option<i64> {
    if attempts >= MAX_ATTEMPTS {
        return None;
    }
    let policy = RETRY_MINUTES[usize::try_from(attempts.max(1) - 1).unwrap_or(0).min(RETRY_MINUTES.len() - 1)] * 60_000;
    let longest = RETRY_MINUTES[RETRY_MINUTES.len() - 1] * 60_000;
    Some(policy.max(retry_after_ms.unwrap_or(0).min(longest)))
}

/// `code` if it has the form of a failure code, which no provider's text has.
fn failure_code(code: Option<&str>) -> &str {
    let sound = |code: &&str| {
        let bytes = code.as_bytes();
        (1..=64).contains(&bytes.len())
            && bytes[0].is_ascii_lowercase()
            && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.'))
    };
    code.filter(sound).unwrap_or(UNSPECIFIED)
}

const UNSPECIFIED: &str = "unspecified";
/// The codes a latest result tells; any other is [`UNSPECIFIED`] there.
const RESULT_CODES: [&str; 18] = [
    "authentication_failed",
    "rejected",
    "tls_failed",
    "provider_unavailable",
    "smtp_temporary_failure",
    "rate_limited",
    "timeout",
    "dns_error",
    "network_error",
    "protocol_error",
    "redirect_refused",
    "invalid_configuration",
    "invalid_payload",
    "notifications_disabled",
    "channel_disabled",
    "notification_type_disabled",
    "lease_expired",
    "unexpected_error",
];
const RESULT_KINDS: [&str; 2] = ["test", "release"];
const RESULT_STATES: [&str; 4] = ["accepted", "retry_scheduled", "failed", "cancelled"];

/// A channel's latest result: of the known forms alone, so that nothing else
/// that was handed over or stored is ever kept or shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Latest {
    at: String,
    kind: &'static str,
    state: &'static str,
    code: Option<&'static str>,
    next_attempt_at: Option<String>,
}

fn known(names: &[&'static str], name: Option<&str>) -> Option<&'static str> {
    names.iter().copied().find(|known| Some(*known) == name)
}

impl Latest {
    /// Of an attempt that ended at `at`; `next_attempt_at` only where another
    /// one follows.
    pub(crate) fn of(kind: &'static str, sent: Sent, code: Option<&str>, at: String, next_attempt_at: Option<&str>) -> Latest {
        let next = next_attempt_at.filter(|next| settings::iso(next) && matches!(sent, Sent::Transient { .. }));
        let state = match sent {
            Sent::Accepted => "accepted",
            _ if next.is_some() => "retry_scheduled",
            _ => "failed",
        };
        let code = (sent != Sent::Accepted).then(|| known(&RESULT_CODES, code).unwrap_or(UNSPECIFIED));
        Latest { at, kind, state, code, next_attempt_at: next.map(str::to_owned) }
    }

    fn read(entry: Node<'_>) -> Option<Latest> {
        let [at, kind, state, code, next] = entry.fields(["at", "kind", "state", "code", "nextRetryAt"]);
        let instant = |node: Option<Node<'_>>| node.and_then(|node| node.text()).filter(|text| settings::iso(text)).map(|text| text.into_owned());
        let named = |names: &[&'static str], node: Option<Node<'_>>| known(names, node.and_then(|node| node.text()).as_deref());
        let state = named(&RESULT_STATES, state)?;
        Some(Latest {
            at: instant(at)?,
            kind: named(&RESULT_KINDS, kind)?,
            state,
            code: (state != "accepted").then(|| named(&RESULT_CODES, code).unwrap_or(UNSPECIFIED)),
            next_attempt_at: instant(next).filter(|_| state == "retry_scheduled"),
        })
    }

    fn json(&self) -> String {
        let text = |text: Option<&str>| text.map_or_else(|| "null".to_owned(), |text| format!("\"{text}\""));
        format!(
            r#"{{"at":"{}","kind":"{}","state":"{}","code":{},"nextRetryAt":{}}}"#,
            self.at,
            self.kind,
            self.state,
            text(self.code),
            text(self.next_attempt_at.as_deref())
        )
    }
}

type Results = [Option<Latest>; CHANNELS.len()];

/// The stored latest results; a document of another form has none.
fn results(stored: Option<&str>) -> Results {
    let mut results = Results::default();
    let Some(text) = stored.filter(|text| spec::validate(text.as_bytes(), &|| false).is_ok()) else { return results };
    let [version, channels] = Node::root(text.as_bytes()).fields(["version", "channels"]);
    if version.and_then(|node| node.value().as_f64()) != Some(1.0) {
        return results;
    }
    let Some(channels) = channels.filter(Node::is_object) else { return results };
    for (result, entry) in results.iter_mut().zip(channels.fields(CHANNELS)) {
        *result = entry.filter(Node::is_object).and_then(Latest::read);
    }
    results
}

fn instant(ms: i64) -> Result<String, PersistenceError> {
    iso_timestamp(ms).ok_or_else(|| PersistenceError::Conflict("the clock is outside the range of a date".to_owned()))
}

fn quoted(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

/// The length of the text stored under `key`, known without reading it.
fn length(conn: &Connection, key: &str) -> rusqlite::Result<u64> {
    conn.query_row("SELECT CASE WHEN typeof(value) = 'text' THEN octet_length(value) ELSE 0 END FROM main.app_meta WHERE key = ?1", [key], |row| {
        row.get::<_, i64>(0)
    })
    .optional()
    .map(|bytes| bytes.map_or(0, |bytes| u64::try_from(bytes).unwrap_or(0)))
}

/// A release that may have a notice: neither published nor archived, of a
/// project that is not, with a planned date.
const ELIGIBLE: &str = "r.archived_at IS NULL AND r.published_date IS NULL AND p.archived_at IS NULL AND p.status <> 'archived'
     AND r.planned_date IS NOT NULL";

/// Of releases `r` of projects `p`: the wall-clock minutes of `ranges` their
/// effective schedule is in, with the instant that is.
const URGENT_RELEASES: &str = "WITH ranges AS (
         SELECT json_extract(value, '$[0]') AS first, json_extract(value, '$[1]') AS last, json_extract(value, '$[2]') AS shift
         FROM json_each(?1)
     )
     SELECT r.id, r.planned_date, NULLIF(r.planned_time, ''),
            CAST(strftime('%s', r.planned_date || ' ' || COALESCE(NULLIF(r.planned_time, ''), ?2)) AS INTEGER) - ranges.shift AS scheduled
     FROM releases r JOIN projects p ON p.id = r.project_id
     JOIN ranges ON r.planned_date || ' ' || COALESCE(NULLIF(r.planned_time, ''), ?2) BETWEEN ranges.first AND ranges.last
     WHERE r.archived_at IS NULL AND r.published_date IS NULL AND p.archived_at IS NULL AND p.status <> 'archived'
       AND r.planned_date BETWEEN ?3 AND ?4
       AND octet_length(r.planned_date) = 10 AND r.planned_date GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'
       AND date(r.planned_date) = r.planned_date
       AND (NULLIF(r.planned_time, '') IS NULL OR octet_length(r.planned_time) = 5
            AND (r.planned_time GLOB '[01][0-9]:[0-5][0-9]' OR r.planned_time GLOB '2[0-3]:[0-5][0-9]'))
     ORDER BY scheduled ASC, r.id ASC";

/// A release with a notice due, and whether that exists already.
#[derive(Clone, Copy, Debug)]
struct Candidate {
    release: i64,
    handled: bool,
    expires_ms: i64,
    schedule: Schedule,
    due: Due,
}

/// The statements that make notices, prepared once for a page of them.
struct Making<'c> {
    exists: rusqlite::Statement<'c>,
    texts: rusqlite::Statement<'c>,
    occurrence: rusqlite::Statement<'c>,
    accepted: rusqlite::Statement<'c>,
    established: rusqlite::Statement<'c>,
    delivery: rusqlite::Statement<'c>,
}

impl<'c> Making<'c> {
    fn prepare(conn: &'c Connection) -> rusqlite::Result<Making<'c>> {
        Ok(Making {
            exists: conn.prepare(NOTICE_EXISTS)?,
            texts: conn.prepare(
                "SELECT octet_length(r.title) + octet_length(p.title), r.planned_date, NULLIF(r.planned_time, ''), r.project_id,
                        CASE WHEN octet_length(r.title) + octet_length(p.title) <= ?2 THEN r.title END,
                        CASE WHEN octet_length(r.title) + octet_length(p.title) <= ?2 THEN p.title END
                 FROM releases r JOIN projects p ON p.id = r.project_id WHERE r.id = ?1",
            )?,
            occurrence: conn.prepare(
                "INSERT INTO release_notification_occurrences
                     (event_id, release_id, occurrence_key, reason, schedule_fingerprint, repeat_due_at, due_at, payload_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?,
            accepted: conn.prepare(
                "SELECT 1 FROM release_notification_occurrences o JOIN release_notification_deliveries d ON d.event_id = o.event_id
                 WHERE o.release_id = ?1 AND o.reason = ?2 AND o.schedule_fingerprint = ?3 AND d.channel = ?4 AND d.state = 'accepted'",
            )?,
            established: conn.prepare(
                "SELECT destination_identity FROM release_notification_channel_destinations
                 WHERE channel = ?1 AND activation_generation = ?2 AND octet_length(destination_identity) = 64",
            )?,
            delivery: conn.prepare(
                "INSERT INTO release_notification_deliveries (delivery_id, event_id, channel, destination_identity, activation_generation,
                     state, attempt_count, next_attempt_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'pending', 0, ?6, ?6, ?6)",
            )?,
        })
    }
}

/// What making a release's notice came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Made {
    Created,
    Existed,
    Undeliverable,
}

const NOTICE_EXISTS: &str = "SELECT 1 FROM release_notification_occurrences WHERE occurrence_key = ?1";

/// The logical identity of a notice. The nominal instant is part of it: another
/// lead or grace makes another notice, and going back to an earlier one finds
/// that again instead of repeating it.
fn occurrence_key(release: i64, schedule: &Schedule, due: Due, due_at: &str) -> String {
    let fingerprint = String::from_utf8_lossy(&schedule.fingerprint);
    format!("release:{release}|{}|{fingerprint}|{due_at}", due.reason.name())
}

impl Write<'_> {
    /// Refuses a request about another database than this one.
    pub(crate) fn of_generation(&self, generation: &str) -> Option<Refusal> {
        (generation != self.generation()).then(|| Refusal::code(STALE_GENERATION))
    }

    /// How long the settings document is.
    pub(crate) fn notification_settings_bytes(&self) -> Result<Measured, PersistenceError> {
        Ok(Measured { document: length(self.conn, SETTINGS_KEY)?, ..Measured::default() })
    }

    /// How long the document of the latest results is.
    pub(crate) fn notification_results_bytes(&self) -> Result<Measured, PersistenceError> {
        Ok(Measured { document: length(self.conn, RESULTS_KEY)?, ..Measured::default() })
    }

    /// How long that and the longest titles a notice would keep are; titles no
    /// reply could ever carry count for nothing, as no notice is made of them.
    pub(crate) fn notification_titles_bytes(&self) -> Result<Measured, PersistenceError> {
        let titles: i64 = self.conn.query_row(
            &format!(
                "SELECT COALESCE(MAX(length), 0) FROM (
                     SELECT octet_length(r.title) + octet_length(p.title) AS length
                     FROM releases r JOIN projects p ON p.id = r.project_id WHERE {ELIGIBLE}) WHERE length <= ?1"
            ),
            [PLAIN_BYTES as i64],
            |row| row.get(0),
        )?;
        Ok(Measured { titles: u64::try_from(titles).unwrap_or(0).max(1), ..self.notification_settings_bytes()? })
    }

    /// How long that and the longest payload that has to be read for a claim
    /// of `channel` are.
    pub(crate) fn notification_claims_bytes(&self, channel: usize, now_ms: i64) -> Result<Measured, PersistenceError> {
        let payload: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(length), 0) FROM (
                 SELECT octet_length(o.payload_json) AS length
                 FROM release_notification_deliveries d JOIN release_notification_occurrences o ON o.event_id = d.event_id
                 WHERE d.channel = ?1 AND (d.state = 'pending' AND d.next_attempt_at <= ?2 OR d.state = 'sending' AND d.claim_expires_at <= ?2))
             WHERE length > ?3 AND length <= ?4",
            params![CHANNELS[channel], instant(now_ms)?, PLAIN_BYTES as i64, CEILING_BYTES as i64],
            |row| row.get(0),
        )?;
        Ok(Measured { payload: u64::try_from(payload).unwrap_or(0), ..self.notification_settings_bytes()? })
    }

    /// The settings, unless they are longer than `measured`.
    fn notification_settings(&self, measured: Measured) -> Result<Option<Settings>, PersistenceError> {
        Ok(settings::stored(self.conn, measured.document)?)
    }

    /// The settings notices are made by, unless they or a title are longer than
    /// `measured`: known before the first notice is written, so that a page is
    /// never made in part.
    fn notice_settings(&self, measured: Measured) -> Result<Option<Settings>, PersistenceError> {
        if self.notification_titles_bytes()?.titles > measured.titles {
            return Ok(None);
        }
        self.notification_settings(measured)
    }

    /// Saves `submitted` and, with it, cancels what it stops: the unsent
    /// deliveries of the channels and the reasons no longer used. What was
    /// sent, or has ended otherwise, stays. `ready` tells which channels can
    /// send with these preferences.
    pub(crate) fn save_notifications(
        &self,
        submitted: &Submitted,
        ready: [bool; CHANNELS.len()],
        measured: Measured,
        now_ms: i64,
    ) -> Result<Attempt<Decided<Settings>>, PersistenceError> {
        let Some(previous) = self.notification_settings(measured)? else { return Ok(Attempt::Outgrown) };
        let fields = || submitted.problems.iter().map(|(field, message)| FieldMessage { field, message: message.clone() }).collect();
        // Turning notifications on for channels none of which can send would
        // only look like it worked. An edit of anything else stays possible
        // while a deployment has made them unavailable.
        if submitted.needs_ready_channel(&previous) && !submitted.named.iter().zip(ready).any(|(named, ready)| *named && ready) {
            return Ok(Attempt::Decided(Err(Refusal { code: NOT_READY, fields: fields() })));
        }
        if !submitted.problems.is_empty() {
            return Ok(Attempt::Decided(Err(Refusal { code: INVALID, fields: fields() })));
        }
        let now = instant(now_ms)?;
        let (saved, stopped) = submitted.settings.clone().saved_over(&previous, &now);
        self.set_meta(SETTINGS_KEY, &saved.document().to_string())?;
        let code = if stopped.globally { "notifications_disabled" } else { "channel_disabled" };
        for channel in stopped.channels {
            schedule::cancel(self.conn, "channel = ?3", &[&code, &now, &channel])?;
        }
        for reason in stopped.reasons {
            schedule::cancel(
                self.conn,
                "event_id IN (SELECT event_id FROM release_notification_occurrences WHERE reason = ?3)",
                &[&"notification_type_disabled", &now, &reason.name()],
            )?;
        }
        Ok(Attempt::Decided(Ok(saved)))
    }

    /// Makes `result` the latest one of `channel`; no other channel's changes.
    pub(crate) fn record_notification_result(&self, channel: usize, result: &Latest, measured: Measured) -> Result<Attempt<()>, PersistenceError> {
        let Some(mut held) = settings::document(self.conn, RESULTS_KEY, measured.document, results)? else { return Ok(Attempt::Outgrown) };
        held[channel] = Some(result.clone());
        let entry = |(name, result): (&str, &Option<Latest>)| format!("\"{name}\":{}", result.as_ref().map_or_else(|| "null".to_owned(), Latest::json));
        let entries: Vec<String> = CHANNELS.into_iter().zip(&held).map(entry).collect();
        self.set_meta(RESULTS_KEY, &format!(r#"{{"version":1,"channels":{{{}}}}}"#, entries.join(",")))?;
        Ok(Attempt::Decided(()))
    }

    /// Cancels what a change of a release, or the archiving of a project, has
    /// made stale. Its failure undoes only itself, and whatever it leaves is
    /// found by the check before each sending: it never keeps the change from
    /// being made. Settings longer than `covered` leave it at that.
    pub(crate) fn outdate_notifications(&self, scope: Scope, zone: Option<&str>, covered: u64, now_ms: i64) {
        if self.conn.execute_batch("SAVEPOINT outdated_notifications").is_err() {
            return;
        }
        let outdated = (|| -> Result<Looked, PersistenceError> {
            let Some(settings) = settings::stored(self.conn, covered)? else { return Ok(Looked::default()) };
            let named = zone.map_or_else(schedule::zone_name, str::to_owned);
            let now = instant(now_ms)?;
            let rules = Rules { settings: &settings, zone: &named, destinations: &Destinations::default(), now_ms, now: &now };
            schedule::cancel_stale(self.conn, scope, &rules, || self.check_interrupted())
        })();
        let end = if outdated.is_ok() {
            "RELEASE outdated_notifications"
        } else {
            "ROLLBACK TO outdated_notifications; RELEASE outdated_notifications"
        };
        let _ = self.conn.execute_batch(end);
    }

    /// Records the ready destination of each active channel as its
    /// established one. Where that was another, what is unsent for it is
    /// cancelled: the new one gets only what comes later.
    fn observe_destinations(&self, settings: &Settings, destinations: &Destinations, now: &str) -> Result<(), PersistenceError> {
        for (index, channel) in CHANNELS.into_iter().enumerate() {
            let Some(ready) = destinations[index].as_ref().filter(|_| settings.active(channel)) else { continue };
            let ready = std::str::from_utf8(ready).unwrap_or_default();
            let established: Option<bool> = self
                .conn
                .prepare("SELECT destination_identity = ?2 FROM release_notification_channel_destinations WHERE channel = ?1")?
                .query_row([channel, ready], |row| row.get(0))
                .optional()?;
            if established == Some(false) {
                self.cancel_other_destinations(channel, ready, now)?;
            }
            self.conn
                .prepare(
                    "INSERT INTO release_notification_channel_destinations (channel, destination_identity, activation_generation, established_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(channel) DO UPDATE SET destination_identity = excluded.destination_identity,
                         activation_generation = excluded.activation_generation, established_at = excluded.established_at
                     WHERE destination_identity <> excluded.destination_identity OR activation_generation <> excluded.activation_generation",
                )?
                .execute(params![channel, ready, settings.activation[index].0, now])?;
        }
        Ok(())
    }

    fn cancel_other_destinations(&self, channel: &str, ready: &str, now: &str) -> Result<usize, PersistenceError> {
        Ok(schedule::cancel(self.conn, "channel = ?3 AND destination_identity <> ?4", &[&"destination_changed", &now, &channel, &ready])?)
    }

    /// Cancels, for every channel with a ready destination, what is unsent for
    /// another, and establishes it. A channel without one is left alone: it may
    /// be unavailable only for a while.
    ///
    /// Asked for before anything else once the application starts, so it also
    /// gives back the claims an earlier one left that nothing was sent for:
    /// what is about to be sent is recorded as an attempt at that very instant,
    /// so a claim without one never was. One that may have been sent stays
    /// claimed until its lease ends, as nobody can tell.
    pub(crate) fn reconcile_destinations(
        &self,
        destinations: &Destinations,
        measured: Measured,
        now_ms: i64,
    ) -> Result<Attempt<Reconciled>, PersistenceError> {
        let Some(settings) = self.notification_settings(measured)? else { return Ok(Attempt::Outgrown) };
        let now = instant(now_ms)?;
        let mut done = Reconciled {
            returned: self.conn.execute(
                "UPDATE release_notification_deliveries SET state = 'pending', attempt_count = MAX(attempt_count - 1, 0), next_attempt_at = ?1,
                     claim_token = NULL, claim_expires_at = NULL, updated_at = ?1
                 WHERE state = 'sending' AND last_attempt_at IS NOT updated_at",
                [&now],
            )?,
            ..Reconciled::default()
        };
        for (index, channel) in CHANNELS.into_iter().enumerate() {
            if let Some(ready) = &destinations[index] {
                done.cancelled[index] = self.cancel_other_destinations(channel, std::str::from_utf8(ready).unwrap_or_default(), &now)?;
            }
        }
        self.observe_destinations(&settings, destinations, &now)?;
        Ok(Attempt::Decided(done))
    }

    /// Makes the notice of a release that is due, with a delivery for each
    /// channel that is on and was when it became due; or finds that it exists.
    /// Deliveries are made only with their notice, so a channel turned on later
    /// never gets an earlier one; and a channel that accepted this notice when
    /// it was timed otherwise does not get it again.
    fn make_notice(
        making: &mut Making<'_>,
        candidate: &Candidate,
        settings: &Settings,
        runtime: &Runtime<'_>,
        titles: u64,
        now: &str,
    ) -> Result<Made, PersistenceError> {
        let Candidate { release, schedule, due, .. } = *candidate;
        let due_at = instant(due.due_ms)?;
        let key = occurrence_key(release, &schedule, due, &due_at);
        if making.exists.exists([&key])? {
            return Ok(Made::Existed);
        }
        let event = random_id()?;
        let base = runtime.base.map_or(0, |base| base.len() as u64);
        let payload = making.texts.query_row(params![release, titles as i64], |row| {
                let length = row.get::<_, i64>(0)?;
                // Every other one was measured, in this transaction.
                if length > titles as i64 {
                    return Ok(None);
                }
                let text = |at: usize| Ok::<_, rusqlite::Error>(row.get_ref(at)?.as_str()?);
                let time = row.get_ref(2)?.as_str_or_null()?;
                let url = runtime.base.map_or_else(|| "null".to_owned(), |base| quoted(&format!("{}/releases/{release}", base.trim_end_matches('/'))));
                // In the application's own order: a webhook's receiver gets it
                // as it is.
                let payload = format!(
                    concat!(
                        r#"{{"schemaVersion":1,"eventId":"{}","type":"{}","createdAt":"{}","dueAt":"{}","release":{{"id":{},"title":{},"url":{}}},"#,
                        r#""project":{{"id":{},"title":{}}},"schedule":{{"plannedDate":"{}","plannedTime":{},"effectiveTime":"{}","#,
                        r#""usedDefaultTime":{},"timeZone":{},"scheduledAt":"{}"}}}}"#
                    ),
                    event,
                    due.reason.name(),
                    now,
                    due_at,
                    release,
                    quoted(text(4)?),
                    url,
                    row.get::<_, i64>(3)?,
                    quoted(text(5)?),
                    text(1)?,
                    time.map_or_else(|| "null".to_owned(), quoted),
                    time.unwrap_or(&settings.date_only_time),
                    time.is_none(),
                    quoted(runtime.zone),
                    iso_timestamp(schedule.scheduled_ms).unwrap_or_default(),
                );
                Ok(Some(payload))
            })?;
        let Some(payload) = payload.filter(|payload| text_bytes(payload.as_bytes()) <= CEILING_BYTES) else { return Ok(Made::Undeliverable) };
        debug_assert!(payload.len() as u64 <= 6 * titles + base + PAYLOAD_FIXED_BYTES);
        let fingerprint = std::str::from_utf8(&schedule.fingerprint).unwrap_or_default();
        let repeat = (due.reason == Reason::Repeat).then_some(&due_at);
        making.occurrence.execute(params![event, release, key, due.reason.name(), fingerprint, repeat, due_at, payload, now])?;
        let global = settings.activated_at.as_deref().and_then(schedule::instant_ms);
        for (index, channel) in CHANNELS.into_iter().enumerate() {
            let active = settings.activation[index].1.as_deref().filter(|_| settings.active(channel)).and_then(schedule::instant_ms);
            // When it was due counts, not when it is made: made late, it is
            // still nothing for a channel that was turned on in between.
            if !matches!((active, global), (Some(active), Some(global)) if due.due_ms >= active.max(global)) {
                continue;
            }
            // Each repeat is a notice of its own; the others are one for each
            // schedule, whatever the lead or grace.
            if due.reason != Reason::Repeat && making.accepted.exists(params![release, due.reason.name(), fingerprint, channel])? {
                continue;
            }
            // The ready destination or, while there is none, the one
            // established since the channel was last turned on. A channel that
            // had none since then gets no delivery, now or later.
            let generation = settings.activation[index].0;
            let destination: Option<String> = match &runtime.destinations[index] {
                Some(ready) => Some(String::from_utf8_lossy(ready).into_owned()),
                None => making.established.query_row(params![channel, generation], |row| row.get(0)).optional()?,
            };
            let Some(destination) = destination else { continue };
            making.delivery.execute(params![random_id()?, event, channel, destination, generation, now])?;
        }
        Ok(Made::Created)
    }

    /// The releases whose current notice of `phase` a later one supersedes,
    /// at most [`URGENT`], those without it first and then the first to be
    /// scheduled; and whether more without it may remain.
    fn urgent(&self, phase: Expiring, settings: &Settings, zone: &str, now_ms: i64) -> Result<(Vec<Candidate>, bool), PersistenceError> {
        let activated = settings.activated_at.as_deref().and_then(schedule::instant_ms).unwrap_or(i64::MAX);
        // Current for schedules in (now - expires, now - due], and none due
        // before notifications were turned on.
        let after = (now_ms - phase.expires).max(activated.saturating_sub(phase.due).saturating_sub(1));
        let through = now_ms - phase.due;
        if after >= through {
            return Ok((Vec::new(), false));
        }
        let ranges = schedule::walls(after, through);
        let (Some(first), Some(last)) = (ranges.first(), ranges.last()) else { return Ok((Vec::new(), false)) };
        let listed: Vec<Value> =
            ranges.iter().map(|walls| serde_json::json!([schedule::wall_text(walls.from), schedule::wall_text(walls.through), walls.offset])).collect();
        let (from, until) = (schedule::wall_text(first.from), schedule::wall_text(last.through));
        let mut statement = self.conn.prepare(URGENT_RELEASES)?;
        let mut rows = statement.query(params![Value::Array(listed).to_string(), settings.date_only_time, &from[..10], &until[..10]])?;
        let mut exists = self.conn.prepare(NOTICE_EXISTS)?;
        let (mut unhandled, mut handled) = (Vec::new(), Vec::new());
        while let Some(row) = rows.next()? {
            self.check_interrupted()?;
            let release = row.get(0)?;
            let date = row.get_ref(1)?.as_str().ok();
            let time = row.get_ref(2)?.as_str_or_null().ok().flatten();
            let Some(schedule) = schedule::resolve(date, time, &settings.date_only_time, zone) else { continue };
            let Some(due) = schedule::due(&schedule, settings, now_ms).filter(|due| due.reason == phase.reason) else { continue };
            let exists = exists.exists([occurrence_key(release, &schedule, due, &instant(due.due_ms)?)])?;
            let candidate = Candidate { release, handled: exists, expires_ms: schedule.scheduled_ms + phase.expires, schedule, due };
            let kept = if exists { &mut handled } else { &mut unhandled };
            if kept.len() < URGENT {
                kept.push(candidate);
            }
            if unhandled.len() == URGENT {
                break;
            }
        }
        let more = unhandled.len() == URGENT;
        handled.truncate(URGENT - unhandled.len());
        unhandled.append(&mut handled);
        Ok((unhandled, more))
    }

    /// Makes the notices that a later phase would supersede before a sweep of
    /// every release is sure to reach them: at most [`URGENT`], those that do
    /// not exist first, then the first to end, then by release.
    ///
    /// `more` asks for another pass at once. It is only told by one that made
    /// something, so that a release no notice can be made of never keeps
    /// asking.
    pub(crate) fn make_urgent_notices(&self, runtime: &Runtime<'_>, measured: Measured, now_ms: i64) -> Result<Attempt<Materialized>, PersistenceError> {
        let Some(settings) = self.notice_settings(measured)? else { return Ok(Attempt::Outgrown) };
        let mut done = Materialized::default();
        if !settings.enabled || settings.activated_at.is_none() {
            return Ok(Attempt::Decided(done));
        }
        let (mut ranked, mut page_full): (Vec<Candidate>, bool) = (Vec::new(), false);
        for phase in schedule::expiring(&settings) {
            let (found, more) = self.urgent(phase, &settings, runtime.zone, now_ms)?;
            page_full |= more;
            for candidate in found {
                if !ranked.iter().any(|known| known.release == candidate.release) {
                    ranked.push(candidate);
                }
            }
        }
        ranked.sort_by_key(|candidate| (candidate.handled, candidate.expires_ms, candidate.release));
        let cut = ranked.get(URGENT).is_some_and(|next| !next.handled);
        ranked.truncate(URGENT);
        if ranked.is_empty() {
            return Ok(Attempt::Decided(done));
        }
        let now = instant(now_ms)?;
        self.observe_destinations(&settings, runtime.destinations, &now)?;
        let mut making = Making::prepare(self.conn)?;
        for candidate in &ranked {
            self.check_interrupted()?;
            match Write::make_notice(&mut making, candidate, &settings, runtime, measured.titles, &now)? {
                Made::Created => done.created += 1,
                Made::Existed => {}
                Made::Undeliverable => done.undeliverable += 1,
            }
        }
        done.scanned = ranked.len() as i64;
        done.more = done.created > 0 && (page_full || cut);
        Ok(Attempt::Decided(done))
    }

    /// Makes the notices due among the next [`PAGE`] releases after `after`,
    /// by their ids. One more is looked at, so that a last page that is exactly
    /// full is known to be the last.
    pub(crate) fn make_notices(&self, after: i64, runtime: &Runtime<'_>, measured: Measured, now_ms: i64) -> Result<Attempt<Materialized>, PersistenceError> {
        let Some(settings) = self.notice_settings(measured)? else { return Ok(Attempt::Outgrown) };
        let mut done = Materialized::default();
        if !settings.enabled {
            return Ok(Attempt::Decided(done));
        }
        let now = instant(now_ms)?;
        self.observe_destinations(&settings, runtime.destinations, &now)?;
        let mut statement = self.conn.prepare(&format!(
            "SELECT r.id, CASE WHEN octet_length(r.planned_date) = 10 THEN r.planned_date END, octet_length(r.planned_time) > 5,
                    CASE WHEN octet_length(r.planned_time) <= 5 THEN r.planned_time END
             FROM releases r JOIN projects p ON p.id = r.project_id WHERE {ELIGIBLE} AND r.id > ?1 ORDER BY r.id ASC LIMIT {}",
            PAGE + 1
        ))?;
        let mut making = Making::prepare(self.conn)?;
        let mut rows = statement.query([after])?;
        let mut last = 0;
        while let Some(row) = rows.next()? {
            self.check_interrupted()?;
            if done.scanned == PAGE as i64 {
                done.next = last;
                break;
            }
            done.scanned += 1;
            last = row.get(0)?;
            let date = row.get_ref(1)?.as_str_or_null().ok().flatten();
            let time = row.get_ref(3)?.as_str_or_null().ok().flatten();
            if row.get::<_, Option<bool>>(2)? == Some(true) {
                continue;
            }
            let Some(schedule) = schedule::resolve(date, time, &settings.date_only_time, runtime.zone) else { continue };
            let Some(due) = schedule::due(&schedule, &settings, now_ms) else { continue };
            let candidate = Candidate { release: last, handled: false, expires_ms: 0, schedule, due };
            match Write::make_notice(&mut making, &candidate, &settings, runtime, measured.titles, &now)? {
                Made::Created => done.created += 1,
                Made::Existed => {}
                Made::Undeliverable => done.undeliverable += 1,
            }
        }
        Ok(Attempt::Decided(done))
    }

    /// Claims what is due for `channel`, whose destination is `runtime`'s,
    /// from one page of at most [`CLAIMS`], the first due first: also what an
    /// expired lease left. What is stale is cancelled instead, and a lease that
    /// expired on the last attempt ends its delivery.
    pub(crate) fn claim_notices(
        &self,
        channel: usize,
        runtime: &Runtime<'_>,
        measured: Measured,
        now_ms: i64,
    ) -> Result<Attempt<Claims>, PersistenceError> {
        let Some(settings) = self.notification_settings(measured)? else { return Ok(Attempt::Outgrown) };
        let (now, expires) = (instant(now_ms)?, instant(now_ms + LEASE_MS)?);
        self.observe_destinations(&settings, runtime.destinations, &now)?;
        let mut done = Claims::default();
        let mut page = Vec::with_capacity(CLAIMS);
        let mut looked_at = 0;
        // Payloads that may be too long to be delivered come last, so that one
        // that is never keeps the others waiting.
        'pages: for (long, limit) in [(false, CLAIMS), (true, LONG_LOOKED_AT)] {
            let columns = Queued::COLUMNS;
            let mut statement = self.conn.prepare(&format!(
                "SELECT {columns}, d.state = 'sending' AND d.attempt_count >= {MAX_ATTEMPTS}, octet_length(o.payload_json)
                 FROM release_notification_deliveries d JOIN release_notification_occurrences o ON o.event_id = d.event_id
                 WHERE d.channel = ?1 AND (d.state = 'pending' AND d.next_attempt_at <= ?2 OR d.state = 'sending' AND d.claim_expires_at <= ?2)
                   AND (octet_length(o.payload_json) > {PLAIN_BYTES}) = ?3
                 ORDER BY COALESCE(d.next_attempt_at, d.claim_expires_at) ASC, d.created_at ASC, d.delivery_id ASC LIMIT {limit}"
            ))?;
            let mut rows = statement.query(params![CHANNELS[channel], now, long])?;
            while let Some(row) = rows.next()? {
                if looked_at == CLAIMS {
                    break 'pages;
                }
                let (queued, spent) = (Queued::read(row)?, row.get::<_, bool>(Queued::COUNT)?);
                let bytes = u64::try_from(row.get::<_, i64>(Queued::COUNT + 1)?).unwrap_or(u64::MAX);
                if long && !spent {
                    match self.deliverable(queued.row, bytes, measured)? {
                        Some(true) => {}
                        Some(false) => {
                            done.undeliverable += 1;
                            continue;
                        }
                        None => return Ok(Attempt::Outgrown),
                    }
                }
                looked_at += 1;
                page.push((queued, spent, bytes));
            }
        }
        let mut release_statement = self.conn.prepare(RELEASE)?;
        for (queued, spent, bytes) in &page {
            if *spent {
                let failed = self.conn.execute(
                    "UPDATE release_notification_deliveries SET state = 'failed', next_attempt_at = NULL, failure_code = 'lease_expired',
                         claim_token = NULL, claim_expires_at = NULL, updated_at = ?2
                     WHERE rowid = ?1 AND state = 'sending'",
                    params![queued.row, now],
                )?;
                done.cleared += failed as i64;
                continue;
            }
            let standing = schedule::standing(&mut release_statement, queued.release, &settings, runtime.zone)?;
            if let Some(reason) = queued.stale(&standing, &settings, runtime.destinations, now_ms) {
                done.cleared += schedule::cancel(self.conn, "rowid = ?3", &[&reason, &now, &queued.row])? as i64;
                continue;
            }
            let token = random_id()?;
            let claimed = self
                .conn
                .prepare(&format!(
                    "UPDATE release_notification_deliveries SET state = 'sending', claim_token = ?2, claim_expires_at = ?3,
                         attempt_count = attempt_count + 1, next_attempt_at = NULL, updated_at = ?4
                     WHERE rowid = ?1 AND {UNSENT} RETURNING delivery_id, attempt_count"
                ))?
                .query_row(params![queued.row, token, expires, now], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()?;
            if let Some((delivery, attempt)) = claimed {
                done.claims.push(Claim { delivery, token, attempt, inline: *bytes <= INLINE_BYTES });
            }
        }
        done.more = page.len() == CLAIMS;
        Ok(Attempt::Decided(done))
    }

    /// Whether a payload of more than [`PLAIN_BYTES`] fits a read's result, as
    /// it is escaped there; `None` if it is longer than was reserved for.
    fn deliverable(&self, delivery: i64, bytes: u64, measured: Measured) -> Result<Option<bool>, PersistenceError> {
        if bytes > CEILING_BYTES as u64 {
            return Ok(Some(false));
        }
        if bytes > measured.payload {
            return Ok(None);
        }
        let sql = "SELECT o.payload_json FROM release_notification_deliveries d JOIN release_notification_occurrences o ON o.event_id = d.event_id
             WHERE d.rowid = ?1";
        Ok(Some(self.conn.query_row(sql, [delivery], |row| Ok(text_bytes(row.get_ref(0)?.as_bytes()?) <= CEILING_BYTES))?))
    }

    /// The last check of a claim, right before it is sent: that it is still
    /// this one, that its lease has not ended and that nothing has made it
    /// stale since. If so it is recorded as being sent now. An ended lease is
    /// told and nothing more: whoever may claim it next decides.
    pub(crate) fn check_notice(
        &self,
        delivery: &str,
        token: &str,
        runtime: &Runtime<'_>,
        measured: Measured,
        now_ms: i64,
    ) -> Result<Attempt<Checked>, PersistenceError> {
        let refused = |code| Ok(Attempt::Decided(Checked::Refused(code, false)));
        let Some(settings) = self.notification_settings(measured)? else { return Ok(Attempt::Outgrown) };
        let now = instant(now_ms)?;
        let columns = Queued::COLUMNS;
        let claimed = self
            .conn
            .prepare(&format!(
                "SELECT {columns}, d.claim_expires_at <= ?3, octet_length(o.payload_json)
                 FROM release_notification_deliveries d JOIN release_notification_occurrences o ON o.event_id = d.event_id
                 WHERE d.delivery_id = ?1 AND d.state = 'sending' AND d.claim_token = ?2"
            ))?
            .query_row(params![delivery, token, now], |row| {
                Ok((Queued::read(row)?, row.get::<_, bool>(Queued::COUNT)?, row.get::<_, i64>(Queued::COUNT + 1)?))
            })
            .optional()?;
        let Some((queued, ended, bytes)) = claimed else { return refused("stale_claim") };
        if ended {
            return refused("claim_expired");
        }
        let standing = schedule::standing(&mut self.conn.prepare(RELEASE)?, queued.release, &settings, runtime.zone)?;
        if let Some(reason) = queued.stale(&standing, &settings, runtime.destinations, now_ms) {
            schedule::cancel(self.conn, "rowid = ?3", &[&reason, &now, &queued.row])?;
            return Ok(Attempt::Decided(Checked::Refused(reason, true)));
        }
        if runtime.destinations[queued.channel].is_none() {
            return refused("destination_unavailable");
        }
        self.conn.execute("UPDATE release_notification_deliveries SET last_attempt_at = ?2, updated_at = ?2 WHERE rowid = ?1", params![queued.row, now])?;
        let payload = (bytes <= INLINE_BYTES as i64)
            .then(|| {
                let sql = "SELECT o.payload_json FROM release_notification_deliveries d JOIN release_notification_occurrences o ON o.event_id = d.event_id
                     WHERE d.rowid = ?1";
                self.conn.query_row(sql, [queued.row], |row| row.get(0))
            })
            .transpose()?;
        Ok(Attempt::Decided(Checked::Valid(payload)))
    }

    /// Gives back a claim nothing was sent for: it is due again at once, and
    /// the attempt it took is returned. Whether it was still this one.
    pub(crate) fn relinquish_notice(&self, delivery: &str, token: &str, now_ms: i64) -> Result<bool, PersistenceError> {
        // What the last real attempt left recorded stays.
        Ok(self.conn.execute(
            "UPDATE release_notification_deliveries SET state = 'pending', attempt_count = MAX(attempt_count - 1, 0), next_attempt_at = ?3,
                 claim_token = NULL, claim_expires_at = NULL, updated_at = ?3
             WHERE delivery_id = ?1 AND state = 'sending' AND claim_token = ?2",
            params![delivery, token, instant(now_ms)?],
        )? == 1)
    }

    /// Records how sending a claimed delivery ended. Only whoever holds the
    /// claim decides that, also once its lease has ended, as long as nobody has
    /// claimed it since. A failure that may pass is tried again until the last
    /// attempt.
    pub(crate) fn complete_notice(&self, delivery: &str, token: &str, sent: Sent, code: Option<&str>, now_ms: i64) -> Result<Completed, PersistenceError> {
        let attempts: Option<i64> = self
            .conn
            .query_row(
                "SELECT attempt_count FROM release_notification_deliveries WHERE delivery_id = ?1 AND state = 'sending' AND claim_token = ?2",
                [delivery, token],
                |row| row.get(0),
            )
            .optional()?;
        let Some(attempts) = attempts else { return Ok(Completed { applied: false, state: None, next_attempt_at: None }) };
        let now = instant(now_ms)?;
        let (state, next) = match sent {
            Sent::Accepted => ("accepted", None),
            Sent::Permanent => ("failed", None),
            Sent::Transient { retry_after_ms } => match retry_ms(attempts, retry_after_ms) {
                Some(delay) => ("pending", Some(instant(now_ms + delay)?)),
                None => ("failed", None),
            },
        };
        self.conn.execute(
            "UPDATE release_notification_deliveries SET state = ?3, next_attempt_at = ?4, accepted_at = ?5, failure_code = ?6,
                 claim_token = NULL, claim_expires_at = NULL, updated_at = ?7
             WHERE delivery_id = ?1 AND state = 'sending' AND claim_token = ?2",
            params![delivery, token, state, next, (sent == Sent::Accepted).then_some(&now), (sent != Sent::Accepted).then(|| failure_code(code)), now],
        )?;
        Ok(Completed { applied: true, state: Some(state), next_attempt_at: next })
    }
}

impl Store {
    /// The stored settings, `None` where what reading them takes is not
    /// available now.
    fn read_notification_settings(&self, out: &Snapshot<'_>) -> Result<Settings, Halt> {
        let bytes = length(&self.conn, SETTINGS_KEY)?;
        let _held = out.hold(settings::demand(bytes))?;
        // One snapshot: what was measured is what is read.
        Ok(settings::stored(&self.conn, bytes)?.unwrap_or_else(|| settings::normalize(None)))
    }

    /// The settings, every channel's latest result and, as an example, how a
    /// release planned for tomorrow without a time is scheduled.
    pub(crate) fn browse_notifications(&self, out: &mut Snapshot<'_>, zone: &str, now_ms: i64) -> Result<(), Halt> {
        let settings = self.read_notification_settings(out)?;
        let document = settings.document().to_string();
        let values = [ValueRef::Text(document.as_bytes()), ValueRef::Text(self.generation().as_bytes())];
        out.values(tag::SETTINGS, values.len(), |at| Ok(values[at]))?;
        let bytes = length(&self.conn, RESULTS_KEY)?;
        let held = {
            let _held = out.hold(settings::demand(bytes))?;
            settings::document(&self.conn, RESULTS_KEY, bytes, results)?.unwrap_or_default()
        };
        for (channel, latest) in CHANNELS.into_iter().zip(&held) {
            let Some(latest) = latest else { continue };
            let text = |text: Option<&'static str>| text.map_or(ValueRef::Null, |text| ValueRef::Text(text.as_bytes()));
            let values = [
                ValueRef::Text(channel.as_bytes()),
                ValueRef::Text(latest.at.as_bytes()),
                text(Some(latest.kind)),
                text(Some(latest.state)),
                text(latest.code),
                latest.next_attempt_at.as_deref().map_or(ValueRef::Null, |next| ValueRef::Text(next.as_bytes())),
            ];
            out.values(tag::RESULT, values.len(), |at| Ok(values[at]))?;
        }
        if let Some(date) = schedule::tomorrow(now_ms)
            && let Some(schedule) = schedule::resolve(Some(&date), None, &settings.date_only_time, zone)
        {
            let values = [ValueRef::Text(date.as_bytes()), ValueRef::Integer(schedule.scheduled_ms)];
            out.values(tag::EXAMPLE, values.len(), |at| Ok(values[at]))?;
        }
        Ok(())
    }

    /// What a delivery cycle goes by, of the settings only what decides which
    /// channels are ready.
    pub(crate) fn browse_notification_configuration(&self, out: &mut Snapshot<'_>, zone: &str) -> Result<(), Halt> {
        let settings = self.read_notification_settings(out)?;
        let email = settings.email.as_deref().map_or(ValueRef::Null, |email| ValueRef::Text(email.as_bytes()));
        let values =
            [ValueRef::Text(self.generation().as_bytes()), ValueRef::Integer(i64::from(settings.enabled)), email, ValueRef::Text(zone.as_bytes())];
        out.values(tag::CONFIGURATION, values.len(), |at| Ok(values[at]))
    }

    /// The payload of a delivery, for whoever holds this claim of it in this
    /// database generation; nothing for anyone else.
    pub(crate) fn browse_notification_payload(&self, out: &mut Snapshot<'_>, generation: &str, delivery: &str, token: &str) -> Result<(), Halt> {
        if generation != self.generation() {
            return Ok(());
        }
        let mut statement = self.conn.prepare(
            "SELECT o.payload_json FROM release_notification_deliveries d JOIN release_notification_occurrences o ON o.event_id = d.event_id
             WHERE d.delivery_id = ?1 AND d.state = 'sending' AND d.claim_token = ?2",
        )?;
        let mut rows = statement.query([delivery, token])?;
        match rows.next()? {
            Some(row) => out.row(tag::PAYLOAD, row),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
