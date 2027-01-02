//! The business authorization of one generated output (WP3-D1, WP3-D2): what
//! the application established when it planned the output, checked again
//! against the current catalogue inside the admission transaction of the
//! output's publication or replacement, and bound to the publication item's
//! registration context, from which the native registration transaction
//! reads it.
//!
//! Two axes stay independent. The physical one, whether the destination name
//! is free or holds an incumbent to replace, is the output's
//! [`Destination`](super::Destination). The catalogue one is here: whether a
//! row is inserted (none may exist at the destination) or an owned row is
//! updated, which may be a row whose file is missing, published to a free
//! name.
//!
//! Only meaningful facts are compared: destination ownership, generated
//! provenance, the expected recorded digest and the required business
//! references (source, managed Watermark, an enabled category). Descriptive
//! metadata a scan, preview or listing legitimately refreshes (size,
//! modification time, animation classification, presence, source generation,
//! category display name or order) is never compared, so such a refresh does
//! not invalidate an admitted output; only the source generation's one
//! advance the registration makes must still be representable. These are
//! facts at admission: a category disabled or a Watermark deleted afterwards
//! does not withdraw an admitted output. The incumbent's bytes are checked
//! separately, once, at the capture ([`super::replacement_authority`]).

use std::sync::Arc;

use serde_json::{Value, json};

use crate::persistence::PersistenceError;
use crate::persistence::catalogue::{CatalogueArtifact, CatalogueAsset};
use crate::recovery::job::Project;

/// Revalidates the project facts an operation was authorized with against
/// the catalogue as transaction `w` reads it (EA-02-WP2-R1 M1): the project
/// still exists, is not archived and still has the directory the operation
/// was granted. Checked once its claims are held and before anything is
/// recorded or staged, and again in the admission transaction of every
/// publication, so authorization gone stale while it waited for capacity
/// or claims never reaches a physical effect. `Ok(Err(why))` is a definite
/// refusal; a database error is not.
pub fn project_current(w: &Write<'_>, project: &Project) -> Result<Result<(), String>, PersistenceError> {
    Ok(match w.catalogue_project(project.id)? {
        None => Err("stale authorization: the project no longer exists".to_owned()),
        Some(current) if current.archived => Err("stale authorization: the project is archived".to_owned()),
        Some(current) if current.directory.as_deref() != Some(project.directory.as_str()) => {
            Err("stale authorization: the project's directory is no longer the one authorized".to_owned())
        }
        Some(_) => Ok(()),
    })
}

/// Revalidates the project's directory ownership (F5) as transaction `w`
/// reads it: the project's binding is still bound with `token`, the token
/// its execution verified against the directory's contained marker before
/// accessing it. A binding that is missing, pending or of another token is a
/// definite refusal; nothing unbound or ambiguous is ever adopted here. The
/// token the application originally submitted is compared where the
/// execution first reads the binding (EA-16R, `crate::archive::resumable`),
/// and from then on equals the verified one.
pub fn project_owned(w: &Write<'_>, project: &Project, token: &str) -> Result<Result<(), String>, PersistenceError> {
    Ok(match w.project_ownership(project.id)? {
        Some((current, true)) if current == token => Ok(()),
        Some((_, true)) => Err("stale authorization: the project's directory is bound to another owner".to_owned()),
        Some((_, false)) => Err("stale authorization: the project's directory ownership is not bound".to_owned()),
        None => Err("stale authorization: the project's directory has no ownership binding".to_owned()),
    })
}
use crate::persistence::records::Write;
use crate::specification::json::Shape;

use super::Incumbent;

/// The producer the existing standalone Archive records on its artifacts.
const ARCHIVE_PRODUCER: &str = "archives";
/// The producer the existing Watermark records on its outputs.
const WATERMARK_PRODUCER: &str = "watermark";
/// The comic types whose archive has an indexed companion asset row.
const COMIC_TYPES: [&str; 3] = ["cbz", "cbr", "cb7"];

/// The typed authorization expectation of one planned output, as the
/// specification's `"authorization"` member gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Authorization {
    Archive(ArchiveAuthorization),
    Watermark(WatermarkAuthorization),
    /// Never of a specification's `"authorization"` member: Core makes it
    /// from the selection (`crate::convert`).
    Convert(ConvertAuthorization),
    /// An edited PNG in the place of its source, which Core makes too.
    Prompts(ConvertAuthorization),
}

/// An archive, a standalone one or, with `watermark`, one of watermarked images:
/// `{ "archive": { "kind", "artifact", "comic"?, "watermark"? } }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveAuthorization {
    pub kind: String,
    /// The owned artifact row to update, as planning read it; `None` inserts
    /// a new row, so none may exist at the destination.
    pub artifact: Option<RecordedArtifact>,
    /// For a destination of a comic type only: the indexed companion asset
    /// row at the destination, whose source facts the publication updates in
    /// the same transaction, or `None` when planning found none.
    pub comic: Option<i64>,
    /// What the members of a Watermark's archive are rendered with, which its
    /// row records; `None` for a standalone archive.
    pub watermark: Option<Rendered>,
}

/// The managed Watermark and the mode an archive's members are rendered with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
    /// Its registry row's identifier and unique storage key, as
    /// [`WatermarkAuthorization::watermark`].
    pub id: i64,
    pub storage_key: String,
    pub mode: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedArtifact {
    pub id: i64,
    pub sha256: String,
    pub output_provenance: Option<String>,
}

/// A Watermark image output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatermarkAuthorization {
    /// The managed Watermark the output is rendered with: its registry row's
    /// numeric identifier and unique storage key, so a deletion followed by
    /// the reuse of the identifier by another row is told apart.
    pub watermark: (i64, String),
    pub mode: String,
    pub variant: Option<String>,
    /// The requested source asset row and its path.
    pub source: (i64, String),
    pub category: Option<i64>,
    pub nested_path: String,
    /// The owned destination row to update, as planning read it; `None`
    /// inserts a new row, so none may exist at the destination.
    pub destination: Option<RecordedOutput>,
}

/// A converted image: `{ "convert": { "source": { "id", "path" }, "in_place" } }`;
/// that of a prompt edit names its source alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvertAuthorization {
    /// The selected source asset row and its path, which the plan of the
    /// conversion holds too.
    pub source: (i64, Arc<str>),
    /// Whether the image takes the source's place, whose row it then updates;
    /// otherwise it gets a new row, so none may exist at its destination.
    pub in_place: bool,
}

impl ConvertAuthorization {
    fn check(&self, w: &Write<'_>, project_id: i64, path: &str) -> Result<Result<(), String>, PersistenceError> {
        match w.catalogue_selected_assets()?.get(project_id, self.source.0)? {
            Some((current, true)) if current.replace('\\', "/") == *self.source.1 => {}
            _ => return Ok(Err("its source asset is no longer recorded at its path".to_owned())),
        }
        if self.in_place {
            return Ok(match w.catalogue_asset(project_id, self.source.0)? {
                Some(source) => advances(&source, "its source asset"),
                None => Err("its source asset no longer exists".to_owned()),
            });
        }
        Ok(match w.catalogue_asset_at(project_id, path)? {
            None => Ok(()),
            Some(_) => Err("an asset is now recorded at the destination".to_owned()),
        })
    }
}

impl Authorization {
    /// The heap this authorization holds, by the allocation model of
    /// `crate::specification`.
    pub(crate) fn heap_bytes(&self) -> u64 {
        use crate::specification::string;
        let optional = |text: &Option<String>| text.as_ref().map_or(0, string);
        match self {
            Authorization::Archive(archive) => {
                string(&archive.kind)
                    + archive.artifact.as_ref().map_or(0, |artifact| {
                        string(&artifact.sha256) + optional(&artifact.output_provenance)
                    })
                    + archive.watermark.as_ref().map_or(0, |watermark| string(&watermark.storage_key) + string(&watermark.mode))
            }
            Authorization::Watermark(watermark) => {
                string(&watermark.watermark.1)
                    + string(&watermark.mode)
                    + optional(&watermark.variant)
                    + string(&watermark.source.1)
                    + string(&watermark.nested_path)
                    + watermark.destination.as_ref().map_or(0, |destination| {
                        string(&destination.source_relative_path)
                            + string(&destination.mode)
                            + optional(&destination.variant)
                            + string(&destination.sha256)
                            + optional(&destination.provenance)
                    })
            }
            // Counted with the plan that shares it.
            Authorization::Convert(_) | Authorization::Prompts(_) => 0,
        }
    }
}

/// The generated-ownership facts of a Watermark destination row as planning
/// read them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedOutput {
    pub id: i64,
    pub source_asset_id: i64,
    pub source_relative_path: String,
    pub mode: String,
    pub variant: Option<String>,
    pub sha256: String,
    pub watermark_id: i64,
    pub provenance: Option<String>,
}

fn positive(value: Option<&Value>, what: &str) -> Result<i64, String> {
    value
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or_else(|| format!("{what} must be a positive integer"))
}

fn text(value: Option<&Value>, what: &str) -> Result<String, String> {
    value
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("{what} must be a string"))
}

fn optional_text(value: Option<&Value>, what: &str) -> Result<Option<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{what} must be a string or null")),
    }
}

fn digest(value: Option<&Value>, what: &str) -> Result<String, String> {
    let text = text(value, what)?;
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{what} must be 64 hexadecimal digits"));
    }
    Ok(text)
}

/// The comic type of a destination path, if it has one.
fn comic_type(path: &str) -> Option<&'static str> {
    let extension = path.rsplit_once('.')?.1.to_ascii_lowercase();
    COMIC_TYPES.into_iter().find(|comic| *comic == extension)
}

/// The registration advances an updated row's source generation once and
/// refuses one it cannot represent, so such an output is refused here,
/// before anything public changes, instead of being published unregistrable.
fn advances(row: &CatalogueAsset, what: &str) -> Result<(), String> {
    if row.generation_advances {
        Ok(())
    } else {
        Err(format!("{what} has a source generation its registration cannot advance"))
    }
}

/// Whether a recorded variant is the requested one, under the existing
/// Watermark ownership's compatibility: an unrecorded variant is a single
/// output, and a single output may be replaced by a resized or unresized one.
fn variant_compatible(recorded: Option<&str>, requested: Option<&str>) -> bool {
    let requested = requested.unwrap_or("single");
    recorded == Some(requested)
        || (recorded.is_none() && requested == "single")
        || (recorded == Some("single") && matches!(requested, "unresized" | "resized"))
}

impl Authorization {
    /// Every member [`Authorization::parse`] reads, so a tree holding only
    /// these is read exactly as the whole member.
    pub(crate) const SHAPE: Shape = Shape::Object(&[
        (
            "archive",
            Shape::Object(&[
                ("kind", Shape::Leaf),
                (
                    "artifact",
                    Shape::Object(&[("id", Shape::Leaf), ("sha256", Shape::Leaf), ("output_provenance", Shape::Leaf)]),
                ),
                ("comic", Shape::Leaf),
                ("watermark", Shape::Object(&[("id", Shape::Leaf), ("storage_key", Shape::Leaf), ("mode", Shape::Leaf)])),
            ]),
        ),
        (
            "watermark",
            Shape::Object(&[
                ("watermark", Shape::Object(&[("id", Shape::Leaf), ("storage_key", Shape::Leaf)])),
                ("mode", Shape::Leaf),
                ("variant", Shape::Leaf),
                ("source", Shape::Object(&[("id", Shape::Leaf), ("path", Shape::Leaf)])),
                ("category", Shape::Leaf),
                ("nested_path", Shape::Leaf),
                (
                    "destination",
                    Shape::Object(&[
                        ("id", Shape::Leaf),
                        ("generated_source_asset_id", Shape::Leaf),
                        ("generated_source_relative_path", Shape::Leaf),
                        ("generated_mode", Shape::Leaf),
                        ("generated_variant", Shape::Leaf),
                        ("generated_output_sha256", Shape::Leaf),
                        ("generated_watermark_id", Shape::Leaf),
                        ("generated_output_provenance", Shape::Leaf),
                    ]),
                ),
            ]),
        ),
    ]);

    /// Parses the `"authorization"` member of the output planned at `path`,
    /// refusing an expectation that contradicts itself, the output's
    /// destination or the replacement authorization `incumbent` before any
    /// private work: an incumbent is replaced only together with the owned
    /// row that records exactly its digest.
    pub fn parse(value: Option<&Value>, path: &str, incumbent: Option<&Incumbent>) -> Result<Authorization, String> {
        let Some(Value::Object(object)) = value else {
            return Err("\"authorization\" must be an object".to_owned());
        };
        let authorization = match (object.get("archive"), object.get("watermark")) {
            (Some(archive), None) => Authorization::Archive(ArchiveAuthorization::parse(archive, path)?),
            (None, Some(watermark)) => Authorization::Watermark(WatermarkAuthorization::parse(watermark)?),
            _ => return Err("\"authorization\" must name exactly one of \"archive\" or \"watermark\"".to_owned()),
        };
        let recorded = match &authorization {
            Authorization::Archive(archive) => archive.artifact.as_ref().map(|artifact| &artifact.sha256),
            Authorization::Watermark(watermark) => watermark.destination.as_ref().map(|output| &output.sha256),
            Authorization::Convert(_) | Authorization::Prompts(_) => None,
        };
        if let Some(incumbent) = incumbent {
            let Some(recorded) = recorded else {
                return Err("an incumbent is replaced only together with the owned row that records it".to_owned());
            };
            if !recorded.eq_ignore_ascii_case(&super::hex(&incumbent.sha256)) {
                return Err("the incumbent's digest is not the one its owned row records".to_owned());
            }
        }
        Ok(authorization)
    }

    /// The canonical form bound to the publication item's registration
    /// context, which the native registration transaction reads
    /// (`crate::persistence::generated`).
    pub fn to_json(&self) -> Value {
        match self {
            Authorization::Archive(archive) => {
                let mut authorized = json!({
                    "kind": archive.kind,
                    "artifact": archive.artifact.as_ref().map(|artifact| json!({
                        "id": artifact.id,
                        "sha256": artifact.sha256,
                        "output_provenance": artifact.output_provenance,
                    })),
                    "comic": archive.comic,
                });
                if let Some(watermark) = &archive.watermark {
                    authorized["watermark"] = json!({ "id": watermark.id, "storage_key": watermark.storage_key, "mode": watermark.mode });
                }
                json!({ "archive": authorized })
            }
            Authorization::Watermark(watermark) => json!({ "watermark": {
                "watermark": { "id": watermark.watermark.0, "storage_key": watermark.watermark.1 },
                "mode": watermark.mode,
                "variant": watermark.variant,
                "source": { "id": watermark.source.0, "path": watermark.source.1 },
                "category": watermark.category,
                "nested_path": watermark.nested_path,
                "destination": watermark.destination.as_ref().map(|output| json!({
                    "id": output.id,
                    "generated_source_asset_id": output.source_asset_id,
                    "generated_source_relative_path": output.source_relative_path,
                    "generated_mode": output.mode,
                    "generated_variant": output.variant,
                    "generated_output_sha256": output.sha256,
                    "generated_watermark_id": output.watermark_id,
                    "generated_output_provenance": output.provenance,
                })),
            }}),
            Authorization::Convert(convert) => json!({ "convert": {
                "source": { "id": convert.source.0, "path": &*convert.source.1 },
                "in_place": convert.in_place,
            }}),
            Authorization::Prompts(edit) => json!({ "workflow_prompt": {
                "source": { "id": edit.source.0, "path": &*edit.source.1 },
            }}),
        }
    }

    /// Checks the expectation against the catalogue as the admission
    /// transaction `w` reads it, for the output at `path` of `project_id`.
    /// `Ok(Err(why))` is a definite refusal; a database error is not.
    pub fn check(&self, w: &Write<'_>, project_id: i64, path: &str) -> Result<Result<(), String>, PersistenceError> {
        match self {
            Authorization::Archive(archive) => archive.check(w, project_id, path),
            Authorization::Watermark(watermark) => watermark.check(w, project_id, path),
            Authorization::Convert(convert) | Authorization::Prompts(convert) => convert.check(w, project_id, path),
        }
    }
}

impl ArchiveAuthorization {
    fn parse(value: &Value, path: &str) -> Result<ArchiveAuthorization, String> {
        let kind = text(value.get("kind"), "\"archive.kind\"")?;
        let artifact = match value.get("artifact") {
            Some(Value::Null) => None,
            Some(artifact) => Some(RecordedArtifact {
                id: positive(artifact.get("id"), "\"archive.artifact.id\"")?,
                sha256: digest(artifact.get("sha256"), "\"archive.artifact.sha256\"")?,
                output_provenance: optional_text(artifact.get("output_provenance"), "\"archive.artifact.output_provenance\"")?,
            }),
            None => return Err("\"archive.artifact\" is required (null for a new artifact)".to_owned()),
        };
        let comic = match (comic_type(path), value.get("comic")) {
            (Some(_), Some(Value::Null)) => None,
            (Some(_), Some(comic)) => Some(positive(Some(comic), "\"archive.comic\"")?),
            (Some(_), None) => return Err("\"archive.comic\" is required for a comic destination (null when none is indexed)".to_owned()),
            (None, None | Some(Value::Null)) => None,
            (None, Some(_)) => return Err("\"archive.comic\" applies only to a comic destination".to_owned()),
        };
        let watermark = match value.get("watermark") {
            None => None,
            Some(watermark) => Some(Rendered {
                id: positive(watermark.get("id"), "\"archive.watermark.id\"")?,
                storage_key: text(watermark.get("storage_key"), "\"archive.watermark.storage_key\"")?,
                mode: text(watermark.get("mode"), "\"archive.watermark.mode\"")?,
            }),
        };
        Ok(ArchiveAuthorization { kind, artifact, comic, watermark })
    }

    fn check(&self, w: &Write<'_>, project_id: i64, path: &str) -> Result<Result<(), String>, PersistenceError> {
        if let Some(watermark) = &self.watermark
            && !w.watermark_identity_exists(watermark.id, &watermark.storage_key)?
        {
            return Ok(Err("the managed Watermark it was rendered with was deleted".to_owned()));
        }
        let current = w.catalogue_artifact_at(project_id, path)?;
        let artifact = match (&self.artifact, current) {
            (None, None) => Ok(()),
            (None, Some(_)) => Err("a generated artifact is now recorded at the destination".to_owned()),
            (Some(_), None) => Err("the generated artifact recorded at the destination no longer exists".to_owned()),
            (Some(expected), Some(current)) => self.owns(expected, &current),
        };
        if let Err(why) = artifact {
            return Ok(Err(why));
        }
        let Some(comic) = comic_type(path) else {
            return Ok(Ok(()));
        };
        let companion = w.catalogue_asset_at(project_id, path)?;
        Ok(match (self.comic, companion) {
            (None, None) => Ok(()),
            (None, Some(_)) => Err("an asset is now indexed at the comic destination".to_owned()),
            (Some(_), None) => Err("the comic indexed at the destination no longer exists".to_owned()),
            (Some(id), Some(asset)) if asset.id == id && asset.extension.eq_ignore_ascii_case(comic) => {
                advances(&asset, "the comic indexed at the destination")
            }
            (Some(_), Some(_)) => Err("the comic indexed at the destination is not the one planned".to_owned()),
        })
    }

    /// What its artifact row names as its producer.
    pub(crate) fn producer(&self) -> &'static str {
        if self.watermark.is_some() { WATERMARK_PRODUCER } else { ARCHIVE_PRODUCER }
    }

    fn owns(&self, expected: &RecordedArtifact, current: &CatalogueArtifact) -> Result<(), String> {
        if current.id != expected.id
            || current.kind != self.kind
            || current.generated_by != self.producer()
            || current.sha256 != expected.sha256
            || current.generated_watermark_id != self.watermark.as_ref().map(|watermark| watermark.id)
            || current.output_provenance != expected.output_provenance
        {
            return Err("the generated artifact at the destination is no longer the one planned".to_owned());
        }
        Ok(())
    }
}

impl WatermarkAuthorization {
    fn parse(value: &Value) -> Result<WatermarkAuthorization, String> {
        let watermark = value.get("watermark");
        let watermark = (
            positive(watermark.and_then(|w| w.get("id")), "\"watermark.watermark.id\"")?,
            text(watermark.and_then(|w| w.get("storage_key")), "\"watermark.watermark.storage_key\"")?,
        );
        let mode = text(value.get("mode"), "\"watermark.mode\"")?;
        let variant = optional_text(value.get("variant"), "\"watermark.variant\"")?;
        let source = value.get("source");
        let source = (
            positive(source.and_then(|s| s.get("id")), "\"watermark.source.id\"")?,
            text(source.and_then(|s| s.get("path")), "\"watermark.source.path\"")?,
        );
        let category = match value.get("category") {
            None | Some(Value::Null) => None,
            category => Some(positive(category, "\"watermark.category\"")?),
        };
        let nested_path = text(value.get("nested_path"), "\"watermark.nested_path\"")?;
        let destination = match value.get("destination") {
            None => return Err("\"watermark.destination\" is required (null for a new row)".to_owned()),
            Some(Value::Null) => None,
            Some(row) => Some(RecordedOutput {
                id: positive(row.get("id"), "\"destination.id\"")?,
                source_asset_id: positive(row.get("generated_source_asset_id"), "\"destination.generated_source_asset_id\"")?,
                source_relative_path: text(row.get("generated_source_relative_path"), "\"destination.generated_source_relative_path\"")?,
                mode: text(row.get("generated_mode"), "\"destination.generated_mode\"")?,
                variant: optional_text(row.get("generated_variant"), "\"destination.generated_variant\"")?,
                sha256: digest(row.get("generated_output_sha256"), "\"destination.generated_output_sha256\"")?,
                watermark_id: positive(row.get("generated_watermark_id"), "\"destination.generated_watermark_id\"")?,
                provenance: optional_text(row.get("generated_output_provenance"), "\"destination.generated_output_provenance\"")?,
            }),
        };
        // The existing ownership of a Watermark destination, as planning
        // established it: the same mode, source path and managed Watermark,
        // and a compatible variant.
        if let Some(output) = &destination {
            if output.mode != mode
                || output.source_relative_path != source.1
                || output.watermark_id != watermark.0
                || !variant_compatible(output.variant.as_deref(), variant.as_deref())
            {
                return Err("\"watermark.destination\" is not a destination this output may own".to_owned());
            }
        }
        Ok(WatermarkAuthorization { watermark, mode, variant, source, category, nested_path, destination })
    }

    fn check(&self, w: &Write<'_>, project_id: i64, path: &str) -> Result<Result<(), String>, PersistenceError> {
        // Private preparation alone gives no authority to publish a result
        // attributed to a Watermark that was deleted meanwhile (WP3-D4).
        if !w.watermark_identity_exists(self.watermark.0, &self.watermark.1)? {
            return Ok(Err("the managed Watermark it was rendered with was deleted".to_owned()));
        }
        match w.catalogue_asset(project_id, self.source.0)? {
            Some(source) if source.relative_path == self.source.1 => {}
            _ => return Ok(Err("its source asset is no longer recorded at its path".to_owned())),
        }
        if let Err(why) = self.check_category(w, project_id, path)? {
            return Ok(Err(why));
        }
        let current = w.catalogue_asset_at(project_id, path)?;
        Ok(match (&self.destination, current) {
            (None, None) => Ok(()),
            (None, Some(_)) => Err("an asset is now recorded at the destination".to_owned()),
            (Some(_), None) => Err("the generated output recorded at the destination no longer exists".to_owned()),
            (Some(expected), Some(current)) => self
                .owns(w, expected, &current)?
                .and_then(|()| advances(&current, "the generated output at the destination")),
        })
    }

    /// The category the output is registered under is the category whose
    /// directory its path is in, with the same nested path, as the existing
    /// path classification assigns them, and the Watermark planner offers
    /// only an enabled output category. A category's display name or order
    /// is not compared.
    fn check_category(&self, w: &Write<'_>, project_id: i64, path: &str) -> Result<Result<(), String>, PersistenceError> {
        let directories: Vec<&str> = path.split('/').collect();
        let directories = &directories[..directories.len() - 1];
        let Some(category_id) = self.category else {
            return Ok(if directories.join("/") == self.nested_path {
                Ok(())
            } else {
                Err("its nested path is not its destination's directory".to_owned())
            });
        };
        let Some(category) = w.catalogue_category(project_id, category_id)? else {
            return Ok(Err("its category no longer exists".to_owned()));
        };
        if !category.enabled {
            return Ok(Err("its category is disabled".to_owned()));
        }
        // The category's identity, not only its directory's path: under an
        // `Exact` naming grant a path comparison alone would not see a
        // deletion of the same category spelled in another case (WP3-D5).
        if w.pending_category_deletion(project_id, category_id)? {
            return Ok(Err("its category is being deleted".to_owned()));
        }
        let slug = category.directory_slug;
        Ok(match directories.split_first() {
            Some((first, nested))
                if (*first == slug || first.to_lowercase() == slug.to_lowercase())
                    && nested.join("/") == self.nested_path =>
            {
                Ok(())
            }
            _ => Err("its destination is no longer in its category's directory".to_owned()),
        })
    }

    /// The existing Watermark destination ownership, on the row as it is
    /// now: exactly the generated facts planning read, a variant compatible
    /// with the requested one, and a recorded source that is the requested
    /// one or no longer exists anywhere.
    fn owns(&self, w: &Write<'_>, expected: &RecordedOutput, current: &CatalogueAsset) -> Result<Result<(), String>, PersistenceError> {
        let unchanged = current.id == expected.id
            && current.generated_by.as_deref() == Some(WATERMARK_PRODUCER)
            && current.generated_source_asset_id == Some(expected.source_asset_id)
            && current.generated_source_relative_path.as_deref() == Some(expected.source_relative_path.as_str())
            && current.generated_mode.as_deref() == Some(expected.mode.as_str())
            && current.generated_variant == expected.variant
            && current.generated_output_sha256.as_deref() == Some(expected.sha256.as_str())
            && current.generated_watermark_id == Some(expected.watermark_id)
            && current.generated_output_provenance == expected.provenance
            && current.category_id == self.category
            && current.nested_path == self.nested_path;
        if !unchanged {
            return Ok(Err("the generated output at the destination is no longer the one planned".to_owned()));
        }
        if expected.source_asset_id != self.source.0 && w.catalogue_asset_exists(expected.source_asset_id)? {
            return Ok(Err("the generated output at the destination belongs to another source".to_owned()));
        }
        Ok(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_existing_variant_compatibility_is_kept_and_not_widened() {
        assert!(variant_compatible(Some("resized"), Some("resized")));
        assert!(variant_compatible(None, None));
        assert!(variant_compatible(None, Some("single")));
        assert!(variant_compatible(Some("single"), Some("unresized")));
        assert!(!variant_compatible(Some("resized"), Some("unresized")));
        assert!(!variant_compatible(None, Some("resized")));
        assert!(!variant_compatible(Some("unresized"), Some("single")));
    }

    #[test]
    fn inconsistent_expectations_are_refused_before_private_work() {
        let sha = "ab".repeat(32);
        let incumbent = Incumbent { sha256: [0xab; 32] };
        let archive = |artifact: Value, comic: Option<Value>| {
            let mut archive = json!({ "kind": "zip", "artifact": artifact });
            if let Some(comic) = comic {
                archive["comic"] = comic;
            }
            json!({ "archive": archive })
        };
        let owned = json!({ "id": 3, "sha256": sha, "output_provenance": null });
        assert!(Authorization::parse(Some(&archive(owned.clone(), None)), "a.zip", Some(&incumbent)).is_ok());
        assert!(Authorization::parse(Some(&archive(Value::Null, None)), "a.zip", Some(&incumbent)).is_err());
        let other = json!({ "id": 3, "sha256": "cd".repeat(32), "output_provenance": null });
        assert!(Authorization::parse(Some(&archive(other, None)), "a.zip", Some(&incumbent)).is_err());
        assert!(Authorization::parse(Some(&archive(Value::Null, None)), "a.cbz", None).is_err());
        assert!(Authorization::parse(Some(&archive(Value::Null, Some(Value::Null))), "a.CBZ", None).is_ok());
        assert!(Authorization::parse(Some(&archive(Value::Null, Some(json!(4)))), "a.zip", None).is_err());
        assert!(Authorization::parse(None, "a.zip", None).is_err());
    }
}
