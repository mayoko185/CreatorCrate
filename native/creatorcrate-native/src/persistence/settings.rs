//! The application's settings: the values of `app_meta` its Settings pages
//! save, with their checks, messages and defaults; the complete Settings save;
//! and the decision whether a changed image policy needs the generated images
//! made again.
//!
//! **One decision.** A complete save ([`Write::save_settings`]) checks all it
//! was given, writes all of it and records the rebuild it makes necessary in
//! one transaction, or writes nothing. What was not submitted for a page that
//! was is the value in effect in that transaction.
//!
//! **The rebuild record** (`images.project_rebuild.v1`) is what the
//! application's rebuild worker reads and advances. Queuing one replaces the
//! record under a new run id, which ends the authority of the run before it. A
//! successor of an unfinished run compares with the policy that run began
//! from, and visits every image if that run may already have made some. No
//! image is read or made here.
//!
//! **Reads** ([`Store::browse_settings`]) tell stored values as they are, also
//! those no longer valid: a page shows them as such and nothing repairs them
//! silently.

use rusqlite::params;
use rusqlite::types::ValueRef;
use rustix::rand::{GetRandomFlags, getrandom};
use serde_json::Value;

use super::category::management::{MAX_SAFE_INTEGER, validate_directory_slug};
use super::creation::{Decided, FieldMessage, Refusal, TagRow};
use super::defaults::{Page, Submitted, Values};
use super::records::Write;
use super::{PersistenceError, Store};
use crate::reads::snapshot::{Halt, Snapshot};

pub const CLOCK_FORMAT_KEY: &str = "display.clock_format";
pub const NOTE_REVISIONS_KEY: &str = "notes.revision_retention_count";
pub const NSFW_FILTER_KEY: &str = "nsfw_filter.enabled";
pub const OPEN_LOCALLY_KEY: &str = "open_locally.windows_projects_path";
pub const BROWSER_DEFAULT_KEY: &str = "asset_browser.default_category";
pub const PREVIEW_CATEGORY_KEY: &str = "preview.default_category";
/// When the application's own project scans were last completed.
pub const SCANS_COMPLETED_KEY: &str = "auto_scan.last_completed_at";
/// When they are next due.
pub const SCANS_NEXT_KEY: &str = "auto_scan.next_scheduled_at";
/// The record of the generated-image rebuild.
pub const REBUILD_KEY: &str = "images.project_rebuild.v1";

/// What is stored for no preview category: no directory slug has this form.
const PREVIEW_DISABLED: &str = "__disabled__";
const NSFW_TAG: &str = "NSFW";
pub(super) const DEFAULT_NOTE_REVISIONS: i64 = 10;

/// Values of the complete save that cannot be saved, by field.
pub const INVALID: &str = "SETTINGS_INVALID";
/// The number of note revisions to keep cannot be saved.
pub const NOTE_REVISIONS_INVALID: &str = "INVALID_REVISION_RETENTION";
/// A single setting's value cannot be saved.
pub const VALUE_INVALID: &str = "SETTING_INVALID";

/// The largest rebuild record read: the worker keeps at most eight short
/// failures in it.
const RECORD_BYTES: usize = 64 * 1024;
/// What a complete save holds at most beside its request: the record read and
/// decoded, and the record written.
pub const WORKING_BYTES: u64 = 8 * RECORD_BYTES as u64;
/// The most fields a refusal of the complete save names: every option of the
/// pages it saves, the clock format and the image policy.
pub const FIELDS: usize = 16;

/// The records of the settings reads, after the option reads' own.
pub mod tag {
    /// A stored setting: key, value. A text longer than one piece is
    /// continued by [`PIECE`] records, here and below.
    pub const SETTING: u8 = 50;
    /// A value the subject project has of its own: page, option, value.
    pub const PROJECT_VALUE: u8 = 51;
    /// Whose values the subject project uses for a page: page, scope.
    pub const PROJECT_SCOPE: u8 = 52;
    /// The subject project's asset browser preference: mode, category.
    pub const PREFERENCE: u8 = 53;
    /// A default category, in their order: id, name, position, enabled,
    /// created, updated, directory slug.
    pub const CATEGORY: u8 = 54;
    /// More of the last text of the record before it.
    pub const PIECE: u8 = 55;
}

/// How an image setting is chosen.
enum Choice {
    Format(&'static [&'static str]),
    Number(i64, i64),
}

struct ImageSetting {
    name: &'static str,
    key: &'static str,
    choice: Choice,
    default: &'static str,
}

/// The settings of the image policy, in the order they are submitted in.
static IMAGE_SETTINGS: [ImageSetting; IMAGES] = [
    ImageSetting { name: "thumbnailFormat", key: "images.thumbnail.format", choice: Choice::Format(&["webp", "png"]), default: "webp" },
    ImageSetting { name: "thumbnailWebpQuality", key: "images.thumbnail.webp_quality", choice: Choice::Number(1, 95), default: "80" },
    ImageSetting { name: "thumbnailMaxDimension", key: "images.thumbnail.max_dimension", choice: Choice::Number(64, 512), default: "256" },
    ImageSetting {
        name: "previewFormat",
        key: "images.preview.format",
        choice: Choice::Format(&["webp", "png", "original"]),
        default: "webp",
    },
    ImageSetting { name: "previewWebpQuality", key: "images.preview.webp_quality", choice: Choice::Number(1, 95), default: "90" },
    ImageSetting { name: "previewMaxDimension", key: "images.preview.max_dimension", choice: Choice::Number(320, 2560), default: "1600" },
];
pub const IMAGES: usize = 6;

/// The names of the image settings, in their order.
pub fn image_settings() -> [&'static str; IMAGES] {
    std::array::from_fn(|at| IMAGE_SETTINGS[at].name)
}

impl ImageSetting {
    /// `text` as it is stored, if the setting can have it.
    fn accepts(&self, text: &str) -> Option<String> {
        match self.choice {
            Choice::Format(formats) => formats.contains(&text).then(|| text.to_owned()),
            Choice::Number(least, most) => {
                let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
                // More digits than any number in range has, but for zeros.
                let number: i64 = digits.then(|| text.trim_start_matches('0')).filter(|text| text.len() < 16)?.parse().ok()?;
                (least..=most).contains(&number).then(|| number.to_string())
            }
        }
    }

    fn message(&self) -> String {
        match self.choice {
            Choice::Format(formats) => {
                let kind = if self.name.starts_with("thumbnail") { "Thumbnail" } else { "Preview" };
                format!("{kind} format must be {}.", formats.join(", "))
            }
            Choice::Number(least, most) => {
                let kind = if self.name.ends_with("Quality") { "WebP quality" } else { "Maximum dimension" };
                format!("{kind} must be an integer from {least} to {most}.")
            }
        }
    }
}

/// One kind of generated image, as it is made.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Rendition {
    format: String,
    quality: i64,
    dimension: i64,
}

/// The image policy.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Policy {
    thumbnail: Rendition,
    preview: Rendition,
}

impl Policy {
    fn of(values: &[String; IMAGES]) -> Policy {
        let number = |at: usize| values[at].parse().unwrap_or(0);
        Policy {
            thumbnail: Rendition { format: values[0].clone(), quality: number(1), dimension: number(2) },
            preview: Rendition { format: values[3].clone(), quality: number(4), dimension: number(5) },
        }
    }

    /// A policy the rebuild record holds, if it is one.
    fn recorded(value: &Value) -> Option<Policy> {
        let mut values = <[String; IMAGES]>::default();
        for (at, setting) in IMAGE_SETTINGS.iter().enumerate() {
            let group = if at < 3 { "thumbnail" } else { "preview" };
            let member = value.get(group)?.get(["format", "webpQuality", "maxDimension"][at % 3])?;
            let text = match setting.choice {
                Choice::Format(_) => member.as_str()?.to_owned(),
                Choice::Number(..) => member.as_i64()?.to_string(),
            };
            values[at] = setting.accepts(&text)?;
        }
        Some(Policy::of(&values))
    }

    /// As the application serializes it: its worker compares the text.
    fn json(&self) -> String {
        let one = |rendition: &Rendition| {
            format!(
                r#"{{"format":"{}","webpQuality":{},"maxDimension":{}}}"#,
                rendition.format, rendition.quality, rendition.dimension
            )
        };
        format!(r#"{{"thumbnail":{},"preview":{}}}"#, one(&self.thumbnail), one(&self.preview))
    }

    fn thumbnail_made(&self) -> (&str, i64, Option<i64>) {
        let Rendition { format, quality, dimension } = &self.thumbnail;
        (format, *dimension, (format == "webp").then_some(*quality))
    }

    /// How the preview of a source is made, or `None` where the original is
    /// shown instead: PNG previews of animated sources are WebP, and a Krita
    /// document, which no browser shows, always has one.
    fn preview_made(&self, source: Source) -> Option<(&str, i64, Option<i64>, bool)> {
        let Rendition { format, quality, dimension } = &self.preview;
        if format == "original" {
            return (source == Source::Krita).then_some(("webp", 1600, Some(90), false));
        }
        let exception = format == "png" && source == Source::Animated;
        let made = if exception { "webp" } else { format.as_str() };
        Some((made, *dimension, (made == "webp").then_some(*quality), exception))
    }

    /// Whether images made under `self` are not those `target` asks for.
    fn differs_from(&self, target: &Policy) -> bool {
        self.thumbnail_made() != target.thumbnail_made()
            || [Source::Still, Source::Animated, Source::Krita]
                .into_iter()
                .any(|source| target.preview_made(source).is_some() && self.preview_made(source) != target.preview_made(source))
    }
}

/// The sources whose previews are made differently.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Still,
    Animated,
    Krita,
}

/// The images a rebuild visits: present, of a project with a directory, and
/// of a kind that has previews.
const REBUILT: &str = "a.is_present = 1 AND p.project_dir IS NOT NULL AND p.project_dir <> ''
    AND ((LOWER(a.extension) = 'png' AND LOWER(a.mime_type) = 'image/png'
        OR LOWER(a.extension) IN ('jpg', 'jpeg') AND LOWER(a.mime_type) = 'image/jpeg'
        OR LOWER(a.extension) = 'webp' AND LOWER(a.mime_type) = 'image/webp'
        OR LOWER(a.extension) = 'gif' AND LOWER(a.mime_type) = 'image/gif'
        OR LOWER(a.extension) IN ('kra', 'krz') AND LOWER(a.mime_type) = 'application/x-krita')
      OR LOWER(a.extension) IN ('cbz', 'cbr', 'cb7'))";

/// A complete Settings save.
#[derive(Debug)]
pub struct Settings {
    /// The pages submitted, each with the options submitted for it.
    pub pages: Vec<(Page, Values)>,
    /// The image policy, if any of it was submitted.
    pub images: Option<[Option<Submitted>; IMAGES]>,
    pub clock_format: Option<Submitted>,
    pub note_revisions: Option<Submitted>,
    /// Whether this installation makes generated images: without them no
    /// rebuild is recorded.
    pub rebuilds: bool,
}

/// The timing of the application's own project scans, as it is recorded:
/// what is `None` stays as it is, and `Some(None)` is recorded as none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanTiming {
    pub last_completed: Option<Option<String>>,
    pub next_scheduled: Option<Option<String>>,
}

/// What a complete save changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsSaved {
    /// How many values of each part are others than before; of the parts that
    /// changed.
    pub changed: Vec<(&'static str, i64)>,
    pub rebuild_queued: bool,
}

fn text(submitted: &Submitted) -> Option<&str> {
    match submitted {
        Submitted::One(text) => Some(text),
        _ => None,
    }
}

/// A positive safe integer in its canonical form.
pub(super) fn revisions(text: &str) -> Option<i64> {
    let canonical = text.bytes().all(|b| b.is_ascii_digit()) && !text.starts_with('0');
    text.parse::<i64>().ok().filter(|count| canonical && (1..=MAX_SAFE_INTEGER).contains(count))
}

fn clock_format(text: &str) -> Option<&str> {
    matches!(text, "12h" | "24h").then_some(text)
}

fn separator(c: char) -> bool {
    matches!(c, '\\' | '/')
}

/// A submitted folder of Windows, as it is stored, or why it cannot be one.
/// Only its form is checked: this machine cannot tell whether it exists.
fn windows_folder(submitted: &str) -> Result<String, &'static str> {
    let bytes = submitted.as_bytes();
    let at = |index: usize| bytes.get(index).copied().unwrap_or(0);
    let separates = |index: usize| matches!(at(index), b'\\' | b'/');
    if submitted.is_empty() {
        return Err("Windows projects path is required.");
    }
    if submitted.contains('\0') {
        return Err("Windows projects path must not contain a null byte.");
    }
    if submitted.chars().any(|c| c.is_ascii_control()) {
        return Err("Windows projects path must not contain control characters.");
    }
    if separates(0) && matches!(at(1), b'.' | b'?') && separates(2) {
        return Err("Windows projects path must not use a device prefix.");
    }
    if submitted.starts_with("\\\\") || submitted.starts_with("//") {
        return Err("Windows projects path must not be a UNC path.");
    }
    if !(at(0).is_ascii_alphabetic() && at(1) == b':' && separates(2)) {
        return Err("Windows projects path must be an absolute Windows drive path.");
    }
    if submitted.split(separator).any(|segment| matches!(segment, "." | "..")) {
        return Err("Windows projects path must not contain traversal segments.");
    }
    // The first segment is the drive; a colon in any other names a stream.
    if submitted.split(separator).skip(1).any(|segment| segment.contains(':')) {
        return Err("Windows projects path must not contain alternate data stream syntax.");
    }
    let folder = submitted.trim_end_matches(separator).replace('/', "\\");
    if folder.len() == 2 {
        return Err("Windows projects path must not be the drive root.");
    }
    Ok(folder)
}

/// A random id in the application's form (UUID version 4).
pub(super) fn random_id() -> Result<String, PersistenceError> {
    let mut bytes = [0u8; 16];
    if getrandom(&mut bytes, GetRandomFlags::empty()) != Ok(bytes.len()) {
        return Err(PersistenceError::Conflict("no random id could be made".to_owned()));
    }
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}

/// A run to record.
struct Run<'a> {
    mode: &'static str,
    previous: Option<&'a Policy>,
    target: &'a Policy,
    reconcile_all: bool,
}

impl Write<'_> {
    /// The image settings in effect: each stored one, or its default while it
    /// is none or not valid.
    fn image_values(&self) -> Result<[String; IMAGES], PersistenceError> {
        let mut values = <[String; IMAGES]>::default();
        for (value, setting) in values.iter_mut().zip(&IMAGE_SETTINGS) {
            let stored = self.meta(setting.key)?;
            *value = stored.and_then(|stored| setting.accepts(&stored)).unwrap_or_else(|| setting.default.to_owned());
        }
        Ok(values)
    }

    fn record_run(&self, run: &Run<'_>) -> Result<(), PersistenceError> {
        let (total, upper): (i64, i64) = self.conn.query_row(
            &format!("SELECT COUNT(*), COALESCE(MAX(a.id), 0) FROM assets a JOIN projects p ON p.id = a.project_id WHERE {REBUILT}"),
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let record = format!(
            r#"{{"version":1,"runId":"{}","mode":"{}","phase":"queued","previousPolicy":{},"targetPolicy":{},"reconcileAll":{},"cursor":0,"upperBound":{upper},"total":{total},"attempted":0,"succeeded":0,"failed":0,"skipped":0,"failures":[]}}"#,
            random_id()?,
            run.mode,
            run.previous.map_or_else(|| "null".to_owned(), Policy::json),
            run.target.json(),
            run.reconcile_all,
        );
        self.set_meta(REBUILD_KEY, &record)
    }

    /// The rebuild record; one that is not a record fails the transaction.
    fn rebuild_record(&self) -> Result<Option<Value>, PersistenceError> {
        let Some(stored) = self.meta(REBUILD_KEY)? else { return Ok(None) };
        let record: Option<Value> = if stored.len() > RECORD_BYTES { None } else { serde_json::from_str(&stored).ok() };
        record
            .filter(|record| record.is_object() && record["version"].as_f64() == Some(1.0))
            .map(Some)
            .ok_or_else(|| PersistenceError::Conflict("the generated-image rebuild record is invalid".to_owned()))
    }

    /// Records the rebuild that changing the policy from `previous` to
    /// `target` makes necessary; whether there is one.
    fn queue_changed_policy(&self, previous: &Policy, target: &Policy) -> Result<bool, PersistenceError> {
        let prior = self.rebuild_record()?;
        let number = |record: &Value, name: &str| record[name].as_f64().unwrap_or(0.0);
        let automatic = |record: &Value| record["mode"] == "automatic";
        let unfinished = prior.as_ref().filter(|record| match record["phase"].as_str() {
            Some("queued" | "running") => true,
            Some("failed") => automatic(record) && number(record, "cursor") < number(record, "upperBound"),
            _ => false,
        });
        let Some(prior) = unfinished else {
            if !previous.differs_from(target) {
                return Ok(false);
            }
            self.record_run(&Run { mode: "automatic", previous: Some(previous), target, reconcile_all: false })?;
            return Ok(true);
        };
        // Images already made by a manual run are not of the policy before it.
        let baseline = if automatic(prior) { Policy::recorded(&prior["previousPolicy"]) } else { Some(previous.clone()) };
        let started = prior["phase"] != "queued"
            || prior["reconcileAll"] == true
            || prior["started"] == true
            || number(prior, "cursor") > 0.0
            || baseline.is_none();
        self.record_run(&Run { mode: "automatic", previous: baseline.as_ref(), target, reconcile_all: started })?;
        Ok(true)
    }

    /// Records a rebuild of every image under the policy in effect.
    pub fn queue_rebuild(&self) -> Result<Decided<()>, PersistenceError> {
        let policy = Policy::of(&self.image_values()?);
        self.record_run(&Run { mode: "manual", previous: None, target: &policy, reconcile_all: false })?;
        Ok(Ok(()))
    }

    /// The complete Settings save (see the module documentation).
    pub fn save_settings(&self, settings: &Settings) -> Result<Decided<SettingsSaved>, PersistenceError> {
        let mut refusal = Refusal::code(INVALID);
        let mut pages = Vec::with_capacity(settings.pages.len());
        for (page, values) in &settings.pages {
            match self.checked(*page, values, true)? {
                Ok(checked) => pages.push((*page, checked)),
                Err(refused) => refusal.fields.extend(refused.fields),
            }
        }
        let previous = self.image_values()?;
        let mut images = settings.images.as_ref().map(|_| previous.clone());
        if let (Some(images), Some(submitted)) = (images.as_mut(), settings.images.as_ref()) {
            for ((value, submitted), setting) in images.iter_mut().zip(submitted).zip(&IMAGE_SETTINGS) {
                let Some(submitted) = submitted else { continue };
                match text(submitted).and_then(|text| setting.accepts(text)) {
                    Some(accepted) => *value = accepted,
                    None => refusal.fields.push(FieldMessage { field: setting.name, message: setting.message() }),
                }
            }
        }
        let clock = settings.clock_format.as_ref().map(|submitted| text(submitted).and_then(clock_format));
        if clock == Some(None) {
            refusal.fields.push(FieldMessage { field: "clockFormat", message: "Clock format must be 12h or 24h.".to_owned() });
        }
        if !refusal.fields.is_empty() {
            return Ok(Err(refusal));
        }

        let mut saved = SettingsSaved::default();
        let mut changed = |part: &'static str, count: i64| {
            if count > 0 {
                saved.changed.push((part, count));
            }
        };
        if let Some(submitted) = &settings.note_revisions {
            let stored = self.meta(NOTE_REVISIONS_KEY)?;
            let before = stored.as_deref().map_or(Some(DEFAULT_NOTE_REVISIONS), revisions);
            let (Some(count), Some(before)) = (text(submitted).and_then(revisions), before) else {
                let message = "Revision retention must be a positive safe integer.";
                return Ok(Err(Refusal::field(NOTE_REVISIONS_INVALID, "revisionRetention", message)));
            };
            self.set_meta(NOTE_REVISIONS_KEY, &count.to_string())?;
            changed("notes", i64::from(count != before));
        }
        if let Some(Some(format)) = clock {
            changed("display", i64::from(self.change_meta(CLOCK_FORMAT_KEY, format, Some("24h"))?));
        }
        let mut rebuild_queued = false;
        if let Some(images) = &images {
            for (value, setting) in images.iter().zip(&IMAGE_SETTINGS) {
                self.set_meta(setting.key, value)?;
            }
            let count = images.iter().zip(&previous).filter(|(now, before)| now != before).count();
            changed("images", i64::try_from(count).unwrap_or(i64::MAX));
            if count > 0 && settings.rebuilds {
                rebuild_queued = self.queue_changed_policy(&Policy::of(&previous), &Policy::of(images))?;
            }
        }
        for (page, values) in &pages {
            self.outdate(*page)?;
            changed(page.name(), self.store_page(*page, values)?);
        }
        saved.rebuild_queued = rebuild_queued;
        Ok(Ok(saved))
    }

    /// Turns the NSFW filter on or off: whether that changed it, and the tag
    /// it is about, if turning it on created that.
    pub fn set_nsfw_filter(&self, enabled: bool) -> Result<Decided<(bool, Option<TagRow>)>, PersistenceError> {
        let mut created = None;
        if enabled {
            match self.ensure_tag(NSFW_TAG)? {
                Ok((tag, new)) => created = new.then_some(tag),
                Err(refusal) => return Ok(Err(refusal)),
            }
        }
        Ok(Ok((self.change_meta(NSFW_FILTER_KEY, if enabled { "1" } else { "0" }, Some("0"))?, created)))
    }

    /// Stores the Windows folder the projects are in as other machines see it,
    /// or that there is none; whether that changed it.
    pub fn set_open_locally(&self, folder: Option<&str>) -> Result<Decided<bool>, PersistenceError> {
        let Some(folder) = folder else {
            let configured = self.meta(OPEN_LOCALLY_KEY)?.is_some_and(|stored| !stored.is_empty());
            if configured {
                self.set_meta(OPEN_LOCALLY_KEY, "")?;
            }
            return Ok(Ok(configured));
        };
        match windows_folder(folder) {
            Ok(folder) => Ok(Ok(self.change_meta(OPEN_LOCALLY_KEY, &folder, None)?)),
            Err(message) => Ok(Err(Refusal::field(VALUE_INVALID, "windowsProjectsPath", message))),
        }
    }

    /// The category every project's assets open with, unless it has its own:
    /// `all` or the slug of an enabled default category. Whether that changed
    /// it.
    pub fn set_browser_default(&self, value: &str) -> Result<Decided<bool>, PersistenceError> {
        if value != "all" {
            let refused = |message| Ok(Err(Refusal::field(VALUE_INVALID, "value", message)));
            match self.enabled_default(value)? {
                Some(true) => {}
                Some(false) => return refused("The selected global category is disabled."),
                None => return refused("Global preference must be all or an enabled global category slug."),
            }
        }
        Ok(Ok(self.change_meta(BROWSER_DEFAULT_KEY, value, Some("all"))?))
    }

    /// The category whose newest image a scan takes for a project's preview:
    /// disabled, or the slug of an enabled default category. Whether that
    /// changed it.
    pub fn set_preview_category(&self, value: &str) -> Result<Decided<bool>, PersistenceError> {
        if value != PREVIEW_DISABLED {
            let refused = |message| Ok(Err(Refusal::field(VALUE_INVALID, "value", message)));
            match self.enabled_default(value)? {
                Some(true) => {}
                Some(false) => return refused("The selected preview category is disabled."),
                None => return refused("Preview category must be Disabled or an enabled global category slug."),
            }
        }
        Ok(Ok(self.change_meta(PREVIEW_CATEGORY_KEY, value, Some(PREVIEW_DISABLED))?))
    }

    /// Records the timing of the application's own project scans.
    pub fn record_scan_timing(&self, timing: &ScanTiming) -> Result<(), PersistenceError> {
        for (key, value) in [(SCANS_COMPLETED_KEY, &timing.last_completed), (SCANS_NEXT_KEY, &timing.next_scheduled)] {
            match value {
                None => {}
                Some(Some(instant)) => self.set_meta(key, instant)?,
                Some(None) => {
                    self.conn.execute("DELETE FROM app_meta WHERE key = ?1", [key])?;
                }
            }
        }
        Ok(())
    }

    /// Whether the default category `slug` is enabled; `None` without one.
    fn enabled_default(&self, slug: &str) -> Result<Option<bool>, PersistenceError> {
        if validate_directory_slug(slug).is_some() {
            return Ok(None);
        }
        let mut statement =
            self.conn.prepare("SELECT enabled FROM asset_category_defaults WHERE directory_slug = ?1 COLLATE BINARY LIMIT 1")?;
        let mut rows = statement.query([slug])?;
        Ok(rows.next()?.map(|row| row.get(0)).transpose()?)
    }
}

/// The most bytes of one piece of a text: escaped, it stays within a record.
const PIECE_BYTES: usize = 8 * 1024;

/// Writes the record `[kind, items..., text]`, `text` continued in pieces.
fn pieces(out: &mut Snapshot<'_>, kind: u8, items: &[ValueRef<'_>], text: &str) -> Result<(), Halt> {
    let mut rest = text;
    let mut first = true;
    loop {
        let mut end = rest.len().min(PIECE_BYTES);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (piece, more) = rest.split_at(end);
        let piece = ValueRef::Text(piece.as_bytes());
        if first {
            out.values(kind, items.len() + 1, |at| Ok(items.get(at).copied().unwrap_or(piece)))?;
        } else {
            out.values(tag::PIECE, 1, |_| Ok(piece))?;
        }
        if more.is_empty() {
            return Ok(());
        }
        (rest, first) = (more, false);
    }
}

impl Store {
    fn browse_values(&self, out: &mut Snapshot<'_>, keys: impl Iterator<Item = &'static str>) -> Result<(), Halt> {
        let mut statement = self.conn.prepare("SELECT value FROM app_meta WHERE key = ?1")?;
        for key in keys {
            let mut rows = statement.query([key])?;
            if let Some(row) = rows.next()? {
                pieces(out, tag::SETTING, &[ValueRef::Text(key.as_bytes())], row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?)?;
            }
        }
        Ok(())
    }

    /// Every stored setting and page default, the generations of the pages,
    /// the release signatures, the settings of Social Preparation, the timing
    /// of the application's own project scans, the
    /// default categories and, for `project`, the page defaults it has of
    /// its own, whose it uses and its asset browser preference.
    pub fn browse_settings(&self, out: &mut Snapshot<'_>, project: Option<i64>) -> Result<(), Halt> {
        let pages = Page::EVERY.into_iter().flat_map(|page| page.definitions().iter().map(|definition| definition.key));
        let generations = Page::EVERY.into_iter().filter_map(Page::generation_key);
        let single = [
            CLOCK_FORMAT_KEY,
            NOTE_REVISIONS_KEY,
            NSFW_FILTER_KEY,
            OPEN_LOCALLY_KEY,
            BROWSER_DEFAULT_KEY,
            PREVIEW_CATEGORY_KEY,
            SCANS_COMPLETED_KEY,
            SCANS_NEXT_KEY,
        ];
        let images = IMAGE_SETTINGS.iter().map(|setting| setting.key);
        let releases = [super::signatures::SIGNATURES_KEY, super::social_prep::ENABLED_KEY, super::social_prep::PLATFORMS_KEY];
        self.browse_values(out, pages.chain(generations).chain(single).chain(images).chain(releases))?;

        let mut statement = self.conn.prepare(
            "SELECT id, display_name, display_order, enabled, created_at, updated_at, directory_slug
             FROM asset_category_defaults ORDER BY display_order ASC, id ASC",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let items = [row.get_ref(0)?, row.get_ref(1)?, row.get_ref(2)?, row.get_ref(3)?, row.get_ref(4)?, row.get_ref(5)?];
            pieces(out, tag::CATEGORY, &items, row.get_ref(6)?.as_str().map_err(rusqlite::Error::from)?)?;
        }

        let Some(project) = project else { return Ok(()) };
        let mut statement = self
            .conn
            .prepare("SELECT page_key, option_key, value FROM project_page_defaults WHERE project_id = ?1 ORDER BY page_key, option_key")?;
        let mut rows = statement.query([project])?;
        while let Some(row) = rows.next()? {
            let items = [row.get_ref(0)?, row.get_ref(1)?];
            pieces(out, tag::PROJECT_VALUE, &items, row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?)?;
        }
        for (kind, sql) in [
            (tag::PROJECT_SCOPE, "SELECT page_key, active_scope FROM project_page_default_scopes WHERE project_id = ?1 ORDER BY page_key"),
            (
                tag::PREFERENCE,
                "SELECT default_category_mode, default_category_id FROM project_asset_browser_preferences WHERE project_id = ?1",
            ),
        ] {
            let mut statement = self.conn.prepare(sql)?;
            let mut rows = statement.query(params![project])?;
            while let Some(row) = rows.next()? {
                out.row(kind, row)?;
            }
        }
        Ok(())
    }

    /// The record of the generated-image rebuild, as it is stored.
    pub fn browse_rebuild(&self, out: &mut Snapshot<'_>) -> Result<(), Halt> {
        self.browse_values(out, [REBUILD_KEY].into_iter())
    }
}

#[cfg(test)]
mod tests;
