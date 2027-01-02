//! The index of generated images: the committed Thumbnail and Preview of an
//! asset (`generated_image_publications`, `generated_image_derivatives`) and
//! the candidate about to become them (`generated_image_publication_intents`).
//!
//! **Whole or not at all.** A publication is one row and exactly its two
//! derivatives, written in one transaction and told only together. What an
//! older cache did not record is NULL and stays so: nothing is made up for it.
//! A candidate never hides the publication it is to replace.
//!
//! **Names.** A publication names a directory by its own name beneath the
//! asset's place in the cache. No absolute path, address or entity tag is
//! kept here, and nothing here looks at a file.
//!
//! **Protected sources.** Images of a file that a native operation still acts
//! on describe no settled file. Each write that leads to a publication asks
//! in its own transaction whether the asset's recorded path, or the one the
//! images were made from, is such a file, lies beneath one or holds one
//! ([`Names::Folded`]). An operation records what it protects in a write
//! transaction too, so neither straddles the other. Only the paths of the one
//! asset are asked about: other work in the project holds nothing up.
//!
//! Whether the index as a whole can be trusted is its [`lifecycle`]'s.

use rusqlite::{Connection, OptionalExtension, Row, named_params, params};
use serde_json::{Value, json};

use super::assets::PATH_PENDING;
use super::category::management::MAX_SAFE_INTEGER;
use super::creation::{Decided, Refusal};
use super::records::Write;
use super::{PersistenceError, Store};
use crate::durable::Names;
use crate::jobs::authority::{Relation, relation};
use crate::specification::json::Node;

pub mod lifecycle;

/// The asset is not one of the project's.
pub const ASSET_GONE: &str = "asset_gone";
/// What was given, or what is stored, is no publication.
pub const INVALID: &str = "publication_invalid";
/// The most intents one page tells.
pub const INTENTS_PAGE: i64 = 32;

const KINDS: [&str; 2] = ["thumbnail", "preview"];

/// Why something is no publication or no intent.
pub type Invalid = String;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Derivative {
    format: String,
    width: i64,
    height: i64,
    size_bytes: i64,
    generation_identity: Option<String>,
}

/// A complete committed publication of one asset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Publication {
    pub project: i64,
    pub asset: i64,
    directory_name: String,
    revision: String,
    generated_at: String,
    cache_schema_version: i64,
    derivative_config_version: i64,
    pub source_relative_path: String,
    source_size_bytes: i64,
    source_mtime: String,
    source_generation: i64,
    source_input_fingerprint: Option<String>,
    policy_fingerprint: Option<String>,
    animated: Option<bool>,
    frame_count: Option<i64>,
    source_preview_quality: Option<String>,
    generation_identity_version: Option<i64>,
    /// In the order of [`KINDS`].
    derivatives: [Derivative; 2],
}

/// The candidate a writer is about to publish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub project: i64,
    pub asset: i64,
    directory_name: String,
    staging_directory_name: String,
    expected_revision: String,
    previous_directory_name: Option<String>,
}

/// What became of a publication to be installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Installed {
    Installed,
    AlreadyPublished,
    IntentPending,
    Gone,
}

fn hexadecimal(text: &str) -> bool {
    text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn digits(text: &str, count: usize) -> bool {
    text.len() == count && hexadecimal(text)
}

/// `r-<revision>-<random>`, as the cache names a published directory.
fn revision_directory(name: &str) -> bool {
    name.strip_prefix("r-")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(revision, random)| (4..=64).contains(&revision.len()) && random.len() >= 6 && hexadecimal(revision) && hexadecimal(random))
}

fn directory_of(name: &str, revision: &str) -> bool {
    revision_directory(name) && name.strip_prefix("r-").and_then(|rest| rest.strip_prefix(revision)).is_some_and(|rest| rest.starts_with('-'))
}

fn staging_directory(name: &str) -> bool {
    name.strip_prefix("tmp-").is_some_and(|random| random.len() >= 6 && hexadecimal(random))
}

/// The members of one object, each taken as what it has to be.
struct Members<'a, const N: usize> {
    names: [&'static str; N],
    found: [Option<Node<'a>>; N],
    of: &'static str,
}

impl<'a, const N: usize> Members<'a, N> {
    /// Takes the object `node`, which names nothing else.
    fn take(of: &'static str, node: Node<'a>, names: [&'static str; N]) -> Result<Self, Invalid> {
        if !node.is_object() {
            return Err(format!("{of} must be an object."));
        }
        for name in node.members().map(|member| member.key.text().unwrap_or_default()) {
            if !names.contains(&name.as_ref()) {
                return Err(format!("{of} takes no {:?}.", crate::specification::shown(&name)));
            }
        }
        Ok(Members { names, found: node.fields(names), of })
    }

    /// The member `name`, where it is given and not null.
    fn given(&self, name: &str) -> Option<Node<'a>> {
        let at = self.names.iter().position(|known| *known == name)?;
        self.found[at].filter(|node| node.raw() != b"null")
    }

    fn wrong(&self, name: &str) -> Invalid {
        format!("{name} of {} is invalid.", self.of)
    }

    fn integer(&self, name: &str) -> Result<i64, Invalid> {
        self.optional_integer(name)?.ok_or_else(|| self.wrong(name))
    }

    fn optional_integer(&self, name: &str) -> Result<Option<i64>, Invalid> {
        self.given(name).map(|node| node.value().as_i64().ok_or_else(|| self.wrong(name))).transpose()
    }

    fn text(&self, name: &str) -> Result<String, Invalid> {
        self.optional_text(name)?.ok_or_else(|| self.wrong(name))
    }

    fn optional_text(&self, name: &str) -> Result<Option<String>, Invalid> {
        self.given(name).map(|node| node.string().ok_or_else(|| self.wrong(name))).transpose()
    }
}

impl Derivative {
    fn parse(kind: &'static str, node: Node<'_>) -> Result<Derivative, Invalid> {
        let members = Members::take(kind, node, ["format", "width", "height", "size_bytes", "generation_identity"])?;
        Ok(Derivative {
            format: members.text("format")?,
            width: members.integer("width")?,
            height: members.integer("height")?,
            size_bytes: members.integer("size_bytes")?,
            generation_identity: members.optional_text("generation_identity")?,
        })
    }

    fn told(&self) -> Value {
        json!({
            "format": self.format,
            "width": self.width,
            "height": self.height,
            "size_bytes": self.size_bytes,
            "generation_identity": self.generation_identity,
        })
    }
}

impl Publication {
    /// The publication `node` describes, if it is one.
    pub fn parse(node: Node<'_>) -> Result<Publication, Invalid> {
        let members = Members::take(
            "The publication",
            node,
            [
                "project_id", "asset_id", "directory_name", "revision", "generated_at", "cache_schema_version", "derivative_config_version",
                "source_relative_path", "source_size_bytes", "source_mtime", "source_generation", "source_input_fingerprint", "policy_fingerprint",
                "animated", "frame_count", "source_preview_quality", "generation_identity_version", "derivatives",
            ],
        )?;
        let pair = members.given("derivatives").ok_or("Publication derivatives are missing.")?;
        let pair = Members::take("derivatives", pair, KINDS)?;
        let derivative = |kind| Derivative::parse(kind, pair.given(kind).ok_or_else(|| format!("{kind} derivative is missing."))?);
        let animated = match members.given("animated").map(|node| node.value()) {
            None => None,
            Some(Value::Bool(animated)) => Some(animated),
            Some(_) => return Err("animated must be a boolean.".to_owned()),
        };
        Publication {
            project: members.integer("project_id")?,
            asset: members.integer("asset_id")?,
            directory_name: members.text("directory_name")?,
            revision: members.text("revision")?,
            generated_at: members.text("generated_at")?,
            cache_schema_version: members.integer("cache_schema_version")?,
            derivative_config_version: members.integer("derivative_config_version")?,
            source_relative_path: members.text("source_relative_path")?,
            source_size_bytes: members.integer("source_size_bytes")?,
            source_mtime: members.text("source_mtime")?,
            source_generation: members.integer("source_generation")?,
            source_input_fingerprint: members.optional_text("source_input_fingerprint")?,
            policy_fingerprint: members.optional_text("policy_fingerprint")?,
            animated,
            frame_count: members.optional_integer("frame_count")?,
            source_preview_quality: members.optional_text("source_preview_quality")?,
            generation_identity_version: members.optional_integer("generation_identity_version")?,
            derivatives: [derivative("thumbnail")?, derivative("preview")?],
        }
        .checked()
    }

    /// The one rule of what a publication is, for what is written and for
    /// what is stored alike.
    fn checked(self) -> Result<Publication, Invalid> {
        let positive = |value: i64| (1..=MAX_SAFE_INTEGER).contains(&value);
        let natural = |value: i64| (0..=MAX_SAFE_INTEGER).contains(&value);
        let optional = |text: &Option<String>, count| text.as_deref().is_none_or(|text| digits(text, count));
        for (holds, name) in [
            (positive(self.project), "projectId"),
            (positive(self.asset), "assetId"),
            (digits(&self.revision, 16), "revision"),
            (directory_of(&self.directory_name, &self.revision), "directoryName"),
            (!self.generated_at.is_empty(), "generatedAt"),
            (positive(self.cache_schema_version), "cacheSchemaVersion"),
            (positive(self.derivative_config_version), "derivativeConfigVersion"),
            (!self.source_relative_path.is_empty(), "sourceRelativePath"),
            (natural(self.source_size_bytes), "sourceSizeBytes"),
            (!self.source_mtime.is_empty(), "sourceMtime"),
            (natural(self.source_generation), "sourceGeneration"),
            (optional(&self.source_input_fingerprint, 64), "sourceInputFingerprint"),
            (optional(&self.policy_fingerprint, 16), "policyFingerprint"),
            (self.frame_count.is_none_or(positive), "frameCount"),
            (self.source_preview_quality.as_deref().is_none_or(|quality| ["merged", "thumbnail"].contains(&quality)), "sourcePreviewQuality"),
            (self.generation_identity_version.is_none_or(positive), "generationIdentityVersion"),
        ] {
            if !holds {
                return Err(format!("{name} is invalid."));
            }
        }
        for (kind, derivative) in KINDS.iter().zip(&self.derivatives) {
            for (holds, name) in [
                (["webp", "png"].contains(&derivative.format.as_str()), "format"),
                (positive(derivative.width), "width"),
                (positive(derivative.height), "height"),
                (natural(derivative.size_bytes), "sizeBytes"),
                (optional(&derivative.generation_identity, 16), "generation identity"),
            ] {
                if !holds {
                    return Err(format!("{kind} {name} is invalid."));
                }
            }
            // A partial set is never proof of anything.
            if derivative.generation_identity.is_some() != self.generation_identity_version.is_some() {
                return Err("Generation identities must be all present or all absent.".to_owned());
            }
        }
        Ok(self)
    }

    fn stored(row: &Row<'_>) -> rusqlite::Result<Publication> {
        let derivative = |prefix: &str| {
            let column = |name: &str| format!("{prefix}_{name}");
            Ok::<_, rusqlite::Error>(Derivative {
                format: row.get(column("format").as_str())?,
                width: row.get(column("width").as_str())?,
                height: row.get(column("height").as_str())?,
                size_bytes: row.get(column("size_bytes").as_str())?,
                generation_identity: row.get(column("generation_identity").as_str())?,
            })
        };
        Ok(Publication {
            project: row.get("project_id")?,
            asset: row.get("asset_id")?,
            directory_name: row.get("directory_name")?,
            revision: row.get("revision")?,
            generated_at: row.get("generated_at")?,
            cache_schema_version: row.get("cache_schema_version")?,
            derivative_config_version: row.get("derivative_config_version")?,
            source_relative_path: row.get("source_relative_path")?,
            source_size_bytes: row.get("source_size_bytes")?,
            source_mtime: row.get("source_mtime")?,
            source_generation: row.get("source_generation")?,
            source_input_fingerprint: row.get("source_input_fingerprint")?,
            policy_fingerprint: row.get("policy_fingerprint")?,
            animated: row.get::<_, Option<i64>>("animated")?.map(|animated| animated == 1),
            frame_count: row.get("frame_count")?,
            source_preview_quality: row.get("source_preview_quality")?,
            generation_identity_version: row.get("generation_identity_version")?,
            derivatives: [derivative("thumbnail")?, derivative("preview")?],
        })
    }

    pub fn told(&self) -> Value {
        json!({
            "project_id": self.project,
            "asset_id": self.asset,
            "directory_name": self.directory_name,
            "revision": self.revision,
            "generated_at": self.generated_at,
            "cache_schema_version": self.cache_schema_version,
            "derivative_config_version": self.derivative_config_version,
            "source_relative_path": self.source_relative_path,
            "source_size_bytes": self.source_size_bytes,
            "source_mtime": self.source_mtime,
            "source_generation": self.source_generation,
            "source_input_fingerprint": self.source_input_fingerprint,
            "policy_fingerprint": self.policy_fingerprint,
            "animated": self.animated,
            "frame_count": self.frame_count,
            "source_preview_quality": self.source_preview_quality,
            "generation_identity_version": self.generation_identity_version,
            "derivatives": { "thumbnail": self.derivatives[0].told(), "preview": self.derivatives[1].told() },
        })
    }
}

impl Candidate {
    /// The candidate `node` describes, if it is one.
    pub fn parse(node: Node<'_>) -> Result<Candidate, Invalid> {
        let members = Members::take(
            "The intent",
            node,
            ["project_id", "asset_id", "candidate_directory_name", "staging_directory_name", "expected_revision", "previous_directory_name"],
        )?;
        let candidate = Candidate {
            project: members.integer("project_id")?,
            asset: members.integer("asset_id")?,
            directory_name: members.text("candidate_directory_name")?,
            staging_directory_name: members.text("staging_directory_name")?,
            expected_revision: members.text("expected_revision")?,
            previous_directory_name: members.optional_text("previous_directory_name")?,
        };
        let positive = |value: i64| (1..=MAX_SAFE_INTEGER).contains(&value);
        for (holds, name) in [
            (positive(candidate.project), "projectId"),
            (positive(candidate.asset), "assetId"),
            (digits(&candidate.expected_revision, 16), "expectedRevision"),
            (directory_of(&candidate.directory_name, &candidate.expected_revision), "candidateDirectoryName"),
            (
                candidate.previous_directory_name.as_deref().is_none_or(|name| revision_directory(name) && name != candidate.directory_name),
                "previousDirectoryName",
            ),
            (staging_directory(&candidate.staging_directory_name), "stagingDirectoryName"),
        ] {
            if !holds {
                return Err(format!("{name} is invalid."));
            }
        }
        Ok(candidate)
    }
}

/// One statement, so a publication and its two derivatives are of one moment,
/// and an incomplete pair is none.
const SNAPSHOT: &str = "SELECT p.*,
        t.format AS thumbnail_format, t.width AS thumbnail_width, t.height AS thumbnail_height,
        t.size_bytes AS thumbnail_size_bytes, t.generation_identity AS thumbnail_generation_identity,
        v.format AS preview_format, v.width AS preview_width, v.height AS preview_height,
        v.size_bytes AS preview_size_bytes, v.generation_identity AS preview_generation_identity
     FROM generated_image_publications p
     JOIN generated_image_derivatives t ON t.asset_id = p.asset_id AND t.kind = 'thumbnail'
     JOIN generated_image_derivatives v ON v.asset_id = p.asset_id AND v.kind = 'preview'
     WHERE p.project_id = ?1 AND p.asset_id = ?2";

fn told_intent(row: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "project_id": row.get::<_, i64>("project_id")?,
        "asset_id": row.get::<_, i64>("asset_id")?,
        "intent_id": row.get::<_, String>("intent_id")?,
        "candidate_directory_name": row.get::<_, String>("candidate_directory_name")?,
        "staging_directory_name": row.get::<_, String>("staging_directory_name")?,
        "expected_revision": row.get::<_, String>("expected_revision")?,
        "previous_directory_name": row.get::<_, Option<String>>("previous_directory_name")?,
        "created_at": row.get::<_, String>("created_at")?,
    }))
}

/// Whether an unsettled native operation still acts on one of `paths` of
/// `project`, on anything beneath it or on a directory above it. Operations of
/// every database generation count, as they do for an admission.
fn protected(conn: &Connection, project: i64, root_label: &str, paths: &[&str]) -> Result<bool, PersistenceError> {
    let mut items = conn.prepare(
        "SELECT item.path, item.source_path FROM native_operation_items AS item
         JOIN native_operations AS operation ON operation.operation_id = item.operation_id
         WHERE item.pending = 1 AND operation.phase <> 'settled' AND operation.project_id = ?1 AND operation.root_label = ?2",
    )?;
    let mut rows = items.query(params![project, root_label])?;
    while let Some(row) = rows.next()? {
        for column in 0..2 {
            let held = row.get_ref(column)?.as_str_or_null().map_err(rusqlite::Error::from)?;
            if held.is_some_and(|held| paths.iter().any(|path| relation(path, held, Names::Folded) != Relation::Unrelated)) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn recorded_path(conn: &Connection, project: i64, asset: i64) -> Result<Option<String>, PersistenceError> {
    Ok(conn.query_row("SELECT relative_path FROM assets WHERE project_id = ?1 AND id = ?2", [project, asset], |row| row.get(0)).optional()?)
}

impl Store {
    /// The committed publication of an asset, or why what is stored is none.
    pub fn generated_publication(&self, project: i64, asset: i64) -> Result<Result<Option<Publication>, Invalid>, PersistenceError> {
        use rusqlite::Error::{FromSqlConversionFailure, IntegralValueOutOfRange, InvalidColumnType};
        match self.conn.query_row(SNAPSHOT, [project, asset], Publication::stored).optional() {
            Ok(stored) => Ok(stored.map(Publication::checked).transpose()),
            Err(error @ (FromSqlConversionFailure(..) | IntegralValueOutOfRange(..) | InvalidColumnType(..))) => Ok(Err(error.to_string())),
            Err(error) => Err(error.into()),
        }
    }

    /// The unresolved intent of an asset.
    pub fn publication_intent(&self, project: i64, asset: i64) -> Result<Option<Value>, PersistenceError> {
        let sql = "SELECT * FROM generated_image_publication_intents WHERE project_id = ?1 AND asset_id = ?2";
        Ok(self.conn.query_row(sql, [project, asset], told_intent).optional()?)
    }

    /// The unresolved intents that come after the one made at `after` for its
    /// asset, oldest first, and whether there are more.
    pub fn publication_intents(&self, after: Option<(&str, i64)>) -> Result<(Vec<Value>, bool), PersistenceError> {
        let (created, asset) = after.unzip();
        let mut statement = self.conn.prepare(
            "SELECT * FROM generated_image_publication_intents WHERE ?1 IS NULL OR (created_at, asset_id) > (?1, ?2)
             ORDER BY created_at ASC, asset_id ASC LIMIT ?3",
        )?;
        let mut intents = statement.query_map(params![created, asset, INTENTS_PAGE + 1], told_intent)?.collect::<rusqlite::Result<Vec<_>>>()?;
        let more = intents.len() as i64 > INTENTS_PAGE;
        intents.truncate(INTENTS_PAGE as usize);
        Ok((intents, more))
    }

    /// Whether what an asset's images are made from is protected now. Only
    /// the writes below decide by it; this spares work that they would refuse.
    pub fn publication_source_protected(&self, project: i64, asset: i64, root_label: &str) -> Result<bool, PersistenceError> {
        match recorded_path(&self.conn, project, asset)? {
            Some(path) => protected(&self.conn, project, root_label, &[&path]),
            None => Ok(false),
        }
    }
}

impl Write<'_> {
    /// Why nothing is published for the asset now: it is not the project's,
    /// or what its images are made from is protected.
    fn publication_withheld(&self, project: i64, asset: i64, source: Option<&str>, root_label: &str) -> Result<Option<Refusal>, PersistenceError> {
        let Some(path) = recorded_path(self.conn, project, asset)? else {
            return Ok(Some(Refusal::code(ASSET_GONE)));
        };
        let held = protected(self.conn, project, root_label, &[&path, source.unwrap_or(&path)])?;
        Ok(held.then(|| Refusal::code(PATH_PENDING)))
    }

    /// Records the one unresolved candidate of an asset under `intent_id`;
    /// nothing where another intent has the asset, which stays as it is.
    pub fn acquire_publication_intent(&self, candidate: &Candidate, intent_id: &str, root_label: &str) -> Result<Decided<Option<Value>>, PersistenceError> {
        if let Some(refusal) = self.publication_withheld(candidate.project, candidate.asset, None, root_label)? {
            return Ok(Err(refusal));
        }
        let acquired = self
            .conn
            .query_row(
                "INSERT INTO generated_image_publication_intents
                     (asset_id, project_id, intent_id, candidate_directory_name, staging_directory_name, expected_revision, previous_directory_name)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(asset_id) DO NOTHING RETURNING *",
                params![
                    candidate.asset,
                    candidate.project,
                    intent_id,
                    candidate.directory_name,
                    candidate.staging_directory_name,
                    candidate.expected_revision,
                    candidate.previous_directory_name,
                ],
                told_intent,
            )
            .optional()?;
        Ok(Ok(acquired))
    }

    /// Removes an intent that is still `intent_id`'s; whether it was.
    pub fn remove_intent(&self, project: i64, asset: i64, intent_id: &str) -> Result<bool, PersistenceError> {
        let removed = self.conn.execute(
            "DELETE FROM generated_image_publication_intents WHERE project_id = ?1 AND asset_id = ?2 AND intent_id = ?3",
            params![project, asset, intent_id],
        )?;
        Ok(removed == 1)
    }

    /// Makes `publication` the asset's and resolves the intent that announced
    /// it; `false`, writing nothing, where `intent_id` has the asset no more.
    pub fn finalize_publication(&self, intent_id: &str, publication: &Publication, root_label: &str) -> Result<Decided<bool>, PersistenceError> {
        let (project, asset) = (publication.project, publication.asset);
        let announced: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT candidate_directory_name, expected_revision FROM generated_image_publication_intents
                 WHERE project_id = ?1 AND asset_id = ?2 AND intent_id = ?3",
                params![project, asset, intent_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((directory, revision)) = announced else {
            return Ok(Ok(false));
        };
        if let Some(refusal) = self.publication_withheld(project, asset, Some(&publication.source_relative_path), root_label)? {
            return Ok(Err(refusal));
        }
        if directory != publication.directory_name || revision != publication.revision {
            return Ok(Err(Refusal::field(INVALID, "publication", "Publication does not match the candidate recorded by its intent.")));
        }
        self.write_publication(publication)?;
        if !self.remove_intent(project, asset, intent_id)? {
            return Err(PersistenceError::Conflict("the publication's intent disappeared as it was finalized".to_owned()));
        }
        Ok(Ok(true))
    }

    /// Gives `publication` to an asset that has none and that no intent has,
    /// so what an older cache held never replaces what a writer published.
    fn install_publication(&self, publication: &Publication, root_label: &str) -> Result<Decided<Installed>, PersistenceError> {
        let (project, asset) = (publication.project, publication.asset);
        if recorded_path(self.conn, project, asset)?.is_none() {
            return Ok(Ok(Installed::Gone));
        }
        let exists = |sql: &str| self.conn.prepare(sql)?.exists([asset]);
        if exists("SELECT 1 FROM generated_image_publications WHERE asset_id = ?1")? {
            return Ok(Ok(Installed::AlreadyPublished));
        }
        if exists("SELECT 1 FROM generated_image_publication_intents WHERE asset_id = ?1")? {
            return Ok(Ok(Installed::IntentPending));
        }
        if let Some(refusal) = self.publication_withheld(project, asset, Some(&publication.source_relative_path), root_label)? {
            return Ok(Err(refusal));
        }
        self.write_publication(publication)?;
        Ok(Ok(Installed::Installed))
    }

    /// Writes a publication with both its derivatives, in place of what the
    /// asset had.
    fn write_publication(&self, publication: &Publication) -> Result<(), PersistenceError> {
        self.conn.execute(
            "INSERT INTO generated_image_publications
                 (asset_id, project_id, directory_name, revision, generated_at, cache_schema_version, derivative_config_version,
                  source_relative_path, source_size_bytes, source_mtime, source_generation, policy_fingerprint, animated, frame_count,
                  source_preview_quality, generation_identity_version, source_input_fingerprint)
             VALUES (:asset, :project, :directory, :revision, :generated_at, :schema, :config, :path, :size, :mtime, :generation, :policy,
                     :animated, :frames, :quality, :identity, :fingerprint)
             ON CONFLICT(asset_id) DO UPDATE SET
                 project_id = excluded.project_id, directory_name = excluded.directory_name, revision = excluded.revision,
                 generated_at = excluded.generated_at, cache_schema_version = excluded.cache_schema_version,
                 derivative_config_version = excluded.derivative_config_version, source_relative_path = excluded.source_relative_path,
                 source_size_bytes = excluded.source_size_bytes, source_mtime = excluded.source_mtime,
                 source_generation = excluded.source_generation, policy_fingerprint = excluded.policy_fingerprint,
                 animated = excluded.animated, frame_count = excluded.frame_count, source_preview_quality = excluded.source_preview_quality,
                 generation_identity_version = excluded.generation_identity_version,
                 source_input_fingerprint = excluded.source_input_fingerprint",
            named_params! {
                ":asset": publication.asset,
                ":project": publication.project,
                ":directory": publication.directory_name,
                ":revision": publication.revision,
                ":generated_at": publication.generated_at,
                ":schema": publication.cache_schema_version,
                ":config": publication.derivative_config_version,
                ":path": publication.source_relative_path,
                ":size": publication.source_size_bytes,
                ":mtime": publication.source_mtime,
                ":generation": publication.source_generation,
                ":policy": publication.policy_fingerprint,
                ":animated": publication.animated,
                ":frames": publication.frame_count,
                ":quality": publication.source_preview_quality,
                ":identity": publication.generation_identity_version,
                ":fingerprint": publication.source_input_fingerprint,
            },
        )?;
        self.conn.execute("DELETE FROM generated_image_derivatives WHERE asset_id = ?1", [publication.asset])?;
        let mut insert = self.conn.prepare(
            "INSERT INTO generated_image_derivatives (asset_id, kind, format, width, height, size_bytes, generation_identity)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for (kind, derivative) in KINDS.iter().zip(&publication.derivatives) {
            insert.execute(params![
                publication.asset,
                kind,
                derivative.format,
                derivative.width,
                derivative.height,
                derivative.size_bytes,
                derivative.generation_identity,
            ])?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;
