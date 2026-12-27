//! Releases, the assets they are made of and the platforms they are for:
//! decisions about the application's records alone, each in the caller's one
//! transaction and in the application's own order of checks.
//!
//! **What may change.** Nothing of a release that is archived, or whose
//! project is; the assets of a published one are as they were published. Its
//! schedule and its link may be stated with what the requester saw of them,
//! and then change only from exactly that.
//!
//! **Publishing** writes the publication and, if one is asked for, the
//! project's new status, both or neither. Every check of either comes before
//! the first write.
//!
//! **What is told.** A release's texts have no bound that fits a reply, so a
//! decision tells the rest of the record ([`Facts`]); whoever submitted a
//! text has it.
//!
//! **Order of assets.** Appended assets follow every one the release has. An
//! asset of another project, which only a damaged database attaches, is never
//! shown, and goes with the next complete selection.

pub mod browse;

use rusqlite::{OptionalExtension, Statement, params};

use super::category::management::{js_trim, utf16_units};
use super::creation::{Catalogue, Claims, Decided, FieldMessage, Refusal};
use super::records::Write;
use super::social_prep::PLATFORMS_KEY;
use super::{PersistenceError, options, social_prep};
use crate::text::weblink;

pub const RELEASE_NOT_FOUND: &str = "RELEASE_NOT_FOUND";
pub const RELEASE_ARCHIVED: &str = "RELEASE_ARCHIVED";
pub const RELEASE_PUBLISHED: &str = "RELEASE_PUBLISHED";
/// The release's project is archived; the field [`PROJECT`] tells which it is.
pub const PARENT_ARCHIVED: &str = "RELEASE_PARENT_ARCHIVED";
/// The schedule, or the link, is another than the requester saw; the fields
/// tell the stored one.
pub const SCHEDULE_CONFLICT: &str = "SCHEDULE_CONFLICT";
pub const LINK_CONFLICT: &str = "RELEASE_LINK_CONFLICT";
/// An asset named is no asset; the field [`ASSET`] tells which.
pub const ASSET_NOT_FOUND: &str = "RELEASE_ASSET_NOT_FOUND";
/// Values that cannot be saved, by field.
pub const RELEASE_INVALID: &str = "RELEASE_INVALID";
pub const ASSET_SELECTION_INVALID: &str = "ASSET_SELECTION_INVALID";
pub const PROJECT_NOT_FOUND: &str = "PROJECT_NOT_FOUND";
pub const PROJECT_ARCHIVED: &str = "PROJECT_ARCHIVED";
pub const CATEGORY_NOT_FOUND: &str = "CATEGORY_NOT_FOUND";

/// Fields that tell an id or a stored value, not a message.
pub const PROJECT: &str = "project";
pub const ASSET: &str = "asset";
pub const LINK: &str = "releaseLink";

const TITLE_UNITS: usize = 200;
const DESCRIPTION_UNITS: usize = 4000;
const NOTES_UNITS: usize = 10_000;
/// The longest stored link a conflict tells; a longer one is read.
pub const LINK_BYTES: usize = 4096;
const LINK_MESSAGE: &str = "Release link must be a valid absolute HTTP or HTTPS URL.";
const LINK_EXPECTATION: &str =
    "This form could not confirm which Release link it loaded. Close and reopen Edit Release, then try again.";
const ROLE_MESSAGE: &str = "Role must be one of: primary, preview, attachment.";

/// The platforms a post can be prepared for, in the order they are shown.
pub const PLATFORMS: [&str; 3] = ["patreon", "x", "bluesky"];

/// `releases r` with their `projects p`.
const FROM: &str = "FROM releases r JOIN projects p ON p.id = r.project_id";
const FACTS: &str = "r.id, r.project_id, r.title, r.planned_date, r.planned_time, r.published_date, r.created_at, r.updated_at,
    r.archived_at, p.title, p.status, p.archived_at IS NOT NULL OR p.status = 'archived', p.project_type";

/// A submitted value, whatever its form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Given {
    /// Not submitted.
    Missing,
    /// Submitted as nothing (null).
    Nothing,
    Text(String),
    /// No text.
    Other,
}

impl Given {
    /// The submitted text; the empty one is none, as every page submits it.
    fn text(&self) -> Option<&str> {
        match self {
            Given::Text(text) if !text.is_empty() => Some(text),
            _ => None,
        }
    }

    fn blank(&self) -> bool {
        match self {
            Given::Nothing => true,
            Given::Text(text) => js_trim(text).is_empty(),
            Given::Missing | Given::Other => false,
        }
    }

    pub fn capacity(&self) -> usize {
        if let Given::Text(text) = self { text.capacity() } else { 0 }
    }
}

/// A release without its texts, and what is told of its project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    pub id: i64,
    pub project: i64,
    pub title: String,
    pub planned_date: Option<String>,
    pub planned_time: Option<String>,
    pub published_date: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub archived_at: Option<String>,
    pub project_title: String,
    pub project_status: String,
    pub project_archived: bool,
    pub project_type: String,
}

/// What became of a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub facts: Facts,
    /// Whether anything of its record is another than before.
    pub changed: bool,
    /// Likewise anything that decides when it is due.
    pub rescheduled: bool,
    /// The schedule before.
    pub previous: (Option<String>, Option<String>),
    /// The platforms chosen for it.
    pub platforms: Vec<String>,
    pub assets: i64,
}

/// A publication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub facts: Facts,
    pub assets: i64,
    /// Whether posts can now be prepared for a platform chosen for it.
    pub preparable: bool,
    /// The project's status before, and whether one was asked for.
    pub previous_status: String,
    pub status_asked: bool,
}

/// What became of a release's assets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Membership {
    pub project: i64,
    pub added: i64,
    pub removed: i64,
    /// Those named that it already had.
    pub already: i64,
    /// How many have each role now and had another before, in [`Role::EVERY`].
    pub roles: [i64; 3],
    /// Whether anything is another than before.
    pub changed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Primary,
    Preview,
    Attachment,
}

impl Role {
    pub const EVERY: [Role; 3] = [Role::Primary, Role::Preview, Role::Attachment];

    pub fn name(self) -> &'static str {
        match self {
            Role::Primary => "primary",
            Role::Preview => "preview",
            Role::Attachment => "attachment",
        }
    }

    pub fn parse(name: &str) -> Option<Role> {
        Role::EVERY.into_iter().find(|role| role.name() == name)
    }
}

/// An asset as a selection names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Member {
    pub asset: i64,
    pub role: Role,
    pub order: i64,
}

/// What an update submits of a release.
#[derive(Debug, PartialEq, Eq)]
pub struct Edit {
    pub title: Given,
    pub description: Given,
    pub notes: Given,
    pub planned_date: Given,
    pub planned_time: Given,
    pub published_date: Given,
    pub link: Given,
    /// The link the requester saw. Without it the link is not compared.
    pub expected_link: Given,
    pub platforms: Option<Vec<String>>,
}

/// A new schedule, and the one the requester saw.
#[derive(Debug, PartialEq, Eq)]
pub struct Rescheduling {
    pub date: Given,
    pub time: Given,
    pub expected_date: Given,
    pub expected_time: Given,
}

/// A new release's values, as submitted.
#[derive(Debug, PartialEq, Eq)]
pub struct Draft {
    pub title: String,
    pub description: String,
    pub notes: String,
    /// Whether it was said to have no date.
    pub undated: bool,
    pub date: Option<String>,
    pub time: Option<String>,
    pub link: Option<String>,
    /// `None` if the submission said nothing of platforms.
    pub platforms: Option<Vec<String>>,
}

/// A release a keyed creation made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Created {
    pub id: i64,
    pub project: i64,
    pub title: String,
    pub assets: i64,
}

fn facts(row: &rusqlite::Row<'_>) -> rusqlite::Result<Facts> {
    Ok(Facts {
        id: row.get(0)?,
        project: row.get(1)?,
        title: row.get(2)?,
        planned_date: row.get(3)?,
        planned_time: row.get(4)?,
        published_date: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
        archived_at: row.get(8)?,
        project_title: row.get(9)?,
        project_status: row.get(10)?,
        project_archived: row.get(11)?,
        project_type: row.get(12)?,
    })
}

/// `text` as a calendar date `YYYY-MM-DD`.
pub fn date(text: &str) -> bool {
    let bytes = text.as_bytes();
    let digits = |from: usize, to: usize| {
        bytes[from..to].iter().try_fold(0u32, |number, b| b.is_ascii_digit().then(|| number * 10 + u32::from(b - b'0')))
    };
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let (Some(year), Some(month), Some(day)) = (digits(0, 4), digits(5, 7), digits(8, 10)) else { return false };
    let leap = year % 4 == 0 && year % 100 != 0 || year % 400 == 0;
    let days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    (1..=12).contains(&month) && (1..=days[month as usize - 1]).contains(&day)
}

/// `text` as a time of day `HH:MM`.
fn time(text: &str) -> bool {
    let bytes = text.as_bytes();
    let pair = |at: usize| (bytes[at].is_ascii_digit() && bytes[at + 1].is_ascii_digit()).then(|| (bytes[at] - b'0') * 10 + bytes[at + 1] - b'0');
    bytes.len() == 5 && bytes[2] == b':' && pair(0).is_some_and(|hour| hour <= 23) && pair(3).is_some_and(|minute| minute <= 59)
}

fn message(field: &'static str, message: impl Into<String>) -> FieldMessage {
    FieldMessage { field, message: message.into() }
}

/// What is wrong with the texts and dates of a release, in the order the
/// application tells it.
fn problems(title: &str, texts: [&str; 2], dates: [Option<&str>; 3], link: Option<&str>) -> Vec<FieldMessage> {
    let mut found = Vec::new();
    match utf16_units(js_trim(title)) {
        0 => found.push(message("title", "Title is required.")),
        units if units > TITLE_UNITS => found.push(message("title", format!("Title must be {TITLE_UNITS} characters or fewer."))),
        _ => {}
    }
    let [description, notes] = texts;
    if utf16_units(description) > DESCRIPTION_UNITS {
        found.push(message("description", format!("Description must be {DESCRIPTION_UNITS} characters or fewer.")));
    }
    if utf16_units(notes) > NOTES_UNITS {
        found.push(message("notes", format!("Notes must be {NOTES_UNITS} characters or fewer.")));
    }
    let [planned, at, published] = dates;
    if planned.is_some_and(|text| !date(text)) {
        found.push(message("plannedDate", "Planned date must be a valid date (YYYY-MM-DD)."));
    }
    if at.is_some_and(|text| !time(text)) {
        found.push(message("plannedTime", "Planned time must be a valid time (HH:MM)."));
    }
    if published.is_some_and(|text| !date(text)) {
        found.push(message("publishedDate", "Published date must be a valid date (YYYY-MM-DD)."));
    }
    if link.is_some_and(|text| !weblink::valid(text)) {
        found.push(message("patreonUrl", LINK_MESSAGE));
    }
    found
}

/// A field of [`Rescheduling`] as a date, or its message.
fn schedule_date(given: &Given, field: &'static str, label: &str, found: &mut Vec<FieldMessage>) -> Option<String> {
    match given {
        Given::Missing => found.push(message(field, format!("{label} is required (use null for no date)."))),
        given if given.blank() => {}
        Given::Text(text) if date(js_trim(text)) => return Some(js_trim(text).to_owned()),
        _ => found.push(message(field, format!("{label} must be a valid date (YYYY-MM-DD) or null."))),
    }
    None
}

/// A stored text, the blank one being none.
fn stored(text: Option<&String>) -> Option<&str> {
    text.map(String::as_str).filter(|text| !text.is_empty())
}

/// `ids` as SQLite reads them with `json_each`.
pub(super) fn listed(ids: impl IntoIterator<Item = i64>) -> String {
    let mut text = String::from("[");
    for (index, id) in ids.into_iter().enumerate() {
        if index > 0 {
            text.push(',');
        }
        text.push_str(&id.to_string());
    }
    text.push(']');
    text
}

fn refused(code: &'static str) -> Refusal {
    Refusal::code(code)
}

fn parent_archived(of: &Facts) -> Refusal {
    Refusal::field(PARENT_ARCHIVED, PROJECT, of.project.to_string())
}

fn selection(text: impl Into<String>) -> Refusal {
    Refusal::field(RELEASE_INVALID, "assets", text)
}

/// Why nothing of the release may change, if so.
fn unchangeable(of: &Facts) -> Option<Refusal> {
    if of.project_archived {
        return Some(parent_archived(of));
    }
    of.archived_at.as_ref().map(|_| refused(RELEASE_ARCHIVED))
}

/// Of an asset: its project, whether it is present and whether a release has
/// it.
struct States<'a>(Statement<'a>);

impl States<'_> {
    fn of(&mut self, release: i64, asset: i64) -> rusqlite::Result<Option<(i64, bool, bool)>> {
        self.0.query_row([release, asset], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional()
    }
}

struct Attaching<'a>(Statement<'a>);

impl Attaching<'_> {
    fn attach(&mut self, release: i64, member: Member) -> rusqlite::Result<()> {
        self.0.execute(params![release, member.asset, member.role.name(), member.order]).map(|_| ())
    }
}

impl Write<'_> {
    fn release(&self, id: i64) -> Result<Option<Facts>, PersistenceError> {
        Ok(self.conn.query_row(&format!("SELECT {FACTS} {FROM} WHERE r.id = ?1"), [id], facts).optional()?)
    }

    fn known_release(&self, id: i64) -> Result<Facts, PersistenceError> {
        self.release(id)?.ok_or_else(|| PersistenceError::Conflict(format!("release {id} is gone within its own transaction")))
    }

    /// How many assets of its own project the release has.
    fn release_assets(&self, id: i64) -> Result<i64, PersistenceError> {
        let count = format!("SELECT COUNT(*) {FROM} JOIN release_assets ra ON ra.release_id = r.id JOIN assets a ON a.id = ra.asset_id AND a.project_id = r.project_id WHERE r.id = ?1");
        Ok(self.conn.query_row(&count, [id], |row| row.get(0))?)
    }

    pub(super) fn chosen_platforms(&self, release: i64) -> Result<Vec<String>, PersistenceError> {
        let mut chosen =
            self.conn.prepare("SELECT platform FROM release_social_platforms WHERE release_id = ?1 AND is_selected = 1 ORDER BY platform")?;
        let platforms = chosen.query_map([release], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(platforms)
    }

    /// Whether `platforms` can be chosen for a release that has `chosen`:
    /// every one is configured or among them, once.
    fn choosable(&self, platforms: &[String], chosen: &[String]) -> Result<Option<Refusal>, PersistenceError> {
        let configured = social_prep::platforms_of(self.meta(PLATFORMS_KEY)?.as_deref());
        let known = |platform: &String| configured.contains(&platform.as_str()) || chosen.contains(platform);
        let sound = platforms.iter().enumerate().all(|(at, platform)| known(platform) && !platforms[..at].contains(platform));
        Ok((!sound).then(|| Refusal::field(RELEASE_INVALID, "selectedPlatforms", "Select valid configured platforms.")))
    }

    /// Chooses exactly `platforms` for the release.
    fn choose_platforms(&self, release: i64, platforms: &[String]) -> Result<(), PersistenceError> {
        let chosen = serde_json::to_string(platforms).unwrap_or_default();
        self.conn.execute(
            "UPDATE release_social_platforms SET is_selected = NOT is_selected, updated_at = datetime('now')
             WHERE release_id = ?1 AND is_selected <> (platform IN (SELECT value FROM json_each(?2)))",
            params![release, chosen],
        )?;
        let mut insert = self.conn.prepare(
            "INSERT INTO release_social_platforms (release_id, platform, created_at, updated_at) VALUES (?1, ?2, datetime('now'), datetime('now'))
             ON CONFLICT(release_id, platform) DO NOTHING",
        )?;
        for platform in platforms {
            insert.execute(params![release, platform])?;
        }
        Ok(())
    }

    /// Saves what `edit` submits of the release; what it does not submit
    /// stays.
    pub fn update_release(&self, id: i64, edit: &Edit) -> Result<Decided<Changed>, PersistenceError> {
        let Some(before) = self.release(id)? else { return Ok(Err(refused(RELEASE_NOT_FOUND))) };
        if let Some(refusal) = unchangeable(&before) {
            return Ok(Err(refusal));
        }
        match &edit.expected_link {
            Given::Missing => {}
            Given::Other => return Ok(Err(Refusal::field(RELEASE_INVALID, "general", LINK_EXPECTATION))),
            expected => {
                if let Some(refusal) = self.link_conflict(id, expected.text())? {
                    return Ok(Err(refusal));
                }
            }
        }
        let text = |given: &Given| match given {
            Given::Missing => None,
            Given::Text(text) => Some(text.clone()),
            _ => Some(String::new()),
        };
        let kept = |given: &Given, stored: &Option<String>| match given {
            Given::Missing => stored.clone().filter(|text| !text.is_empty()),
            // What is no text is no date either.
            Given::Other => Some("?".to_owned()),
            given => given.text().map(str::to_owned),
        };
        let (title, description, notes) = (text(&edit.title), text(&edit.description), text(&edit.notes));
        let planned = kept(&edit.planned_date, &before.planned_date);
        let at = kept(&edit.planned_time, &before.planned_time);
        let published = kept(&edit.published_date, &before.published_date);
        let link = match &edit.link {
            Given::Missing => None,
            Given::Other => Some(Some("?")),
            given => Some(given.text()),
        };
        let found = problems(
            title.as_deref().unwrap_or(&before.title),
            [description.as_deref().unwrap_or_default(), notes.as_deref().unwrap_or_default()],
            [planned.as_deref(), at.as_deref(), published.as_deref()],
            link.flatten(),
        );
        if !found.is_empty() {
            return Ok(Err(Refusal { code: RELEASE_INVALID, fields: found }));
        }
        if let Some(platforms) = &edit.platforms {
            if let Some(refusal) = self.choosable(platforms, &self.chosen_platforms(id)?)? {
                return Ok(Err(refusal));
            }
            if self.prepares_unless(id, platforms)? {
                let busy = "Cannot deselect a platform while its preparation session is active.";
                return Ok(Err(Refusal::field(RELEASE_INVALID, "selectedPlatforms", busy)));
            }
        }
        let title = title.map(|title| js_trim(&title).to_owned());
        let at = planned.as_ref().and(at);
        let values = params![id, title, description, notes, planned, at, published, link.is_some(), link.flatten()];
        let changed: bool = self.conn.query_row(
            "SELECT title IS NOT COALESCE(?2, title) OR description IS NOT COALESCE(?3, description) OR notes IS NOT COALESCE(?4, notes)
                    OR planned_date IS NOT ?5 OR planned_time IS NOT ?6 OR published_date IS NOT ?7 OR (?8 AND patreon_url IS NOT ?9)
             FROM releases WHERE id = ?1",
            values,
            |row| row.get(0),
        )?;
        self.conn.execute(
            "UPDATE releases SET title = COALESCE(?2, title), description = COALESCE(?3, description), notes = COALESCE(?4, notes),
                    planned_date = ?5, planned_time = ?6, published_date = ?7,
                    patreon_url = CASE WHEN ?8 THEN ?9 ELSE patreon_url END, updated_at = datetime('now')
             WHERE id = ?1",
            values,
        )?;
        if let Some(platforms) = &edit.platforms {
            self.choose_platforms(id, platforms)?;
        }
        let rescheduled = before.planned_date != planned || before.planned_time != at || before.published_date != published;
        self.changed(id, before, changed, rescheduled).map(Ok)
    }

    fn changed(&self, id: i64, before: Facts, changed: bool, rescheduled: bool) -> Result<Changed, PersistenceError> {
        Ok(Changed {
            facts: self.known_release(id)?,
            changed,
            rescheduled,
            previous: (before.planned_date.filter(|date| !date.is_empty()), before.planned_time.filter(|time| !time.is_empty())),
            platforms: self.chosen_platforms(id)?,
            assets: self.release_assets(id)?,
        })
    }

    /// The conflict if the release's link is not `expected`; the stored link
    /// is told unless it is longer than one is told.
    fn link_conflict(&self, id: i64, expected: Option<&str>) -> Result<Option<Refusal>, PersistenceError> {
        let (same, current): (bool, Option<String>) = self.conn.query_row(
            "SELECT NULLIF(patreon_url, '') IS ?2, CASE WHEN length(CAST(patreon_url AS BLOB)) <= ?3 THEN NULLIF(patreon_url, '') END
             FROM releases WHERE id = ?1",
            params![id, expected, LINK_BYTES as i64],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let told = current.map_or_else(|| Refusal::code(LINK_CONFLICT), |link| Refusal::field(LINK_CONFLICT, LINK, link));
        Ok((!same).then_some(told))
    }

    /// Gives the release alone another link, from the one the requester saw;
    /// whether it had another. A link it already has needs no comparison.
    pub(super) fn update_link(&self, id: i64, link: Option<&str>, expected: Option<&str>) -> Result<Decided<(Facts, bool)>, PersistenceError> {
        let Some(release) = self.release(id)? else { return Ok(Err(refused(RELEASE_NOT_FOUND))) };
        if let Some(refusal) = unchangeable(&release) {
            return Ok(Err(refusal));
        }
        let link = link.map(js_trim).filter(|link| !link.is_empty());
        if link.is_some_and(|link| !weblink::valid(link)) {
            return Ok(Err(Refusal::field(RELEASE_INVALID, "patreonUrl", LINK_MESSAGE)));
        }
        if self.link_conflict(id, link)?.is_none() {
            return Ok(Ok((release, false)));
        }
        if let Some(refusal) = self.link_conflict(id, expected.filter(|link| !link.is_empty()))? {
            return Ok(Err(refusal));
        }
        self.conn.execute("UPDATE releases SET patreon_url = ?2, updated_at = datetime('now') WHERE id = ?1", params![id, link])?;
        Ok(Ok((self.known_release(id)?, true)))
    }

    /// Gives the release another date, or none, and no time, from the
    /// schedule the requester saw.
    pub fn schedule_release(&self, id: i64, asked: &Rescheduling) -> Result<Decided<Changed>, PersistenceError> {
        let Some(before) = self.release(id)? else { return Ok(Err(refused(RELEASE_NOT_FOUND))) };
        if let Some(refusal) = unchangeable(&before) {
            return Ok(Err(refusal));
        }
        if before.published_date.is_some() {
            return Ok(Err(Refusal::field(RELEASE_INVALID, "plannedDate", "Published releases cannot be rescheduled here.")));
        }
        let mut found = Vec::new();
        let planned = schedule_date(&asked.date, "plannedDate", "Planned date", &mut found);
        let expected = schedule_date(&asked.expected_date, "expectedPlannedDate", "Expected planned date", &mut found);
        let expected_at = match &asked.expected_time {
            Given::Missing => {
                found.push(message("expectedPlannedTime", "Expected planned time is required (use null for no time)."));
                None
            }
            given if given.blank() => None,
            Given::Text(text) if time(js_trim(text)) => Some(js_trim(text)),
            _ => {
                found.push(message("expectedPlannedTime", "Expected planned time must be a valid time (HH:MM) or null."));
                None
            }
        };
        if asked.time != Given::Missing && !asked.time.blank() {
            found.push(message("plannedTime", "Quick scheduling sets a date only; planned time must be empty."));
        }
        if !found.is_empty() {
            return Ok(Err(Refusal { code: RELEASE_INVALID, fields: found }));
        }
        let current = (stored(before.planned_date.as_ref()), stored(before.planned_time.as_ref()));
        if current != (expected.as_deref(), expected_at) {
            let told = [("plannedDate", current.0), ("plannedTime", current.1)];
            let fields = told.into_iter().filter_map(|(field, value)| Some(message(field, value?))).collect();
            return Ok(Err(Refusal { code: SCHEDULE_CONFLICT, fields }));
        }
        let changed = current != (planned.as_deref(), None);
        if changed {
            self.conn.execute(
                "UPDATE releases SET planned_date = ?2, planned_time = NULL, updated_at = datetime('now') WHERE id = ?1",
                params![id, planned],
            )?;
        }
        self.changed(id, before, changed, changed).map(Ok)
    }

    /// Publishes the release on `on` and gives its project the status asked
    /// for, both or neither.
    pub fn publish_release(&self, id: i64, on: &str, status: &Given) -> Result<Decided<Published>, PersistenceError> {
        let Some(before) = self.release(id)? else { return Ok(Err(refused(RELEASE_NOT_FOUND))) };
        if let Some(refusal) = unchangeable(&before) {
            return Ok(Err(refusal));
        }
        let invalid = |field, text: &str| Ok(Err(Refusal::field(RELEASE_INVALID, field, text)));
        if before.published_date.is_some() {
            return invalid("general", "Release is already published.");
        }
        if !date(on) {
            return invalid("publishedDate", "Published date must be a valid date (YYYY-MM-DD).");
        }
        if *status == Given::Other {
            return invalid("projectStatus", "Choose a valid project status.");
        }
        let status = status.text();
        if let Some(status) = status
            && let Some(refusal) = self.status_refused(before.project, status)?
        {
            return Ok(Err(refusal));
        }
        self.conn.execute("UPDATE releases SET published_date = ?2, updated_at = datetime('now') WHERE id = ?1", params![id, on])?;
        if let Some(status) = status {
            self.conn.execute("UPDATE projects SET status = ?2, updated_at = datetime('now') WHERE id = ?1", params![before.project, status])?;
        }
        let configured = social_prep::platforms_of(self.meta(PLATFORMS_KEY)?.as_deref());
        // A platform chosen for a release has its record already, pending.
        let preparable = self.preparation_enabled()?
            && self.chosen_platforms(id)?.iter().any(|platform| configured.contains(&platform.as_str()));
        Ok(Ok(Published {
            facts: self.known_release(id)?,
            assets: self.release_assets(id)?,
            preparable,
            previous_status: before.project_status,
            status_asked: status.is_some(),
        }))
    }

    /// Why the project cannot be saved with `status`. A project is saved as a
    /// whole, so a record of it that could not be saved again is refused too.
    fn status_refused(&self, project: i64, status: &str) -> Result<Option<Refusal>, PersistenceError> {
        if status == options::ARCHIVED || options::entry(self.conn, Catalogue::Status, status)?.is_none() {
            let gone = "The selected project status is no longer available. Choose another status.";
            return Ok(Some(Refusal::field(RELEASE_INVALID, "projectStatus", gone)));
        }
        let mut statement = self.conn.prepare("SELECT title, description, notes, project_type, patreon_url FROM projects WHERE id = ?1")?;
        let mut rows = statement.query([project])?;
        let Some(row) = rows.next()? else {
            return Ok(Some(Refusal::field(RELEASE_INVALID, "general", "The parent project no longer exists.")));
        };
        let text = |at: usize| Ok::<_, rusqlite::Error>(row.get_ref(at)?.as_str_or_null()?.unwrap_or_default());
        let units = |at: usize| Ok::<_, rusqlite::Error>(utf16_units(text(at)?));
        let link = Some(text(4)?).filter(|link| !link.is_empty());
        let title = utf16_units(js_trim(text(0)?));
        let known = options::entry(self.conn, Catalogue::ProjectType, text(3)?)?.is_some();
        let why = if title == 0 {
            "Title is required."
        } else if title > TITLE_UNITS {
            "Title must be 200 characters or fewer."
        } else if units(1)? > DESCRIPTION_UNITS {
            "Description must be 4000 characters or fewer."
        } else if units(2)? > NOTES_UNITS {
            "Notes must be 10000 characters or fewer."
        } else if !known {
            "its project type is no longer available."
        } else if link.is_some_and(|link| !weblink::valid(link)) {
            "Project link must be a valid absolute HTTP or HTTPS URL."
        } else {
            return Ok(None);
        };
        Ok(Some(Refusal::field(RELEASE_INVALID, "general", format!("The project status could not be updated: {why}"))))
    }

    /// Archives the release.
    pub fn archive_release(&self, id: i64) -> Result<Decided<Changed>, PersistenceError> {
        let Some(before) = self.release(id)? else { return Ok(Err(refused(RELEASE_NOT_FOUND))) };
        if let Some(refusal) = unchangeable(&before) {
            return Ok(Err(refusal));
        }
        self.conn.execute("UPDATE releases SET archived_at = datetime('now'), updated_at = datetime('now') WHERE id = ?1", [id])?;
        self.changed(id, before, true, true).map(Ok)
    }

    /// Deletes the release with everything of it; its project's assets stay.
    /// Told as it was.
    pub fn delete_release(&self, id: i64) -> Result<Decided<Changed>, PersistenceError> {
        let Some(before) = self.release(id)? else { return Ok(Err(refused(RELEASE_NOT_FOUND))) };
        if let Some(refusal) = unchangeable(&before) {
            return Ok(Err(refusal));
        }
        let told = self.changed(id, before, true, true)?;
        self.conn.execute("DELETE FROM releases WHERE id = ?1", [id])?;
        Ok(Ok(told))
    }

    /// The release, if its assets may change.
    fn open_selection(&self, id: i64) -> Result<Decided<Facts>, PersistenceError> {
        let Some(release) = self.release(id)? else { return Ok(Err(refused(RELEASE_NOT_FOUND))) };
        Ok(if release.archived_at.is_some() {
            Err(refused(RELEASE_ARCHIVED))
        } else if release.project_archived {
            Err(parent_archived(&release))
        } else if release.published_date.is_some() {
            Err(refused(RELEASE_PUBLISHED))
        } else {
            Ok(release)
        })
    }

    fn asset_states(&self) -> Result<States<'_>, PersistenceError> {
        Ok(States(self.conn.prepare(
            "SELECT project_id, is_present <> 0, EXISTS (SELECT 1 FROM release_assets WHERE release_id = ?1 AND asset_id = ?2)
             FROM assets WHERE id = ?2",
        )?))
    }

    /// The order after every asset the release has.
    fn next_order(&self, release: i64) -> Result<i64, PersistenceError> {
        Ok(self.conn.query_row("SELECT COALESCE(MAX(sort_order) + 1, 0) FROM release_assets WHERE release_id = ?1", [release], |row| row.get(0))?)
    }

    fn attaching(&self) -> Result<Attaching<'_>, PersistenceError> {
        Ok(Attaching(self.conn.prepare("INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES (?1, ?2, ?3, ?4)")?))
    }

    /// Gives the assets of the release the orders 0, 1, ... in the order they
    /// have.
    fn renumber(&self, release: i64) -> Result<(), PersistenceError> {
        self.conn.execute(
            "UPDATE release_assets SET sort_order = placed.place
             FROM (SELECT asset_id, ROW_NUMBER() OVER (ORDER BY sort_order ASC, asset_id ASC) - 1 AS place
                   FROM release_assets WHERE release_id = ?1) AS placed
             WHERE release_assets.release_id = ?1 AND release_assets.asset_id = placed.asset_id",
            [release],
        )?;
        Ok(())
    }

    /// Makes `selected` the release's assets. With `membership` only which
    /// they are is asked: those it has keep their role and their order among
    /// themselves, and the others follow in the order named. Otherwise each
    /// gets the role and order stated, and an asset it has that is missing
    /// and not named stays as it is.
    pub fn select_assets(&self, id: i64, selected: &[Member], membership: bool) -> Result<Decided<Membership>, PersistenceError> {
        let release = match self.open_selection(id)? {
            Ok(release) => release,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let mut named: Vec<i64> = selected.iter().map(|member| member.asset).collect();
        named.sort_unstable();
        if named.windows(2).any(|pair| pair[0] == pair[1]) {
            return Ok(Err(selection("Duplicate asset IDs are not allowed.")));
        }
        let mut last = None;
        let mut states = self.asset_states()?;
        for Member { asset, .. } in selected {
            let Some((project, present, has)) = states.of(id, *asset)? else {
                return Ok(Err(Refusal::field(ASSET_NOT_FOUND, ASSET, asset.to_string())));
            };
            if project != release.project {
                last = Some(format!("Asset {asset} does not belong to the release's project."));
            }
            if !present && !(has && project == release.project) {
                last = Some(format!("Asset {asset} is currently missing and cannot be selected."));
            }
        }
        if let Some(message) = last {
            return Ok(Err(selection(message)));
        }
        let mut done = Membership { project: release.project, ..Membership::default() };
        // What it has that is no longer selected, its own project's told.
        let dropped = "release_id = ?1 AND asset_id NOT IN (SELECT value FROM json_each(?2))
             AND (?3 OR (SELECT a.is_present <> 0 OR a.project_id <> ?4 FROM assets a WHERE a.id = asset_id))";
        let values = params![id, listed(named), membership, release.project];
        done.removed = self.conn.query_row(
            &format!("SELECT COUNT(*) FROM release_assets WHERE {dropped} AND (SELECT a.project_id FROM assets a WHERE a.id = asset_id) = ?4"),
            values,
            |row| row.get(0),
        )?;
        self.conn.execute(&format!("DELETE FROM release_assets WHERE {dropped}"), values)?;
        if membership {
            self.renumber(id)?;
        }
        let mut next = self.next_order(id)?;
        let mut role = self.conn.prepare("SELECT role FROM release_assets WHERE release_id = ?1 AND asset_id = ?2")?;
        let mut attaching = self.attaching()?;
        let mut restate = self.conn.prepare("UPDATE release_assets SET role = ?3, sort_order = ?4 WHERE release_id = ?1 AND asset_id = ?2")?;
        for member in selected {
            let had: Option<String> = role.query_row([id, member.asset], |row| row.get(0)).optional()?;
            match had {
                None if membership => {
                    attaching.attach(id, Member { asset: member.asset, role: Role::Attachment, order: next })?;
                    next += 1;
                    done.added += 1;
                }
                None => {
                    attaching.attach(id, *member)?;
                    done.added += 1;
                }
                Some(_) if membership => {}
                Some(had) => {
                    restate.execute(params![id, member.asset, member.role.name(), member.order])?;
                    if had != member.role.name() {
                        done.roles[member.role as usize] += 1;
                    }
                }
            }
        }
        done.changed = done.added + done.removed + done.roles.iter().sum::<i64>() > 0;
        Ok(Ok(done))
    }

    /// Appends present assets of `project` to its release, in the order named,
    /// as attachments. Those it has stay as they are; `once` refuses one
    /// instead.
    pub fn add_assets(&self, id: i64, project: Option<i64>, assets: &[i64], once: bool) -> Result<Decided<Membership>, PersistenceError> {
        // A release of another project is told like none.
        let Some(release) = self.release(id)?.filter(|release| project.is_none_or(|project| project == release.project)) else {
            return Ok(Err(refused(RELEASE_NOT_FOUND)));
        };
        if project.is_some()
            && let Some(refusal) = unchangeable(&release)
        {
            return Ok(Err(refusal));
        }
        if let Err(refusal) = self.open_selection(id)? {
            return Ok(Err(refusal));
        }
        let mut done = Membership { project: release.project, ..Membership::default() };
        let mut states = self.asset_states()?;
        for asset in assets {
            let Some((of, present, has)) = states.of(id, *asset)? else {
                return Ok(Err(Refusal::field(ASSET_NOT_FOUND, ASSET, asset.to_string())));
            };
            if of != release.project {
                return Ok(Err(selection(format!("Asset {asset} does not belong to the release's project."))));
            }
            if !present {
                let what = if once { "selected" } else { "added" };
                return Ok(Err(selection(format!("Asset {asset} is currently missing and cannot be {what}."))));
            }
            if once && has {
                return Ok(Err(selection(format!("Asset {asset} is already selected for this release."))));
            }
        }
        let mut order = self.next_order(id)?;
        let mut attaching = self.attaching()?;
        for asset in assets {
            if states.of(id, *asset)?.is_some_and(|(_, _, has)| has) {
                done.already += 1;
                continue;
            }
            attaching.attach(id, Member { asset: *asset, role: Role::Attachment, order })?;
            order += 1;
            done.added += 1;
        }
        done.changed = done.added > 0;
        Ok(Ok(done))
    }

    /// The project of the release, if it has the asset and may change.
    fn selected_asset(&self, id: i64, asset: i64) -> Result<Decided<(i64, bool)>, PersistenceError> {
        let release = match self.open_selection(id)? {
            Ok(release) => release,
            Err(refusal) => return Ok(Err(refusal)),
        };
        self.selected_of(&release, asset)
    }

    fn selected_of(&self, release: &Facts, asset: i64) -> Result<Decided<(i64, bool)>, PersistenceError> {
        let Some((project, present, has)) = self.asset_states()?.of(release.id, asset)? else {
            return Ok(Err(Refusal::field(ASSET_NOT_FOUND, ASSET, asset.to_string())));
        };
        Ok(if project != release.project {
            Err(selection(format!("Asset {asset} does not belong to the release's project.")))
        } else if has {
            Ok((project, present))
        } else {
            Err(selection(format!("Asset {asset} is not selected for this release.")))
        })
    }

    /// Takes one asset from the release. With `missing` only one that is
    /// gone, and the others keep their orders.
    pub fn remove_asset(&self, id: i64, asset: i64, missing: bool) -> Result<Decided<Membership>, PersistenceError> {
        let (project, present) = match self.selected_asset(id, asset)? {
            Ok(selected) => selected,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if missing && present {
            return Ok(Err(selection(format!("Asset {asset} is currently present and cannot be removed."))));
        }
        self.conn.execute("DELETE FROM release_assets WHERE release_id = ?1 AND asset_id = ?2", [id, asset])?;
        if !missing {
            self.renumber(id)?;
        }
        Ok(Ok(Membership { project, removed: 1, changed: true, ..Membership::default() }))
    }

    /// Gives one asset of the release the role named.
    pub fn set_asset_role(&self, id: i64, asset: i64, role: &str) -> Result<Decided<Membership>, PersistenceError> {
        let release = match self.open_selection(id)? {
            Ok(release) => release,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let Some(role) = Role::parse(&js_trim(role).to_lowercase()) else {
            return Ok(Err(Refusal::field(RELEASE_INVALID, "role", ROLE_MESSAGE)));
        };
        let project = match self.selected_of(&release, asset)? {
            Ok((project, _)) => project,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let changed = self.conn.execute(
            "UPDATE release_assets SET role = ?3 WHERE release_id = ?1 AND asset_id = ?2 AND role <> ?3",
            params![id, asset, role.name()],
        )? > 0;
        let mut done = Membership { project, changed, ..Membership::default() };
        done.roles[role as usize] = i64::from(changed);
        Ok(Ok(done))
    }

    /// Exchanges one asset of the release with the one before it, or after
    /// it; the first, or last, stays where it is.
    pub fn move_asset(&self, id: i64, asset: i64, up: bool) -> Result<Decided<Membership>, PersistenceError> {
        let project = match self.selected_asset(id, asset)? {
            Ok((project, _)) => project,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let neighbour: Option<i64> = self.conn.query_row(
            &format!(
                "SELECT beside FROM (SELECT ra.asset_id, {}(ra.asset_id) OVER (ORDER BY ra.sort_order ASC, ra.asset_id ASC) AS beside
                 FROM release_assets ra JOIN assets a ON a.id = ra.asset_id AND a.project_id = ?3 WHERE ra.release_id = ?1) WHERE asset_id = ?2",
                if up { "LAG" } else { "LEAD" }
            ),
            [id, asset, project],
            |row| row.get(0),
        )?;
        let Some(neighbour) = neighbour else { return Ok(Ok(Membership { project, ..Membership::default() })) };
        self.renumber(id)?;
        let mut place = self.conn.prepare("SELECT sort_order FROM release_assets WHERE release_id = ?1 AND asset_id = ?2")?;
        let (from, to): (i64, i64) = (place.query_row([id, asset], |row| row.get(0))?, place.query_row([id, neighbour], |row| row.get(0))?);
        let mut put = self.conn.prepare("UPDATE release_assets SET sort_order = ?3 WHERE release_id = ?1 AND asset_id = ?2")?;
        put.execute([id, asset, to])?;
        put.execute([id, neighbour, from])?;
        Ok(Ok(Membership { project, changed: true, ..Membership::default() }))
    }

    /// The project a new release is for, or why there can be none.
    fn open_project(&self, project: i64) -> Result<Option<Refusal>, PersistenceError> {
        let archived: Option<bool> = self
            .conn
            .query_row("SELECT archived_at IS NOT NULL OR status = 'archived' FROM projects WHERE id = ?1", [project], |row| row.get(0))
            .optional()?;
        Ok(match archived {
            None => Some(Refusal::field(PROJECT_NOT_FOUND, "projectId", "Project not found.")),
            Some(true) => Some(Refusal::field(PROJECT_ARCHIVED, "projectId", "Cannot create release for archived project.")),
            Some(false) => None,
        })
    }

    /// Creates a release of `project` from `draft`, with `assets` as its
    /// attachments in the order named if any are asked for.
    pub fn create_release(&self, project: i64, draft: &Draft, assets: Option<&[i64]>) -> Result<Decided<Created>, PersistenceError> {
        if let Some(refusal) = self.open_project(project)? {
            return Ok(Err(refusal));
        }
        if let Some(assets) = assets {
            let refuse = |field, text: String| Ok(Err(Refusal::field(ASSET_SELECTION_INVALID, field, text)));
            if assets.is_empty() {
                return refuse("assetIds", "At least one asset must be selected.".to_owned());
            }
            let mut states = self.asset_states()?;
            for asset in assets {
                match states.of(0, *asset)? {
                    None => return refuse("assets", format!("Asset {asset} not found")),
                    Some((of, ..)) if of != project => {
                        return refuse("assets", format!("Asset {asset} does not belong to the specified project."));
                    }
                    Some((_, false, _)) => return refuse("assets", format!("Asset {asset} is currently missing and cannot be selected.")),
                    Some(_) => {}
                }
            }
        }
        let dates = [draft.date.as_deref(), draft.time.as_deref(), None];
        let found = problems(&draft.title, [&draft.description, &draft.notes], dates, draft.link.as_deref());
        if !found.is_empty() {
            return Ok(Err(Refusal { code: RELEASE_INVALID, fields: found }));
        }
        if let Some(platforms) = &draft.platforms
            && let Some(refusal) = self.choosable(platforms, &[])?
        {
            return Ok(Err(refusal));
        }
        let title = js_trim(&draft.title);
        let id = self.conn.query_row(
            "INSERT INTO releases (project_id, title, description, notes, planned_date, planned_time, patreon_url)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING id",
            params![project, title, draft.description, draft.notes, draft.date, draft.date.as_ref().and(draft.time.as_ref()), draft.link],
            |row| row.get(0),
        )?;
        let mut attaching = self.attaching()?;
        for (order, asset) in (0..).zip(assets.unwrap_or_default()) {
            attaching.attach(id, Member { asset: *asset, role: Role::Attachment, order })?;
        }
        if let Some(platforms) = &draft.platforms {
            self.choose_platforms(id, platforms)?;
        }
        let assets = i64::try_from(assets.map_or(0, <[i64]>::len)).unwrap_or(i64::MAX);
        Ok(Ok(Created { id, project, title: title.to_owned(), assets }))
    }

    /// Creates a release named after a category of `project`, planned for
    /// `on` at `at`, with the category's present assets as the project's
    /// pages order them.
    pub fn create_category_release(&self, project: i64, category: i64, on: &str, at: &str) -> Result<Decided<Created>, PersistenceError> {
        if let Some(refusal) = self.open_project(project)? {
            return Ok(Err(refused(refusal.code)));
        }
        let name: Option<String> = self
            .conn
            .query_row("SELECT display_name FROM project_asset_categories WHERE id = ?1 AND project_id = ?2", [category, project], |row| row.get(0))
            .optional()?;
        let Some(name) = name else { return Ok(Err(refused(CATEGORY_NOT_FOUND))) };
        let draft = Draft {
            title: name,
            description: String::new(),
            notes: String::new(),
            undated: false,
            date: Some(on.to_owned()),
            time: Some(at.to_owned()),
            link: None,
            platforms: None,
        };
        let created = match self.create_release(project, &draft, None)? {
            Ok(created) => created,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let assets = self.conn.execute(
            "INSERT INTO release_assets (release_id, asset_id, role, sort_order)
             SELECT ?1, id, 'attachment', ROW_NUMBER() OVER (ORDER BY filename COLLATE NOCASE ASC, id ASC) - 1
             FROM assets WHERE project_id = ?2 AND category_id = ?3 AND is_present = 1",
            [created.id, project, category],
        )?;
        Ok(Ok(Created { assets: i64::try_from(assets).unwrap_or(i64::MAX), ..created }))
    }

    /// Records the release `id` as what the operation of `claims` created.
    pub fn record_created_release(&self, id: i64, claims: &Claims) -> Result<(), PersistenceError> {
        self.conn
            .execute("INSERT INTO release_creation_operations (release_id, operation_id) VALUES (?1, ?2)", params![id, claims.operation_id()])?;
        Ok(())
    }
}

/// The release `id` that `operation_id` created, while it exists, with the
/// assets it has now.
pub(super) fn created_release(conn: &rusqlite::Connection, id: i64, operation_id: &str) -> rusqlite::Result<Option<Created>> {
    conn.query_row(
        "SELECT r.id, r.project_id, r.title, (SELECT COUNT(*) FROM release_assets WHERE release_id = r.id)
         FROM releases r JOIN release_creation_operations o ON o.release_id = r.id WHERE r.id = ?1 AND o.operation_id = ?2",
        params![id, operation_id],
        |row| Ok(Created { id: row.get(0)?, project: row.get(1)?, title: row.get(2)?, assets: row.get(3)? }),
    )
    .optional()
}

#[cfg(test)]
pub(crate) mod tests;
