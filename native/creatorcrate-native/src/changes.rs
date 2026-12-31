//! Changes of the application's catalogue that concern its database alone:
//! archiving a project, the tag catalogue and the tags of projects and
//! assets, the Project option catalogues, the settings and saved page
//! defaults, the default asset categories, the processing presets, the
//! Watermark names, default and scale maps, the Books, Chapters and Pages of
//! the Notes, their orders, revisions and deletion, what a Book previews, its
//! cover and a project's primary image as far as the database alone decides
//! them, the removal of the records of a project's missing assets, the import
//! of whole Books that brings no cover of its own (`crate::covers`), the releases with their assets, platforms, schedule and publication, the
//! release signatures, the settings of Social Preparation, the preferences of
//! release notifications and the result of a test of one, the clearing of the
//! application's log, and the keyed
//! creation of a tag, an option, a default category, a preset, an imported
//! bundle of presets, a Book, a Chapter, a Page, a release, a signature or a
//! preparation. One gated continuation job kind,
//! [`KIND`], whose specification names one business operation ([`Request`]);
//! the decisions are those of `persistence::tagging`, `options`, `settings`,
//! `defaults`, `default_categories`, `presets`, `watermarks`, `books`,
//! `notes`, `previews`, `covers`, `primary_images`, `missing`, `transfer`, `releases`, `signatures`,
//! `social_prep`, `notifications`, `logs` and `creation`, each one short transaction of
//! the session's write owner.
//!
//! **No physical authority.** The job is phased and takes no footprint, so it
//! holds up no other job and the engine refuses it every physical call. A
//! project is archived, and its records are changed, while its storage is
//! unavailable.
//!
//! **Keyed creation.** A `create` carries a verified ticket's claims, the
//! payload fingerprint and the typed intent. It is accepted only as exactly
//! what its request's own authority bound ([`CreationBinding`]): the ticket
//! that authority verified for the owner it derived, and the canonical
//! encoding of the intent ([`Intent::canonical`]) it derived the fingerprint
//! from. A further type needs its [`Kind`], its [`Intent`] and what creates
//! it; admission, receipts, replay, discovery and closing are shared. What a
//! delivery needs beside its intent, and what differs with each (when a
//! category's release is planned, the launch of a preparation), is its
//! [`Delivery`]: no part of the intent, never compared, and of a launch only
//! the digest.
//!
//! **Lost confirmations.** A change with a record of its own effect may be
//! attempted again after a commit whose confirmation was lost: a keyed
//! creation finds its receipt, and a tag that must exist is found existing.
//! No other change has one, so its uncertainty is reported at once
//! (`uncertain`) and it is never repeated: it can neither apply twice nor
//! overwrite a later change, and no later read is taken as evidence of it.
//!
//! **Delivery.** The retained result ([`summary`]) tells a committed decision,
//! a definitive refusal with its field messages, a failure known not to have
//! committed and an uncertain commit apart. It holds at most one record, and
//! nothing that has no small bound: a client reads a preset's settings, a
//! batch's presets and a scale map's definition. Only two grow: that of an
//! import with what was submitted, by one bit for each association and the ids
//! of each Book, and that of the removal of missing assets with their ids. Each
//! fits one reply, and keeps its own part of the job's reservation for as long
//! as the job's record does ([`Received`], [`Cleared`]).
//!
//! **Accounting.** The job reserves, before its first transaction, what its
//! request and its transactions hold at their largest ([`FIXED_BYTES`],
//! `Request::held_bytes`). The deletion of a Page that can be undone, and its
//! Undo, also hold a snapshot, whose size only the database tells: a first
//! transaction measures it, then the job gives back what it holds and waits
//! for that and the snapshot at once, so that two such jobs never wait for
//! each other. One that could never be held is refused, nothing written. The
//! release signatures and what is stored of release notifications, each a
//! document of any length, are measured likewise, and so are the records of a
//! project's missing assets with the paths native work protects in it.
//!
//! **Notifications.** A change of a release's schedule or standing, and the
//! archiving of a project, cancels in its own transaction what is queued of
//! notices it makes stale. That is only the sooner: every notice is checked
//! again before it is sent, so nothing about it keeps the change from being
//! made.
//!
//! **Whose deletion.** What a specification says of the owner of a deleted
//! Page is used only if it is the owner the request's own authority derived.
//!
//! [`CreationBinding`]: crate::authentication::admission::CreationBinding

use std::fmt;
use std::sync::Arc;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::jobs::{
    Bound, Class, Completion, Continuation, Decision, Declared, Disposition, Execution, Identity, Need, Next, Reservation,
    Resource, Retained, SpecificationAuthority, Wait, WriteClass, WriteOutcome, Written,
};
use crate::persistence::PersistenceError;
use crate::persistence::category::ledger::{Capability, Fingerprint, ROW_TEXT_BYTES};
use crate::persistence::category::management::{self, MAX_SAFE_INTEGER, PreferenceValue};
use crate::persistence::creation::{self, Admission, Catalogue, Claims, Decided, Entity, FieldMessage, Kind, Refusal, Resolved, Settled};
use crate::persistence::defaults::{Page, Scope, Submitted, Values};
use crate::persistence::records::Write;
use crate::persistence::settings::{IMAGES, Settings};
use crate::persistence::books::{Item, Ordered};
use crate::persistence::covers::{Selected, Source};
use crate::persistence::notes::{self, Container, Ids, Place, undo};
use crate::persistence::previews::{self, Previews};
use crate::persistence::releases::{self, Draft, Edit, Given, Member, Rescheduling, Role};
use crate::persistence::social_prep::Launch;
use crate::persistence::transfer::{Import, Imported};
use crate::persistence::notifications::settings::{self as notifying, CHANNELS, Submitted as Preferences};
use crate::persistence::notifications::schedule::{Scope as Notices, valid_zone};
use crate::persistence::notifications::{Latest, Measured, STALE_GENERATION, Sent};
use crate::persistence::{default_categories, defaults, missing, now_ms, options, presets as stored, settings, signatures, tagging, watermarks};
use crate::presets::{self, Type};
use crate::recovery::job::Composition;
use crate::specification::json::{self, Node};

/// The job kind, and the key of its retained result's summary.
pub const KIND: &str = "catalogue_change";
/// The one engine label its jobs are submitted under: a phased job takes no
/// grant, so it excludes nothing.
pub const GRANT: &str = "catalogue-change";

/// The most UTF-8 bytes of the names a decision reports or repeats: a tag's
/// or an option's name of 100 UTF-16 units, at most three bytes each, whose
/// lower case may take twice as many; and an option's value, whose longest
/// replacement of one unit is under 16, or a category's slug as far as it is
/// told, or a preset's name or a Book's, a Chapter's or a Page's title of 200
/// units, whose two times are among the shorter texts.
const NAME_BYTES: usize = 300;
const NORMALIZED_BYTES: usize = 2 * NAME_BYTES;
const VALUE_BYTES: usize = 1600;
const DETAIL_BYTES: usize = 512;
const STATEMENT_BYTES: usize = 1024;
/// A refusal's fields, in storage that may have grown to twice them, and
/// their messages.
const FIELDS: usize = 2 * settings::FIELDS;
const MESSAGE_BYTES: usize = 128;
/// The names of what a change of saved defaults or settings was about.
const PARTS_BYTES: usize = 2 * defaults::OPTIONS * size_of::<(&str, i64)>();
const _: () = assert!(default_categories::SLUG_BYTES <= VALUE_BYTES);
/// The most times what a change reads is measured before it, changed by
/// others each time, is left as it is.
const MEASURES: u8 = 8;
/// By how much the release signatures may grow after they were measured.
const SIGNATURES_SLACK: u64 = 64 * 1024;
/// Likewise a document of the release notifications.
const NOTIFYING_SLACK: u64 = 4 * 1024;
/// The longest notification settings read to cancel what a change makes stale:
/// many times what their fields can hold.
const NOTIFYING_COVERED: u64 = 8 * 1024;
/// What a decision about a release holds: its record without its texts, before
/// and after, as decided and as told, and a stored link that is told.
const RELEASE_BYTES: u64 = 4 * (2 * allocated(NAME_BYTES * 2) + 8 * allocated(64)) + 2 * allocated(releases::LINK_BYTES);
/// What a Page's text takes: itself, bound in SQLite, and in its row.
const TEXT_COPIES: u64 = 3;
/// What normalizing one preset holds beside its text: the settings a preset
/// has without saying so, as a list and as text, and formatted numbers.
const SETTINGS_BYTES: u64 = 16 * 1024;
/// And at most for each byte of its text, whose shortest number may be
/// written in 22: one normalized preset, or a scale map's entries. Of an
/// import, the ids and names of its presets too, whose shortest is 32 bytes.
const SETTINGS_PER_BYTE: u64 = 24;

const fn allocated(bytes: usize) -> u64 {
    if bytes == 0 { 0 } else { bytes as u64 + crate::specification::ALLOCATION_OVERHEAD }
}

const fn row_bytes() -> u64 {
    let mut total = 0;
    let mut index = 0;
    while index < ROW_TEXT_BYTES.len() {
        total += allocated(ROW_TEXT_BYTES[index]);
        index += 1;
    }
    total
}

/// What a job holds beside its request, each allocation at its largest: the
/// continuation and its retained outcome, a failure's text and the write
/// owner's own, a refusal's messages, one record's texts twice (as decided
/// and as reported), a ledger row, a boxed decision and formatted statements.
pub const FIXED_BYTES: u64 = allocated(size_of::<Changing>())
    + allocated(size_of::<Outcome>() + 2 * size_of::<usize>())
    + allocated(DETAIL_BYTES)
    + allocated(crate::jobs::writer::FAULT_DETAIL_BYTES)
    + allocated(FIELDS * size_of::<FieldMessage>())
    + settings::FIELDS as u64 * allocated(MESSAGE_BYTES)
    + allocated(PARTS_BYTES)
    + 2 * allocated(VALUE_BYTES + 128)
    + 2 * (allocated(VALUE_BYTES) + allocated(NAME_BYTES) + allocated(NORMALIZED_BYTES))
    + row_bytes()
    + allocated(size_of::<Decided<Applied>>() + size_of::<creation::Completion>())
    + 4 * allocated(STATEMENT_BYTES);

/// What a keyed creation creates, as submitted: its payload identity's own
/// values, which the domain normalizes only for what it stores.
#[derive(Debug, PartialEq, Eq)]
pub enum Intent {
    Tag { name: String },
    ProjectOption { name: String, color: String },
    DefaultCategory { display_name: String, directory_slug: String, enabled: bool },
    /// Settings as canonical JSON text ([`presets::text::canonical`]).
    Preset { kind: Type, display_name: String, config: String },
    /// Likewise a whole bundle.
    PresetImport { kind: Type, bundle: String },
    /// The Book a Chapter is for is its scope's to name.
    Book { title: String },
    Chapter { title: String },
    /// What the Page is in is its scope's to name.
    Page { title: String, content: String, projects: Vec<i64>, assets: Vec<i64> },
    /// The project it is for is its scope's.
    ProjectNote { book: Option<i64>, chapter: Option<i64>, title: String, content: String, assets: Vec<i64> },
    /// With the assets selected for it, for a creation from a selection.
    Release { project: i64, draft: Box<Draft>, assets: Option<Vec<i64>> },
    /// The category it is made of is its scope's.
    CategoryRelease,
    Signature { name: String, body: String },
    /// Without platforms, every one that can be prepared.
    Activation { platforms: Option<Vec<String>>, reprepare: bool },
    /// The session replaced.
    Reissue { session: String },
}

/// What one delivery of a keyed creation adds to its intent.
#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    Nothing,
    /// When a category's release is planned: the day and time where the
    /// application is.
    Planned { date: String, time: String },
    Launch(Launch),
}

/// What a keyed creation is completed with beside its intent.
struct Within<'a> {
    delivery: &'a Delivery,
    /// The most bytes of the release signatures it may read.
    signatures: u64,
    /// The label under which native work records the projects' files.
    root: &'a str,
}

/// A value of a payload, as the application types it.
enum Typed<'a> {
    Text(&'a str),
    Flag(bool),
    /// Or nothing.
    Number(Option<i64>),
    /// Ids in no order.
    Set(&'a [i64]),
    /// Ids in theirs, each as its text.
    Ids(&'a [i64]),
    /// Texts in theirs.
    List(&'a [String]),
    /// Texts in none, or nothing.
    Names(Option<&'a [String]>),
}

impl<'a> Typed<'a> {
    fn optional(text: Option<&'a str>) -> Typed<'a> {
        text.map_or(Typed::Number(None), Typed::Text)
    }
}

/// `parts`, each after its length.
fn prefixed<'a>(into: &mut Vec<u8>, parts: impl IntoIterator<Item = &'a [u8]>) {
    for part in parts {
        into.extend_from_slice(&u32::try_from(part.len()).unwrap_or(u32::MAX).to_be_bytes());
        into.extend_from_slice(part);
    }
}

impl Intent {
    /// The payload fields of a creation of `kind`, named, typed and ordered
    /// as the application fingerprints them.
    fn fields(&self, kind: Kind) -> Vec<(&'static str, Typed<'_>)> {
        use Typed::{Flag, Number, Set, Text};
        match self {
            Intent::Tag { name } => vec![("name", Text(name))],
            Intent::ProjectOption { name, color } => vec![("name", Text(name)), ("color", Text(color))],
            Intent::DefaultCategory { display_name, directory_slug, enabled } => {
                vec![("displayName", Text(display_name)), ("directorySlug", Text(directory_slug)), ("enabled", Flag(*enabled))]
            }
            Intent::Preset { kind, display_name, config } => {
                vec![("operationType", Text(kind.name())), ("displayName", Text(display_name)), ("config", Text(config))]
            }
            Intent::PresetImport { kind, bundle } => vec![("operationType", Text(kind.name())), ("bundle", Text(bundle))],
            Intent::Book { title } | Intent::Chapter { title } => vec![("title", Text(title))],
            Intent::Page { title, content, projects, assets } => {
                let (placement, parent) = match kind.page_container() {
                    Some(Container::Book(id)) => ("book", Some(id)),
                    Some(Container::Chapter(id)) => ("chapter", Some(id)),
                    None => ("", None),
                };
                vec![
                    ("placement", Text(placement)),
                    ("parentId", Number(parent)),
                    ("title", Text(title)),
                    ("content", Text(content)),
                    ("projectIds", Set(projects)),
                    ("assetIds", Set(assets)),
                ]
            }
            Intent::ProjectNote { book, chapter, title, content, assets } => vec![
                ("host", Number(if let Kind::ProjectNote(project) = kind { Some(project) } else { None })),
                ("placement", Text(if chapter.is_some() { "chapter" } else { "book" })),
                ("bookId", Number(*book)),
                ("chapterId", Number(*chapter)),
                ("title", Text(title)),
                ("content", Text(content)),
                ("assetIds", Set(assets)),
            ],
            Intent::Release { project, draft, assets } => {
                let mut fields = vec![
                    ("projectId", Number(Some(*project))),
                    ("title", Text(&draft.title)),
                    ("description", Text(&draft.description)),
                    ("notes", Text(&draft.notes)),
                    ("noSetReleaseDate", Flag(draft.undated)),
                    ("plannedDate", Typed::optional(draft.date.as_deref())),
                    ("plannedTime", Typed::optional(draft.time.as_deref())),
                    ("patreonUrl", Typed::optional(draft.link.as_deref())),
                    ("platformsPresent", Flag(draft.platforms.is_some())),
                    ("platforms", Typed::List(draft.platforms.as_deref().unwrap_or_default())),
                ];
                if let Some(assets) = assets {
                    fields.push(("assetIds", Typed::Ids(assets)));
                }
                fields
            }
            Intent::CategoryRelease => match kind {
                Kind::CategoryRelease { project, category } => {
                    vec![("projectId", Number(Some(project))), ("categoryId", Number(Some(category)))]
                }
                _ => Vec::new(),
            },
            Intent::Signature { name, body } => vec![("name", Text(name)), ("body", Text(body))],
            Intent::Activation { platforms, reprepare } => {
                vec![("platforms", Typed::Names(platforms.as_deref())), ("reprepare", Flag(*reprepare))]
            }
            Intent::Reissue { session } => vec![("session", Text(session))],
        }
    }

    /// The canonical encoding a fingerprint is derived from
    /// (`encodeFingerprintFields`), as the request's authority receives it.
    pub fn canonical(&self, kind: Kind) -> String {
        let mut bytes = Vec::new();
        for (name, value) in self.fields(kind) {
            let name = name.as_bytes();
            match value {
                Typed::Text(text) => prefixed(&mut bytes, [name, b"s", text.as_bytes()]),
                Typed::Flag(flag) => prefixed(&mut bytes, [name, b"b", if flag { b"1" } else { b"0" }]),
                Typed::Number(None) => prefixed(&mut bytes, [name, b"n", b""]),
                Typed::Number(Some(number)) => prefixed(&mut bytes, [name, b"i", number.to_string().as_bytes()]),
                Typed::Set(ids) => {
                    // A set is encoded in the order of its members' bytes, not
                    // of the numbers they are.
                    let mut members: Vec<String> = ids.iter().map(i64::to_string).collect();
                    members.sort_unstable();
                    let mut set = Vec::new();
                    prefixed(&mut set, members.iter().map(String::as_bytes));
                    prefixed(&mut bytes, [name, b"u", &set]);
                }
                Typed::Ids(ids) => {
                    let members: Vec<String> = ids.iter().map(i64::to_string).collect();
                    let mut listed = Vec::new();
                    prefixed(&mut listed, members.iter().map(String::as_bytes));
                    prefixed(&mut bytes, [name, b"l", &listed]);
                }
                Typed::List(texts) => {
                    let mut listed = Vec::new();
                    prefixed(&mut listed, texts.iter().map(String::as_bytes));
                    prefixed(&mut bytes, [name, b"l", &listed]);
                }
                Typed::Names(None) => prefixed(&mut bytes, [name, b"n", b""]),
                Typed::Names(Some(texts)) => {
                    let mut members: Vec<&str> = texts.iter().map(String::as_str).collect();
                    members.sort_unstable();
                    let mut set = Vec::new();
                    prefixed(&mut set, members.into_iter().map(str::as_bytes));
                    prefixed(&mut bytes, [name, b"u", &set]);
                }
            }
        }
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn held_bytes(&self) -> u64 {
        // Each text, and the trimmed copy a decision makes of it.
        let texts = |texts: &[&String]| texts.iter().map(|text| 2 * allocated(text.len())).sum::<u64>();
        // The ids, and their list as SQLite reads it, here and there.
        let ids = |ids: &Vec<i64>| crate::specification::vec(ids) + TEXT_COPIES * allocated(2 + 17 * ids.len());
        match self {
            Intent::Tag { name: text } | Intent::Book { title: text } | Intent::Chapter { title: text } => texts(&[text]),
            Intent::ProjectOption { name, color } => texts(&[name, color]),
            Intent::DefaultCategory { display_name, directory_slug, .. } => texts(&[display_name, directory_slug]),
            Intent::Preset { display_name, config, .. } => texts(&[display_name, config]) + settings_bytes(config),
            Intent::PresetImport { bundle, .. } => texts(&[bundle]) + settings_bytes(bundle),
            Intent::Page { title, content, projects, assets } => {
                texts(&[title]) + TEXT_COPIES * allocated(content.len()) + ids(projects) + ids(assets)
            }
            Intent::ProjectNote { title, content, assets, .. } => {
                texts(&[title]) + TEXT_COPIES * allocated(content.len()) + 2 * ids(assets) + TEXT_COPIES * allocated(19)
            }
            Intent::Release { draft, assets, .. } => {
                let platforms = draft.platforms.as_ref().map_or(0, |platforms| named_bytes(platforms));
                let optional = [&draft.date, &draft.time, &draft.link].into_iter().flatten().map(|text| 2 * allocated(text.len())).sum::<u64>();
                allocated(size_of::<Draft>())
                    + TEXT_COPIES * (allocated(draft.title.len()) + allocated(draft.description.len()) + allocated(draft.notes.len()))
                    + optional
                    + platforms
                    + assets.as_ref().map_or(0, crate::specification::vec)
                    + RELEASE_BYTES
            }
            Intent::CategoryRelease => RELEASE_BYTES,
            // As submitted, as added, as told; the document is measured.
            Intent::Signature { name, body } => 4 * (allocated(name.len()) + allocated(body.len())),
            Intent::Activation { platforms, .. } => platforms.as_ref().map_or(0, |platforms| named_bytes(platforms)) + RELEASE_BYTES,
            Intent::Reissue { session } => texts(&[session]) + RELEASE_BYTES,
        }
    }
}

/// Names, and their list as SQLite reads it.
fn named_bytes(names: &Vec<String>) -> u64 {
    crate::specification::vec(names)
        + names.iter().map(|name| 2 * allocated(name.len())).sum::<u64>()
        + 2 * allocated(names.iter().map(|name| 6 * name.len() + 3).sum::<usize>() + 2)
}

/// What normalizing the JSON text `submitted` holds at most.
fn settings_bytes(submitted: &str) -> u64 {
    SETTINGS_BYTES + SETTINGS_PER_BYTE * submitted.len() as u64
}

/// One operation, validated from its specification.
#[derive(Debug)]
pub enum Request {
    ArchiveProject { project: i64 },
    /// The tag of that name, created only if there is none.
    EnsureTag { name: String },
    RenameTag { tag: i64, name: String },
    DeleteTag { tag: i64 },
    ReplaceProjectTags { project: i64, tags: Vec<i64> },
    ReplaceAssetTags { project: i64, asset: i64, tags: Vec<i64>, reviewed: String },
    RecolorOption { catalogue: Catalogue, value: String, color: String },
    ReorderOptions { catalogue: Catalogue, values: Vec<String> },
    DeleteOption { catalogue: Catalogue, value: String, replacement: Option<String> },
    /// Every option of a page; with `scoped`, for a project's use.
    SavePageDefaults { page: Page, values: Values, expected: Option<i64>, scoped: Option<(i64, Scope)> },
    /// The Global values of a page, or with `project` that project's own.
    ResetPageDefaults { page: Page, expected: Option<i64>, project: Option<i64> },
    ActivatePageScope { page: Page, project: i64, scope: Scope },
    SaveSettings(Box<Settings>),
    SetNsfwFilter { enabled: bool },
    SetOpenLocally { folder: Option<String> },
    SetBrowserDefault { value: String },
    SetProjectBrowserDefault { project: i64, value: String },
    SetPreviewCategory { value: String },
    EditDefaultCategory { category: i64, name: String, slug: String, reviewed: [String; 2] },
    EnableDefaultCategory { category: i64, enabled: bool },
    ReorderDefaultCategories { categories: Vec<i64> },
    DeleteDefaultCategory { category: i64 },
    /// Every generated image made again under the policy in effect.
    QueueImageRebuild,
    /// The application's log, cleared: how many records it had.
    ClearLogs,
    RenamePreset { preset: i64, name: String },
    /// Settings, and a scale map's definition, as JSON text.
    ReplacePreset { preset: i64, config: String },
    DeletePreset { preset: i64 },
    AddScaleMap { name: String, definition: String },
    RenameScaleMap { map: i64, name: String },
    /// Without a `map`, the canonical one's.
    ReplaceScaleMap { map: Option<i64>, definition: String },
    DeleteScaleMap { map: i64 },
    RenameWatermark { watermark: i64, name: String },
    /// Or none.
    ChooseWatermark { watermark: Option<i64> },
    /// Without a title, the one it has.
    UpdateBook { book: i64, title: Option<Submitted> },
    ReorderBooks { books: Vec<i64> },
    DeleteBook { book: i64 },
    UpdateChapter { chapter: i64, title: Option<Submitted> },
    ReorderChapters { book: i64, chapters: Vec<i64> },
    DeleteChapter { chapter: i64 },
    /// The Chapters and direct Pages of a Book, mixed.
    ReorderContents { book: i64, items: Vec<Item> },
    UpdatePage { page: i64, change: notes::Change },
    RestoreRevision { page: i64, revision: i64 },
    MovePage { page: i64, to: Container },
    /// The Pages of a Chapter, or those directly in a Book, among themselves.
    ReorderPages { of: Container, pages: Vec<i64> },
    ReorderHierarchy { book: i64, expected: Vec<Place>, target: Vec<Place> },
    ReorderRelated { project: i64, expected: Vec<i64>, notes: Vec<i64> },
    DeletePage { page: i64, undo: Option<undo::Named> },
    UndoDeletion(undo::Undoing),
    /// Which Pages a Book previews.
    ReplacePreviews { book: i64, previews: Previews },
    /// With them the navigation every Book shows.
    SaveBookDefaults { book: i64, navigation: Values, previews: Previews },
    /// With an `expected` cover, only while the Book has that one or none.
    SelectCover { book: i64, asset: i64, expected: Option<Option<Source>> },
    ClearCover { book: i64, expected: Option<Source> },
    /// Makes an asset recorded as an image its project's primary image.
    SelectPrimaryImage { project: i64, asset: i64 },
    /// Only while `asset` is the project's primary image.
    ClearPrimaryImage { project: i64, asset: i64 },
    /// The records of its missing assets, whatever a page shows of them.
    RemoveMissing { project: i64 },
    ImportBooks(Import),
    UpdateRelease { release: i64, edit: Box<Edit> },
    ArchiveRelease { release: i64 },
    DeleteRelease { release: i64 },
    ScheduleRelease { release: i64, asked: Box<Rescheduling> },
    /// With the status its project is given, if one is asked for.
    PublishRelease { release: i64, date: String, status: Given },
    /// Every asset of a release; with `membership` only which they are.
    SelectAssets { release: i64, members: Vec<Member>, membership: bool },
    /// Of a release of `project`, if that is told; `once` refuses one it has.
    AddAssets { release: i64, project: Option<i64>, assets: Vec<i64>, once: bool },
    /// With `missing` only one that is gone.
    RemoveAsset { release: i64, asset: i64, missing: bool },
    SetAssetRole { release: i64, asset: i64, role: String },
    MoveAsset { release: i64, asset: i64, up: bool },
    ChangeSignatures(signatures::Change),
    /// What is not given stays.
    SetPreparation { enabled: Option<bool>, platforms: Option<Vec<String>> },
    /// The preferences of release notifications, and which channels could send
    /// with them.
    SaveNotifications { preferences: Box<Preferences>, ready: [bool; CHANNELS.len()] },
    /// How a test of a channel ended, for the database it was asked in.
    RecordNotificationTest { channel: usize, sent: Sent, code: Option<String>, generation: String },
    Create { claims: Claims, fingerprint: Fingerprint, intent: Intent, delivery: Delivery },
}

impl Request {
    fn name(&self) -> &'static str {
        match self {
            Request::ArchiveProject { .. } => "archive_project",
            Request::EnsureTag { .. } => "ensure_tag",
            Request::RenameTag { .. } => "rename_tag",
            Request::DeleteTag { .. } => "delete_tag",
            Request::ReplaceProjectTags { .. } => "replace_project_tags",
            Request::ReplaceAssetTags { .. } => "replace_asset_tags",
            Request::RecolorOption { .. } => "recolor_option",
            Request::ReorderOptions { .. } => "reorder_options",
            Request::DeleteOption { .. } => "delete_option",
            Request::SavePageDefaults { .. } => "save_page_defaults",
            Request::ResetPageDefaults { .. } => "reset_page_defaults",
            Request::ActivatePageScope { .. } => "activate_page_scope",
            Request::SaveSettings(_) => "save_settings",
            Request::SetNsfwFilter { .. } => "set_nsfw_filter",
            Request::SetOpenLocally { .. } => "set_open_locally",
            Request::SetBrowserDefault { .. } => "set_browser_default",
            Request::SetProjectBrowserDefault { .. } => "set_project_browser_default",
            Request::SetPreviewCategory { .. } => "set_preview_category",
            Request::EditDefaultCategory { .. } => "edit_default_category",
            Request::EnableDefaultCategory { .. } => "enable_default_category",
            Request::ReorderDefaultCategories { .. } => "reorder_default_categories",
            Request::DeleteDefaultCategory { .. } => "delete_default_category",
            Request::QueueImageRebuild => "queue_image_rebuild",
            Request::ClearLogs => "clear_logs",
            Request::RenamePreset { .. } => "rename_preset",
            Request::ReplacePreset { .. } => "replace_preset",
            Request::DeletePreset { .. } => "delete_preset",
            Request::AddScaleMap { .. } => "add_scale_map",
            Request::RenameScaleMap { .. } => "rename_scale_map",
            Request::ReplaceScaleMap { .. } => "replace_scale_map",
            Request::DeleteScaleMap { .. } => "delete_scale_map",
            Request::RenameWatermark { .. } => "rename_watermark",
            Request::ChooseWatermark { .. } => "choose_watermark",
            Request::UpdateBook { .. } => "update_book",
            Request::ReorderBooks { .. } => "reorder_books",
            Request::DeleteBook { .. } => "delete_book",
            Request::UpdateChapter { .. } => "update_chapter",
            Request::ReorderChapters { .. } => "reorder_chapters",
            Request::DeleteChapter { .. } => "delete_chapter",
            Request::ReorderContents { .. } => "reorder_contents",
            Request::UpdatePage { .. } => "update_page",
            Request::RestoreRevision { .. } => "restore_revision",
            Request::MovePage { .. } => "move_page",
            Request::ReorderPages { .. } => "reorder_pages",
            Request::ReorderHierarchy { .. } => "reorder_hierarchy",
            Request::ReorderRelated { .. } => "reorder_related",
            Request::DeletePage { .. } => "delete_page",
            Request::UndoDeletion(_) => "undo_deletion",
            Request::ReplacePreviews { .. } => "replace_previews",
            Request::SaveBookDefaults { .. } => "save_book_defaults",
            Request::SelectCover { .. } => "select_cover",
            Request::ClearCover { .. } => "clear_cover",
            Request::SelectPrimaryImage { .. } => "select_primary_image",
            Request::ClearPrimaryImage { .. } => "clear_primary_image",
            Request::RemoveMissing { .. } => "remove_missing_assets",
            Request::ImportBooks(_) => "import_books",
            Request::UpdateRelease { .. } => "update_release",
            Request::ArchiveRelease { .. } => "archive_release",
            Request::DeleteRelease { .. } => "delete_release",
            Request::ScheduleRelease { .. } => "schedule_release",
            Request::PublishRelease { .. } => "publish_release",
            Request::SelectAssets { .. } => "select_release_assets",
            Request::AddAssets { .. } => "add_release_assets",
            Request::RemoveAsset { .. } => "remove_release_asset",
            Request::SetAssetRole { .. } => "set_release_asset_role",
            Request::MoveAsset { .. } => "move_release_asset",
            Request::ChangeSignatures(_) => "change_signatures",
            Request::SetPreparation { .. } => "set_social_preparation",
            Request::SaveNotifications { .. } => "save_release_notifications",
            Request::RecordNotificationTest { .. } => "record_notification_test",
            Request::Create { .. } => "create",
        }
    }

    /// The heap its values hold, with what its transactions copy of them at
    /// once and, for an option, what its catalogue takes.
    fn held_bytes(&self) -> u64 {
        use crate::specification::{string, vec};
        // The ids themselves, the stored set (never larger than what is
        // removed and kept), its sorted copy and the text of a review.
        let tags = |tags: &Vec<i64>| vec(tags) + 2 * allocated(size_of_val(tags.as_slice())) + allocated(17 * tags.len());
        // Each value as submitted, selected and stored: as JSON, each of its
        // bytes may take six.
        let one = |submitted: &Submitted| match submitted {
            Submitted::One(text) => string(text) + allocated(6 * text.len() + 8),
            Submitted::Many(texts) => {
                vec(texts)
                    + allocated(2 * size_of_val(texts.as_slice()))
                    + texts.iter().map(string).sum::<u64>()
                    + 3 * allocated(texts.iter().map(|text| 6 * text.len() + 40).sum())
            }
            Submitted::Unusable => 0,
        };
        let page = |page: Page, values: &Values| {
            let catalogues = matches!(page, Page::Projects | Page::NewProject);
            vec(values)
                + allocated(defaults::OPTIONS * size_of::<String>())
                + values.iter().flatten().map(one).sum::<u64>()
                + if catalogues { options::WORKING_BYTES } else { 0 }
        };
        // The order asked for, the current one and a sorted copy of each.
        fn order<T>(ordered: &Vec<T>) -> u64 {
            vec(ordered) + 3 * allocated(size_of_val(ordered.as_slice()))
        }
        match self {
            Request::ArchiveProject { .. }
            | Request::SelectPrimaryImage { .. }
            | Request::ClearPrimaryImage { .. }
            // What it reads is measured.
            | Request::RemoveMissing { .. }
            | Request::DeleteTag { .. }
            | Request::DeleteBook { .. }
            | Request::DeleteChapter { .. }
            | Request::ResetPageDefaults { .. }
            | Request::ActivatePageScope { .. }
            | Request::EnableDefaultCategory { .. }
            | Request::DeleteDefaultCategory { .. }
            | Request::SetNsfwFilter { .. }
            | Request::DeletePreset { .. }
            | Request::DeleteScaleMap { .. }
            | Request::ChooseWatermark { .. }
            | Request::RestoreRevision { .. }
            | Request::MovePage { .. }
            | Request::QueueImageRebuild
            | Request::ClearLogs => 0,
            Request::UpdatePage { change: notes::Change { title, content, projects, assets }, .. } => {
                let content = match content {
                    Some(Submitted::One(text)) => string(text) + (TEXT_COPIES - 1) * allocated(text.len()),
                    Some(other) => one(other),
                    None => 0,
                };
                let ids = |ids: &Option<Ids>| match ids {
                    Some(Ids::Given(ids)) => vec(ids) + TEXT_COPIES * allocated(2 + 17 * ids.len()),
                    _ => 0,
                };
                title.as_ref().map_or(0, one) + content + ids(projects) + ids(assets)
            }
            Request::ReorderPages { pages: ids, .. } => order(ids),
            // Both orders, a sorted copy of each as contents, and twice where
            // each has its Pages.
            Request::ReorderHierarchy { expected, target, .. } => {
                let places = expected.len().max(target.len());
                vec(expected) + vec(target) + 2 * allocated(places * size_of::<Item>()) + 4 * allocated(places * size_of::<(i64, Container)>())
            }
            Request::ReorderRelated { expected, notes, .. } => order(expected) + order(notes),
            Request::DeletePage { undo, .. } => undo.as_ref().map_or(0, |named| string(&named.deletion) + string(&named.owner_key)),
            Request::UndoDeletion(undo::Undoing { named, .. }) => string(&named.deletion) + string(&named.owner_key),
            Request::ReplacePreviews { previews, .. } => previews.pages.as_ref().map_or(0, vec),
            Request::SaveBookDefaults { navigation, previews, .. } => {
                page(Page::BookDetail, navigation) + previews.pages.as_ref().map_or(0, vec)
            }
            // With the one the Book has, whose name is no longer.
            Request::SelectCover { expected: Some(Some(Source::Managed(id))), .. }
            | Request::ClearCover { expected: Some(Source::Managed(id)), .. } => string(id) + allocated(NAME_BYTES),
            Request::SelectCover { .. } | Request::ClearCover { .. } => allocated(NAME_BYTES),
            Request::ImportBooks(import) => import.working_bytes(),
            Request::ArchiveRelease { .. }
            | Request::DeleteRelease { .. }
            | Request::RemoveAsset { .. }
            | Request::MoveAsset { .. } => RELEASE_BYTES,
            Request::UpdateRelease { edit, .. } => {
                let Edit { title, description, notes, planned_date, planned_time, published_date, link, expected_link, platforms } = &**edit;
                let given = [title, description, notes, planned_date, planned_time, published_date, link, expected_link];
                allocated(size_of::<Edit>())
                    + given.into_iter().map(|given| TEXT_COPIES * allocated(given.capacity())).sum::<u64>()
                    + platforms.as_ref().map_or(0, named_bytes)
                    + RELEASE_BYTES
            }
            Request::ScheduleRelease { asked, .. } => {
                let given = [&asked.date, &asked.time, &asked.expected_date, &asked.expected_time];
                allocated(size_of::<Rescheduling>()) + given.into_iter().map(|given| 2 * allocated(given.capacity())).sum::<u64>() + RELEASE_BYTES
            }
            Request::PublishRelease { date, status, .. } => {
                2 * (string(date) + allocated(status.capacity())) + options::WORKING_BYTES + RELEASE_BYTES
            }
            // The ids alone, sorted and as SQLite reads them.
            Request::SelectAssets { members, .. } => {
                vec(members) + allocated(members.len() * size_of::<i64>()) + 2 * allocated(2 + 17 * members.len()) + RELEASE_BYTES
            }
            Request::AddAssets { assets, .. } => vec(assets) + RELEASE_BYTES,
            Request::SetAssetRole { role, .. } => 3 * string(role) + RELEASE_BYTES,
            // The document is measured.
            Request::ChangeSignatures(change) => match change {
                signatures::Change::Add { name, body } => 4 * (string(name) + string(body)),
                signatures::Change::Edit { id, name, body } => 2 * string(id) + 3 * (string(name) + string(body)),
                signatures::Change::Delete { id } => string(id),
                signatures::Change::Reorder { ids } => vec(ids) + ids.iter().map(string).sum::<u64>() + 2 * allocated(ids.len() * size_of::<usize>()),
                signatures::Change::Choose { id } => id.as_ref().map_or(0, |id| 2 * string(id)),
            },
            Request::SetPreparation { platforms, .. } => platforms.as_ref().map_or(0, named_bytes),
            // As submitted, as saved and as told, with its refusals; the
            // documents are measured.
            Request::SaveNotifications { preferences, .. } => {
                let email = preferences.settings.email.as_ref().map_or(0, string);
                allocated(size_of::<Preferences>()) + 4 * email + 2 * notifying::FIELDS as u64 * allocated(MESSAGE_BYTES)
            }
            Request::RecordNotificationTest { code, generation, .. } => code.as_ref().map_or(0, string) + string(generation),
            // With the stored settings they are compared with.
            Request::ReplacePreset { config: text, .. } | Request::ReplaceScaleMap { definition: text, .. } => {
                string(text) + settings_bytes(text) + stored::WORKING_BYTES
            }
            Request::AddScaleMap { name, definition } => 2 * string(name) + string(definition) + settings_bytes(definition),
            // A preset's settings are read to refuse one that has none.
            Request::RenamePreset { name, .. } => 2 * string(name) + stored::WORKING_BYTES,
            Request::RenameScaleMap { name, .. } => 2 * string(name) + stored::WORKING_BYTES,
            Request::RenameWatermark { name, .. } => 2 * string(name),
            Request::UpdateBook { title, .. } | Request::UpdateChapter { title, .. } => title.as_ref().map_or(0, one),
            Request::ReorderBooks { books: ids } | Request::ReorderChapters { chapters: ids, .. } => order(ids),
            Request::ReorderContents { items, .. } => order(items),
            Request::SavePageDefaults { page: of, values, .. } => page(*of, values),
            Request::SaveSettings(settings) => {
                let Settings { pages, images, clock_format, note_revisions, .. } = &**settings;
                allocated(size_of::<Settings>())
                    + 2 * vec(pages)
                    + pages.iter().map(|(of, values)| page(*of, values)).sum::<u64>()
                    + images.iter().flatten().flatten().chain(clock_format).chain(note_revisions).map(one).sum::<u64>()
                    + settings::WORKING_BYTES
            }
            Request::SetOpenLocally { folder } => folder.as_ref().map_or(0, |folder| 3 * string(folder)),
            Request::SetBrowserDefault { value }
            | Request::SetProjectBrowserDefault { value, .. }
            | Request::SetPreviewCategory { value } => string(value),
            Request::EditDefaultCategory { name, slug, reviewed, .. } => {
                2 * (string(name) + string(slug)) + reviewed.iter().map(string).sum::<u64>()
            }
            Request::ReorderDefaultCategories { categories } => 2 * vec(categories),
            Request::EnsureTag { name } | Request::RenameTag { name, .. } => 2 * string(name),
            Request::ReplaceProjectTags { tags: ids, .. } => tags(ids),
            Request::ReplaceAssetTags { tags: ids, reviewed, .. } => tags(ids) + string(reviewed),
            Request::RecolorOption { value, color, .. } => 2 * string(value) + 2 * string(color) + options::WORKING_BYTES,
            Request::ReorderOptions { values, .. } => {
                vec(values) + 3 * allocated(size_of_val(values.as_slice())) + values.iter().map(string).sum::<u64>() + options::WORKING_BYTES
            }
            Request::DeleteOption { value, replacement, .. } => {
                string(value) + replacement.as_ref().map_or(0, string) + options::WORKING_BYTES
            }
            Request::Create { claims, fingerprint, intent, delivery } => {
                claims.capacities().into_iter().map(allocated).sum::<u64>()
                    + allocated(fingerprint.capacity())
                    + intent.held_bytes()
                    + match delivery {
                        Delivery::Nothing => 0,
                        Delivery::Planned { date: a, time: b } | Delivery::Launch(Launch { digest: a, expires_at: b }) => 2 * (string(a) + string(b)),
                    }
                    + match claims.kind() {
                        Kind::Tag
                        | Kind::DefaultCategory
                        | Kind::Preset(_)
                        | Kind::PresetImport(_)
                        | Kind::Book
                        | Kind::Chapter(_)
                        | Kind::BookPage(_)
                        | Kind::ChapterPage(_)
                        | Kind::ProjectNote(_)
                        | Kind::Release
                        | Kind::AssetsRelease(_)
                        | Kind::CategoryRelease { .. }
                        | Kind::Signature
                        | Kind::Activation(_)
                        | Kind::Reissue(_)
                        | Kind::DisabledCategory(_) => 0,
                        Kind::ProjectOption(_) => options::WORKING_BYTES,
                    }
            }
        }
    }

    /// Whether another attempt recognizes this change's own effect (see
    /// "Lost confirmations").
    fn recognizes_its_effect(&self) -> bool {
        matches!(self, Request::Create { .. } | Request::EnsureTag { .. })
    }

    /// The deletion it makes or undoes.
    fn deletion(&self) -> Option<&undo::Named> {
        match self {
            Request::DeletePage { undo, .. } => undo.as_ref(),
            Request::UndoDeletion(undoing) => Some(&undoing.named),
            _ => None,
        }
    }

    /// Whether it reads a document of the release notifications.
    fn reads_notifications(&self) -> bool {
        matches!(self, Request::SaveNotifications { .. } | Request::RecordNotificationTest { .. })
    }

    /// Whether it removes the records of missing assets.
    fn removes_missing(&self) -> bool {
        matches!(self, Request::RemoveMissing { .. })
    }

    /// Whether what it reads is measured first.
    fn is_measured(&self) -> bool {
        self.deletion().is_some() || self.reads_signatures() || self.reads_notifications() || self.removes_missing()
    }

    /// Whose queued notices what it applied may have made stale.
    fn outdates(&self, applied: &Applied) -> Option<Notices> {
        match (self, applied) {
            (Request::ArchiveProject { project }, _) => Some(Notices::Project(*project)),
            (Request::PublishRelease { release, .. } | Request::ArchiveRelease { release }, _) => Some(Notices::Release(*release)),
            (Request::UpdateRelease { release, .. } | Request::ScheduleRelease { release, .. }, Applied::Release(done)) => {
                done.rescheduled.then_some(Notices::Release(*release))
            }
            _ => None,
        }
    }

    /// Whether it can make a queued notice stale.
    fn may_outdate(&self) -> bool {
        matches!(
            self,
            Request::ArchiveProject { .. }
                | Request::PublishRelease { .. }
                | Request::ArchiveRelease { .. }
                | Request::UpdateRelease { .. }
                | Request::ScheduleRelease { .. }
        )
    }

    /// Whether it reads the release signatures.
    fn reads_signatures(&self) -> bool {
        match self {
            Request::ChangeSignatures(_) => true,
            Request::Create { claims, .. } => claims.kind() == Kind::Signature,
            _ => false,
        }
    }

    /// What it holds beside its request, once that measures `bytes`.
    fn measured_bytes(&self, bytes: u64) -> u64 {
        if self.reads_signatures() {
            signatures::working_bytes(bytes)
        } else if self.reads_notifications() {
            notifying::demand(bytes)
        } else if self.removes_missing() {
            bytes
        } else {
            undo::working_bytes(bytes)
        }
    }

    /// Whether it changes a Page, so that what expired of earlier deletions
    /// goes with it.
    fn changes_pages(&self) -> bool {
        matches!(
            self,
            Request::UpdatePage { .. }
                | Request::RestoreRevision { .. }
                | Request::MovePage { .. }
                | Request::ReorderPages { .. }
                | Request::ReorderHierarchy { .. }
                | Request::DeletePage { .. }
                | Request::UndoDeletion(_)
        )
    }

    /// `{ "operation": <name>, ...its members }`, decoded from the accepted
    /// text without a tree of it. A keyed creation must be the one its
    /// request's authority bound; no other operation takes such an authority.
    /// Without an authentication owner (`Unbound`, compositions that have
    /// none) nothing is bound.
    pub fn parse(bytes: &[u8], admission: SpecificationAuthority) -> Result<Request, String> {
        match json::validate(bytes, &|| false) {
            Ok(()) => {}
            Err(json::Invalid::Syntax(e)) => return Err(format!("the specification is not JSON: {e}")),
            Err(json::Invalid::TooLong) => return Err("the specification is too long to decode".to_owned()),
            Err(json::Invalid::Stopped) => return Err("the decoding was stopped".to_owned()),
        }
        let root = Node::root(bytes);
        if !root.is_object() {
            return Err("the specification must be an object".to_owned());
        }
        let member = |name: &'static str| root.fields([name])[0];
        let operation = text(member("operation"), "operation")?;
        let request = match operation.as_str() {
            "archive_project" => Request::ArchiveProject { project: id(member("project"), "project")? },
            "ensure_tag" => Request::EnsureTag { name: text(member("name"), "name")? },
            "rename_tag" => Request::RenameTag { tag: id(member("tag"), "tag")?, name: text(member("name"), "name")? },
            "delete_tag" => Request::DeleteTag { tag: id(member("tag"), "tag")? },
            "replace_project_tags" => {
                Request::ReplaceProjectTags { project: id(member("project"), "project")?, tags: tags(member("tags"))? }
            }
            "replace_asset_tags" => Request::ReplaceAssetTags {
                project: id(member("project"), "project")?,
                asset: id(member("asset"), "asset")?,
                tags: tags(member("tags"))?,
                reviewed: text(member("reviewed"), "reviewed")?,
            },
            "recolor_option" => Request::RecolorOption {
                catalogue: catalogue(member("catalogue"))?,
                value: text(member("value"), "value")?,
                color: text(member("color"), "color")?,
            },
            "reorder_options" => Request::ReorderOptions {
                catalogue: catalogue(member("catalogue"))?,
                values: list(member("values"), "values", |value| text(Some(value), "values[]"))?,
            },
            "delete_option" => Request::DeleteOption {
                catalogue: catalogue(member("catalogue"))?,
                value: text(member("value"), "value")?,
                replacement: member("replacement").map(|value| text(Some(value), "replacement")).transpose()?,
            },
            "save_page_defaults" => {
                let page = page(member("page"))?;
                let scoped = match (member("project"), member("scope")) {
                    (None, None) => None,
                    (project, chosen) => Some((id(project, "project")?, scope(chosen)?)),
                };
                if scoped.is_some() != page.scoped() {
                    return Err("\"project\" and \"scope\" name whose use a page's defaults are for, exactly where projects have their own".to_owned());
                }
                Request::SavePageDefaults { page, values: values(page, member("values"))?, expected: count(member("expected")), scoped }
            }
            "reset_page_defaults" => {
                let page = page(member("page"))?;
                let project = member("project").map(|project| id(Some(project), "project")).transpose()?;
                if project.is_some() && !page.scoped() {
                    return Err("no project has defaults of its own for this page".to_owned());
                }
                Request::ResetPageDefaults { page, expected: count(member("expected")), project }
            }
            "activate_page_scope" => {
                let page = page(member("page"))?;
                if !page.scoped() {
                    return Err("no project has defaults of its own for this page".to_owned());
                }
                Request::ActivatePageScope { page, project: id(member("project"), "project")?, scope: scope(member("scope"))? }
            }
            "save_settings" => Request::SaveSettings(Box::new(complete(&root)?)),
            "set_nsfw_filter" => Request::SetNsfwFilter { enabled: flag(member("enabled"), "enabled")? },
            "set_open_locally" => {
                Request::SetOpenLocally { folder: member("folder").map(|folder| text(Some(folder), "folder")).transpose()? }
            }
            "set_browser_default" => Request::SetBrowserDefault { value: text(member("value"), "value")? },
            "set_project_browser_default" => {
                Request::SetProjectBrowserDefault { project: id(member("project"), "project")?, value: text(member("value"), "value")? }
            }
            "set_preview_category" => Request::SetPreviewCategory { value: text(member("value"), "value")? },
            "edit_default_category" => {
                let details = |node: &Node<'_>| {
                    let [name, slug] = node.fields(["display_name", "directory_slug"]);
                    Ok::<_, String>([text(name, "display_name")?, text(slug, "directory_slug")?])
                };
                let reviewed = member("reviewed").filter(Node::is_object).ok_or("\"reviewed\" must be an object")?;
                let [name, slug] = details(&root)?;
                Request::EditDefaultCategory { category: id(member("category"), "category")?, name, slug, reviewed: details(&reviewed)? }
            }
            "save_release_notifications" => {
                let preferences = member("preferences").ok_or("\"preferences\" must be a document")?;
                let mut ready = [false; CHANNELS.len()];
                for channel in list(member("ready"), "ready", |channel| text(Some(channel), "ready[]"))? {
                    ready[notifying::channel(&channel).ok_or("\"ready\" names an unknown channel")?] = true;
                }
                Request::SaveNotifications { preferences: Box::new(Preferences::read(preferences)), ready }
            }
            "record_notification_test" => {
                let code = member("failure_code").filter(|node| node.raw() != b"null").map(|code| text(Some(code), "failure_code")).transpose()?;
                Request::RecordNotificationTest {
                    channel: notifying::channel(&text(member("channel"), "channel")?).ok_or("\"channel\" names no channel")?,
                    sent: Sent::parse(&text(member("outcome"), "outcome")?, None).ok_or("\"outcome\" is not how a transport ends")?,
                    code,
                    generation: text(member("generation"), "generation")?,
                }
            }
            "enable_default_category" => {
                Request::EnableDefaultCategory { category: id(member("category"), "category")?, enabled: flag(member("enabled"), "enabled")? }
            }
            "reorder_default_categories" => Request::ReorderDefaultCategories {
                categories: list(member("categories"), "categories", |category| id(Some(category), "categories[]"))?,
            },
            "delete_default_category" => Request::DeleteDefaultCategory { category: id(member("category"), "category")? },
            "queue_image_rebuild" => Request::QueueImageRebuild,
            "clear_logs" => Request::ClearLogs,
            "rename_preset" => Request::RenamePreset { preset: id(member("preset"), "preset")?, name: text(member("name"), "name")? },
            "replace_preset" => {
                Request::ReplacePreset { preset: id(member("preset"), "preset")?, config: text(member("config"), "config")? }
            }
            "delete_preset" => Request::DeletePreset { preset: id(member("preset"), "preset")? },
            "add_scale_map" => {
                Request::AddScaleMap { name: text(member("name"), "name")?, definition: text(member("definition"), "definition")? }
            }
            "rename_scale_map" => Request::RenameScaleMap { map: id(member("map"), "map")?, name: text(member("name"), "name")? },
            "replace_scale_map" => Request::ReplaceScaleMap {
                map: member("map").map(|map| id(Some(map), "map")).transpose()?,
                definition: text(member("definition"), "definition")?,
            },
            "delete_scale_map" => Request::DeleteScaleMap { map: id(member("map"), "map")? },
            "rename_watermark" => {
                Request::RenameWatermark { watermark: id(member("watermark"), "watermark")?, name: text(member("name"), "name")? }
            }
            "choose_watermark" => {
                Request::ChooseWatermark { watermark: member("watermark").map(|chosen| id(Some(chosen), "watermark")).transpose()? }
            }
            "update_book" => Request::UpdateBook { book: id(member("book"), "book")?, title: member("title").map(submitted) },
            "reorder_books" => Request::ReorderBooks { books: list(member("books"), "books", |book| id(Some(book), "books[]"))? },
            "delete_book" => Request::DeleteBook { book: id(member("book"), "book")? },
            "update_chapter" => {
                Request::UpdateChapter { chapter: id(member("chapter"), "chapter")?, title: member("title").map(submitted) }
            }
            "reorder_chapters" => Request::ReorderChapters {
                book: id(member("book"), "book")?,
                chapters: list(member("chapters"), "chapters", |chapter| id(Some(chapter), "chapters[]"))?,
            },
            "delete_chapter" => Request::DeleteChapter { chapter: id(member("chapter"), "chapter")? },
            "reorder_contents" => {
                Request::ReorderContents { book: id(member("book"), "book")?, items: list(member("items"), "items", item)? }
            }
            "update_page" => Request::UpdatePage {
                page: id(member("page"), "page")?,
                change: notes::Change {
                    title: member("title").map(submitted),
                    content: member("content").map(submitted),
                    projects: member("projects").map(connections),
                    assets: member("assets").map(connections),
                },
            },
            "restore_revision" => {
                Request::RestoreRevision { page: id(member("page"), "page")?, revision: id(member("revision"), "revision")? }
            }
            "move_page" => Request::MovePage { page: id(member("page"), "page")?, to: container(member("to"), "to")? },
            "reorder_pages" => Request::ReorderPages {
                of: container(member("of"), "of")?,
                pages: list(member("pages"), "pages", |page| id(Some(page), "pages[]"))?,
            },
            "reorder_hierarchy" => Request::ReorderHierarchy {
                book: id(member("book"), "book")?,
                expected: list(member("expected"), "expected", place)?,
                target: list(member("target"), "target", place)?,
            },
            "reorder_related" => Request::ReorderRelated {
                project: id(member("project"), "project")?,
                expected: list(member("expected"), "expected", |note| id(Some(note), "expected[]"))?,
                notes: list(member("notes"), "notes", |note| id(Some(note), "notes[]"))?,
            },
            "delete_page" => Request::DeletePage {
                page: id(member("page"), "page")?,
                undo: member("deletion").map(|deletion| named_deletion(deletion, member("owner_key"))).transpose()?,
            },
            "undo_deletion" => Request::UndoDeletion(undo::Undoing {
                named: named_deletion(member("deletion").ok_or("\"deletion\" must be a string")?, member("owner_key"))?,
                page: id(member("page"), "page")?,
                expires_at: id(member("expires_at"), "expires_at")?,
            }),
            "replace_previews" => {
                Request::ReplacePreviews { book: id(member("book"), "book")?, previews: previews_of(member("previews"))? }
            }
            "save_book_defaults" => Request::SaveBookDefaults {
                book: id(member("book"), "book")?,
                navigation: vec![member("navigation").map(submitted)],
                previews: previews_of(member("previews"))?,
            },
            "select_cover" => Request::SelectCover {
                book: id(member("book"), "book")?,
                asset: id(member("asset"), "asset")?,
                expected: member("expected").map(cover).transpose()?,
            },
            "clear_cover" => Request::ClearCover {
                book: id(member("book"), "book")?,
                expected: cover(member("expected").ok_or("\"expected\" tells the cover to clear")?)?,
            },
            "select_primary_image" => Request::SelectPrimaryImage {
                project: id(member("project"), "project")?,
                asset: id(member("asset"), "asset")?,
            },
            "clear_primary_image" => Request::ClearPrimaryImage {
                project: id(member("project"), "project")?,
                asset: id(member("asset"), "asset")?,
            },
            "remove_missing_assets" => Request::RemoveMissing { project: id(member("project"), "project")? },
            "import_books" => {
                let import = Import::of(bytes)?;
                if import.brings_covers() {
                    return Err("an import that brings covers is not a change of the database alone".to_owned());
                }
                Request::ImportBooks(import)
            }
            "update_release" => Request::UpdateRelease {
                release: id(member("release"), "release")?,
                edit: Box::new(Edit {
                    title: given(member("title")),
                    description: given(member("description")),
                    notes: given(member("notes")),
                    planned_date: given(member("planned_date")),
                    planned_time: given(member("planned_time")),
                    published_date: given(member("published_date")),
                    link: given(member("link")),
                    expected_link: given(member("expected_link")),
                    platforms: member("platforms").map(|platforms| names(Some(platforms), "platforms")).transpose()?,
                }),
            },
            "archive_release" => Request::ArchiveRelease { release: id(member("release"), "release")? },
            "delete_release" => Request::DeleteRelease { release: id(member("release"), "release")? },
            "schedule_release" => Request::ScheduleRelease {
                release: id(member("release"), "release")?,
                asked: Box::new(Rescheduling {
                    date: given(member("date")),
                    time: given(member("time")),
                    expected_date: given(member("expected_date")),
                    expected_time: given(member("expected_time")),
                }),
            },
            "publish_release" => Request::PublishRelease {
                release: id(member("release"), "release")?,
                date: text(member("date"), "date")?,
                status: given(member("project_status")),
            },
            "select_release_assets" => Request::SelectAssets {
                release: id(member("release"), "release")?,
                members: list(member("assets"), "assets", selected)?,
                membership: flag(member("membership"), "membership")?,
            },
            "add_release_assets" => Request::AddAssets {
                release: id(member("release"), "release")?,
                project: member("project").map(|project| id(Some(project), "project")).transpose()?,
                assets: list(member("assets"), "assets", |asset| id(Some(asset), "assets[]"))?,
                once: flag(member("once"), "once")?,
            },
            "remove_release_asset" => Request::RemoveAsset {
                release: id(member("release"), "release")?,
                asset: id(member("asset"), "asset")?,
                missing: flag(member("missing"), "missing")?,
            },
            "set_release_asset_role" => Request::SetAssetRole {
                release: id(member("release"), "release")?,
                asset: id(member("asset"), "asset")?,
                role: text(member("role"), "role")?,
            },
            "move_release_asset" => Request::MoveAsset {
                release: id(member("release"), "release")?,
                asset: id(member("asset"), "asset")?,
                up: flag(member("up"), "up")?,
            },
            "change_signatures" => Request::ChangeSignatures(signature_change(&root)?),
            "set_social_preparation" => Request::SetPreparation {
                enabled: member("enabled").map(|enabled| flag(Some(enabled), "enabled")).transpose()?,
                platforms: member("platforms").map(|platforms| names(Some(platforms), "platforms")).transpose()?,
            },
            "create" => return keyed(&root, admission),
            _ => return Err(format!("unsupported catalogue change {:?}", crate::specification::shown(&operation))),
        };
        if matches!(admission, SpecificationAuthority::Authorized(Bound::Creation(_))) {
            return Err("a creation authority binds only a keyed creation".to_owned());
        }
        Ok(request)
    }
}

fn id(node: Option<Node<'_>>, name: &str) -> Result<i64, String> {
    node.filter(|node| !node.is_object() && !node.is_array())
        .and_then(|node| node.value().as_i64())
        .filter(|id| (1..=MAX_SAFE_INTEGER).contains(id))
        .ok_or_else(|| format!("\"{name}\" must be a positive safe integer"))
}

fn text(node: Option<Node<'_>>, name: &str) -> Result<String, String> {
    node.filter(Node::is_string).and_then(|node| node.string()).ok_or_else(|| format!("\"{name}\" must be a string"))
}

/// `{ "chapter": <id> }` or `{ "page": <id> }`.
fn item(node: Node<'_>) -> Result<Item, String> {
    match node.is_object().then(|| node.fields(["chapter", "page"])) {
        Some([Some(chapter), None]) => id(Some(chapter), "items[].chapter").map(Item::Chapter),
        Some([None, Some(page)]) => id(Some(page), "items[].page").map(Item::Page),
        _ => Err("\"items\" names each a \"chapter\" or a \"page\"".to_owned()),
    }
}

/// What a Page is in, likewise `{ "book": <id> }` or `{ "chapter": <id> }`.
fn container(node: Option<Node<'_>>, name: &str) -> Result<Container, String> {
    match node.filter(Node::is_object).map(|node| node.fields(["book", "chapter"])) {
        Some([Some(book), None]) => id(Some(book), "book").map(Container::Book),
        Some([None, Some(chapter)]) => id(Some(chapter), "chapter").map(Container::Chapter),
        _ => Err(format!("\"{name}\" names a \"book\" or a \"chapter\"")),
    }
}

/// A place of a hierarchy, likewise a `chapter`, a `page` or, in the Chapter
/// before it, an `inner` one.
fn place(node: Node<'_>) -> Result<Place, String> {
    match node.is_object().then(|| node.fields(["chapter", "page", "inner"])) {
        Some([Some(chapter), None, None]) => id(Some(chapter), "chapter").map(Place::Chapter),
        Some([None, Some(page), None]) => id(Some(page), "page").map(Place::Page),
        Some([None, None, Some(page)]) => id(Some(page), "inner").map(Place::Inner),
        _ => Err("a hierarchy names each place a \"chapter\", a \"page\" or an \"inner\" page".to_owned()),
    }
}

/// A submitted value of a release, whatever its form.
fn given(node: Option<Node<'_>>) -> Given {
    match node {
        None => Given::Missing,
        Some(node) if node.raw() == b"null" => Given::Nothing,
        Some(node) => node.string().map_or(Given::Other, Given::Text),
    }
}

fn names(node: Option<Node<'_>>, name: &str) -> Result<Vec<String>, String> {
    list(node, name, |element| text(Some(element), name))
}

/// An asset of a complete selection, `{ "asset", "role", "order" }`; the last
/// two are not told of a mere membership.
fn selected(node: Node<'_>) -> Result<Member, String> {
    let [asset, role, order] = node.fields(["asset", "role", "order"]);
    let role = role.map(|role| Role::parse(&text(Some(role), "assets[].role")?).ok_or("\"assets[].role\" must be a role".to_owned())).transpose()?;
    let order = order.map(|order| count(Some(order)).ok_or("\"assets[].order\" must not be negative".to_owned())).transpose()?;
    Ok(Member { asset: id(asset, "assets[].asset")?, role: role.unwrap_or(Role::Attachment), order: order.unwrap_or(0) })
}

/// `{ "change": <what>, ...its members }`.
fn signature_change(root: &Node<'_>) -> Result<signatures::Change, String> {
    use signatures::Change::{Add, Choose, Delete, Edit, Reorder};
    let [change, signature, name, body, ids] = root.fields(["change", "signature", "name", "body", "signatures"]);
    Ok(match text(change, "change")?.as_str() {
        "add" => Add { name: text(name, "name")?, body: text(body, "body")? },
        "edit" => Edit { id: text(signature, "signature")?, name: text(name, "name")?, body: text(body, "body")? },
        "delete" => Delete { id: text(signature, "signature")? },
        "reorder" => Reorder { ids: names(ids, "signatures")? },
        "choose" => Choose { id: signature.map(|id| text(Some(id), "signature")).transpose()? },
        _ => return Err("\"change\" names no change of the signatures".to_owned()),
    })
}

/// Submitted ids, whatever their form: what is no list of ids is the
/// decision's to tell.
fn connections(node: Node<'_>) -> Ids {
    if !node.is_array() {
        return Ids::Unlisted;
    }
    let Ok(ids) = list(Some(node), "", |element| id(Some(element), "")) else { return Ids::Malformed };
    let mut distinct: Vec<i64> = Vec::with_capacity(ids.len());
    distinct.extend(&ids);
    distinct.sort_unstable();
    distinct.dedup();
    if distinct.len() == ids.len() { Ids::Given(ids) } else { Ids::Given(distinct) }
}

/// `{ "mode", "random_count", "pages" }`, whatever their forms: what no Book
/// can have is the decision's to tell.
fn previews_of(node: Option<Node<'_>>) -> Result<Previews, String> {
    let [mode, random_count, pages] =
        node.filter(Node::is_object).ok_or("\"previews\" must be an object")?.fields(["mode", "random_count", "pages"]);
    let pages = pages.map_or(Ids::Unlisted, connections);
    Ok(Previews {
        mode: mode.and_then(|mode| previews::mode(&mode.text()?)),
        random_count: random_count
            .filter(|count| !count.is_object() && !count.is_array())
            .and_then(|count| previews::count(count.value().as_i64()?)),
        pages: if let Ids::Given(mut pages) = pages {
            pages.sort_unstable();
            Some(pages)
        } else {
            None
        },
    })
}

/// What a cover is made from: `{ "asset": <id> }`, `{ "managed": <id> }`, or
/// null for none.
pub(crate) fn cover(node: Node<'_>) -> Result<Option<Source>, String> {
    match node.is_object().then(|| node.fields(["asset", "managed"])) {
        Some([Some(asset), None]) => id(Some(asset), "asset").map(|asset| Some(Source::Asset(asset))),
        Some([None, Some(managed)]) => text(Some(managed), "managed").map(|managed| Some(Source::Managed(managed))),
        None if node.raw() == b"null" => Ok(None),
        _ => Err("\"expected\" names an \"asset\", a \"managed\" image or nothing".to_owned()),
    }
}

fn named_deletion(deletion: Node<'_>, owner_key: Option<Node<'_>>) -> Result<undo::Named, String> {
    let named = undo::Named { deletion: text(Some(deletion), "deletion")?, owner_key: text(owner_key, "owner_key")? };
    if [&named.deletion, &named.owner_key].into_iter().any(|text| !undo::identity(text)) {
        return Err("a deletion and its owner are named by 64 lowercase hexadecimal digits each".to_owned());
    }
    Ok(named)
}

/// Counted first, so that its storage is made once.
fn list<T>(node: Option<Node<'_>>, name: &str, item: impl Fn(Node<'_>) -> Result<T, String>) -> Result<Vec<T>, String> {
    let node = node.filter(Node::is_array).ok_or_else(|| format!("\"{name}\" must be an array"))?;
    let mut items = Vec::with_capacity(node.elements().count());
    for element in node.elements() {
        items.push(item(element)?);
    }
    Ok(items)
}

/// The tag ids, each once, in the order first named.
fn tags(node: Option<Node<'_>>) -> Result<Vec<i64>, String> {
    set(node, "tags")
}

fn set(node: Option<Node<'_>>, name: &str) -> Result<Vec<i64>, String> {
    let ids = list(node, name, |element| id(Some(element), name))?;
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(format!("\"{name}\" must name each one once"));
    }
    Ok(ids)
}

fn catalogue(node: Option<Node<'_>>) -> Result<Catalogue, String> {
    Catalogue::parse(&text(node, "catalogue")?).ok_or_else(|| "\"catalogue\" must be \"status\" or \"projectType\"".to_owned())
}

fn flag(node: Option<Node<'_>>, name: &str) -> Result<bool, String> {
    match node.map(|node| node.value()) {
        Some(Value::Bool(flag)) => Ok(flag),
        _ => Err(format!("\"{name}\" must be a boolean")),
    }
}

/// A stated generation; anything else states none, which matches none.
fn count(node: Option<Node<'_>>) -> Option<i64> {
    node.and_then(|node| node.value().as_i64()).filter(|count| (0..=MAX_SAFE_INTEGER).contains(count))
}

fn page(node: Option<Node<'_>>) -> Result<Page, String> {
    Page::parse(&text(node, "page")?).ok_or_else(|| "\"page\" must name a page with saved defaults".to_owned())
}

fn scope(node: Option<Node<'_>>) -> Result<Scope, String> {
    Scope::parse(&text(node, "scope")?).ok_or_else(|| "\"scope\" must be \"global\" or \"project\"".to_owned())
}

/// A submitted value, whatever its form: whether an option can have it is the
/// decision's to tell, with the option's message.
fn submitted(node: Node<'_>) -> Submitted {
    if node.is_array() {
        return list(Some(node), "", |item| text(Some(item), "")).map_or(Submitted::Unusable, Submitted::Many);
    }
    node.string().map_or(Submitted::Unusable, Submitted::One)
}

/// The members of an object that names only `known` things, in their order.
fn named<const N: usize>(node: Option<Node<'_>>, name: &str, known: [&'static str; N]) -> Result<[Option<Submitted>; N], String> {
    let node = node.filter(Node::is_object).ok_or_else(|| format!("\"{name}\" must be an object"))?;
    if node.members().any(|member| !member.key.string().is_some_and(|key| known.contains(&key.as_str()))) {
        return Err(format!("\"{name}\" names something unknown"));
    }
    Ok(node.fields(known).map(|value| value.map(submitted)))
}

/// The submitted options of `page`.
fn values(page: Page, node: Option<Node<'_>>) -> Result<Values, String> {
    let definitions = page.definitions();
    // Names beyond the page's own match no member.
    let known: [&'static str; defaults::OPTIONS] = std::array::from_fn(|at| definitions.get(at).map_or("", |definition| definition.name));
    let mut values: Values = named(node, "values", known)?.into();
    values.truncate(definitions.len());
    Ok(values)
}

/// `{ "pages": { <page>: { <option>: value } }, "images": { ... },
/// "clock_format", "note_revisions", "rebuilds" }`, whose absent members were
/// not submitted.
fn complete(root: &Node<'_>) -> Result<Settings, String> {
    let [pages, images, clock_format, note_revisions, rebuilds] =
        root.fields(["pages", "images", "clock_format", "note_revisions", "rebuilds"]);
    let submitted_pages = pages.filter(Node::is_object).ok_or("\"pages\" must be an object")?;
    let mut pages: Vec<(Page, Values)> = Vec::with_capacity(submitted_pages.members().count());
    for member in submitted_pages.members() {
        let page = Page::parse(&member.key.string().unwrap_or_default())
            .filter(|page| matches!(page, Page::NewProject | Page::Releases | Page::Calendar))
            .filter(|page| pages.iter().all(|(known, _)| known != page))
            .ok_or("\"pages\" names each page the Settings save, once")?;
        pages.push((page, values(page, Some(member.value))?));
    }
    let images = images.map(|images| named::<IMAGES>(Some(images), "images", settings::image_settings())).transpose()?;
    Ok(Settings {
        pages,
        images,
        clock_format: clock_format.map(submitted),
        note_revisions: note_revisions.map(submitted),
        rebuilds: flag(rebuilds, "rebuilds")?,
    })
}

/// A keyed creation's JSON text, exactly as the application fingerprints it,
/// and without a name it refuses before it admits one.
fn canonical(node: Option<Node<'_>>, name: &str, paths: bool) -> Result<String, String> {
    let text = text(node, name)?;
    let value = presets::text::canonical(&text).ok_or_else(|| format!("\"{name}\" must be canonical JSON text"))?;
    if !value.is_object() || presets::forbidden(value, paths) {
        return Err(format!("\"{name}\" must be an object without a forbidden name"));
    }
    Ok(text)
}

/// `{ "operation": "create", "claims": { operation_id, generation, owner_key,
/// operation_type, target_scope, admission_deadline, capability },
/// "fingerprint": { version, digest }, "intent": { ... }, "delivery"?: { ... } }`.
fn keyed(root: &Node<'_>, admission: SpecificationAuthority) -> Result<Request, String> {
    fn object<'a>(node: Option<Node<'a>>, name: &str) -> Result<Node<'a>, String> {
        node.filter(Node::is_object).ok_or_else(|| format!("\"{name}\" must be an object"))
    }
    let [claimed, fingerprint, intent, delivery] = root.fields(["claims", "fingerprint", "intent", "delivery"]);
    let [operation_id, generation, owner_key, operation_type, scope, deadline, capability] = object(claimed, "claims")?.fields([
        "operation_id",
        "generation",
        "owner_key",
        "operation_type",
        "target_scope",
        "admission_deadline",
        "capability",
    ]);
    let (operation_id, generation, owner_key) = (
        text(operation_id, "claims.operation_id")?,
        text(generation, "claims.generation")?,
        text(owner_key, "claims.owner_key")?,
    );
    let (operation_type, scope) = (text(operation_type, "claims.operation_type")?, text(scope, "claims.target_scope")?);
    let deadline = id(deadline, "claims.admission_deadline")?;
    let capable = text(capability, "claims.capability")?;
    let capability = match capable.as_str() {
        "deliver" => Capability::Deliver,
        "verify" => Capability::Verify,
        _ => return Err("\"claims.capability\" must be \"deliver\" or \"verify\"".to_owned()),
    };
    let kind = Kind::of(&operation_type, &scope).ok_or("the claims name no creation this worker completes in that scope")?;
    let claims = Claims::new(kind, &operation_id, &generation, &owner_key, deadline, capability)?;
    let [version, digest] = object(fingerprint, "fingerprint")?.fields(["version", "digest"]);
    let (version, digest) = (id(version, "fingerprint.version")?, text(digest, "fingerprint.digest")?);
    let fingerprint = Fingerprint::new(version, &digest)?;
    let intent = object(intent, "intent")?;
    let member = |name: &'static str| intent.fields([name])[0];
    let intent = match kind {
        Kind::Tag => Intent::Tag { name: text(member("name"), "intent.name")? },
        Kind::ProjectOption(_) => {
            Intent::ProjectOption { name: text(member("name"), "intent.name")?, color: text(member("color"), "intent.color")? }
        }
        Kind::DefaultCategory => Intent::DefaultCategory {
            display_name: text(member("displayName"), "intent.displayName")?,
            directory_slug: text(member("directorySlug"), "intent.directorySlug")?,
            enabled: flag(member("enabled"), "intent.enabled")?,
        },
        Kind::Preset(kind) => Intent::Preset {
            kind: of_type(member("operationType"), kind)?,
            display_name: text(member("displayName"), "intent.displayName")?,
            config: canonical(member("config"), "intent.config", true)?,
        },
        Kind::PresetImport(kind) => Intent::PresetImport {
            kind: of_type(member("operationType"), kind)?,
            bundle: canonical(member("bundle"), "intent.bundle", false)?,
        },
        Kind::Book => Intent::Book { title: text(member("title"), "intent.title")? },
        Kind::Chapter(_) => Intent::Chapter { title: text(member("title"), "intent.title")? },
        Kind::BookPage(_) | Kind::ChapterPage(_) => Intent::Page {
            title: text(member("title"), "intent.title")?,
            content: text(member("content"), "intent.content")?,
            projects: set(member("projectIds"), "intent.projectIds")?,
            assets: set(member("assetIds"), "intent.assetIds")?,
        },
        Kind::ProjectNote(_) => {
            let within = |name: &'static str| member(name).filter(|node| node.raw() != b"null").map(|node| id(Some(node), name)).transpose();
            let (book, chapter) = (within("bookId")?, within("chapterId")?);
            if book.is_none() && chapter.is_none() {
                return Err("\"intent\" names a \"bookId\" or a \"chapterId\"".to_owned());
            }
            Intent::ProjectNote {
                book,
                chapter,
                title: text(member("title"), "intent.title")?,
                content: text(member("content"), "intent.content")?,
                assets: set(member("assetIds"), "intent.assetIds")?,
            }
        }
        Kind::Release | Kind::AssetsRelease(_) => {
            let project = id(member("projectId"), "intent.projectId")?;
            if matches!(kind, Kind::AssetsRelease(of) if of != project) {
                return Err("\"intent.projectId\" must be the project of its scope".to_owned());
            }
            let optional = |name: &'static str| member(name).filter(|node| node.raw() != b"null").map(|node| text(Some(node), name)).transpose();
            let draft = Draft {
                title: text(member("title"), "intent.title")?,
                description: text(member("description"), "intent.description")?,
                notes: text(member("notes"), "intent.notes")?,
                undated: flag(member("noSetReleaseDate"), "intent.noSetReleaseDate")?,
                date: optional("plannedDate")?,
                time: optional("plannedTime")?,
                link: optional("patreonUrl")?,
                platforms: member("platforms").filter(|node| node.raw() != b"null").map(|node| names(Some(node), "intent.platforms")).transpose()?,
            };
            if draft.undated && (draft.date.is_some() || draft.time.is_some()) {
                return Err("an intent without a date names none".to_owned());
            }
            let assets = match kind {
                Kind::AssetsRelease(_) => Some(set(member("assetIds"), "intent.assetIds")?),
                _ => None,
            };
            Intent::Release { project, draft: Box::new(draft), assets }
        }
        Kind::CategoryRelease { .. } => Intent::CategoryRelease,
        Kind::Signature => Intent::Signature { name: text(member("name"), "intent.name")?, body: text(member("body"), "intent.body")? },
        Kind::Activation(_) => Intent::Activation {
            platforms: member("platforms").filter(|node| node.raw() != b"null").map(|node| names(Some(node), "intent.platforms")).transpose()?,
            reprepare: flag(member("reprepare"), "intent.reprepare")?,
        },
        Kind::Reissue(_) => Intent::Reissue { session: text(member("sessionId"), "intent.sessionId")? },
        Kind::DisabledCategory(_) => return Err("a disabled project category is created by a job of its own".to_owned()),
    };
    let delivery = delivered(kind, delivery)?;
    if let SpecificationAuthority::Authorized(bound) = admission {
        let Bound::Creation(creation) = bound else {
            return Err("a keyed creation is accepted only under its request's own creation authority".to_owned());
        };
        let parts = crate::authentication::admission::CreationParts {
            owner_key: &owner_key,
            operation_id: &operation_id,
            generation: &generation,
            operation_type: &operation_type,
            target_scope: &scope,
            admission_deadline: deadline,
            capability: &capable,
            fingerprint_version: version,
            fingerprint: &digest,
            display_name: &intent.canonical(kind),
            directory_slug: "",
        };
        if !creation.binds(&parts) {
            return Err("the keyed creation is not the one its request's authority verified".to_owned());
        }
    }
    Ok(Request::Create { claims, fingerprint, intent, delivery })
}

/// What a delivery of a creation of `kind` adds: `{ "plannedDate",
/// "plannedTime" }`, `{ "intentHash", "expiresAt" }` or nothing.
fn delivered(kind: Kind, node: Option<Node<'_>>) -> Result<Delivery, String> {
    let two = |names: [&'static str; 2]| {
        let [first, second] = node.ok_or("the creation needs its \"delivery\"")?.fields(names);
        Ok::<_, String>((text(first, names[0])?, text(second, names[1])?))
    };
    match kind {
        Kind::CategoryRelease { .. } => two(["plannedDate", "plannedTime"]).map(|(date, time)| Delivery::Planned { date, time }),
        Kind::Activation(_) | Kind::Reissue(_) => {
            let (digest, expires_at) = two(["intentHash", "expiresAt"])?;
            let launch = Launch { digest, expires_at };
            if launch.sound() { Ok(Delivery::Launch(launch)) } else { Err("a launch names its digest and when it expires".to_owned()) }
        }
        _ if node.is_some() => Err("the creation takes no \"delivery\"".to_owned()),
        _ => Ok(Delivery::Nothing),
    }
}

/// The processing type an intent names, which must be its scope's.
fn of_type(node: Option<Node<'_>>, scope: Type) -> Result<Type, String> {
    match Type::parse(&text(node, "intent.operationType")?) {
        Some(kind) if kind == scope => Ok(kind),
        _ => Err("\"intent.operationType\" must be the processing type of its scope".to_owned()),
    }
}

/// What an unkeyed change established.
#[derive(Debug)]
enum Applied {
    Project(tagging::ArchivedProject),
    /// A tag, and whether it was created or its name changed.
    Tag(creation::TagRow, bool),
    Option(creation::OptionEntry),
    Tags(tagging::Replaced),
    /// How many options or categories were ordered, or projects moved.
    Count(i64),
    Defaults(defaults::Saved),
    Reset(defaults::Reset),
    Activated(defaults::Activated),
    Settings(settings::SettingsSaved),
    /// Whether a setting's value is another than before.
    Setting(bool),
    /// Likewise the NSFW filter's, with its tag if that was created.
    NsfwFilter(bool, Option<creation::TagRow>),
    Preference(management::StoredPreference),
    DeletedCategory(default_categories::Deleted),
    /// A preset, and whether its name or settings are others than before.
    Preset(stored::PresetRow, bool),
    /// Likewise a scale map.
    ScaleMap(watermarks::ScaleMap, bool),
    /// A Book or a Chapter, and whether its title is another than before.
    /// Likewise a Page, and whether anything of it is.
    Record(Entity, bool),
    Ordered(Ordered),
    Moved(notes::Moved),
    Deleted(undo::Deleted),
    Restored(undo::Restored),
    Cover(Selected),
    Cleared(Cleared),
    Imported(Received),
    Release(Box<releases::Changed>),
    Published(Box<releases::Published>),
    Membership(releases::Membership),
    Notifications(Box<notifying::Settings>),
    Done,
}

/// What an import did, with what the job reserved for telling it: given back
/// only once nothing of it is left.
#[derive(Debug)]
struct Received {
    imported: Imported,
    /// Held for its release alone, so it is the last to go.
    coverage: Option<Box<Reservation>>,
}

/// Likewise which records of missing assets were removed.
#[derive(Debug)]
struct Cleared {
    removed: missing::Removed,
    coverage: Option<Box<Reservation>>,
}

/// A keyed creation's ledger disposition.
#[derive(Debug)]
struct Keyed {
    operation_id: String,
    disposition: &'static str,
    /// Resolved before this delivery completed it: work of the first commit
    /// belongs only to a delivery that is not a replay.
    replayed: bool,
    state: Option<String>,
    outcome_code: Option<String>,
    result: Option<Resolved>,
}

/// What a job established, retained as its result.
#[derive(Debug)]
pub struct Outcome {
    operation: &'static str,
    /// `committed`, `refused`, `failed` (certainly not committed),
    /// `uncertain` (may have committed) or `stopped` (before any attempt).
    outcome: &'static str,
    refusal: Option<Refusal>,
    applied: Option<Applied>,
    /// Attempted again after an attempt whose commit may have applied: what is
    /// reported rests on the records the next attempt read.
    recovered: bool,
    keyed: Option<Keyed>,
    failure: Option<String>,
}

impl Outcome {
    fn new(operation: &'static str) -> Outcome {
        Outcome { operation, outcome: "failed", refusal: None, applied: None, recovered: false, keyed: None, failure: None }
    }

    fn refused(&mut self, refusal: Refusal) {
        self.outcome = "refused";
        self.refusal = Some(refusal);
    }
}

fn facts_json(facts: &releases::Facts) -> Value {
    json!({
        "id": facts.id, "project_id": facts.project, "title": facts.title, "planned_date": facts.planned_date,
        "planned_time": facts.planned_time, "published_date": facts.published_date, "created_at": facts.created_at,
        "updated_at": facts.updated_at, "archived_at": facts.archived_at, "project_title": facts.project_title,
        "project_status": facts.project_status, "project_archived": facts.project_archived, "project_type": facts.project_type,
    })
}

fn applied_json(applied: &Applied) -> Value {
    match applied {
        Applied::Project(project) => json!({ "project": {
            "id": project.id, "status": project.status, "project_type": project.project_type, "archived_at": project.archived_at,
        } }),
        Applied::Tag(tag, changed) => json!({ "tag": Entity::Tag(tag.clone()).json(), "changed": changed }),
        Applied::Option(option) => json!({ "option": Entity::ProjectOption(option.clone()).json() }),
        Applied::Tags(tags) => json!({ "project_id": tags.project, "assigned": tags.assigned, "removed": tags.removed }),
        Applied::Count(count) => json!({ "count": count }),
        Applied::Defaults(saved) => json!({ "generation": saved.generation, "changed": saved.changed }),
        Applied::Reset(reset) => json!({
            "generation": reset.generation, "deleted": reset.deleted, "changed": reset.changed,
            "previous_scope": reset.previous.map(Scope::name),
        }),
        Applied::Activated(activated) => {
            json!({ "previous_scope": activated.previous.name(), "active_scope": activated.active.name() })
        }
        Applied::Settings(saved) => {
            let changed: Map<String, Value> = saved.changed.iter().map(|(part, count)| ((*part).to_owned(), Value::from(*count))).collect();
            json!({ "changed": changed, "rebuild_queued": saved.rebuild_queued })
        }
        Applied::Setting(changed) => json!({ "changed": changed }),
        Applied::NsfwFilter(changed, created) => {
            json!({ "changed": changed, "created_tag": created.as_ref().map(|tag| Entity::Tag(tag.clone()).json()) })
        }
        Applied::Preference(preference) => json!({ "mode": preference.mode, "category_id": preference.category_id }),
        Applied::DeletedCategory(deleted) => json!({
            "category": Entity::DefaultCategory(deleted.category.clone()).json(),
            "browser_default": deleted.browser_default,
            "preview_category": deleted.preview_category,
        }),
        Applied::Preset(preset, changed) => json!({ "preset": Entity::Preset(preset.clone()).json(), "changed": changed }),
        Applied::ScaleMap(map, changed) => json!({ "scale_map": { "id": map.id, "entries": map.entries }, "changed": changed }),
        Applied::Record(record, changed) => json!({ "record": record.json(), "changed": changed }),
        Applied::Ordered(ordered) => json!({ "count": ordered.count, "changed": ordered.changed }),
        Applied::Moved(moved) => json!({
            "record": Entity::Page(moved.page.clone()).json(),
            "from": { "book_id": moved.from_book, "chapter_id": moved.from_chapter },
        }),
        Applied::Deleted(deleted) => json!({
            "record": Entity::Page(deleted.page.clone()).json(),
            "created_at": deleted.recoverable.map(|(created_at, _)| created_at),
            "expires_at": deleted.recoverable.map(|(_, expires_at)| expires_at),
        }),
        Applied::Restored(restored) => json!({
            "page_id": restored.page, "book_id": restored.book, "chapter_id": restored.chapter, "restored_at": restored.at,
        }),
        Applied::Cover(selected) => json!({ "changed": selected.changed, "project_id": selected.project }),
        // Assigned, as `json!` copies whatever it is given.
        Applied::Cleared(Cleared { removed: missing::Removed { removed, published }, .. }) => {
            let mut told = json!({ "removed": { "count": removed.count }, "published": { "count": published.count } });
            told["removed"]["ids"] = removed.ids.as_deref().into();
            told["published"]["ids"] = published.ids.as_deref().into();
            told
        }
        Applied::Imported(Received { imported, .. }) => {
            let mut told = json!({ "books": null, "unresolved": null });
            told["books"] = imported.books.iter().map(|book| json!([book.id, book.suffix, book.chapter, book.page])).collect();
            told["unresolved"] = imported.unresolved.as_str().into();
            told
        }
        Applied::Release(done) => json!({
            "release": facts_json(&done.facts), "changed": done.changed, "rescheduled": done.rescheduled,
            "previous": { "planned_date": done.previous.0, "planned_time": done.previous.1 },
            "platforms": done.platforms, "asset_count": done.assets,
        }),
        Applied::Published(done) => json!({
            "release": facts_json(&done.facts), "asset_count": done.assets, "preparable": done.preparable,
            "previous_status": done.previous_status, "status_asked": done.status_asked,
        }),
        Applied::Membership(done) => {
            let roles: Map<String, Value> =
                Role::EVERY.iter().zip(done.roles).map(|(role, count)| (role.name().to_owned(), Value::from(count))).collect();
            json!({
                "project_id": done.project, "added": done.added, "removed": done.removed, "already": done.already, "roles": roles,
                "changed": done.changed,
            })
        }
        Applied::Notifications(settings) => json!({ "settings": settings.document() }),
        Applied::Done => json!({}),
    }
}

/// The job's retained result as the job reply reports it, under [`KIND`].
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<Outcome>()?;
    let refusal = outcome.refusal.as_ref();
    let fields: Map<String, Value> = refusal
        .into_iter()
        .flat_map(|refusal| &refusal.fields)
        .map(|field| (field.field.to_owned(), Value::from(field.message.as_str())))
        .collect();
    let mut told = json!({ KIND: {
        "operation": outcome.operation,
        "outcome": outcome.outcome,
        "refusal": refusal.map(|refusal| refusal.code),
        "fields": if fields.is_empty() { Value::Null } else { Value::Object(fields) },
        "applied": null,
        "recovered": outcome.recovered,
        "failure": outcome.failure,
        "keyed": outcome.keyed.as_ref().map(|keyed| json!({
            "operation_id": keyed.operation_id,
            "disposition": keyed.disposition,
            "replayed": keyed.replayed,
            "state": keyed.state,
            "outcome_code": keyed.outcome_code,
            "result": keyed.result.as_ref().map(Resolved::json),
        })),
    }});
    if let Some(applied) = &outcome.applied {
        told[KIND]["applied"] = applied_json(applied);
    }
    Some(told)
}

/// `text`, cut at a character boundary within [`DETAIL_BYTES`].
fn detail(text: &str) -> String {
    let mut end = text.len().min(DETAIL_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// A refused project preference, as every other change tells a refusal.
fn refused_preference(refused: management::Refused) -> Refusal {
    let code = match &refused {
        management::Refused::Invalid(_) => settings::VALUE_INVALID,
        other => other.code(),
    };
    let errors = if let management::Refused::Invalid(errors) = refused { errors } else { Vec::new() };
    let fields = errors.into_iter().map(|error| FieldMessage { field: error.field, message: error.message.to_owned() });
    Refusal { code, fields: fields.collect() }
}

/// The command a job waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    /// How much a deletion's snapshot, or what else the change reads, takes.
    Measure,
    /// An unkeyed change's one transaction.
    Apply,
    Admit,
    Complete,
}

/// One change: decodes its specification, reserves its capacity and waits for
/// the write owner's transactions.
pub struct Changing {
    composition: Arc<Composition>,
    request: Option<Request>,
    /// The database request unit, held between two commands.
    unit: Option<Reservation>,
    /// The structure capacity, held until the job ends.
    held: Option<Reservation>,
    /// The size of a deletion's snapshot, or of what else the change reads, as
    /// last measured, and how often it was.
    measured: Option<u64>,
    measures: u8,
    pending: Option<Pending>,
    outcome: Option<Outcome>,
    /// The zone name notices are told stale under, if the client names it.
    zone: Option<String>,
    /// The specification claim, held until the structure capacity is:
    /// declared last, so a drop frees what it covers first.
    decoded: Option<Reservation>,
}

impl fmt::Debug for Changing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Changing").field("pending", &self.pending).finish_non_exhaustive()
    }
}

impl Changing {
    pub fn new(composition: Arc<Composition>) -> Changing {
        Changing {
            composition,
            request: None,
            unit: None,
            held: None,
            measured: None,
            measures: 0,
            pending: None,
            outcome: None,
            zone: None,
            decoded: None,
        }
    }

    fn start(mut self: Box<Self>, execution: &Execution<'_>, specification: crate::jobs::Specification) -> Next {
        let crate::jobs::Specification { reservation, bytes, admission, .. } = specification;
        let mut request = match Request::parse(&bytes, admission) {
            Ok(request) => request,
            Err(error) => return Next::Done(Err(detail(&error))),
        };
        if request.may_outdate() {
            let [zone] = Node::root(&bytes).fields(["time_zone"]);
            self.zone = zone.and_then(|zone| zone.string()).filter(|zone| valid_zone(zone));
        }
        if let Request::ImportBooks(import) = &mut request {
            import.keep(bytes);
        } else {
            drop(bytes);
        }
        self.decoded = reservation;
        let mut outcome = Outcome::new(request.name());
        if let Request::Create { claims, .. } = &request {
            outcome.keyed = Some(Keyed {
                operation_id: claims.operation_id().to_owned(),
                disposition: "admission-failed",
                replayed: false,
                state: None,
                outcome_code: None,
                result: None,
            });
        }
        // The owner a specification names is none until the request's own
        // authority says it is the requester.
        if let (Some(named), SpecificationAuthority::Authorized(bound)) = (request.deletion(), admission)
            && !matches!(bound, Bound::DeletedPages(owner) if owner.is(&named.owner_key))
        {
            outcome.refused(Refusal::code(undo::UNAVAILABLE));
            self.outcome = Some(outcome);
            return self.end(execution);
        }
        self.outcome = Some(outcome);
        self.request = Some(request);
        self.reserve(0)
    }

    /// Waits for everything the change holds, with a snapshot of `snapshot`
    /// bytes. Holds nothing meanwhile but its request, whose few texts are
    /// counted again with it.
    fn reserve(self: Box<Self>, snapshot: u64) -> Next {
        let of = |request: &Request| {
            let notices = if request.may_outdate() { notifying::demand(NOTIFYING_COVERED) } else { 0 };
            request.held_bytes() + request.measured_bytes(snapshot) + notices
        };
        let zone = 2 * self.zone.as_ref().map_or(0, crate::specification::string);
        let structure = FIXED_BYTES + zone + self.request.as_ref().map_or(0, of);
        Next::Await(
            self,
            Wait::Reserve {
                class: Class::Ordinary,
                needs: vec![(Resource::DatabaseRequests, Need::count(1)), (Resource::Structures, Need::new(0, structure))],
            },
        )
    }

    /// The snapshot measures `bytes`: waits for what it takes.
    fn sized(mut self: Box<Self>, bytes: u64) -> Next {
        self.measured = Some(bytes);
        self.unit = None;
        self.held = None;
        self.reserve(bytes)
    }

    fn reserved(mut self: Box<Self>, mut reservation: Reservation) -> Next {
        drop(self.decoded.take());
        let first = match &self.request {
            Some(request) if request.is_measured() && self.measured.is_none() => Pending::Measure,
            Some(Request::Create { .. }) => Pending::Admit,
            Some(_) => Pending::Apply,
            None => return Next::Done(Err("the request was not validated".to_owned())),
        };
        let Ok(unit) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
            return Next::Done(Err("the reservation holds no database request unit".to_owned()));
        };
        self.unit = Some(unit);
        self.held = Some(reservation);
        self.send(first)
    }

    fn send(mut self: Box<Self>, pending: Pending) -> Next {
        let Some(reservation) = self.unit.take() else {
            return Next::Done(Err("the job holds no database request unit".to_owned()));
        };
        self.pending = Some(pending);
        Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation })
    }

    fn outcome(&mut self) -> &mut Outcome {
        self.outcome.get_or_insert_with(|| Outcome::new("unknown"))
    }

    fn end(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let outcome = self.outcome.take().unwrap_or_else(|| Outcome::new("unknown"));
        let settled = execution.settle_processing(
            &format!("catalogue change {}", outcome.operation),
            matches!(outcome.outcome, "committed" | "refused"),
            outcome.failure.as_deref(),
            || Some(format!("the catalogue change {} ended {}", outcome.operation, outcome.outcome)),
        );
        execution.retain_held(Arc::new(outcome));
        Next::Done(settled)
    }

    /// A transaction that did not commit, or may have.
    fn unwritten(mut self: Box<Self>, execution: &Execution<'_>, pending: Pending, disposition: Disposition, attempt: &WriteOutcome) -> Next {
        let uncertain = disposition == Disposition::Uncertain;
        let outcome = self.outcome();
        outcome.outcome = if uncertain { "uncertain" } else { "failed" };
        let why = match attempt {
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => fault.detail.to_string(),
            WriteOutcome::NotAttempted(refusal) => format!("not attempted: {refusal:?}"),
            WriteOutcome::Committed(_) => String::new(),
        };
        outcome.failure = Some(detail(&format!("the {} transaction did not commit ({}): {why}", outcome.operation, disposition.name())));
        if let Some(keyed) = outcome.keyed.as_mut() {
            keyed.disposition = match (pending, uncertain) {
                (_, true) => "outcome-unknown",
                (Pending::Admit, false) => "admission-failed",
                (_, false) => "execution-failed",
            };
        }
        self.end(execution)
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let Some(pending) = self.pending.take() else {
            return Next::Done(Err("a write completed that the job did not wait for".to_owned()));
        };
        let disposition = written.disposition();
        let recovered = written.uncertain;
        let Written { outcome: attempt, reservation, .. } = written;
        self.unit = Some(reservation);
        let decision = match attempt {
            WriteOutcome::Committed(decision) => decision,
            attempt => return self.unwritten(execution, pending, disposition, &attempt),
        };
        self.outcome().recovered |= recovered;
        let nothing = || Next::Done(Err("the transaction decided nothing".to_owned()));
        match pending {
            Pending::Measure => return decision.take::<u64>().map_or_else(nothing, |bytes| self.sized(bytes)),
            Pending::Apply => {
                let Some(attempt) = decision.take::<undo::Attempt<Decided<Applied>>>() else { return nothing() };
                let undo::Attempt::Decided(decided) = attempt else {
                    self.measured = None;
                    self.measures += 1;
                    if self.measures < MEASURES {
                        return self.send(Pending::Measure);
                    }
                    self.outcome().failure = Some("what the change reads kept growing while it was prepared; nothing was changed".to_owned());
                    return self.end(execution);
                };
                let decided = decided.map(|applied| self.received(applied));
                let outcome = self.outcome();
                match decided {
                    Ok(applied) => {
                        outcome.outcome = "committed";
                        outcome.applied = Some(applied);
                    }
                    Err(refusal) => outcome.refused(refusal),
                }
            }
            Pending::Admit => match decision.take::<Admission>() {
                Some(Admission::Admitted { .. }) => return self.send(Pending::Complete),
                Some(Admission::Settled(settled)) => self.settled(settled),
                None => return nothing(),
            },
            Pending::Complete => match decision.take::<creation::Completion>() {
                Some(creation::Completion::Committed(entity)) => self.resolved("committed", None, Some(Resolved::Available(entity))),
                Some(creation::Completion::Rejected(refusal)) => {
                    self.resolved("rejected", Some(refusal.code), None);
                    self.outcome().refused(refusal);
                }
                Some(creation::Completion::Settled(settled)) => self.settled(settled),
                None => return nothing(),
            },
        }
        self.end(execution)
    }

    /// Leaves what an import did, or which records of missing assets were
    /// removed, the part of the job's reservation that is for telling it, which
    /// outlives the job.
    fn received(&mut self, mut applied: Applied) -> Applied {
        let Some(held) = &mut self.held else { return applied };
        let mut part = |bytes| held.split(Resource::Structures, Need::new(0, bytes)).ok().map(Box::new);
        match (&mut applied, &self.request) {
            (Applied::Imported(received), Some(Request::ImportBooks(import))) => received.coverage = part(import.told_bytes()),
            (Applied::Cleared(cleared), _) => cleared.coverage = part(cleared.removed.told_bytes()),
            _ => {}
        }
        applied
    }

    /// This delivery's own receipt.
    fn resolved(&mut self, state: &'static str, code: Option<&'static str>, result: Option<Resolved>) {
        let outcome = self.outcome();
        outcome.outcome = "committed";
        if let Some(keyed) = outcome.keyed.as_mut() {
            keyed.disposition = state;
            keyed.state = Some(state.to_owned());
            keyed.outcome_code = code.map(str::to_owned);
            keyed.result = result;
        }
    }

    /// What was found instead: a receipt resolved before, or a delivery that
    /// executes nothing. A receipt found after an uncertain attempt of this
    /// delivery may be that attempt's own, which only the records can tell:
    /// it is a replay.
    fn settled(&mut self, settled: Settled) {
        let disposition = settled.disposition();
        let receipt = settled.receipt();
        let outcome = self.outcome();
        outcome.outcome = if disposition == "committed" { "committed" } else { "refused" };
        if let Some(keyed) = outcome.keyed.as_mut() {
            keyed.disposition = disposition;
            keyed.replayed = true;
            if let Some(receipt) = receipt {
                keyed.state = Some(receipt.state);
                keyed.outcome_code = receipt.outcome_code;
                keyed.result = receipt.result;
            }
        }
    }

    /// What the job's one transaction writes for an unkeyed change.
    fn apply(request: &Request, w: &Write<'_>) -> Result<Decided<Applied>, PersistenceError> {
        Ok(match request {
            Request::ArchiveProject { project } => w.archive_project(*project)?.map(Applied::Project),
            Request::EnsureTag { name } => w.ensure_tag(name)?.map(|(tag, created)| Applied::Tag(tag, created)),
            Request::RenameTag { tag, name } => w.rename_tag(*tag, name)?.map(|(tag, changed)| Applied::Tag(tag, changed)),
            Request::DeleteTag { tag } => w.delete_tag(*tag)?.map(|()| Applied::Done),
            Request::ReplaceProjectTags { project, tags } => w.replace_project_tags(*project, tags)?.map(Applied::Tags),
            Request::ReplaceAssetTags { project, asset, tags, reviewed } => {
                w.replace_asset_tags(*project, *asset, tags, reviewed)?.map(Applied::Tags)
            }
            Request::RecolorOption { catalogue, value, color } => w.recolor_option(*catalogue, value, color)?.map(Applied::Option),
            Request::ReorderOptions { catalogue, values } => {
                w.reorder_options(*catalogue, values)?.map(|count| Applied::Count(i64::try_from(count).unwrap_or(i64::MAX)))
            }
            Request::DeleteOption { catalogue, value, replacement } => {
                w.delete_option(*catalogue, value, replacement.as_deref())?.map(Applied::Count)
            }
            Request::SavePageDefaults { page, values, expected, scoped } => {
                w.save_page_defaults(*page, values, *expected, *scoped)?.map(Applied::Defaults)
            }
            Request::ResetPageDefaults { page, project: Some(project), .. } => {
                w.reset_project_page_defaults(*page, *project)?.map(Applied::Reset)
            }
            Request::ResetPageDefaults { page, expected, project: None } => w.reset_page_defaults(*page, *expected)?.map(Applied::Reset),
            Request::ActivatePageScope { page, project, scope } => w.activate_page_scope(*page, *project, *scope)?.map(Applied::Activated),
            Request::SaveSettings(settings) => w.save_settings(settings)?.map(Applied::Settings),
            Request::SetNsfwFilter { enabled } => {
                w.set_nsfw_filter(*enabled)?.map(|(changed, created)| Applied::NsfwFilter(changed, created))
            }
            Request::SetOpenLocally { folder } => w.set_open_locally(folder.as_deref())?.map(Applied::Setting),
            Request::SetBrowserDefault { value } => w.set_browser_default(value)?.map(Applied::Setting),
            Request::SetProjectBrowserDefault { project, value } => {
                w.set_project_preference(*project, PreferenceValue::parse(value))?.map(Applied::Preference).map_err(refused_preference)
            }
            Request::SetPreviewCategory { value } => w.set_preview_category(value)?.map(Applied::Setting),
            Request::EditDefaultCategory { category, name, slug, reviewed: [reviewed_name, reviewed_slug] } => {
                w.edit_default_category(*category, name, slug, [reviewed_name, reviewed_slug])?.map(|()| Applied::Done)
            }
            Request::EnableDefaultCategory { category, enabled } => w.enable_default_category(*category, *enabled)?.map(|()| Applied::Done),
            Request::ReorderDefaultCategories { categories } => {
                w.reorder_default_categories(categories)?.map(|count| Applied::Count(i64::try_from(count).unwrap_or(i64::MAX)))
            }
            Request::DeleteDefaultCategory { category } => w.delete_default_category(*category)?.map(Applied::DeletedCategory),
            Request::QueueImageRebuild => w.queue_rebuild()?.map(|()| Applied::Done),
            Request::ClearLogs => w.clear_logs(now_ms())?.map(Applied::Count),
            Request::RenamePreset { preset, name } => {
                w.rename_preset(*preset, name)?.map(|(preset, changed)| Applied::Preset(preset, changed))
            }
            Request::ReplacePreset { preset, config } => {
                w.replace_preset(*preset, config)?.map(|(preset, changed)| Applied::Preset(preset, changed))
            }
            Request::DeletePreset { preset } => w.delete_preset(*preset)?.map(|preset| Applied::Preset(preset, true)),
            Request::AddScaleMap { name, definition } => w.add_scale_map(name, definition)?.map(|map| Applied::ScaleMap(map, true)),
            Request::RenameScaleMap { map, name } => w.rename_scale_map(*map, name)?.map(|()| Applied::Done),
            Request::ReplaceScaleMap { map, definition } => {
                w.replace_scale_map(*map, definition)?.map(|(map, changed)| Applied::ScaleMap(map, changed))
            }
            Request::DeleteScaleMap { map } => w.delete_scale_map(*map)?.map(|()| Applied::Done),
            Request::RenameWatermark { watermark, name } => w.rename_watermark(*watermark, name)?.map(|()| Applied::Done),
            Request::ChooseWatermark { watermark } => w.choose_watermark(*watermark)?.map(Applied::Setting),
            Request::UpdateBook { book, title } => {
                w.update_book(*book, title.as_ref())?.map(|(book, changed)| Applied::Record(Entity::Book(book), changed))
            }
            Request::ReorderBooks { books } => w.reorder_books(books)?.map(Applied::Ordered),
            Request::DeleteBook { book } => w.delete_book(*book)?.map(|book| Applied::Record(Entity::Book(book), true)),
            Request::UpdateChapter { chapter, title } => {
                w.update_chapter(*chapter, title.as_ref())?.map(|(chapter, changed)| Applied::Record(Entity::Chapter(chapter), changed))
            }
            Request::ReorderChapters { book, chapters } => w.reorder_chapters(*book, chapters)?.map(Applied::Ordered),
            Request::DeleteChapter { chapter } => {
                w.delete_chapter(*chapter)?.map(|chapter| Applied::Record(Entity::Chapter(chapter), true))
            }
            Request::ReorderContents { book, items } => w.reorder_contents(*book, items)?.map(Applied::Ordered),
            Request::UpdatePage { page, change } => {
                w.update_page(*page, change)?.map(|(page, changed)| Applied::Record(Entity::Page(page), changed))
            }
            Request::RestoreRevision { page, revision } => {
                w.restore_revision(*page, *revision)?.map(|(page, changed)| Applied::Record(Entity::Page(page), changed))
            }
            Request::MovePage { page, to } => w.move_page(*page, *to)?.map(Applied::Moved),
            Request::ReorderPages { of, pages } => w.reorder_pages(*of, pages)?.map(Applied::Ordered),
            Request::ReorderHierarchy { book, expected, target } => w.reorder_hierarchy(*book, expected, target)?.map(Applied::Setting),
            Request::ReorderRelated { project, expected, notes } => w.reorder_related(*project, expected, notes)?.map(Applied::Ordered),
            Request::ReplacePreviews { book, previews } => w.replace_previews(*book, previews)?.map(|()| Applied::Done),
            Request::SaveBookDefaults { book, navigation, previews } => {
                w.save_book_defaults(*book, navigation, previews)?.map(|()| Applied::Done)
            }
            Request::SelectCover { book, asset, expected } => w.select_cover(*book, *asset, expected.as_ref())?.map(Applied::Cover),
            Request::ClearCover { book, expected } => w.clear_cover(*book, expected.as_ref())?.map(Applied::Cover),
            Request::SelectPrimaryImage { project, asset } => w.select_primary_image(*project, *asset)?.map(Applied::Cover),
            Request::ClearPrimaryImage { project, asset } => w.clear_primary_image(*project, *asset)?.map(Applied::Cover),
            Request::ImportBooks(import) => {
                w.import_books(import, &[])?.map(|imported| Applied::Imported(Received { imported, coverage: None }))
            }
            Request::UpdateRelease { release, edit } => w.update_release(*release, edit)?.map(|done| Applied::Release(Box::new(done))),
            Request::ArchiveRelease { release } => w.archive_release(*release)?.map(|done| Applied::Release(Box::new(done))),
            Request::DeleteRelease { release } => w.delete_release(*release)?.map(|done| Applied::Release(Box::new(done))),
            Request::ScheduleRelease { release, asked } => w.schedule_release(*release, asked)?.map(|done| Applied::Release(Box::new(done))),
            Request::PublishRelease { release, date, status } => {
                w.publish_release(*release, date, status)?.map(|done| Applied::Published(Box::new(done)))
            }
            Request::SelectAssets { release, members, membership } => w.select_assets(*release, members, *membership)?.map(Applied::Membership),
            Request::AddAssets { release, project, assets, once } => w.add_assets(*release, *project, assets, *once)?.map(Applied::Membership),
            Request::RemoveAsset { release, asset, missing } => w.remove_asset(*release, *asset, *missing)?.map(Applied::Membership),
            Request::SetAssetRole { release, asset, role } => w.set_asset_role(*release, *asset, role)?.map(Applied::Membership),
            Request::MoveAsset { release, asset, up } => w.move_asset(*release, *asset, *up)?.map(Applied::Membership),
            Request::SetPreparation { enabled, platforms } => w.set_preparation(*enabled, platforms.as_deref())?.map(Applied::Setting),
            Request::DeletePage { page, undo: None } => w.delete_page(*page)?.map(Applied::Deleted),
            Request::DeletePage { undo: Some(_), .. }
            | Request::UndoDeletion(_)
            | Request::ChangeSignatures(_)
            | Request::SaveNotifications { .. }
            | Request::RecordNotificationTest { .. }
            | Request::RemoveMissing { .. } => {
                return Err(PersistenceError::Conflict("what the change reads is measured first".to_owned()));
            }
            Request::Create { .. } => return Err(PersistenceError::Conflict("a keyed creation has transactions of its own".to_owned())),
        })
    }

    /// The size of the snapshot of the deletion `request` makes or undoes, of
    /// the document it reads, or of what the removal of missing assets holds.
    /// `root` is the label under which native work records the projects' files.
    fn measure(request: &Request, root: &str, w: &Write<'_>) -> Result<u64, PersistenceError> {
        match request {
            Request::RemoveMissing { project } => w.missing_bytes(*project, root),
            request if request.reads_signatures() => Ok(w.signatures_bytes()? + SIGNATURES_SLACK),
            Request::DeletePage { page, undo: Some(_) } => w.deletion_bytes(*page),
            Request::UndoDeletion(undoing) => w.restoration_bytes(undoing),
            Request::SaveNotifications { .. } => Ok(w.notification_settings_bytes()?.document + NOTIFYING_SLACK),
            Request::RecordNotificationTest { .. } => Ok(w.notification_results_bytes()?.document + NOTIFYING_SLACK),
            _ => Ok(0),
        }
    }

    /// [`Changing::apply`] for every unkeyed change, what was measured of it
    /// being of at most `measured` bytes.
    fn attempt(request: &Request, measured: u64, root: &str, w: &Write<'_>) -> Result<undo::Attempt<Decided<Applied>>, PersistenceError> {
        fn told<T>(attempt: undo::Attempt<Decided<T>>, applied: fn(T) -> Applied) -> undo::Attempt<Decided<Applied>> {
            match attempt {
                undo::Attempt::Decided(decided) => undo::Attempt::Decided(decided.map(applied)),
                undo::Attempt::Outgrown => undo::Attempt::Outgrown,
            }
        }
        let attempt = match request {
            Request::DeletePage { page, undo: Some(named) } => told(w.delete_page_with_undo(*page, named, measured)?, Applied::Deleted),
            Request::UndoDeletion(undoing) => told(w.restore_page(undoing, measured)?, Applied::Restored),
            Request::ChangeSignatures(change) => told(w.change_signatures(change, measured)?, |_| Applied::Done),
            Request::RemoveMissing { project } => {
                told(w.remove_missing(*project, root, measured)?, |removed| Applied::Cleared(Cleared { removed, coverage: None }))
            }
            Request::SaveNotifications { preferences, ready } => {
                let measured = Measured { document: measured, ..Measured::default() };
                told(w.save_notifications(preferences, *ready, measured, now_ms())?, |saved| Applied::Notifications(Box::new(saved)))
            }
            Request::RecordNotificationTest { channel, sent, code, generation } => {
                // A test asked for before a Restore tells nothing of the
                // database after it.
                if w.of_generation(generation).is_some() {
                    return Ok(undo::Attempt::Decided(Err(Refusal::code(STALE_GENERATION))));
                }
                let at = crate::authentication::service::iso_timestamp(now_ms()).unwrap_or_default();
                let latest = Latest::of("test", *sent, code.as_deref(), at, None);
                match w.record_notification_result(*channel, &latest, Measured { document: measured, ..Measured::default() })? {
                    undo::Attempt::Decided(()) => undo::Attempt::Decided(Ok(Applied::Done)),
                    undo::Attempt::Outgrown => undo::Attempt::Outgrown,
                }
            }
            request => undo::Attempt::Decided(Changing::apply(request, w)?),
        };
        if request.changes_pages() {
            w.clear_expired_deletions();
        }
        Ok(attempt)
    }

    /// Creates what `intent` describes for the operation of `claims`, with
    /// its identity row: the entity, and its receipt's reference.
    fn create(w: &Write<'_>, claims: &Claims, intent: &Intent, within: &Within<'_>) -> Result<Decided<(Entity, i64)>, PersistenceError> {
        let &Within { delivery, signatures: measured, root } = within;
        match (claims.kind(), intent) {
            (Kind::Release | Kind::AssetsRelease(_), Intent::Release { project, draft, assets }) => {
                Changing::created_release(w, claims, w.create_release(*project, draft, assets.as_deref())?)
            }
            (Kind::CategoryRelease { project, category }, Intent::CategoryRelease) => {
                let Delivery::Planned { date, time } = delivery else { return Err(Changing::undelivered()) };
                Changing::created_release(w, claims, w.create_category_release(project, category, date, time)?)
            }
            (Kind::Signature, Intent::Signature { name, body }) => {
                let change = signatures::Change::Add { name: name.clone(), body: body.clone() };
                let undo::Attempt::Decided(decided) = w.change_signatures(&change, measured)? else {
                    return Err(PersistenceError::Conflict("the release signatures have outgrown what was reserved for them".to_owned()));
                };
                let added = match decided {
                    Ok(Some(added)) => added,
                    Ok(None) => return Err(PersistenceError::Conflict("no signature was added".to_owned())),
                    Err(refusal) => return Ok(Err(refusal)),
                };
                let id = w.record_created_signature(&added.id, claims)?;
                Ok(Ok((Entity::Signature(added), id)))
            }
            (Kind::Activation(release), Intent::Activation { platforms, reprepare }) => {
                let Delivery::Launch(launch) = delivery else { return Err(Changing::undelivered()) };
                Changing::created_attempt(w, claims, w.activate(release, platforms.as_deref(), *reprepare, launch, root)?)
            }
            (Kind::Reissue(release), Intent::Reissue { session }) => {
                let Delivery::Launch(launch) = delivery else { return Err(Changing::undelivered()) };
                Changing::created_attempt(w, claims, w.reissue(release, session, launch, root)?)
            }
            (Kind::Tag, Intent::Tag { name }) => match w.create_tag(name)? {
                Ok(tag) => {
                    w.record_created_tag(tag.id, claims)?;
                    let id = tag.id;
                    Ok(Ok((Entity::Tag(tag), id)))
                }
                Err(refusal) => Ok(Err(refusal)),
            },
            (Kind::ProjectOption(catalogue), Intent::ProjectOption { name, color }) => match w.add_option(catalogue, name, color)? {
                Ok(option) => {
                    let id = w.record_created_option(catalogue, &option.value, claims)?;
                    Ok(Ok((Entity::ProjectOption(option), id)))
                }
                Err(refusal) => Ok(Err(refusal)),
            },
            (Kind::DefaultCategory, Intent::DefaultCategory { display_name, directory_slug, enabled }) => {
                match w.add_default_category(display_name, directory_slug, *enabled)? {
                    Ok(category) => {
                        w.record_created_default_category(category.id, claims)?;
                        let id = category.id;
                        Ok(Ok((Entity::DefaultCategory(category), id)))
                    }
                    Err(refusal) => Ok(Err(refusal)),
                }
            }
            (Kind::Preset(_), Intent::Preset { kind, display_name, config }) => match w.add_preset(*kind, display_name, config)? {
                Ok(preset) => {
                    w.record_created_preset(preset.id, claims)?;
                    let id = preset.id;
                    Ok(Ok((Entity::Preset(preset), id)))
                }
                Err(refusal) => Ok(Err(refusal)),
            },
            (Kind::PresetImport(_), Intent::PresetImport { kind, bundle }) => {
                Ok(w.import_presets(*kind, bundle, claims)?.map(|batch| {
                    let id = batch.id;
                    (Entity::PresetImport(batch), id)
                }))
            }
            (Kind::Book, Intent::Book { title }) => match w.add_book(title)? {
                Ok(book) => {
                    w.record_created_book(book.id, claims)?;
                    let id = book.id;
                    Ok(Ok((Entity::Book(book), id)))
                }
                Err(refusal) => Ok(Err(refusal)),
            },
            (Kind::Chapter(book), Intent::Chapter { title }) => match w.add_chapter(book, title)? {
                Ok(chapter) => {
                    w.record_created_chapter(chapter.id, claims)?;
                    let id = chapter.id;
                    Ok(Ok((Entity::Chapter(chapter), id)))
                }
                Err(refusal) => Ok(Err(refusal)),
            },
            (kind, Intent::Page { title, content, projects, assets }) => {
                let container = kind.page_container().ok_or_else(|| PersistenceError::Conflict("the claims name no place for a Page".to_owned()))?;
                Changing::created_page(w, claims, w.add_page(container, title, content, projects, assets)?)
            }
            (Kind::ProjectNote(project), Intent::ProjectNote { book, chapter, title, content, assets }) => {
                Changing::created_page(w, claims, w.add_project_page(project, (*book, *chapter), title, content, assets)?)
            }
            _ => Err(PersistenceError::Conflict("the intent is another type's than the claims".to_owned())),
        }
    }

    fn undelivered() -> PersistenceError {
        PersistenceError::Conflict("the creation has no delivery of its own".to_owned())
    }

    fn created_release(w: &Write<'_>, claims: &Claims, added: Decided<releases::Created>) -> Result<Decided<(Entity, i64)>, PersistenceError> {
        let release = match added {
            Ok(release) => release,
            Err(refusal) => return Ok(Err(refusal)),
        };
        w.record_created_release(release.id, claims)?;
        let id = release.id;
        Ok(Ok((Entity::Release(release), id)))
    }

    fn created_attempt(
        w: &Write<'_>,
        claims: &Claims,
        added: Decided<crate::persistence::social_prep::Attempt>,
    ) -> Result<Decided<(Entity, i64)>, PersistenceError> {
        let attempt = match added {
            Ok(attempt) => attempt,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let id = w.record_created_attempt(&attempt, claims)?;
        Ok(Ok((Entity::Attempt(attempt), id)))
    }

    fn created_page(w: &Write<'_>, claims: &Claims, added: Decided<notes::Page>) -> Result<Decided<(Entity, i64)>, PersistenceError> {
        let page = match added {
            Ok(page) => page,
            Err(refusal) => return Ok(Err(refusal)),
        };
        w.record_created_page(page.id, claims)?;
        let id = page.id;
        Ok(Ok((Entity::Page(page), id)))
    }
}

impl Continuation for Changing {
    fn kind(&self) -> &'static str {
        KIND
    }

    /// The incoming text and everything its decoding holds at once: its own
    /// texts and ids, in storage counted first.
    fn specification_claim(&self, declared: Declared) -> u64 {
        crate::specification::archive_claim(declared.bytes)
    }

    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: None,
            phase: match self.pending {
                Some(Pending::Measure) => "measure",
                Some(Pending::Apply) => "apply",
                Some(Pending::Admit) => "admit",
                Some(Pending::Complete) => "complete",
                None => "between",
            },
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Authorized(specification) => self.start(execution, specification),
            Completion::Reserved(reservation) => self.reserved(reservation),
            Completion::Unreservable(_) if self.measured.is_some() && self.request.as_ref().is_some_and(|request| request.deletion().is_some()) => {
                self.outcome().refused(Refusal::code(undo::TOO_LARGE));
                self.end(execution)
            }
            Completion::Unreservable(exhausted) if self.request.as_ref().is_some_and(Request::removes_missing) => {
                self.outcome().failure = Some(detail(&format!("the missing assets can never be held: {exhausted}")));
                self.end(execution)
            }
            Completion::Unreservable(exhausted) => {
                Next::Done(Err(format!("the change's capacity can never be reserved: {exhausted}")))
            }
            Completion::Stopped | Completion::Retired => {
                self.outcome().outcome = "stopped";
                self.end(execution)
            }
            Completion::Written(written) => self.written(execution, written),
            _ => Next::Done(Err("a catalogue change is admitted only gated and waits for no claim or settlement".to_owned())),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let none = || PersistenceError::Conflict("the change has no pending command".to_owned());
        match (self.pending.ok_or_else(none)?, self.request.as_ref().ok_or_else(none)?) {
            (Pending::Measure, request) => Changing::measure(request, self.composition.root_label(), w).map(Decision::new),
            (Pending::Apply, request) => {
                let attempt = Changing::attempt(request, self.measured.unwrap_or(0), self.composition.root_label(), w)?;
                if let undo::Attempt::Decided(Ok(applied)) = &attempt
                    && let Some(scope) = request.outdates(applied)
                {
                    w.outdate_notifications(scope, self.zone.as_deref(), NOTIFYING_COVERED, now_ms());
                }
                Ok(Decision::new(attempt))
            }
            (Pending::Admit, Request::Create { claims, fingerprint, .. }) => w.admit_keyed_creation(claims, fingerprint).map(Decision::new),
            (Pending::Complete, Request::Create { claims, fingerprint, intent, delivery }) => {
                let within = Within { delivery, signatures: self.measured.unwrap_or(0), root: self.composition.root_label() };
                w.complete_keyed_creation(claims, fingerprint, |w| Changing::create(w, claims, intent, &within)).map(Decision::new)
            }
            _ => Err(none()),
        }
    }

    fn retries_uncertain(&self) -> bool {
        self.request.as_ref().is_some_and(Request::recognizes_its_effect)
    }
}

#[cfg(test)]
mod tests;
