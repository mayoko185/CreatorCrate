//! When a release's notices are due, and why a queued one is no longer sent:
//! the local schedule of a planned date and time, its fingerprint, the phases
//! a schedule passes through and the stale reasons in their order.
//!
//! The one implementation for live notifications and for Restore, which
//! cancels under the same reasons.
//!
//! **Zone.** Local times are those of the process's own zone, whose rules are
//! the C library's. The *name* a fingerprint carries is the application's own
//! (`time_zone` of a request), because a stored fingerprint was made under
//! it; it is never taken for a zone to calculate in.

use rusqlite::types::{Type, ValueRef};
use rusqlite::{Connection, OptionalExtension as _};
use serde_json::json;
use sha2::{Digest as _, Sha256};

use super::super::storage_class;
use super::settings::{CHANNELS, Settings, hh_mm};

unsafe extern "C" {
    /// POSIX `tzset`, which the `libc` crate does not bind for this target.
    fn tzset();
}

/// The longest zone name a client may name.
pub(crate) const MAX_ZONE_BYTES: usize = 128;
/// `UNSENT`: what a stale reason cancels.
pub(crate) const UNSENT: &str = "state IN ('pending', 'sending')";
/// `ARCHIVED_PROJECT_STATUS`.
const ARCHIVED_PROJECT_STATUS: &str = "archived";
const MINUTE_MS: i64 = 60_000;
const DAY_SECONDS: i64 = 86_400;

/// Why a notice is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    Advance,
    Scheduled,
    Overdue,
    Repeat,
}

impl Reason {
    pub(crate) const EVERY: [Reason; 4] = [Reason::Advance, Reason::Scheduled, Reason::Overdue, Reason::Repeat];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Reason::Advance => "release.advance",
            Reason::Scheduled => "release.scheduled",
            Reason::Overdue => "release.overdue",
            Reason::Repeat => "release.overdue_repeat",
        }
    }

    pub(crate) fn parse(name: &str) -> Option<Reason> {
        Reason::EVERY.into_iter().find(|reason| reason.name() == name)
    }
}

/// Whether `zone` can be the zone name of a request.
pub(crate) fn valid_zone(zone: &str) -> bool {
    (1..=MAX_ZONE_BYTES).contains(&zone.len())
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
    // SAFETY: localtime_r is given a valid time and an exclusively owned
    // structure.
    unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&instant, &mut local).is_null() { None } else { Some(i64::from(local.tm_gmtoff)) }
    }
}

/// Reads the process zone again, which `localtime_r` alone need not.
fn read_zone() {
    // SAFETY: tzset has no preconditions.
    unsafe { tzset() }
}

/// The instant of the local wall-clock time `wall` (the seconds its fields
/// would be in UTC), as ECMAScript's `new Date(year, ...)` resolves it
/// (`UTC(t)`): of two possible instants the earlier; in a gap, the offset
/// before the transition, which moves it forward.
fn instant_of(wall: i64) -> Option<i64> {
    let (before, after) = (offset(wall - DAY_SECONDS)?, offset(wall + DAY_SECONDS)?);
    let possible = [wall - before, wall - after].into_iter().filter(|instant| offset(*instant) == Some(wall - instant)).min();
    Some(possible.unwrap_or(wall - before))
}

/// [`instant_of`], if that is still on the wall-clock time's own local
/// calendar date: one inside an ordinary gap moves forward on the same date
/// and is kept, one of a date the zone skipped is not.
fn instant_on_date(wall: i64) -> Option<i64> {
    let instant = instant_of(wall)?;
    ((instant + offset(instant)?).div_euclid(DAY_SECONDS) == wall.div_euclid(DAY_SECONDS)).then_some(instant)
}

/// The local date after that of `now_ms`, as `YYYY-MM-DD`.
pub(crate) fn tomorrow(now_ms: i64) -> Option<String> {
    read_zone();
    let now = now_ms.div_euclid(1000);
    let (year, month, day) = civil_from_days((now + offset(now)?).div_euclid(DAY_SECONDS) + 1);
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

/// A computed schedule fingerprint's length (64 hexadecimal digits): a
/// stored one of any other length never equals it, so it is never read.
pub(crate) const FINGERPRINT_BYTES: usize = 64;
pub(crate) type Fingerprint = [u8; FINGERPRINT_BYTES];

/// The effective schedule of a release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Schedule {
    /// Its identity. No title, note or other field takes part in it, so an
    /// edit of those never makes another notice.
    pub(crate) fingerprint: Fingerprint,
    pub(crate) scheduled_ms: i64,
}

/// `resolveReleaseSchedule`: the schedule of a planned date and time, with
/// `date_only_time` where there is no time; `None` without one that resolves
/// on its own local date.
pub(crate) fn resolve(planned_date: Option<&str>, planned_time: Option<&str>, date_only_time: &str, zone: &str) -> Option<Schedule> {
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
    let number = |text: &str| text.parse::<i64>().ok();
    let (year, month, day) = (number(&date[0..4])?, number(&date[5..7])?, number(&date[8..10])?);
    let (hour, minute) = (number(&effective[0..2])?, number(&effective[3..5])?);
    // `new Date(year, ...)` takes years 0 to 99 as 1900 to 1999, and a month
    // or day out of range as one of another date: neither resolves on itself.
    let days = days_from_civil(year, month, day);
    if year < 100 || !(1..=12).contains(&month) || civil_from_days(days) != (year, month, day) {
        return None;
    }
    read_zone();
    let instant = instant_on_date(days * DAY_SECONDS + hour * 3600 + minute * 60)?;
    let parts = json!(["schedule.v1", date, planned, effective, zone]);
    let mut fingerprint = [0; FINGERPRINT_BYTES];
    for (pair, byte) in fingerprint.chunks_exact_mut(2).zip(Sha256::digest(parts.to_string().as_bytes())) {
        pair[0] = b"0123456789abcdef"[usize::from(byte >> 4)];
        pair[1] = b"0123456789abcdef"[usize::from(byte & 15)];
    }
    Some(Schedule { fingerprint, scheduled_ms: instant * 1000 })
}

/// A phase whose notice is due, and when it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Due {
    pub(crate) reason: Reason,
    pub(crate) due_ms: i64,
}

/// The latest phase settings send that has come at `now_ms`. An advance notice
/// ends with the scheduled instant.
fn latest(scheduled_ms: i64, settings: &Settings, now_ms: i64) -> Option<Due> {
    let mut latest: Option<Due> = None;
    let mut consider = |reason, due_ms| {
        if latest.is_none_or(|best| due_ms > best.due_ms) {
            latest = Some(Due { reason, due_ms });
        }
    };
    let lead = scheduled_ms - settings.advance.1 * MINUTE_MS;
    if settings.advance.0 && lead <= now_ms && now_ms < scheduled_ms {
        consider(Reason::Advance, lead);
    }
    if settings.scheduled && scheduled_ms <= now_ms {
        consider(Reason::Scheduled, scheduled_ms);
    }
    let overdue = scheduled_ms + settings.overdue.1 * MINUTE_MS;
    if settings.overdue.0 && overdue <= now_ms {
        consider(Reason::Overdue, overdue);
        let interval = settings.repeat.1 * MINUTE_MS;
        let repeats = (now_ms - overdue) / interval;
        if settings.repeat.0 && repeats >= 1 {
            consider(Reason::Repeat, overdue + repeats * interval);
        }
    }
    latest
}

/// The one notice a release of this schedule has at `now_ms`: after an
/// interruption one current notice, never each that was missed, and none that
/// was due before notifications were turned on.
pub(crate) fn due(schedule: &Schedule, settings: &Settings, now_ms: i64) -> Option<Due> {
    let activated = settings.activated_at.as_deref().filter(|_| settings.enabled).and_then(instant_ms)?;
    latest(schedule.scheduled_ms, settings, now_ms).filter(|due| due.due_ms >= activated)
}

/// The milliseconds of a UTC instant as `Date#toISOString()` writes it.
pub(crate) fn instant_ms(text: &str) -> Option<i64> {
    if !super::settings::iso(text) {
        return None;
    }
    let number = |range: std::ops::Range<usize>| text[range].parse::<i64>().unwrap_or(0);
    let days = days_from_civil(number(0..4), number(5..7), number(8..10));
    let fraction = text[19..].trim_start_matches('.').trim_end_matches('Z');
    let millis = format!("{fraction:0<3}").parse::<i64>().unwrap_or(0);
    Some((days * DAY_SECONDS + number(11..13) * 3600 + number(14..16) * 60 + number(17..19)) * 1000 + millis)
}

/// When the settings have a notice of `reason` due; `None` for a repeat that
/// is not on their grid.
fn configured(scheduled_ms: i64, settings: &Settings, reason: Reason, repeat_ms: Option<i64>) -> Option<i64> {
    let overdue = scheduled_ms + settings.overdue.1 * MINUTE_MS;
    match reason {
        Reason::Advance => Some(scheduled_ms - settings.advance.1 * MINUTE_MS),
        Reason::Scheduled => Some(scheduled_ms),
        Reason::Overdue => Some(overdue),
        Reason::Repeat => {
            let interval = settings.repeat.1 * MINUTE_MS;
            repeat_ms.filter(|repeat| (repeat - overdue) % interval == 0 && (repeat - overdue) / interval >= 1)
        }
    }
}

/// A phase that a later one supersedes: due at `scheduled + due` and over at
/// `scheduled + expires`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Expiring {
    pub(crate) reason: Reason,
    pub(crate) due: i64,
    pub(crate) expires: i64,
}

/// The phases the settings let a later one supersede. The others stay
/// current, or come again after an hour at the earliest, so that a sweep of
/// every release reaches them in time.
pub(crate) fn expiring(settings: &Settings) -> impl Iterator<Item = Expiring> {
    let (lead, grace) = (settings.advance.1 * MINUTE_MS, settings.overdue.1 * MINUTE_MS);
    let interval = settings.repeat.1 * MINUTE_MS;
    [
        settings.advance.0.then_some(Expiring { reason: Reason::Advance, due: -lead, expires: 0 }),
        (settings.scheduled && settings.overdue.0).then_some(Expiring { reason: Reason::Scheduled, due: 0, expires: grace }),
        (settings.overdue.0 && settings.repeat.0).then_some(Expiring { reason: Reason::Overdue, due: grace, expires: grace + interval }),
    ]
    .into_iter()
    .flatten()
}

/// Wall-clock minutes, inclusive, that all have one offset to their instants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Walls {
    pub(crate) from: i64,
    pub(crate) through: i64,
    pub(crate) offset: i64,
}

fn minute(seconds: i64) -> i64 {
    seconds.div_euclid(60) * 60
}

/// The last minute from `first` to `last` for which `holds`, given that it
/// holds for `first` and, from some minute on, no more.
fn last_that(first: i64, last: i64, holds: impl Fn(i64) -> bool) -> i64 {
    let (mut low, mut high) = (first, last);
    while high - low > 60 {
        let middle = low + minute((high - low) / 2);
        if holds(middle) { low = middle } else { high = middle }
    }
    low
}

/// Exactly the wall-clock minutes [`resolve`] resolves to an instant in
/// (`after_ms`, `through_ms`], in ascending order. Around a change of the
/// zone's offset they are no single range: a time in a gap resolves behind
/// it, a repeated one to its first instant, and one that is moved to a later
/// date to none, so that none of those ever takes a place among the releases
/// that are due.
///
/// No offset reaches a day, so all are within a day of the instants. Offsets
/// are looked at hourly, which assumes at most one change an hour.
pub(crate) fn walls(after_ms: i64, through_ms: i64) -> Vec<Walls> {
    read_zone();
    let (after, through) = (after_ms.div_euclid(1000), through_ms.div_euclid(1000));
    let offset_at = |wall: i64| instant_of(wall).map_or(0, |instant| wall - instant);
    let kept = |wall: i64| instant_on_date(wall).is_some();
    let mut ranges: Vec<Walls> = Vec::new();
    // Those of one run of minutes of the same offset.
    let mut run = |from: i64, last: i64, offset: i64| {
        // The wall-clock time `W` resolves to `W - offset`.
        let (mut from, last) = (from.max(minute(after + offset) + 60), last.min(minute(through + offset)));
        while from <= last {
            // Within a day a time is only moved forward, so what leaves the
            // day is its end.
            let day = ((from.div_euclid(DAY_SECONDS) + 1) * DAY_SECONDS - 60).min(last);
            let through = if kept(day) { day } else { last_that(from - 60, day, |wall| wall < from || kept(wall)) };
            if through >= from {
                match ranges.last_mut() {
                    Some(previous) if previous.offset == offset && previous.through + 60 == from => previous.through = through,
                    _ => ranges.push(Walls { from, through, offset }),
                }
            }
            from = day + 60;
        }
    };
    let end = minute(through + DAY_SECONDS);
    let mut start = minute(after - DAY_SECONDS);
    let mut current = offset_at(start);
    let mut probe = start;
    while probe < end {
        let next = (probe + 3600).min(end);
        if offset_at(next) == current {
            probe = next;
            continue;
        }
        let last = last_that(probe, next, |wall| offset_at(wall) == current);
        run(start, last, current);
        start = last + 60;
        current = offset_at(start);
        probe = start;
    }
    run(start, end, current);
    ranges
}

/// `YYYY-MM-DD HH:MM` of a wall-clock time.
pub(crate) fn wall_text(wall: i64) -> String {
    let (year, month, day) = civil_from_days(wall.div_euclid(DAY_SECONDS));
    let minutes = wall.rem_euclid(DAY_SECONDS) / 60;
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}", minutes / 60, minutes % 60)
}

/// A release's standing and schedule as [`standing`] classifies it.
/// A planned date or time is selected only at a length that can resolve
/// (`YYYY-MM-DD`; empty or `HH:MM`), and a project status only at the
/// length of `archived`: anything longer or shorter cannot resolve or
/// match, and is known by its length alone, never read.
pub(crate) const RELEASE: &str = "SELECT typeof(r.planned_date),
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
    match storage_class(row.get_ref(kind)?) {
        Type::Null => Ok(Short::Null),
        Type::Text => match row.get_ref(value)? {
            ValueRef::Text(bytes) => std::str::from_utf8(bytes).map(Short::Text).map_err(|e| rusqlite::Error::Utf8Error(value, e)),
            _ => Ok(Short::Other),
        },
        other => Err(rusqlite::Error::InvalidColumnType(value, "value".to_owned(), other)),
    }
}

/// Where a release stands, whatever is queued for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    /// Nothing of it is sent any more.
    Ended(&'static str),
    /// With its schedule, if it has one that resolves.
    Open(Option<Schedule>),
}

/// The first stale reasons, those of the release's own standing, in their
/// order. `statement` is of [`RELEASE`].
pub(crate) fn standing(statement: &mut rusqlite::Statement<'_>, release: i64, settings: &Settings, zone: &str) -> rusqlite::Result<Standing> {
    debug_assert_eq!(ARCHIVED_PROJECT_STATUS.len(), 8);
    let standing = statement
        .query_row([release], |row| {
            let (date, time) = (short(row, 0, 1)?, short(row, 2, 3)?);
            let (published, archived) = (row.get::<_, bool>(4)?, row.get::<_, bool>(5)?);
            let (status, project_archived) = (short(row, 6, 7)?, row.get::<_, bool>(8)?);
            if published {
                return Ok(Standing::Ended("release_published"));
            }
            if archived {
                return Ok(Standing::Ended("release_archived"));
            }
            if project_archived || matches!(status, Short::Text(status) if status == ARCHIVED_PROJECT_STATUS) {
                return Ok(Standing::Ended("project_archived"));
            }
            Ok(Standing::Open(match (date, time) {
                (Short::Text(date), Short::Null) => resolve(Some(date), None, &settings.date_only_time, zone),
                (Short::Text(date), Short::Text(time)) => resolve(Some(date), Some(time), &settings.date_only_time, zone),
                // No date, or a date or time that cannot resolve.
                _ => None,
            }))
        })
        .optional()?;
    Ok(standing.unwrap_or(Standing::Ended("release_missing")))
}

/// The opaque identity of a destination: 64 hexadecimal digits.
pub(crate) type Destination = [u8; 64];
/// The ready destination of each channel, by its place.
pub(crate) type Destinations = [Option<Destination>; CHANNELS.len()];

/// What decides whether an unsent delivery is stale: fixed in size, whatever
/// is stored. A stored text of a length no such value has never equals one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Queued {
    pub(crate) row: i64,
    pub(crate) release: i64,
    pub(crate) reason: Reason,
    pub(crate) channel: usize,
    pub(crate) generation: i64,
    schedule: Option<Fingerprint>,
    due_ms: Option<i64>,
    repeat_ms: Option<i64>,
    pub(crate) destination: Option<Destination>,
}

impl Queued {
    /// The columns [`Queued::read`] reads, of a delivery `d` and its
    /// occurrence `o`.
    pub(crate) const COLUMNS: &str = "d.rowid, o.release_id, o.reason, d.channel, d.activation_generation,
         CASE WHEN octet_length(o.schedule_fingerprint) = 64 THEN o.schedule_fingerprint END,
         CASE WHEN octet_length(o.due_at) <= 32 THEN o.due_at END,
         CASE WHEN octet_length(o.repeat_due_at) <= 32 THEN o.repeat_due_at END,
         CASE WHEN octet_length(d.destination_identity) = 64 THEN d.destination_identity END";
    /// How many those are.
    pub(crate) const COUNT: usize = 9;

    pub(crate) fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Queued> {
        fn digits(value: ValueRef<'_>) -> Option<[u8; 64]> {
            if let ValueRef::Text(bytes) = value { bytes.try_into().ok() } else { None }
        }
        let instant = |at: usize| Ok::<_, rusqlite::Error>(row.get_ref(at)?.as_str_or_null().ok().flatten().and_then(instant_ms));
        let unknown = |at: usize| rusqlite::Error::InvalidColumnType(at, "value".to_owned(), Type::Text);
        Ok(Queued {
            row: row.get(0)?,
            release: row.get(1)?,
            reason: Reason::parse(row.get_ref(2)?.as_str()?).ok_or_else(|| unknown(2))?,
            channel: super::settings::channel(row.get_ref(3)?.as_str()?).ok_or_else(|| unknown(3))?,
            generation: row.get_ref(4)?.as_i64().unwrap_or(-1),
            schedule: digits(row.get_ref(5)?),
            due_ms: instant(6)?,
            repeat_ms: instant(7)?,
            destination: digits(row.get_ref(8)?),
        })
    }

    /// `findStaleDeliveryReason`: why this delivery must no longer be sent, the
    /// first of the twelve reasons that applies. A channel without a ready
    /// destination may only be unavailable for a while, which is no reason.
    pub(crate) fn stale(&self, standing: &Standing, settings: &Settings, destinations: &Destinations, now_ms: i64) -> Option<&'static str> {
        let schedule = match standing {
            Standing::Ended(reason) => return Some(reason),
            Standing::Open(schedule) => schedule.filter(|schedule| self.schedule == Some(schedule.fingerprint)),
        };
        let Some(Schedule { scheduled_ms, .. }) = schedule else { return Some("schedule_changed") };
        if !settings.enabled {
            return Some("notifications_disabled");
        }
        if !settings.sends(self.reason) {
            return Some("notification_type_disabled");
        }
        if !settings.active(CHANNELS[self.channel]) {
            return Some("channel_disabled");
        }
        if settings.activation[self.channel].0 != self.generation {
            return Some("channel_generation_changed");
        }
        // The lead, the grace or the interval is another than it was.
        let configured = configured(scheduled_ms, settings, self.reason, self.repeat_ms);
        if configured.is_none() || configured != self.due_ms {
            return Some("timing_changed");
        }
        if latest(scheduled_ms, settings, now_ms) != configured.map(|due_ms| Due { reason: self.reason, due_ms }) {
            return Some("superseded");
        }
        let ready = destinations[self.channel];
        (ready.is_some() && ready != self.destination).then_some("destination_changed")
    }
}

/// Which unsent deliveries are looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    All,
    Release(i64),
    Project(i64),
}

/// How stale deliveries are told apart.
pub(crate) struct Rules<'a> {
    pub(crate) settings: &'a Settings,
    pub(crate) zone: &'a str,
    pub(crate) destinations: &'a Destinations,
    pub(crate) now_ms: i64,
    /// `now_ms` as it is recorded.
    pub(crate) now: &'a str,
}

/// How many unsent deliveries were looked at, and cancelled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Looked {
    pub(crate) seen: usize,
    pub(crate) cancelled: usize,
}

/// Unsent deliveries classified and cancelled per batch: the processing
/// holds at most this many at once, however many there are.
pub(crate) const BATCH: usize = 64;

/// Cancels, with its reason, what matches `filter` and is unsent.
pub(crate) fn cancel(conn: &Connection, filter: &str, values: &[&dyn rusqlite::ToSql]) -> rusqlite::Result<usize> {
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

/// Cancels every stale unsent delivery of `scope`, in batches of [`BATCH`] in
/// row order. A reason depends on the release, the settings, the zone, the
/// destinations and the instant, none of which the transaction changes
/// meanwhile, so the reasons are those of classifying every delivery first, in
/// whatever order. `between` is asked before each batch whether to go on.
pub(crate) fn cancel_stale<E: From<rusqlite::Error>>(
    conn: &Connection,
    scope: Scope,
    rules: &Rules<'_>,
    between: impl Fn() -> Result<(), E>,
) -> Result<Looked, E> {
    // Of one release or project, what it has is found first, not every unsent
    // delivery there is.
    let (from, id) = match scope {
        Scope::All => ("release_notification_deliveries d JOIN release_notification_occurrences o ON o.event_id = d.event_id WHERE ?2 IS NULL", None),
        Scope::Release(id) => (
            "release_notification_occurrences o CROSS JOIN release_notification_deliveries d ON d.event_id = o.event_id
             WHERE o.release_id = ?2",
            Some(id),
        ),
        Scope::Project(id) => (
            "releases r CROSS JOIN release_notification_occurrences o ON o.release_id = r.id
             CROSS JOIN release_notification_deliveries d ON d.event_id = o.event_id WHERE r.project_id = ?2",
            Some(id),
        ),
    };
    let columns = Queued::COLUMNS;
    let mut statement = conn.prepare(&format!("SELECT {columns} FROM {from} AND d.{UNSENT} AND d.rowid > ?1 ORDER BY d.rowid LIMIT {BATCH}"))?;
    let mut release_statement = conn.prepare(RELEASE)?;
    let mut batch: Vec<Queued> = Vec::with_capacity(BATCH);
    let mut releases: Vec<(i64, Standing)> = Vec::with_capacity(BATCH);
    let mut looked = Looked::default();
    let mut after = i64::MIN;
    loop {
        between()?;
        batch.clear();
        let mut rows = statement.query(rusqlite::params![after, id])?;
        while let Some(row) = rows.next()? {
            batch.push(Queued::read(row)?);
        }
        drop(rows);
        let Some(last) = batch.last() else { return Ok(looked) };
        after = last.row;
        releases.clear();
        for queued in &batch {
            let known = releases.iter().find(|(id, _)| *id == queued.release).map(|(_, standing)| *standing);
            let standing = match known {
                Some(standing) => standing,
                None => {
                    let found = standing(&mut release_statement, queued.release, rules.settings, rules.zone)?;
                    releases.push((queued.release, found));
                    found
                }
            };
            looked.seen += 1;
            if let Some(reason) = queued.stale(&standing, rules.settings, rules.destinations, rules.now_ms) {
                looked.cancelled += cancel(conn, "rowid = ?3", &[&reason, &rules.now, &queued.row])?;
            }
        }
    }
}
