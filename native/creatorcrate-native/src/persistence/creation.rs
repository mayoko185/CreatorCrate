//! Keyed creations completed by the Core: the transitions of the existing
//! `creation_operations` ledger (migration 049) for every operation type whose
//! entity a Core transaction creates ([`Kind`]). No schema and no receipt of
//! its own; rows and receipts written by the web layer before it are read and
//! resolved as they are.
//!
//! **A type** names its scope, its result reference and what creates and finds
//! its entity ([`Entity`]); everything else here is the same for all of them.
//!
//! **Trust.** The caller delivers a ticket's claims, a payload fingerprint and
//! the typed intent, which the request's own authority bound together
//! (`crate::authentication::admission::CreationBinding`). Nothing here derives
//! a key or trusts a claim beyond the row: every transition is guarded by the
//! row's whole identity (operation, generation, owner, type and scope), its
//! state and its bound fingerprint, and by the database's own generation read
//! in the same statement.
//!
//! **Two transactions.** *Admission* ([`Write::admit_keyed_creation`]) binds the
//! payload of an `issued` row before its deadline (`accepted`), or matches the
//! fingerprint of a row already bound. *Completion*
//! ([`Write::complete_keyed_creation`]) reads the row again: a resolved row is its
//! receipt; an `accepted` one with the same fingerprint executes. The entity,
//! its identity row and the `committed` receipt are one transaction. A
//! definitive refusal undoes the entity's savepoint and is recorded as the
//! `rejected` receipt; any other failure rolls everything back and leaves the
//! row `accepted`, so the same delivery may be repeated. Both recognize their
//! own effect in the row, so both may be attempted again after a commit whose
//! confirmation was lost.
//!
//! **Results.** A receipt resolves to its entity only while the identity row
//! pairs the referenced id with the receipt's own operation. A deleted entity,
//! or another under a reused id or name, is the original result deleted.
//!
//! **A disabled project category** is admitted and completed by transactions of
//! its own (`super::category::ledger`), which write the same rows and receipts.
//! Here it only is discovered and closed, as every other type is.
//!
//! **Discovery and closing** ([`Store::creation_standing`],
//! [`Store::creation_page`], [`Write::close_creation`]) serve only the owner the
//! authority derived from the request's own evidence; any other owner's row,
//! and one of another type or scope, does not exist for it.

use std::borrow::Cow;

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use super::books::{Book, Chapter};
use super::category::ledger::{self, Capability, Fingerprint, RESULT_VERSION};
use super::category::management::MAX_SAFE_INTEGER;
use super::default_categories::DefaultCategory;
use super::issuance::identifier;
use super::notes::{Container, Page as NotePage};
use super::presets::{ImportBatch, PresetRow};
use super::records::Write;
use super::releases::Created;
use super::signatures::Signature;
use super::social_prep::Attempt;
use super::{PersistenceError, Store, now_ms};
use crate::presets::Type;

const CURRENT_GENERATION: &str = "(SELECT value FROM app_meta WHERE key = 'creation_operation_generation')";
const IDENTITY: &str = "operation_id = ?1 AND generation = ?2 AND owner_key = ?3 AND operation_type = ?4 AND target_scope = ?5";
/// The receipt of an operation its owner closed.
pub const CLOSED_BY_OWNER: &str = "CLOSED_BY_OWNER";
/// The most operations one page of [`Store::creation_page`] lists.
pub const PAGE_LIMIT: i64 = 50;

/// A Project option catalogue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Catalogue {
    Status,
    ProjectType,
}

impl Catalogue {
    /// Its name in the application's records.
    pub fn name(self) -> &'static str {
        match self {
            Catalogue::Status => "status",
            Catalogue::ProjectType => "projectType",
        }
    }

    pub fn parse(name: &str) -> Option<Catalogue> {
        [Catalogue::Status, Catalogue::ProjectType].into_iter().find(|catalogue| catalogue.name() == name)
    }
}

/// What a type creates, with what its scope names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `settings.tag.create`, scope `tags`.
    Tag,
    /// `settings.project-option.create`, scope `project-options:status` or
    /// `project-options:project-type`.
    ProjectOption(Catalogue),
    /// `settings.asset-category-default.create`, scope
    /// `asset-category-defaults`.
    DefaultCategory,
    /// `processing.preset.create`, scope `processing-presets:<type>`.
    Preset(Type),
    /// `processing.preset.import`, likewise: one batch, however many presets.
    PresetImport(Type),
    /// `notes.book.create`, scope `books`.
    Book,
    /// `notes.chapter.create`, scope `book:<id>` of the Book it is for.
    Chapter(i64),
    /// `notes.page.create`, scope `book:<id>` of the Book it is directly in.
    BookPage(i64),
    /// Likewise, scope `chapter:<id>`.
    ChapterPage(i64),
    /// `notes.project-note.create`, scope `project:<id>` of the project it is
    /// for, archived or not.
    ProjectNote(i64),
    /// `releases.release.create`, scope `releases`: which project it is for is
    /// submitted.
    Release,
    /// `releases.selected-assets-release.create`, scope `project:<id>` of the
    /// project whose assets were selected.
    AssetsRelease(i64),
    /// `releases.category-release.create`, scope
    /// `project:<id>:category:<id>`.
    CategoryRelease { project: i64, category: i64 },
    /// `releases.signature.create`, scope `release-signatures`.
    Signature,
    /// `releases.social-prep.activate`, scope `releases/<id>/social-prep` of
    /// the release prepared.
    Activation(i64),
    /// `releases.social-prep.reissue`, likewise.
    Reissue(i64),
    /// `projects.asset-category.disabled.create`, scope
    /// `project:<id>:asset-categories`. No `catalogue_change` creates one.
    DisabledCategory(i64),
}

pub const BOOK_CREATE: &str = "notes.book.create";
pub const CHAPTER_CREATE: &str = "notes.chapter.create";
pub const PAGE_CREATE: &str = "notes.page.create";
pub const PROJECT_NOTE_CREATE: &str = "notes.project-note.create";
pub const TAG_CREATE: &str = "settings.tag.create";
pub const PROJECT_OPTION_CREATE: &str = "settings.project-option.create";
pub const DEFAULT_CATEGORY_CREATE: &str = "settings.asset-category-default.create";
pub const PRESET_CREATE: &str = "processing.preset.create";
pub const PRESET_IMPORT: &str = "processing.preset.import";
pub const RELEASE_CREATE: &str = "releases.release.create";
pub const ASSETS_RELEASE_CREATE: &str = "releases.selected-assets-release.create";
pub const CATEGORY_RELEASE_CREATE: &str = "releases.category-release.create";
pub const SIGNATURE_CREATE: &str = "releases.signature.create";
pub const PREPARATION_ACTIVATE: &str = "releases.social-prep.activate";
pub const PREPARATION_REISSUE: &str = "releases.social-prep.reissue";

/// The release a scope `releases/<id>/social-prep` names.
fn prepared_release(scope: &str) -> Option<i64> {
    identifier(scope.strip_prefix("releases/")?.strip_suffix("/social-prep")?)
}

impl Kind {
    /// The kind `operation_type` creates in `scope`: `None` for a type the
    /// Core does not complete, or a scope that is not the type's own.
    pub fn of(operation_type: &str, scope: &str) -> Option<Kind> {
        match (operation_type, scope) {
            (TAG_CREATE, "tags") => Some(Kind::Tag),
            (PROJECT_OPTION_CREATE, "project-options:status") => Some(Kind::ProjectOption(Catalogue::Status)),
            (PROJECT_OPTION_CREATE, "project-options:project-type") => Some(Kind::ProjectOption(Catalogue::ProjectType)),
            (DEFAULT_CATEGORY_CREATE, "asset-category-defaults") => Some(Kind::DefaultCategory),
            (PRESET_CREATE, scope) => Type::of_scope(scope).map(Kind::Preset),
            (PRESET_IMPORT, scope) => Type::of_scope(scope).map(Kind::PresetImport),
            (BOOK_CREATE, "books") => Some(Kind::Book),
            (CHAPTER_CREATE, scope) => scope.strip_prefix("book:").and_then(identifier).map(Kind::Chapter),
            (PAGE_CREATE, scope) => match scope.split_once(':')? {
                ("book", id) => identifier(id).map(Kind::BookPage),
                ("chapter", id) => identifier(id).map(Kind::ChapterPage),
                _ => None,
            },
            (PROJECT_NOTE_CREATE, scope) => scope.strip_prefix("project:").and_then(identifier).map(Kind::ProjectNote),
            (RELEASE_CREATE, "releases") => Some(Kind::Release),
            (ASSETS_RELEASE_CREATE, scope) => scope.strip_prefix("project:").and_then(identifier).map(Kind::AssetsRelease),
            (CATEGORY_RELEASE_CREATE, scope) => {
                let (project, category) = scope.strip_prefix("project:")?.split_once(":category:")?;
                Some(Kind::CategoryRelease { project: identifier(project)?, category: identifier(category)? })
            }
            (SIGNATURE_CREATE, "release-signatures") => Some(Kind::Signature),
            (PREPARATION_ACTIVATE, scope) => prepared_release(scope).map(Kind::Activation),
            (PREPARATION_REISSUE, scope) => prepared_release(scope).map(Kind::Reissue),
            (ledger::OPERATION_TYPE, scope) => ledger::parse_scope(scope).map(Kind::DisabledCategory),
            _ => None,
        }
    }

    /// Whether the Core completes the creations of `operation_type`.
    pub fn completes(operation_type: &str) -> bool {
        matches!(
            operation_type,
            TAG_CREATE
                | PROJECT_OPTION_CREATE
                | DEFAULT_CATEGORY_CREATE
                | PRESET_CREATE
                | PRESET_IMPORT
                | BOOK_CREATE
                | CHAPTER_CREATE
                | PAGE_CREATE
                | PROJECT_NOTE_CREATE
                | RELEASE_CREATE
                | ASSETS_RELEASE_CREATE
                | CATEGORY_RELEASE_CREATE
                | SIGNATURE_CREATE
                | PREPARATION_ACTIVATE
                | PREPARATION_REISSUE
                | ledger::OPERATION_TYPE
        )
    }

    pub fn operation_type(self) -> &'static str {
        match self {
            Kind::Tag => TAG_CREATE,
            Kind::ProjectOption(_) => PROJECT_OPTION_CREATE,
            Kind::DefaultCategory => DEFAULT_CATEGORY_CREATE,
            Kind::Preset(_) => PRESET_CREATE,
            Kind::PresetImport(_) => PRESET_IMPORT,
            Kind::Book => BOOK_CREATE,
            Kind::Chapter(_) => CHAPTER_CREATE,
            Kind::BookPage(_) | Kind::ChapterPage(_) => PAGE_CREATE,
            Kind::ProjectNote(_) => PROJECT_NOTE_CREATE,
            Kind::Release => RELEASE_CREATE,
            Kind::AssetsRelease(_) => ASSETS_RELEASE_CREATE,
            Kind::CategoryRelease { .. } => CATEGORY_RELEASE_CREATE,
            Kind::Signature => SIGNATURE_CREATE,
            Kind::Activation(_) => PREPARATION_ACTIVATE,
            Kind::Reissue(_) => PREPARATION_REISSUE,
            Kind::DisabledCategory(_) => ledger::OPERATION_TYPE,
        }
    }

    pub fn scope(self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Kind::Tag => "tags",
            Kind::ProjectOption(Catalogue::Status) => "project-options:status",
            Kind::ProjectOption(Catalogue::ProjectType) => "project-options:project-type",
            Kind::DefaultCategory => "asset-category-defaults",
            Kind::Preset(kind) | Kind::PresetImport(kind) => kind.scope(),
            Kind::Book => "books",
            Kind::Chapter(book) | Kind::BookPage(book) => return Cow::Owned(format!("book:{book}")),
            Kind::ChapterPage(chapter) => return Cow::Owned(format!("chapter:{chapter}")),
            Kind::ProjectNote(project) | Kind::AssetsRelease(project) => return Cow::Owned(format!("project:{project}")),
            Kind::Release => "releases",
            Kind::CategoryRelease { project, category } => return Cow::Owned(format!("project:{project}:category:{category}")),
            Kind::Signature => "release-signatures",
            Kind::Activation(release) | Kind::Reissue(release) => return Cow::Owned(format!("releases/{release}/social-prep")),
            Kind::DisabledCategory(project) => return Cow::Owned(ledger::scope(project)),
        })
    }

    /// The `kind` of its result reference: `{ kind, id, key: operation id }`.
    fn reference(self) -> &'static str {
        match self {
            Kind::Tag => "tag",
            Kind::ProjectOption(_) => "project_option",
            Kind::DefaultCategory => "asset_category_default",
            Kind::Preset(_) => "processing_preset",
            Kind::PresetImport(_) => "processing_preset_import",
            Kind::Book => "book",
            Kind::Chapter(_) => "chapter",
            Kind::BookPage(_) | Kind::ChapterPage(_) | Kind::ProjectNote(_) => "note",
            Kind::Release | Kind::AssetsRelease(_) | Kind::CategoryRelease { .. } => "release",
            Kind::Signature => "release_signature",
            Kind::Activation(_) | Kind::Reissue(_) => "social_prep_attempt",
            Kind::DisabledCategory(_) => ledger::RESULT_KIND,
        }
    }

    /// Where the Page of a `notes.page.create` goes.
    pub fn page_container(self) -> Option<Container> {
        match self {
            Kind::BookPage(book) => Some(Container::Book(book)),
            Kind::ChapterPage(chapter) => Some(Container::Chapter(chapter)),
            _ => None,
        }
    }
}

/// A `tags` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagRow {
    pub id: i64,
    pub display_name: String,
    pub normalized_name: String,
}

/// An entry of a Project option catalogue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionEntry {
    pub value: String,
    pub label: String,
    pub color: String,
}

/// What a keyed creation made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entity {
    Tag(TagRow),
    ProjectOption(OptionEntry),
    DefaultCategory(DefaultCategory),
    /// A preset without its settings, which may be larger than an answer: a
    /// client reads them (`Store::browse_created_presets`).
    Preset(PresetRow),
    /// Likewise a batch without its presets.
    PresetImport(ImportBatch),
    Book(Book),
    Chapter(Chapter),
    /// Likewise a Page without its text and connections
    /// (`Store::browse_created_pages`).
    Page(NotePage),
    Release(Created),
    Signature(Signature),
    Attempt(Attempt),
    /// A project's own category, which has the same details as a default one.
    ProjectCategory { project: i64, category: DefaultCategory },
}

impl Entity {
    /// As a client is told of it.
    pub fn json(&self) -> Value {
        match self {
            Entity::Tag(tag) => json!({ "id": tag.id, "display_name": tag.display_name, "normalized_name": tag.normalized_name }),
            Entity::ProjectOption(option) => json!({ "value": option.value, "label": option.label, "color": option.color }),
            Entity::DefaultCategory(category) => json!({
                "id": category.id, "display_name": category.display_name,
                "directory_slug": category.directory_slug, "enabled": category.enabled,
            }),
            Entity::Preset(preset) => json!({
                "id": preset.id, "operation_type": preset.kind.name(), "display_name": preset.display_name,
            }),
            Entity::PresetImport(batch) => json!({
                "id": batch.id, "operation_type": batch.kind.name(), "imported": batch.imported, "renamed": batch.renamed,
            }),
            Entity::Book(book) => json!({
                "id": book.id, "title": book.title, "sort_order": book.sort_order,
                "created_at": book.created_at, "updated_at": book.updated_at,
            }),
            Entity::Chapter(chapter) => json!({
                "id": chapter.id, "book_id": chapter.book_id, "title": chapter.title, "sort_order": chapter.sort_order,
                "created_at": chapter.created_at, "updated_at": chapter.updated_at,
            }),
            Entity::Page(page) => json!({
                "id": page.id, "book_id": page.book_id, "chapter_id": page.chapter_id, "title": page.title,
                "sort_order": page.sort_order, "created_at": page.created_at, "updated_at": page.updated_at,
            }),
            Entity::Release(release) => json!({
                "id": release.id, "project_id": release.project, "title": release.title, "asset_count": release.assets,
            }),
            Entity::Signature(signature) => json!({ "id": signature.id, "name": signature.name, "body": signature.body }),
            Entity::Attempt(attempt) => json!({
                "session_id": attempt.session, "release_id": attempt.release, "kind": attempt.kind, "state": attempt.state,
                "platforms": attempt.platforms.split(',').collect::<Vec<_>>(),
            }),
            Entity::ProjectCategory { project, category } => json!({
                "id": category.id, "project_id": project, "display_name": category.display_name,
                "directory_slug": category.directory_slug, "enabled": category.enabled,
            }),
        }
    }
}

/// A field a refusal is about, as the application names it, and its message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldMessage {
    pub field: &'static str,
    pub message: String,
}

/// A definitive refusal: nothing of the decision was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub fields: Vec<FieldMessage>,
}

impl Refusal {
    pub fn code(code: &'static str) -> Refusal {
        Refusal { code, fields: Vec::new() }
    }

    pub fn field(code: &'static str, field: &'static str, message: impl Into<String>) -> Refusal {
        Refusal { code, fields: vec![FieldMessage { field, message: message.into() }] }
    }
}

/// The value a decision committed, or its refusal.
pub type Decided<T> = Result<T, Refusal>;

/// A verified ticket's claims.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claims {
    kind: Kind,
    operation_id: String,
    generation: String,
    owner_key: String,
    admission_deadline: i64,
    capability: Capability,
}

fn lower_hex(text: &str, digits: usize) -> bool {
    text.len() == digits && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether `id` has the form of an operation id.
pub fn operation_id(id: &str) -> bool {
    lower_hex(id, 32)
}

impl Claims {
    pub fn new(
        kind: Kind,
        id: &str,
        generation: &str,
        owner_key: &str,
        admission_deadline: i64,
        capability: Capability,
    ) -> Result<Claims, &'static str> {
        if !operation_id(id) {
            return Err("the operation id is not 32 lowercase hex digits");
        }
        if !lower_hex(generation, 32) {
            return Err("the generation is not 32 lowercase hex digits");
        }
        if !lower_hex(owner_key, 64) {
            return Err("the owner key is not 64 lowercase hex digits");
        }
        if !(1..=MAX_SAFE_INTEGER).contains(&admission_deadline) {
            return Err("the admission deadline is not a positive safe integer");
        }
        Ok(Claims {
            kind,
            operation_id: id.to_owned(),
            generation: generation.to_owned(),
            owner_key: owner_key.to_owned(),
            admission_deadline,
            capability,
        })
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    /// The capacity of each of its texts.
    pub fn capacities(&self) -> [usize; 3] {
        [self.operation_id.capacity(), self.generation.capacity(), self.owner_key.capacity()]
    }
}

/// A row as its transitions read it; its texts are bounded by the ledger's
/// schema (`super::category::ledger::ROW_TEXT_BYTES`).
struct Row {
    operation_type: String,
    target_scope: String,
    state: String,
    fingerprint_version: Option<i64>,
    payload_fingerprint: Option<String>,
    admission_deadline: i64,
    result_version: Option<i64>,
    result_refs: Option<String>,
    outcome_code: Option<String>,
}

/// What a committed receipt's reference resolves to now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    Available(Entity),
    Deleted,
    /// The reference is not one this type writes.
    Unavailable,
}

impl Resolved {
    pub fn json(&self) -> Value {
        match self {
            Resolved::Available(entity) => json!({ "state": "available", "entity": entity.json() }),
            Resolved::Deleted => json!({ "state": "deleted" }),
            Resolved::Unavailable => json!({ "state": "unavailable" }),
        }
    }
}

/// A resolved operation's receipt; of an earlier generation, any state's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub state: String,
    pub outcome_code: Option<String>,
    pub result: Option<Resolved>,
}

/// What a transition found instead of doing what it was asked to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Settled {
    /// The row is another type's or scope's.
    NotFound,
    /// The ticket is of an earlier database generation: evidence only, with
    /// the receipt this database holds of it, if any.
    Timeline(Option<Receipt>),
    Expired,
    /// A current ticket without a row, which never becomes a new operation.
    Missing,
    PayloadMismatch,
    /// A verification-only ticket of a row that has no payload to compare.
    Unverified,
    /// Already resolved.
    Terminal(Receipt),
}

impl Settled {
    /// Its disposition, as the web layer presents it.
    pub fn disposition(&self) -> &'static str {
        match self {
            Settled::NotFound => "not-found",
            Settled::Timeline(Some(_)) => "historical",
            Settled::Timeline(None) => "replaced-timeline",
            Settled::Expired => "expired",
            Settled::Missing => "missing",
            Settled::PayloadMismatch => "payload-mismatch",
            Settled::Unverified => "unverified",
            Settled::Terminal(receipt) => match receipt.state.as_str() {
                "committed" => "committed",
                "rejected" => "rejected",
                _ => "closed",
            },
        }
    }

    pub fn receipt(self) -> Option<Receipt> {
        match self {
            Settled::Timeline(receipt) => receipt,
            Settled::Terminal(receipt) => Some(receipt),
            _ => None,
        }
    }
}

/// What the admission decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admission {
    /// The payload is bound, by this transaction or before it.
    Admitted { newly_bound: bool },
    Settled(Settled),
}

/// What the completion decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Completion {
    /// This transaction created the entity and committed its receipt.
    Committed(Entity),
    /// This transaction recorded a refusal; its messages are told once and
    /// never stored.
    Rejected(Refusal),
    Settled(Settled),
}

/// The id a type's own canonical reference names:
/// `[{"kind":<kind>,"id":<id>,"key":<operation id>}]`, exactly as
/// `serializeResultRefs` writes it. `None` for any other text.
fn referenced(refs: &str, kind: Kind, operation_id: &str) -> Option<i64> {
    let rest = refs.strip_prefix(r#"[{"kind":""#)?.strip_prefix(kind.reference())?.strip_prefix(r#"","id":"#)?;
    let digits = rest.find(|c: char| !c.is_ascii_digit()).map_or(rest, |end| &rest[..end]);
    let rest = rest[digits.len()..].strip_prefix(r#","key":""#)?.strip_prefix(operation_id)?;
    if rest != r#""}]"# || digits.starts_with('0') {
        return None;
    }
    digits.parse::<i64>().ok().filter(|id| (1..=MAX_SAFE_INTEGER).contains(id))
}

/// The entity `id` that `operation_id` created, while it exists.
fn created_entity(conn: &rusqlite::Connection, kind: Kind, id: i64, operation_id: &str) -> Result<Resolved, PersistenceError> {
    match kind {
        Kind::Tag => {
            let found = conn
                .query_row(
                    "SELECT t.id, t.display_name, t.normalized_name FROM tags t
                     JOIN tag_creation_operations o ON o.tag_id = t.id
                     WHERE t.id = ?1 AND o.operation_id = ?2",
                    params![id, operation_id],
                    |row| Ok(TagRow { id: row.get(0)?, display_name: row.get(1)?, normalized_name: row.get(2)? }),
                )
                .optional()?;
            Ok(found.map_or(Resolved::Deleted, |tag| Resolved::Available(Entity::Tag(tag))))
        }
        Kind::ProjectOption(catalogue) => {
            let value: Option<String> = conn
                .query_row(
                    "SELECT option_value FROM project_option_creation_operations
                     WHERE id = ?1 AND operation_id = ?2 AND catalogue = ?3",
                    params![id, operation_id, catalogue.name()],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(value) = value else { return Ok(Resolved::Deleted) };
            // A catalogue that cannot be read is no deletion.
            Ok(match super::options::entry(conn, catalogue, &value) {
                Ok(Some(entry)) => Resolved::Available(Entity::ProjectOption(entry)),
                Ok(None) => Resolved::Deleted,
                Err(PersistenceError::Conflict(_)) => Resolved::Unavailable,
                Err(error) => return Err(error),
            })
        }
        Kind::DefaultCategory => {
            let found = conn
                .query_row(
                    &format!(
                        "SELECT {} FROM asset_category_defaults c
                         JOIN asset_category_default_creation_operations o ON o.category_id = c.id
                         WHERE c.id = ?1 AND o.operation_id = ?2",
                        super::default_categories::COLUMNS
                    ),
                    params![id, operation_id],
                    super::default_categories::category_row,
                )
                .optional()?;
            Ok(found.map_or(Resolved::Deleted, |category| Resolved::Available(Entity::DefaultCategory(category))))
        }
        Kind::Preset(_) => {
            let found = super::presets::created_preset(conn, id, operation_id)?;
            Ok(found.map_or(Resolved::Deleted, |preset| Resolved::Available(Entity::Preset(preset))))
        }
        Kind::PresetImport(_) => {
            let found = super::presets::imported_batch(conn, id, operation_id)?;
            Ok(found.map_or(Resolved::Deleted, |batch| Resolved::Available(Entity::PresetImport(batch))))
        }
        Kind::Book => {
            let found = super::books::created_book(conn, id, operation_id)?;
            Ok(found.map_or(Resolved::Deleted, |book| Resolved::Available(Entity::Book(book))))
        }
        Kind::Chapter(_) => {
            let found = super::books::created_chapter(conn, id, operation_id)?;
            Ok(found.map_or(Resolved::Deleted, |chapter| Resolved::Available(Entity::Chapter(chapter))))
        }
        Kind::BookPage(_) | Kind::ChapterPage(_) | Kind::ProjectNote(_) => {
            let found = super::notes::created_page(conn, id, operation_id)?;
            Ok(found.map_or(Resolved::Deleted, |page| Resolved::Available(Entity::Page(page))))
        }
        Kind::Release | Kind::AssetsRelease(_) | Kind::CategoryRelease { .. } => {
            let found = super::releases::created_release(conn, id, operation_id)?;
            Ok(found.map_or(Resolved::Deleted, |release| Resolved::Available(Entity::Release(release))))
        }
        Kind::Signature => {
            let found = super::signatures::created_signature(conn, id, operation_id)?;
            Ok(found.map_or(Resolved::Deleted, |signature| Resolved::Available(Entity::Signature(signature))))
        }
        Kind::Activation(release) | Kind::Reissue(release) => {
            let found = super::social_prep::created_attempt(conn, id, operation_id)?;
            Ok(match found {
                None => Resolved::Deleted,
                Some(attempt) if attempt.release == release => Resolved::Available(Entity::Attempt(attempt)),
                Some(_) => Resolved::Unavailable,
            })
        }
        Kind::DisabledCategory(project) => {
            let found = conn
                .query_row(
                    &format!(
                        "SELECT {} FROM project_asset_categories c
                         JOIN project_asset_category_creation_operations o ON o.category_id = c.id
                         WHERE c.id = ?1 AND c.project_id = ?2 AND o.operation_id = ?3",
                        super::default_categories::COLUMNS
                    ),
                    params![id, project, operation_id],
                    super::default_categories::category_row,
                )
                .optional()?;
            Ok(found.map_or(Resolved::Deleted, |category| Resolved::Available(Entity::ProjectCategory { project, category })))
        }
    }
}

impl Write<'_> {
    fn keyed_row(&self, claims: &Claims) -> Result<Option<Row>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT operation_type, target_scope, state, fingerprint_version, payload_fingerprint,
                        admission_deadline, result_version, result_refs, outcome_code
                 FROM creation_operations WHERE operation_id = ?1 AND generation = ?2 AND owner_key = ?3",
                params![claims.operation_id, claims.generation, claims.owner_key],
                |row| {
                    Ok(Row {
                        operation_type: row.get(0)?,
                        target_scope: row.get(1)?,
                        state: row.get(2)?,
                        fingerprint_version: row.get(3)?,
                        payload_fingerprint: row.get(4)?,
                        admission_deadline: row.get(5)?,
                        result_version: row.get(6)?,
                        result_refs: row.get(7)?,
                        outcome_code: row.get(8)?,
                    })
                },
            )
            .optional()?)
    }

    fn keyed_receipt(&self, claims: &Claims, row: Row) -> Result<Receipt, PersistenceError> {
        let result = resolved(self.conn, claims.kind, claims.operation_id(), &row.state, row.result_version, row.result_refs.as_deref())?;
        Ok(Receipt { state: row.state, outcome_code: row.outcome_code, result })
    }

    /// The row `claims` name, or what settles a delivery that has none.
    fn standing_row(&self, claims: &Claims, at: i64) -> Result<Result<Row, Settled>, PersistenceError> {
        let row = self.keyed_row(claims)?;
        if row
            .as_ref()
            .is_some_and(|row| row.operation_type != claims.kind.operation_type() || row.target_scope != claims.kind.scope())
        {
            return Ok(Err(Settled::NotFound));
        }
        if claims.generation != self.generation {
            let receipt = row.map(|row| self.keyed_receipt(claims, row)).transpose()?;
            return Ok(Err(Settled::Timeline(receipt)));
        }
        // Never recreated: a cleaned-up expired ticket, or an anomaly.
        Ok(row.ok_or(if at >= claims.admission_deadline { Settled::Expired } else { Settled::Missing }))
    }

    /// The admission transaction (see the module documentation).
    pub fn admit_keyed_creation(&self, claims: &Claims, fingerprint: &Fingerprint) -> Result<Admission, PersistenceError> {
        let at = now_ms();
        let row = match self.standing_row(claims, at)? {
            Ok(row) => row,
            Err(settled) => return Ok(Admission::Settled(settled)),
        };
        if row.state == "issued" {
            if at >= row.admission_deadline {
                return Ok(Admission::Settled(Settled::Expired));
            }
            if claims.capability != Capability::Deliver {
                return Ok(Admission::Settled(Settled::Unverified));
            }
            let bound = self.conn.execute(
                &format!(
                    "UPDATE creation_operations
                     SET state = 'accepted', fingerprint_version = ?6, payload_fingerprint = ?7, accepted_at = ?8, updated_at = ?8
                     WHERE {IDENTITY} AND state = 'issued' AND admission_deadline > ?8
                       AND issued_at <= ?8 AND generation = {CURRENT_GENERATION}"
                ),
                params![
                    claims.operation_id,
                    claims.generation,
                    claims.owner_key,
                    claims.kind.operation_type(),
                    claims.kind.scope(),
                    fingerprint.version(),
                    fingerprint.digest(),
                    at
                ],
            )?;
            if bound != 1 {
                return Err(PersistenceError::Conflict(format!(
                    "creation operation {} could not be bound although it is issued and unexpired",
                    claims.operation_id
                )));
            }
            return Ok(Admission::Admitted { newly_bound: true });
        }
        let matches = fingerprint.matches(row.fingerprint_version, row.payload_fingerprint.as_deref());
        Ok(if row.state == "accepted" && matches {
            Admission::Admitted { newly_bound: false }
        } else if row.state != "accepted" && (matches || (row.state == "closed" && row.payload_fingerprint.is_none())) {
            Admission::Settled(Settled::Terminal(self.keyed_receipt(claims, row)?))
        } else {
            Admission::Settled(Settled::PayloadMismatch)
        })
    }

    /// The completion transaction (see the module documentation). `create`
    /// makes the entity and records its identity, in a savepoint that its
    /// refusal undoes; it returns the entity and its reference's id.
    pub fn complete_keyed_creation(
        &self,
        claims: &Claims,
        fingerprint: &Fingerprint,
        create: impl FnOnce(&Write<'_>) -> Result<Decided<(Entity, i64)>, PersistenceError>,
    ) -> Result<Completion, PersistenceError> {
        let at = now_ms();
        let row = match self.standing_row(claims, at)? {
            Ok(row) => row,
            // The row was admitted: without it, nothing says it expired.
            Err(Settled::Expired | Settled::NotFound) => return Ok(Completion::Settled(Settled::Missing)),
            Err(settled) => return Ok(Completion::Settled(settled)),
        };
        if !fingerprint.matches(row.fingerprint_version, row.payload_fingerprint.as_deref()) {
            return Ok(Completion::Settled(Settled::PayloadMismatch));
        }
        if row.state != "accepted" {
            return Ok(Completion::Settled(Settled::Terminal(self.keyed_receipt(claims, row)?)));
        }
        self.conn.execute_batch("SAVEPOINT keyed_creation")?;
        match create(self)? {
            Ok((entity, id)) => {
                self.conn.execute_batch("RELEASE keyed_creation")?;
                // As the application serializes it (`serializeResultRefs`).
                let refs = format!(r#"[{{"kind":"{}","id":{id},"key":"{}"}}]"#, claims.kind.reference(), claims.operation_id);
                self.resolve_keyed(claims, fingerprint, at, "committed", Some(&refs), None)?;
                Ok(Completion::Committed(entity))
            }
            Err(refusal) => {
                self.conn.execute_batch("ROLLBACK TO keyed_creation; RELEASE keyed_creation")?;
                self.resolve_keyed(claims, fingerprint, at, "rejected", None, Some(refusal.code))?;
                Ok(Completion::Rejected(refusal))
            }
        }
    }

    /// `accepted` to `state`, for the bound fingerprint, in the current
    /// generation; a transition that does not match fails the transaction.
    fn resolve_keyed(
        &self,
        claims: &Claims,
        fingerprint: &Fingerprint,
        at: i64,
        state: &str,
        refs: Option<&str>,
        code: Option<&str>,
    ) -> Result<(), PersistenceError> {
        let changed = self.conn.execute(
            &format!(
                "UPDATE creation_operations
                 SET state = ?6, resolved_at = ?9, updated_at = ?9,
                     result_version = CASE WHEN ?10 IS NULL THEN NULL ELSE {RESULT_VERSION} END, result_refs = ?10, outcome_code = ?11
                 WHERE {IDENTITY} AND state = 'accepted'
                   AND fingerprint_version = ?7 AND payload_fingerprint = ?8
                   AND accepted_at <= ?9 AND generation = {CURRENT_GENERATION}"
            ),
            params![
                claims.operation_id,
                claims.generation,
                claims.owner_key,
                claims.kind.operation_type(),
                claims.kind.scope(),
                state,
                fingerprint.version(),
                fingerprint.digest(),
                at,
                refs,
                code
            ],
        )?;
        if changed != 1 {
            return Err(PersistenceError::Conflict(format!(
                "creation operation {} could not be recorded as {state}",
                claims.operation_id
            )));
        }
        Ok(())
    }

    /// Closes the owner's unresolved operation, so that no later delivery can
    /// run it. A resolved one keeps its receipt. Closing one again finds the
    /// receipt of the first, so this too may be attempted again after a commit
    /// whose confirmation was lost.
    pub fn close_creation(&self, closing: &Owned) -> Result<Closing, PersistenceError> {
        let at = now_ms();
        let found = standing(self.conn, closing, self.generation, at)?;
        let Some(standing) = found else { return Ok(Closing::Unchanged(None)) };
        if !matches!(standing.disposition, "issued" | "accepted") {
            return Ok(Closing::Unchanged(Some(standing)));
        }
        let closed = self.conn.execute(
            &format!(
                "UPDATE creation_operations
                 SET state = 'closed', resolved_at = ?7, updated_at = ?7, outcome_code = '{CLOSED_BY_OWNER}'
                 WHERE {IDENTITY} AND state = ?6 AND issued_at <= ?7 AND (accepted_at IS NULL OR accepted_at <= ?7)
                   AND generation = {CURRENT_GENERATION}"
            ),
            params![
                closing.operation_id,
                self.generation,
                closing.owner_key,
                closing.kind.operation_type(),
                closing.kind.scope(),
                standing.state,
                at
            ],
        )?;
        if closed != 1 {
            return Err(PersistenceError::Conflict(format!("creation operation {} could not be closed", closing.operation_id)));
        }
        Ok(Closing::Closed)
    }
}

/// One operation an owner names.
#[derive(Debug)]
pub struct Owned {
    pub kind: Kind,
    pub owner_key: String,
    pub operation_id: String,
}

/// What closing an operation did.
#[derive(Debug)]
pub enum Closing {
    Closed,
    /// It could not run any more, or is not the owner's.
    Unchanged(Option<Standing>),
}

/// An owned operation as its owner is told of it: no owner key, fingerprint
/// or payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    /// `issued`, `accepted`, `expired`, `committed`, `rejected`, `closed` or
    /// `historical`.
    pub disposition: &'static str,
    pub operation_id: String,
    pub state: String,
    pub current_timeline: bool,
    pub issued_at: i64,
    pub admission_deadline: i64,
    pub accepted_at: Option<i64>,
    pub resolved_at: Option<i64>,
    pub outcome_code: Option<String>,
    pub result: Option<Resolved>,
}

impl Standing {
    pub fn json(&self) -> Value {
        json!({
            "disposition": self.disposition,
            "operation_id": self.operation_id,
            "state": self.state,
            "current_timeline": self.current_timeline,
            "issued_at": self.issued_at,
            "admission_deadline": self.admission_deadline,
            "accepted_at": self.accepted_at,
            "resolved_at": self.resolved_at,
            "outcome_code": self.outcome_code,
            "result": self.result.as_ref().map(Resolved::json),
        })
    }
}

fn resolved(
    conn: &rusqlite::Connection,
    kind: Kind,
    operation_id: &str,
    state: &str,
    version: Option<i64>,
    refs: Option<&str>,
) -> Result<Option<Resolved>, PersistenceError> {
    if state != "committed" {
        return Ok(None);
    }
    let id = refs.filter(|_| version == Some(RESULT_VERSION)).and_then(|refs| referenced(refs, kind, operation_id));
    Ok(Some(match id {
        Some(id) => created_entity(conn, kind, id, operation_id)?,
        None => Resolved::Unavailable,
    }))
}

const STANDING_COLUMNS: &str = "operation_id, generation, state, issued_at, admission_deadline, accepted_at, resolved_at,
    outcome_code, result_version, result_refs";

/// A row of [`STANDING_COLUMNS`], with its result still a reference.
type Read = (Standing, Option<i64>, Option<String>);

fn standing_of(row: &rusqlite::Row<'_>, generation: &str, at: i64) -> rusqlite::Result<Read> {
    let current_timeline = row.get_ref(1)?.as_str()? == generation;
    let (state, admission_deadline): (String, i64) = (row.get(2)?, row.get(4)?);
    let disposition = match state.as_str() {
        _ if !current_timeline => "historical",
        "issued" if at >= admission_deadline => "expired",
        "issued" => "issued",
        "accepted" => "accepted",
        "committed" => "committed",
        "rejected" => "rejected",
        _ => "closed",
    };
    let standing = Standing {
        disposition,
        operation_id: row.get(0)?,
        state,
        current_timeline,
        issued_at: row.get(3)?,
        admission_deadline,
        accepted_at: row.get(5)?,
        resolved_at: row.get(6)?,
        outcome_code: row.get(7)?,
        result: None,
    };
    Ok((standing, row.get(8)?, row.get(9)?))
}

fn with_result(conn: &rusqlite::Connection, kind: Kind, (mut standing, version, refs): Read) -> Result<Standing, PersistenceError> {
    standing.result = resolved(conn, kind, &standing.operation_id, &standing.state, version, refs.as_deref())?;
    Ok(standing)
}

fn standing(conn: &rusqlite::Connection, owned: &Owned, generation: &str, at: i64) -> Result<Option<Standing>, PersistenceError> {
    conn.query_row(
        &format!(
            "SELECT {STANDING_COLUMNS} FROM creation_operations
             WHERE operation_id = ?1 AND owner_key = ?2 AND operation_type = ?3 AND target_scope = ?4"
        ),
        params![owned.operation_id, owned.owner_key, owned.kind.operation_type(), owned.kind.scope()],
        |row| standing_of(row, generation, at),
    )
    .optional()?
    .map(|read| with_result(conn, owned.kind, read))
    .transpose()
}

/// Where a page of an owner's operations continues: after this position.
#[derive(Clone, Debug)]
pub struct Position {
    pub rank: i64,
    pub issued_at: i64,
    pub operation_id: String,
}

/// What a listing asks for.
#[derive(Debug)]
pub struct Listing {
    pub kind: Kind,
    pub owner_key: String,
    pub limit: i64,
    pub after: Option<Position>,
}

/// One page of an owner's operations of one type and scope.
#[derive(Debug)]
pub struct Page {
    /// Each with its rank: 0 submitted and unresolved, 1 unused and still
    /// deliverable, 2 everything else.
    pub operations: Vec<(i64, Standing)>,
    pub more: bool,
    /// How many of rank 0 and of rank 1 there are in all.
    pub accepted: i64,
    pub unused: i64,
}

/// The traversal rank: what needs attention first, then what may, then
/// history, so that neither unused tickets nor history hide a submission.
const RANK: &str = "CASE WHEN state = 'accepted' AND generation = ?4 THEN 0
    WHEN state = 'issued' AND generation = ?4 AND admission_deadline > ?5 THEN 1 ELSE 2 END";

impl Store {
    /// The standing of the owner's operation, if it is one of that type and
    /// scope. Read-only.
    pub fn creation_standing(&self, owned: &Owned) -> Result<Option<Standing>, PersistenceError> {
        standing(&self.conn, owned, &self.generation, now_ms())
    }

    /// One page, by rank, newest first within a rank, then by operation id.
    /// Read-only; everything it tells is one snapshot.
    pub fn creation_page(&self, listing: &Listing) -> Result<Page, PersistenceError> {
        let at = now_ms();
        let scope = "owner_key = ?1 AND operation_type = ?2 AND target_scope = ?3";
        let (operation_type, target_scope) = (listing.kind.operation_type(), listing.kind.scope());
        let (accepted, unused) = self.conn.query_row(
            &format!(
                "SELECT COALESCE(SUM(({RANK}) = 0), 0), COALESCE(SUM(({RANK}) = 1), 0)
                 FROM creation_operations WHERE {scope} AND state IN ('accepted', 'issued')"
            ),
            params![listing.owner_key, operation_type, target_scope, self.generation, at],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut statement = self.conn.prepare(&format!(
            "SELECT {STANDING_COLUMNS}, {RANK} AS rank FROM creation_operations
             WHERE {scope} AND (?6 IS NULL OR (rank, -issued_at, operation_id) > (?6, -?7, ?8))
             ORDER BY rank ASC, issued_at DESC, operation_id ASC LIMIT ?9"
        ))?;
        let after = listing.after.as_ref();
        let read = statement
            .query_map(
                params![
                    listing.owner_key,
                    operation_type,
                    target_scope,
                    self.generation,
                    at,
                    after.map(|after| after.rank),
                    after.map(|after| after.issued_at),
                    after.map(|after| after.operation_id.as_str()),
                    listing.limit + 1
                ],
                |row| Ok((row.get::<_, i64>(10)?, standing_of(row, &self.generation, at)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = i64::try_from(read.len()).is_ok_and(|read| read > listing.limit);
        let operations = read
            .into_iter()
            .take(usize::try_from(listing.limit).unwrap_or(0))
            .map(|(rank, read)| Ok((rank, with_result(&self.conn, listing.kind, read)?)))
            .collect::<Result<Vec<_>, PersistenceError>>()?;
        Ok(Page { operations, more, accepted, unused })
    }
}

#[cfg(test)]
pub(crate) mod tests;
