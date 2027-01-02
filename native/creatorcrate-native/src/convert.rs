//! Convert as one durable native operation on the permanent engine: selected
//! source images, each rendered in another image format beside itself, or in
//! its own format in its own place.
//!
//! The renderer is the application's own, run by the transitional codec
//! adapter (`Codec::convert`). Everything physical is Core's: one boxed
//! continuation stages every conversion privately ([`Converting`]), the shared
//! physical execution of generated outputs publishes what it staged
//! (`crate::generated::resumable`), and a last step reads the settled facts of
//! every published file for its catalogue row ([`Converted`]).
//!
//! **Staging.** Every source is read once, without following a link, into the
//! codec's prepared input and hashed as it is read, and its converted image is
//! written to a stage in a workspace of its own, in the operation's private
//! directory: never in the project, where the outgoing Convert keeps its
//! `.creatorcrate-convert-staging`. Nothing is published before every
//! selected source is converted, so a source that cannot be converted, a
//! destination that is taken or a stop ends the whole conversion with the
//! project as it was, as the outgoing Convert ends it.
//!
//! **Publication.** A stage is completed and closed before it is published.
//! An image of another extension is published to its free name alone: by a
//! hard link that replaces nothing (`Workspace::publish`), with no fallback,
//! and it is the staged file itself, so nothing is copied, nothing reads the
//! stage again and nothing can find it changed. An image of its source's own
//! extension takes the source's place: the source is captured, whole, into a
//! retention slot of the operation only if it still holds exactly the bytes
//! the image was converted from (`generated::replacement_authority`), and only
//! then is the image published there. Until the registration of the
//! replacement commits nothing disposes of the captured source, so a
//! replacement that is stopped or refused, and a registration that fails,
//! leave the only copy of the original where its record finds it.
//!
//! **Originals.** Only once every image is public are the sources done away with
//! that are to be ([`originals`]): moved into `originals` beside them, or
//! captured into retention slots of the operation, which are disposed of only
//! after the registration committed. Nothing is done to a source that no longer
//! holds the bytes it was converted from. They are items of the same operation as
//! the images, recorded with them before anything of it is public.
//!
//! **All or none.** The registration of a conversion is one transaction
//! (`crate::persistence::conversions`). Whatever keeps the conversion from it, a
//! refused image or original, a stop, a refused registration or the end of the
//! process, everything it did is taken back from its records
//! ([`recovery`]), and the project is as it was.
//!
//! **Settled facts.** A catalogue row must tell what the next scan finds, or
//! that scan counts the file as updated. So the size, the modification time
//! and the output provenance are read from the published name once the file is
//! closed and linked ([`settled`]), and whether a GIF or WebP is animated is
//! what the codec told of the image it wrote.
//!
//! **Authority.** It takes no project grant. It reads its sources and writes
//! its destinations under claims of exactly those names
//! ([`ConvertSpecification`]), with those its originals leave and take, as the
//! Archive staging does
//! (`crate::archive::resumable`, "Exact operation authority"), so other work of
//! the project goes on beside it.
//!
//! **Prompt edits** ([`prompts`]) are the same operation with another codec: each
//! image takes its own place, so the staging is one for both ([`Staging`]), and so
//! is everything after it.
//!
//! **Report.** A job of the application's composition ([`create`]) bears its
//! complete result and the report of it: every selected source, what was to be
//! made of it, and what was. An image that was left alone is told as such, with
//! why. What its report holds is reserved with its settlement capacity, before
//! anything is staged.

pub(crate) mod originals;
pub(crate) mod prompts;
pub(crate) mod qualification;
pub(crate) mod recovery;

use std::borrow::Cow;
use std::io::Read as _;
use std::marker::PhantomData;
use std::os::unix::fs::MetadataExt as _;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::archive::{STOP_INTERVAL, accepted, count, vector_for};
use crate::codec::{Codec, Conversion as Rendered};
use crate::durable::Names;
use crate::durable::resumable::{self, Command, Operation, Prepared};
use crate::durable::{ItemSpec, OperationSpec, Scope};
use crate::filesystem::workspace::{
    self, CHUNK_BYTES, ContainedRoot, Flow, FsError, HeldWorkspace, MAX_PATH_BYTES, Stage, Workspace, WorkspaceArea,
};
use crate::generated::authorization::{ConvertAuthorization, project_current, project_owned};
use crate::generated::resumable::{Batch, Candidate, Planned, Publish, Ready};
use crate::generated::cleanup::Report;
use crate::generated::{self, Authorization, Context, Destination, Incumbent, Publication, SUPERSEDED, Unstaged};
use crate::jobs::{
    Binding, Completion, Continuation, Decision, Declared, Engaged, Execution, Footprint, Identity, Need, Next,
    Reservation, Resource, Specification, Wait, WriteClass, WriteOutcome, Written, authority, codec_unit,
};
use crate::persistence::PersistenceError;
use crate::persistence::conversions::{noun, published_refusal};
use crate::persistence::records::{Effect, OperationId, PendingObligation, Write};
use crate::recovery::job::{Composition, Project, project_marker};
use crate::reports::{Members, OriginalFacts, PlanFact, ReportShare, report_need};
use crate::specification::json::Node;
use crate::specification::{self, Validated};

/// What a durable Convert operation is called where it is recorded and
/// reported.
pub(crate) const CONVERT: generated::Kind = generated::Kind {
    label: crate::persistence::conversions::LABEL,
    operation: "convert_create",
    output: "converted image",
    outputs: "conversions",
    single_round: true,
};

/// What becomes of the sources (`ORIGINAL_HANDLINGS` of
/// `asset-processing-contracts.js`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Originals {
    Keep,
    /// Into the folder `originals` of the one each is in.
    Move,
    Delete,
}

impl Originals {
    fn parse(name: &str) -> Option<Originals> {
        [Originals::Keep, Originals::Move, Originals::Delete].into_iter().find(|originals| originals.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Originals::Keep => "keep",
            Originals::Move => "move",
            Originals::Delete => "delete",
        }
    }
}

/// The folder moved originals go to, in the one they were in.
const FOLDER: &str = "originals";

/// An image format Convert writes, and the only ones it reads
/// (`CONVERSION_FORMATS` of `asset-processing-contracts.js`). JPEG has two,
/// named by their extensions: converting one to the other makes a new file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpg,
    Jpeg,
    Bmp,
    Gif,
    Webp,
}

impl Format {
    pub const ALL: [Format; 6] = [Format::Png, Format::Jpg, Format::Jpeg, Format::Bmp, Format::Gif, Format::Webp];

    /// The format whose files have the lower-case extension `extension`.
    pub fn parse(extension: &str) -> Option<Format> {
        Format::ALL.into_iter().find(|format| format.extension() == extension)
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Jpg => "jpg",
            Format::Jpeg => "jpeg",
            Format::Bmp => "bmp",
            Format::Gif => "gif",
            Format::Webp => "webp",
        }
    }
}

/// The qualities Convert offers, also where the format has none.
const QUALITIES: std::ops::RangeInclusive<u64> = 1..=95;

/// The format of the source at `path`, by its file name's extension as
/// `deriveExtensionFromFilename` reads it: after the last dot, in lower case,
/// and none for a name whose only dot is its first character.
fn source_format(path: &str) -> Option<Format> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let dot = name.rfind('.').filter(|dot| *dot > 0)?;
    Format::parse(&name[dot + 1..].to_lowercase())
}

/// One selected source and the path its conversion is published at.
#[derive(Debug, PartialEq, Eq)]
pub struct Conversion {
    /// Its row in the catalogue.
    pub asset: i64,
    pub source: Arc<str>,
    pub source_format: Format,
    pub path: String,
    /// Where the source is moved to, if it is.
    pub original: Option<String>,
}

/// The folder `path` is in, which is not the project's own directory.
fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

impl Conversion {
    /// The conversion of `source` to `format` as `deriveConversionOutputPlan`
    /// plans it: in place where the source already has the format's
    /// extension, in any case, which leaves no original to move or delete;
    /// otherwise beside it, its extension replaced.
    fn plan(asset: i64, source: String, format: Format, originals: Originals) -> Result<Conversion, String> {
        workspace::relative_path(&source).map_err(|e| e.to_string())?;
        let source_format = source_format(&source)
            .ok_or_else(|| format!("source {:?} is not a supported source image", specification::shown(&source)))?;
        let path = if source_format == format {
            source.clone()
        } else {
            // The extension of a supported source follows the last dot.
            let stem = source.rfind('.').map_or(source.as_str(), |dot| &source[..dot]);
            let mut path = String::with_capacity(stem.len() + 1 + format.extension().len());
            path.push_str(stem);
            path.push('.');
            path.push_str(format.extension());
            path
        };
        workspace::relative_path(&path).map_err(|e| e.to_string())?;
        if source_format == format && originals != Originals::Keep {
            return Err("a conversion to the source's own extension requires \"original_handling\" \"keep\"".to_owned());
        }
        let original = (originals == Originals::Move).then(|| {
            let (folder, name) = source.split_at(source.rfind('/').map_or(0, |slash| slash + 1));
            let mut original = String::with_capacity(source.len() + FOLDER.len() + 1);
            for part in [folder, FOLDER, "/", name] {
                original.push_str(part);
            }
            original
        });
        if let Some(original) = &original {
            workspace::relative_path(original).map_err(|e| e.to_string())?;
        }
        Ok(Conversion { asset, source: source.into(), source_format, path, original })
    }

    /// Whether the converted image takes its source's place.
    pub fn in_place(&self) -> bool {
        *self.source == *self.path
    }

    /// What the texts of its plan hold, its source's shared with its
    /// authorization.
    fn heap_bytes(&self) -> u64 {
        let counts = 2 * std::mem::size_of::<usize>();
        specification::allocation((counts + self.source.len()) as u64)
            + specification::string(&self.path)
            + self.original.as_ref().map_or(0, specification::string)
    }

    fn items(&self) -> usize {
        if self.in_place() { 2 } else { 1 }
    }
}

/// The validated specification of a Convert job: `{ "scope": the project,
/// "owner": its directory's ownership token, "format", "quality",
/// "original_handling", "conversions": [{ "asset", "source" }] }`.
/// Where each conversion is published, and its original moved, follows from its
/// source, the format and the handling, so a specification cannot say otherwise.
///
/// That of a prompt edit is another ([`prompts`]), and decodes to this.
#[derive(Debug, PartialEq, Eq)]
pub struct ConvertRequest {
    pub kind: &'static generated::Kind,
    pub project: Project,
    pub owner: String,
    pub format: Format,
    /// Of a conversion alone.
    pub quality: u8,
    /// Of a prompt edit alone: its rules, as the codec is given them.
    pub rules: Option<String>,
    pub originals: Originals,
    pub conversions: Vec<Conversion>,
    registration: Context,
    /// One per conversion, in order.
    publications: Vec<Publication>,
}

/// What decoding holds at once that does not grow with the specification: the
/// one path being decoded, whose token is bounded ([`short`]) and takes at
/// most four times its size while it is, error messages and the scope's tree.
const DECODING_FIXED: u64 = 192 << 10;
const _: () = assert!(4 * token_bytes(MAX_PATH_BYTES) as u64 <= DECODING_FIXED / 2);
/// What decoding holds per byte of text beside it: of a source's path three
/// copies, its own, its destination's and its original's. Before the
/// first path is decoded, the syntax pass and the scope's directory take no
/// more than that of the longest leaf. With [`DECODING_PER_CONVERSION`] that
/// keeps the claim of the largest specification within the capacity the
/// engine has for one (`specification::archive_claim`).
const DECODING_PER_BYTE: u64 = 3;
/// The texts of one conversion: its three paths, and its output's registration
/// context.
const TEXTS: u64 = 4;
/// The most writes one conversion plans: its destination, its source's path and
/// its original's, and the folder that takes it.
const WRITES: usize = 4;
/// What one conversion's fixed-size storage takes: its plan, its publication,
/// its claims, its places in the indexes, what is known of its source, and its
/// texts' allocations, of which the source's is counted, a destination may be
/// longer than its source by an extension and an original by its folder.
const DECODING_PER_CONVERSION: u64 = (std::mem::size_of::<Conversion>()
    + std::mem::size_of::<Publication>()
    + WRITES * std::mem::size_of::<AtomicBool>()
    + std::mem::size_of::<OnceLock<Source>>()
    + 3 * std::mem::size_of::<u32>()) as u64
    + TEXTS * specification::ALLOCATION_OVERHEAD
    + 48;

impl ConvertRequest {
    /// The complete specification claim of a Convert job for `declared`: the
    /// delivered bytes and everything decoding and validating a specification
    /// of that size, with at most that many conversions, holds beside them.
    fn claim(declared: Declared) -> u64 {
        let bytes = declared.bytes as u64;
        specification::allocation(bytes)
            .saturating_add(bytes.saturating_mul(DECODING_PER_BYTE))
            .saturating_add((declared.paths as u64).saturating_mul(DECODING_PER_CONVERSION))
            .saturating_add(DECODING_FIXED)
    }

    /// Decodes and validates `bytes`, which may affect at most `paths`
    /// paths (one per conversion, and another where its original is not kept),
    /// for the job of project grant `grant`, whose storage compares names as
    /// `names`; `None` once a stop was observed.
    fn decode(bytes: &[u8], paths: usize, grant: &str, names: Names, stopped: &dyn Fn() -> bool) -> Result<Option<ConvertRequest>, String> {
        let Some(root) = accepted(bytes, stopped)? else {
            return Ok(None);
        };
        let [scope, owner, format, quality, originals, conversions] =
            root.fields(["scope", "owner", "format", "quality", "original_handling", "conversions"]);
        let (project, owner) = granted(scope, owner, grant)?;
        let format = format
            .and_then(|format| short(format, 4))
            .and_then(|format| Format::parse(&format))
            .ok_or("\"format\" must be one of png, jpg, jpeg, bmp, gif and webp")?;
        let quality = quality
            .filter(|quality| quality.len() <= NUMBER_BYTES)
            .and_then(|quality| quality.value().as_u64())
            .filter(|quality| QUALITIES.contains(quality))
            .ok_or("\"quality\" must be an integer from 1 to 95")? as u8;
        let originals = originals
            .and_then(|originals| short(originals, 6))
            .and_then(|originals| Originals::parse(&originals))
            .ok_or("\"original_handling\" must be one of keep, move and delete")?;
        let authorize =
            |planned: &Conversion| Ok(Authorization::Convert(ConvertAuthorization { source: (planned.asset, planned.source.clone()), in_place: planned.in_place() }));
        let Some((conversions, publications)) = selected(("conversions", conversions), (format, originals), paths, names, stopped, &authorize)? else {
            return Ok(None);
        };
        let registration = json!({
            "operation": "convert",
            "version": 1,
            "format": format.extension(),
            "quality": quality,
            "original_handling": originals.name(),
        });
        Ok(Some(ConvertRequest {
            kind: &CONVERT,
            project,
            owner,
            format,
            quality,
            rules: None,
            originals,
            conversions,
            registration: Context::parse(Some(&registration), generated::MAX_OPERATION_CONTEXT_BYTES)?,
            publications,
        }))
    }

    fn heap_bytes(&self) -> u64 {
        specification::string(&self.project.directory)
            + specification::string(&self.owner)
            + self.rules.as_ref().map_or(0, specification::string)
            + specification::vec(&self.conversions)
            + self.conversions.iter().map(Conversion::heap_bytes).sum::<u64>()
            + self.registration.heap_bytes()
            + specification::vec(&self.publications)
            + self.publications.iter().map(Publication::heap_bytes).sum::<u64>()
    }
}

/// The project of a job with project grant `grant`, as `scope` names it, and the
/// ownership token of its directory.
pub(crate) fn granted(scope: Option<Node<'_>>, owner: Option<Node<'_>>, grant: &str) -> Result<(Project, String), String> {
    let project = Project::parse(scope.map(|scope| scope.pruned(&Project::SHAPE)).as_ref())?;
    if project.grant() != grant {
        return Err(format!("the specification is for project {}, not the job's project {grant:?}", project.id));
    }
    if project.archived {
        return Err("archived projects cannot be processed".to_owned());
    }
    let owner = owner
        .and_then(|owner| short(owner, 64))
        .filter(|owner| owner.len() == 64 && owner.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
        .ok_or("\"owner\" must be 64 lowercase hexadecimal digits")?;
    Ok((project, owner))
}

/// The sources selected in the member `name` of a specification, `list`, each
/// planned to `format` and authorized by `authorize`, and their publications.
/// `None` once `stopped`.
fn selected(
    (name, list): (&str, Option<Node<'_>>),
    (format, originals): (Format, Originals),
    paths: usize,
    names: Names,
    stopped: &dyn Fn() -> bool,
    authorize: &dyn Fn(&Conversion) -> Result<Authorization, String>,
) -> Result<Option<(Vec<Conversion>, Vec<Publication>)>, String> {
    let Some(list) = list.filter(Node::is_array) else {
        return Err(format!("the specification requires a \"{name}\" array"));
    };
    let Some(elements) = count(list, stopped) else {
        return Ok(None);
    };
    if elements == 0 {
        return Err(format!("\"{name}\" needs at least one source"));
    }
    let affected = if originals == Originals::Keep { elements } else { elements.saturating_mul(2) };
    if affected > paths {
        return Err(format!("the specification affects {affected} paths, more than the {paths} it declared"));
    }
    let mut conversions: Vec<Conversion> = vector_for(list, elements, 1)?;
    let mut publications: Vec<Publication> = vector_for(list, elements, 1)?;
    for (index, conversion) in list.elements().enumerate() {
        if index % STOP_INTERVAL == 0 && stopped() {
            return Ok(None);
        }
        let [asset, source] = conversion.fields(["asset", "source"]);
        let asset = asset
            .filter(|asset| asset.len() <= NUMBER_BYTES)
            .and_then(|asset| asset.value().as_i64())
            .filter(|asset| (1..=MAX_ID).contains(asset))
            .ok_or_else(|| format!("{name}[{index}]: \"asset\" must be an asset id from 1 to 2^53-1"))?;
        let source = source
            .and_then(|source| short(source, MAX_PATH_BYTES))
            .ok_or_else(|| format!("{name}[{index}]: \"source\" must be a path of at most {MAX_PATH_BYTES} bytes"))?;
        let planned = Conversion::plan(asset, source, format, originals).map_err(|e| format!("{name}[{index}]: {e}"))?;
        publications.push(Publication {
            // The digest a source is replaced by is that of the bytes its
            // image was made from, known once they were read.
            incumbent: None,
            registration: Context::parse(Some(&json!({})), generated::MAX_OUTPUT_CONTEXT_BYTES)?,
            authorization: authorize(&planned).map_err(|e| format!("{name}[{index}]: {e}"))?,
        });
        conversions.push(planned);
    }
    match duplicate(&conversions, names) {
        Some(duplicate) => Err(duplicate),
        None => Ok(Some((conversions, publications))),
    }
}

/// The longest token a number of a specification is read from.
const NUMBER_BYTES: usize = 32;

/// The most bytes the token of a string of `bytes` bytes has: its quotes, and
/// every byte written as an escape of six.
const fn token_bytes(bytes: usize) -> usize {
    2 + 6 * bytes
}

/// The text of `node`, a string that may be valid only with at most `bytes`
/// bytes: one whose token is longer than any such string's is never decoded,
/// so what decoding it holds is bounded.
fn short(node: Node<'_>, bytes: usize) -> Option<String> {
    (node.len() <= token_bytes(bytes)).then(|| node.string()).flatten().filter(|text| text.len() <= bytes)
}

/// `Number.MAX_SAFE_INTEGER`, the bound the application keeps identifiers in.
const MAX_ID: i64 = 9_007_199_254_740_991;

/// Why `conversions` cannot be one batch: an asset selected twice, or two of
/// the files it makes or moves with one destination, as two rows of one path
/// also have. Names are compared as the storage compares them, so that two it
/// takes for one are refused before anything is changed.
fn duplicate(conversions: &[Conversion], names: Names) -> Option<String> {
    let mut order: Vec<u32> = (0..conversions.len() as u32).collect();
    let of = |index: &u32| &conversions[*index as usize];
    order.sort_unstable_by_key(|index| of(index).asset);
    if let Some(pair) = order.windows(2).find(|pair| of(&pair[0]).asset == of(&pair[1]).asset) {
        return Some(format!("asset {} is selected twice", of(&pair[0]).asset));
    }
    // The destinations of the images, and after them those of the originals.
    let count = conversions.len();
    let moved = conversions.iter().filter(|conversion| conversion.original.is_some()).count();
    order.extend((count..count + moved).map(|index| index as u32));
    let destination = |index: u32| {
        let conversion = &conversions[index as usize % count];
        if index as usize >= count { conversion.original.as_deref().unwrap_or_default() } else { conversion.path.as_str() }
    };
    order.sort_unstable_by(|a, b| authority::order(destination(*a), destination(*b), names));
    let same = |a, b| authority::relation(destination(a), destination(b), names) == authority::Relation::Same;
    let pair = order.windows(2).find(|pair| same(pair[0], pair[1]))?;
    Some(format!(
        "assets {} and {} would use the same {} destination {:?}",
        conversions[pair[0] as usize % count].asset,
        conversions[pair[1] as usize % count].asset,
        if pair.iter().any(|index| (*index as usize) < count) { "output" } else { "originals" },
        specification::shown(destination(pair[0]))
    ))
}

/// A source as it was read for what is made of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Source {
    pub(crate) sha256: [u8; 32],
    pub(crate) bytes: u64,
}

/// The validated specification of a Convert job as its footprint holds it
/// (see "Exact operation authority" in `crate::jobs`): claims over the
/// request's own paths, never copied. Its reads are its sources; its planned
/// writes are its destinations, one in its source's place vacating it first;
/// after them, of originals that are not kept, every source's path, which it
/// vacates; and of moved ones their new paths and the folders these are in.
pub struct ConvertSpecification {
    pub request: ConvertRequest,
    composition: Arc<Composition>,
    /// The project grant its job was admitted with.
    project: String,
    /// The conversions, in the order of their sources ([`authority::order`]).
    sources: Vec<u32>,
    /// Of every folder that takes originals, the first conversion it is of.
    folders: Vec<u32>,
    /// Per conversion, its source as it was read.
    read: Box<[OnceLock<Source>]>,
    /// Per planned write, whether it is claimed.
    writes: Box<[AtomicBool]>,
    /// How many of `writes` are claimed, so that a footprint with none is
    /// passed over without a walk of them under the engine's lock.
    engaged: AtomicUsize,
    released: AtomicBool,
}

/// The validated specification a conversion shares with its job's record of
/// the claims it holds: its memory and its specification capacity end
/// together, with its last owner.
pub type Shared = Arc<Validated<ConvertSpecification>>;

impl ConvertSpecification {
    fn new(request: ConvertRequest, composition: Arc<Composition>, project: &str) -> ConvertSpecification {
        let mut sources: Vec<u32> = (0..request.conversions.len() as u32).collect();
        // Folded whatever the binding's names: one index serves the exact and
        // the folded comparison of a pair (`authority::holds`).
        sources.sort_unstable_by(|a, b| {
            let source = |index: &u32| &*request.conversions[*index as usize].source;
            authority::order(source(a), source(b), Names::Folded)
        });
        // Sources of one folder come together in that order.
        let folder_of = |index: u32| folder(request.conversions[index as usize].original.as_deref().unwrap_or_default());
        let mut folders: Vec<u32> = Vec::new();
        if request.originals == Originals::Move {
            folders = sources.clone();
            folders.sort_unstable_by(|a, b| {
                let (one, other) = (folder_of(*a), folder_of(*b));
                authority::order(one, other, Names::Folded).then_with(|| one.cmp(other)).then(a.cmp(b))
            });
            folders.dedup_by(|next, first| folder_of(*next) == folder_of(*first));
        }
        let planned = request.conversions.len()
            * match request.originals {
                Originals::Keep => 1,
                Originals::Delete => 2,
                Originals::Move => 3,
            }
            + folders.len();
        ConvertSpecification {
            composition,
            project: project.to_owned(),
            sources,
            folders,
            read: request.conversions.iter().map(|_| OnceLock::new()).collect(),
            writes: (0..planned).map(|_| AtomicBool::new(false)).collect(),
            engaged: AtomicUsize::new(0),
            released: AtomicBool::new(false),
            request,
        }
    }

    /// What it holds, by the allocation model of `crate::specification`, with
    /// the shared allocation it lives in ([`Shared`]).
    fn retained_bytes(&self) -> u64 {
        let shared = 2 * std::mem::size_of::<usize>() + std::mem::size_of::<Validated<ConvertSpecification>>();
        self.request.heap_bytes()
            + specification::string(&self.project)
            + specification::vec(&self.sources)
            + specification::vec(&self.folders)
            + specification::allocation((self.read.len() * std::mem::size_of::<OnceLock<Source>>()) as u64)
            + specification::allocation((self.writes.len() * std::mem::size_of::<AtomicBool>()) as u64)
            + specification::allocation(shared as u64)
    }

    /// The items its operation records after those of its images: the folders
    /// that are to take originals, then what is done with each original.
    fn further(&self) -> usize {
        match self.request.originals {
            Originals::Keep => 0,
            Originals::Move => self.folders.len() + self.request.conversions.len(),
            Originals::Delete => self.request.conversions.len(),
        }
    }

    fn folder(&self, at: usize) -> Option<&str> {
        let first = self.request.conversions.get(*self.folders.get(at)? as usize)?;
        first.original.as_deref().map(folder)
    }
}

impl Footprint for ConvertSpecification {
    fn binding(&self) -> Binding<'_> {
        Binding {
            project: &self.project,
            root: self.composition.root_label(),
            directory: &self.request.project.directory,
            names: self.composition.names(),
        }
    }

    fn reads(&self, path: &str, beneath: bool, names: Names) -> bool {
        let source = |index: &u32| &*self.request.conversions[*index as usize].source;
        !self.released.load(Ordering::Acquire) && authority::holds(&self.sources, source, path, beneath, names)
    }

    fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        self.engaged.load(Ordering::Acquire) > 0
            && self.writes.iter().enumerate().any(|(index, held)| {
                held.load(Ordering::Acquire) && self.planned(index).is_some_and(|(path, vacates)| visit(path, vacates))
            })
    }

    fn planned(&self, index: usize) -> Option<(&str, bool)> {
        let conversions = &self.request.conversions;
        let conversion = &conversions[index % conversions.len()];
        match (index / conversions.len(), self.request.originals) {
            (0, _) => Some((conversion.path.as_str(), conversion.in_place())),
            (1, Originals::Move | Originals::Delete) => Some((&*conversion.source, true)),
            (2, Originals::Move) => conversion.original.as_deref().map(|original| (original, false)),
            (_, Originals::Move) => self.folder(index - 3 * conversions.len()).map(|folder| (folder, true)),
            _ => None,
        }
    }

    fn hold_write(&self, _: &Engaged, index: usize, held: bool) {
        if let Some(write) = self.writes.get(index)
            && write.swap(held, Ordering::AcqRel) != held
        {
            if held {
                self.engaged.fetch_add(1, Ordering::AcqRel);
            } else {
                self.engaged.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }

    fn release_reads(&self, _: &Engaged) {
        self.released.store(true, Ordering::Release);
    }

    fn grant_reads(&self, _: &Engaged) {
        self.released.store(false, Ordering::Release);
    }
}

impl generated::resumable::Plan for Shared {
    fn publications(&self) -> &[Publication] {
        &self.get().request.publications
    }

    fn project(&self) -> &Project {
        &self.get().request.project
    }

    fn claimed(&self, index: usize) -> bool {
        self.get().writes.get(index).is_some_and(|held| held.load(Ordering::Acquire))
    }

    fn ownership(&self) -> Option<&str> {
        Some(&self.get().request.owner)
    }

    fn following(&self) -> Vec<ItemSpec> {
        let specification = self.get();
        let item = |effect, path: &str, source_path: Option<&str>, registration_context| ItemSpec {
            effect,
            path: path.to_owned(),
            source_path: source_path.map(str::to_owned),
            registration_context,
        };
        let mut items = Vec::with_capacity(specification.further());
        items.extend((0..).map_while(|at| specification.folder(at)).map(|folder| item(Effect::CreateDirectory, folder, None, None)));
        for (conversion, read) in specification.request.conversions.iter().zip(&specification.read) {
            match (specification.request.originals, conversion.original.as_deref()) {
                (Originals::Move, Some(original)) => {
                    // By which recovery knows the file where it was moved to.
                    let holds = read.get().map(|read| json!({ "sha256": generated::hex(&read.sha256), "size_bytes": read.bytes }).to_string());
                    items.push(item(Effect::Move, original, Some(&conversion.source), holds));
                }
                (Originals::Delete, _) => items.push(item(Effect::Capture, &conversion.source, None, Some(SUPERSEDED.to_owned()))),
                _ => {}
            }
        }
        items
    }

    fn completes(&self) -> bool {
        false
    }
}

/// By which a file is known again under another name.
#[derive(Clone, Copy, Debug)]
struct Known {
    /// Its device and inode, which a link and a rename keep.
    file: (u64, u64),
    bytes: u64,
    sha256: [u8; 32],
}

/// What is known of a staged image beside its bytes, kept until its published
/// file is read: what the codec told of it, and the staged file.
#[derive(Clone, Debug)]
struct Staged {
    rendered: Rendered,
    known: Known,
}

/// The settled facts of one published image, as its catalogue row records
/// them: what a scan of the project finds of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settled {
    pub size_bytes: u64,
    /// As `assets.modified_at` holds it.
    pub modified_at: String,
    pub output_provenance: Option<String>,
    pub source_animated: Option<bool>,
    pub width: u32,
    pub height: u32,
}

/// The settled facts of an original where it was moved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    pub size_bytes: u64,
    pub modified_at: String,
}

/// A conversion at the end of its physical execution, handed to its
/// registration with everything still owned by the job: the registration-ready
/// state of the shared execution ([`Ready`]), all of whose images are public,
/// the specification, and the settled facts of every image and every moved
/// original.
pub struct Converted {
    pub ready: Ready,
    pub specification: Shared,
    /// Of every image that was written, with its conversion's place.
    pub settled: Vec<(usize, Settled)>,
    pub moved: Vec<Moved>,
}

/// A test's place of the registration: receives the converted batch and returns
/// the job's next continuation.
#[cfg(test)]
pub(crate) type Successor = Box<dyn FnOnce(Converted) -> Box<dyn Continuation> + Send>;

/// The file at `path` beneath `root`, opened by that name, if it is the one
/// `known`, and whether the storage numbers it as it did then.
///
/// A share mounted without `serverino` has no numbers of its own: Linux makes
/// them up, and a name it looks up anew may get another for the same file. Such a
/// file is known by every byte it holds, and by nothing less.
fn open_known(root: &ContainedRoot, path: &str, known: &Known) -> Result<(std::fs::File, std::fs::Metadata, bool), String> {
    let mut file = root.open_regular_file_nofollow(path).map_err(|e| e.to_string())?.into_std();
    let inspect = |file: &std::fs::File| file.metadata().map_err(|e| format!("its metadata could not be read: {e}"));
    let other = || "it is no longer the file that was published".to_owned();
    let metadata = inspect(&file)?;
    if metadata.dev() != known.file.0 || metadata.len() != known.bytes {
        return Err(other());
    }
    if metadata.ino() == known.file.1 {
        return Ok((file, metadata, true));
    }
    let (sha256, bytes) = digest(&mut file, &|| false).map_err(|e| format!("it could not be read: {e}"))?.ok_or_else(other)?;
    let after = inspect(&file)?;
    let unchanged = (after.len(), after.mtime(), after.mtime_nsec()) == (metadata.len(), metadata.mtime(), metadata.mtime_nsec());
    if !unchanged || bytes != known.bytes || sha256 != known.sha256 {
        return Err(other());
    }
    Ok((file, after, false))
}

/// The storage a file is read again through.
const READ_BYTES: usize = 128 << 10;

/// The SHA-256 and length of everything `file` holds; `None` once `stopped`.
fn digest(file: &mut std::fs::File, stopped: &dyn Fn() -> bool) -> std::io::Result<Option<([u8; 32], u64)>> {
    let (mut hasher, mut bytes, mut buffer) = (Sha256::new(), 0, vec![0u8; READ_BYTES]);
    loop {
        if stopped() {
            return Ok(None);
        }
        match file.read(&mut buffer) {
            Ok(0) => return Ok(Some((hasher.finalize().into(), bytes))),
            Ok(read) => {
                hasher.update(&buffer[..read]);
                bytes += read as u64;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn modified_at(metadata: &std::fs::Metadata) -> Result<String, String> {
    let modified = crate::backup::modified_millis(metadata.mtime(), metadata.mtime_nsec());
    Ok(crate::authentication::service::iso_timestamp(modified).ok_or("its modification time is none the catalogue can hold")?)
}

/// The settled facts of the image published at `path` beneath `root`, staged
/// as `staged`. They are read through the public name and an open of it, once
/// the stage was flushed, closed and linked there: what a scan reads, and on
/// network storage no longer what the writing handle still cached. A file that
/// is not the one staged was put there by something else. One that the storage
/// numbers anew with every look has no provenance, which its number is part of.
fn settled(root: &ContainedRoot, path: &str, staged: &Staged) -> Result<Settled, String> {
    let (file, metadata, numbered) = open_known(root, path, &staged.known)?;
    Ok(Settled {
        size_bytes: metadata.len(),
        modified_at: modified_at(&metadata)?,
        output_provenance: if numbered { generated::provenance(&file, &metadata) } else { None },
        source_animated: staged.rendered.source_animated,
        width: staged.rendered.width,
        height: staged.rendered.height,
    })
}

/// What the Identify transaction decided: the operation's identifier, or that
/// the project facts went stale while it waited.
enum Identified {
    Operation(OperationId),
    Stale(String),
}

/// What the Verify transaction decided, under the granted reads and before
/// anything of the project is accessed: every fact the conversion was
/// submitted with still holds; one went stale; or an outstanding durable
/// obligation of another operation affects a source.
enum Verified {
    Current,
    Stale(String),
    Pending(PendingObligation),
}

/// What the continuation waits for while it is suspended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiting {
    Settlement,
    Verify,
    Settle,
    Identify,
    Command(Command),
    Codec,
}

/// The conversion whose codec run is due, held into the wait for its unit.
struct Current {
    index: usize,
    workspace: HeldWorkspace,
    /// The codec's prepared input and the length of its header.
    input: (Stage, u64),
    /// The source as it was read.
    source: Source,
}

/// What a staging is of: a conversion or a prompt edit.
pub trait Work: Send + 'static {
    const KIND: &'static generated::Kind;

    /// Decodes and validates a specification, as [`ConvertRequest::decode`]
    /// does that of a conversion, within [`ConvertRequest::claim`].
    fn decode(bytes: &[u8], paths: usize, grant: &str, names: Names, stopped: &dyn Fn() -> bool) -> Result<Option<ConvertRequest>, String>;
}

pub struct Conversions;

impl Work for Conversions {
    const KIND: &'static generated::Kind = &CONVERT;

    fn decode(bytes: &[u8], paths: usize, grant: &str, names: Names, stopped: &dyn Fn() -> bool) -> Result<Option<ConvertRequest>, String> {
        ConvertRequest::decode(bytes, paths, grant, names, stopped)
    }
}

pub type Converting = Staging<Conversions>;

/// The conversion, or prompt edit, of a batch of sources of project
/// grant `grant`, as continuation steps (see the module documentation). How it
/// waits is how the Archive staging waits (`crate::archive::resumable`): for its
/// settlement capacity with its claims, for every database command and for
/// every codec unit it suspends holding no worker, and it keeps a codec unit
/// for one run alone, until that child has been reaped.
pub struct Staging<W: Work> {
    work: PhantomData<W>,
    composition: Arc<Composition>,
    codec: Arc<Codec>,
    grant: String,
    /// Receives what became of a conversion that got as far as its files.
    report: Option<Report>,
    waiting: Option<Waiting>,
    specification: Option<Shared>,
    scope: Option<Arc<Scope>>,
    operation: Option<Operation>,
    request: Option<Reservation>,
    outcomes: Option<Reservation>,
    /// The structural reservation of the shared generated chain, which also
    /// covers `staged` and the settled facts.
    structure: Option<Reservation>,
    /// The settlement capacity granted with the reads, until the Verify
    /// transaction decides.
    granted: Option<Reservation>,
    /// The settlement epoch read before the Verify transaction was submitted.
    observed: u64,
    obligation: Option<PendingObligation>,
    /// Of every source gone through, its image, or that it was left alone.
    candidates: Vec<Result<Candidate, Unstaged>>,
    staged: Vec<Option<Staged>>,
    current: Option<Current>,
    unprepared: Option<FsError>,
    /// A test's view of the publication of what was converted, and of what
    /// comes after it.
    #[cfg(test)]
    pub(crate) probe: Option<generated::resumable::Probe>,
    #[cfg(test)]
    pub(crate) watch: originals::Watch,
}

/// The durable conversion, or prompt edit, of project grant `grant`, whole: its
/// last step installs the complete result.
pub fn create<W: Work>(composition: Arc<Composition>, codec: Arc<Codec>, grant: String) -> Staging<W> {
    Staging::new(composition, codec, grant, generated::result::settling())
}

/// The normalized settings of `conversion` as its report keeps them: canonical
/// JSON. The rules of a prompt edit are the user's words, and are not among
/// them.
fn settings(request: &ConvertRequest, conversion: &Conversion) -> String {
    match &request.rules {
        Some(_) => json!({ "format": request.format.extension() }),
        None => json!({
            "format": request.format.extension(),
            "original": conversion.original,
            "original_handling": request.originals.name(),
            "quality": request.quality,
        }),
    }
    .to_string()
}

/// The [`Resource::Reports`] the report of `request` needs at most, from the
/// facts it will keep, measured without making them.
fn report(request: &ConvertRequest) -> Need {
    let allocation = |bytes: usize| specification::allocation(bytes as u64);
    let conversions = &request.conversions;
    let facts = allocation(conversions.iter().map(|conversion| conversion.source.len()).sum())
        + allocation(conversions.len() * std::mem::size_of::<(Option<i64>, u32)>())
        + allocation(conversions.len() * std::mem::size_of::<PlanFact>())
        + allocation(request.owner.len())
        + conversions.iter().map(|conversion| allocation(conversion.path.len()) + allocation(settings(request, conversion).len())).sum::<u64>();
    report_need(facts, conversions.iter().map(|conversion| conversion.path.len()))
}

/// The original authorized facts of `request`: one output for every source, in
/// the order they were selected in.
fn facts(request: &ConvertRequest) -> Result<OriginalFacts, String> {
    OriginalFacts::new(
        request.kind.operation,
        request.project.id,
        Some(&request.owner),
        request.conversions.iter().map(|conversion| (Some(conversion.asset), &*conversion.source)),
        request.conversions.iter().map(|conversion| (conversion.path.clone(), settings(request, conversion), "")),
        Members::PerSource,
    )
}

/// The settlement, structural and report capacity of `specification`: two items for a
/// source replaced in place, one for a new file, one more for an original that
/// is not kept and one for every folder that takes them; and what the conversion
/// itself keeps of every output from its rendering to its registration.
fn needs(specification: &ConvertSpecification) -> Vec<(Resource, Need)> {
    let request = &specification.request;
    let items = request.conversions.iter().map(Conversion::items).sum::<usize>() + specification.further();
    let folders = specification.folders.len();
    let planned = request.conversions.iter().zip(&request.publications).enumerate().map(|(at, (conversion, publication))| Planned {
        path: conversion.path.len().max(conversion.source.len()).max(conversion.original.as_ref().map_or(0, String::len)),
        context: publication.context_bytes(),
        items: conversion.items() + usize::from(request.originals != Originals::Keep) + usize::from(at < folders),
    });
    let mut needs = generated::resumable::needs::<Shared>(items, planned, request.registration.as_str().len());
    let outputs = request.conversions.len() as u64;
    let vector = |size: usize| specification::allocation(outputs * size as u64);
    // Of each output a media type, and later a time and a provenance, and of
    // its original a path, a context and a time: none longer than the facts of
    // an item context.
    let texts = outputs * specification::allocation(generated::FACTS_BYTES as u64) * 4
        + request.conversions.iter().map(Conversion::heap_bytes).sum::<u64>();
    let kept = vector(std::mem::size_of::<Result<Candidate, Unstaged>>())
        + vector(std::mem::size_of::<Option<Staged>>())
        + vector(std::mem::size_of::<(usize, Settled)>())
        + vector(std::mem::size_of::<Moved>())
        + vector(std::mem::size_of::<Option<(u64, u64)>>())
        + originals::HELD_BYTES
        + recovery::HELD_BYTES
        + texts;
    needs.push((Resource::Structures, Need::new(0, kept)));
    needs.push((Resource::Reports, report(request)));
    needs
}

impl<W: Work> Staging<W> {
    pub fn new(composition: Arc<Composition>, codec: Arc<Codec>, grant: String, report: Report) -> Staging<W> {
        Staging {
            work: PhantomData,
            composition,
            codec,
            grant,
            report: Some(report),
            waiting: None,
            specification: None,
            scope: None,
            operation: None,
            request: None,
            outcomes: None,
            structure: None,
            granted: None,
            observed: 0,
            obligation: None,
            candidates: Vec::new(),
            staged: Vec::new(),
            current: None,
            unprepared: None,
            #[cfg(test)]
            probe: None,
            #[cfg(test)]
            watch: originals::Watch::default(),
        }
    }

    fn wait(mut self: Box<Self>, waiting: Waiting, wait: Wait) -> Next {
        self.waiting = Some(waiting);
        Next::Await(self, wait)
    }

    fn send(mut self: Box<Self>, waiting: Waiting) -> Next {
        let Some(reservation) = self.request.take() else {
            return Next::Done(Err(format!("the {} holds no database request unit", noun(W::KIND.label))));
        };
        let class = match waiting {
            Waiting::Command(command) => command.class(),
            _ => WriteClass::Ordinary,
        };
        self.wait(waiting, Wait::Write { class, reservation })
    }

    /// The first step: decodes and validates the specification within the
    /// claim its job was selected with, keeps exactly what it retains, and
    /// waits for its whole settlement capacity together with its claims. It
    /// observes nothing physical: what it looked up before its claims could
    /// change before they are granted.
    fn authorized(mut self: Box<Self>, execution: &Execution<'_>, specification: Specification) -> Next {
        let Specification { declared, bytes, reservation: Some(storage), .. } = specification else {
            return Next::Done(Err("the specification holds no specification capacity".to_owned()));
        };
        let decoded = W::decode(&bytes, declared.paths, &self.grant, self.composition.names(), &|| execution.stop_requested());
        drop(bytes);
        let request = match decoded {
            Ok(Some(request)) if !execution.stop_requested() => request,
            Ok(_) => return self.stopped(),
            Err(error) => return Next::Done(Err(error)),
        };
        let validated = ConvertSpecification::new(request, Arc::clone(&self.composition), &self.grant);
        let retained = validated.retained_bytes();
        match Validated::keep(validated, retained, storage) {
            Ok(validated) => self.specification = Some(Arc::new(validated)),
            Err(error) => return Next::Done(Err(error)),
        }
        self.authorize()
    }

    /// Asks for the settlement capacity and the claims, whole; again after an
    /// obligation another job owned was settled.
    fn authorize(mut self: Box<Self>) -> Next {
        let Some(specification) = self.specification.as_ref() else {
            return Next::Done(Err(format!("the {} holds no specification", noun(W::KIND.label))));
        };
        let needs = needs(specification.get());
        let footprint: Arc<dyn Footprint> = specification.clone();
        self.obligation = None;
        self.wait(Waiting::Settlement, Wait::Authorize { needs, footprint })
    }

    /// The capacity and the claims are granted: one transaction verifies what
    /// the conversion was submitted with, before the project is accessed.
    fn verify(mut self: Box<Self>, execution: &Execution<'_>, mut reservation: Reservation) -> Next {
        if execution.stop_requested() {
            drop(reservation);
            return self.stopped();
        }
        let Ok(request) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
            return Next::Done(Err("the reservation holds no database request unit".to_owned()));
        };
        self.observed = execution.settlement_epoch();
        self.granted = Some(reservation);
        self.request = Some(request);
        self.send(Waiting::Verify)
    }

    /// An obligation on a source is waited for where a job owns it, holding
    /// neither claims nor capacity; one that no job owns cannot settle in this
    /// session without a recovery, and ends the conversion.
    fn verified(mut self: Box<Self>, execution: &Execution<'_>, decision: Decision) -> Next {
        match decision.take::<Verified>() {
            Some(Verified::Current) => self.executing(execution),
            Some(Verified::Stale(stale)) => Next::Done(Err(stale)),
            Some(Verified::Pending(obligation)) => {
                drop((self.granted.take(), self.request.take()));
                execution.release_footprint();
                let wait = Wait::Settle {
                    generation: obligation.generation.as_str().into(),
                    operation: obligation.operation_id.as_str().into(),
                    observed: self.observed,
                };
                self.obligation = Some(obligation);
                self.wait(Waiting::Settle, wait)
            }
            None => Next::Done(Err("the verification committed without its decision".to_owned())),
        }
    }

    fn unresolved(self: Box<Self>) -> Next {
        Next::Done(Err(match &self.obligation {
            Some(obligation) => format!(
                "unresolved recovery dependency: item {} of operation {} of generation {} is pending and no job owns the operation; a recovery must settle it before the {} of its path (nothing was recorded or staged)",
                obligation.ordinal,
                obligation.operation_id.as_str(),
                obligation.generation,
                noun(W::KIND.label)
            ),
            None => "unresolved recovery dependency: an outstanding obligation affects the sources".to_owned(),
        }))
    }

    /// Everything submitted still holds: only now the project is opened, its
    /// ownership marker compared with the submitted token, and every new
    /// destination looked up. One that is taken ends the conversion before
    /// anything is recorded or rendered; the publication itself is what
    /// refuses one taken later.
    fn executing(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let (Some(specification), Some(mut reservation)) = (self.specification.as_ref(), self.granted.take()) else {
            return Next::Done(Err(format!("the {} holds no settlement capacity", noun(W::KIND.label))));
        };
        let request = &specification.get().request;
        let scope = match self.composition.project_scope(&request.project, generated::WORKSPACE_BYTES) {
            Ok(scope) => Arc::new(scope),
            Err(error) => return Next::Done(Err(error)),
        };
        match project_marker(scope.root()) {
            Ok(Ok(marker)) if marker == request.owner => {}
            Ok(Ok(_)) => {
                return Next::Done(Err("stale authorization: the project directory's ownership marker names another owner".to_owned()));
            }
            Ok(Err(why)) => {
                return Next::Done(Err(format!("stale authorization: the project directory's ownership marker {why}")));
            }
            Err(error) => return Next::Done(Err(format!("the project directory's ownership marker cannot be read: {error}"))),
        }
        for conversion in request.conversions.iter().filter(|conversion| !conversion.in_place()) {
            if execution.stop_requested() {
                return self.stopped();
            }
            if let Err(error) = generated::eligibility(scope.root(), &conversion.path, None) {
                return Next::Done(Err(format!("{} {:?}: {error}", W::KIND.output, conversion.path)));
            }
            if let Some(original) = &conversion.original
                && let Err(error) = generated::eligibility(scope.root(), original, None)
            {
                return Next::Done(Err(format!("original {original:?}: {error}")));
            }
        }
        // What has the name of a folder that is to take originals is found
        // unsafe before anything is rendered; one that is missing is made
        // after all of it is.
        for folder in (0..).map_while(|at| specification.get().folder(at)) {
            if let Err(error) = originals::folder_there(scope.root(), folder) {
                return Next::Done(Err(format!("originals directory {folder:?}: {error}")));
            }
        }
        let held = reservation.holds(Resource::Reports);
        let Ok(reports) = reservation.split(Resource::Reports, held) else {
            unreachable!("split exactly what it holds");
        };
        let share = match facts(request) {
            Ok(facts) => Box::new(ReportShare::new(facts, reports)),
            Err(error) => return Next::Done(Err(error)),
        };
        if execution.reserve_report(share).is_err() {
            return Next::Done(Err("the operation's report ownership could not be handed to its result".to_owned()));
        }
        let outputs = request.conversions.len();
        let structure = reservation.holds(Resource::Structures);
        let Ok(structure) = reservation.split(Resource::Structures, structure) else {
            unreachable!("split exactly what it holds");
        };
        self.structure = Some(structure);
        self.outcomes = Some(reservation);
        self.candidates = Vec::with_capacity(outputs);
        self.staged = Vec::with_capacity(outputs);
        self.scope = Some(scope);
        execution.progress(0, outputs as u64);
        self.send(Waiting::Identify)
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, waiting: Waiting, written: Written) -> Next {
        self.request = Some(written.reservation);
        let decision = match written.outcome {
            WriteOutcome::Committed(decision) => decision,
            not_committed => {
                let why = match not_committed {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => fault.detail,
                    WriteOutcome::NotAttempted(refusal) => format!("not attempted: {refusal:?}"),
                    WriteOutcome::Committed(_) => unreachable!("matched above"),
                };
                // Nothing is staged before the preparation commits: a failure
                // leaves at most a record in `preparing` without a directory,
                // which recovery reconciles.
                return match waiting {
                    Waiting::Command(Command::Unprepared) => self.failed_preparation(),
                    _ => Next::Done(Err(format!("the {} could not be recorded ({waiting:?}): {why}", noun(W::KIND.label)))),
                };
            }
        };
        match waiting {
            Waiting::Verify => self.verified(execution, decision),
            Waiting::Identify => self.identified(execution, decision),
            Waiting::Command(Command::Prepare) => match self.operation.as_mut().map(Operation::prepared) {
                Some(Prepared::Ready) => self.next_source(execution),
                Some(Prepared::Failed { error, settle }) => {
                    self.unprepared = Some(error);
                    if settle { self.send(Waiting::Command(Command::Unprepared)) } else { self.failed_preparation() }
                }
                None => Next::Done(Err("no operation was prepared".to_owned())),
            },
            Waiting::Command(Command::Unprepared) => self.failed_preparation(),
            other => Next::Done(Err(format!("a write completed that the {} did not wait for: {other:?}", noun(W::KIND.label)))),
        }
    }

    /// The operation's identifier is decided: the job takes its ownership
    /// before anything of it is recorded, and records its preparation.
    fn identified(mut self: Box<Self>, execution: &Execution<'_>, decision: Decision) -> Next {
        let id = match decision.take::<Identified>() {
            Some(Identified::Operation(id)) => id,
            Some(Identified::Stale(stale)) => return Next::Done(Err(stale)),
            None => return Next::Done(Err("the operation's identifier was not decided".to_owned())),
        };
        let (Some(specification), Some(scope)) = (self.specification.as_ref(), self.scope.as_ref()) else {
            return Next::Done(Err(format!("the {} holds no project scope", noun(W::KIND.label))));
        };
        let generation = self.composition.generation().to_owned();
        // A fresh identifier is owned by nobody; a refusal means only that
        // the session is retiring.
        let authority = match execution.own(&generation, id.as_str()) {
            Ok(owned) => owned.into_authority(),
            Err(refused) => return Next::Done(Err(format!("the operation could not be owned: {refused:?}"))),
        };
        let spec = OperationSpec {
            id,
            label: W::KIND.label.to_owned(),
            registration_context: Some(specification.get().request.registration.as_str().to_owned()),
        };
        match Operation::preparing(Arc::clone(scope), generation, spec, generated::WORKSPACE_BYTES, authority) {
            Ok(operation) => self.operation = Some(operation),
            Err(error) => return Next::Done(Err(error.to_string())),
        }
        self.send(Waiting::Command(Command::Prepare))
    }

    fn failed_preparation(mut self: Box<Self>) -> Next {
        Next::Done(Err(self
            .unprepared
            .take()
            .map_or_else(|| "the private directory was not created".to_owned(), |error| error.to_string())))
    }

    /// Reads the next source into the codec's input and waits for the unit of
    /// its run; or hands over the batch once every source is converted.
    fn next_source(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        if execution.stop_requested() {
            return self.stopped();
        }
        let index = self.candidates.len();
        let (Some(specification), Some(scope), Some(area)) =
            (self.specification.as_ref(), self.scope.as_ref(), self.operation.as_ref().and_then(Operation::area))
        else {
            return self.ended(Some(format!("the {} holds no prepared operation", noun(W::KIND.label))));
        };
        let request = &specification.get().request;
        if index == request.conversions.len() {
            return self.complete(execution);
        }
        match frame(area, scope.root(), request, index, execution) {
            Ok(Some(current)) => {
                // Read once; a second reading there never is.
                let _ = specification.get().read[index].set(current.source);
                self.current = Some(current);
                self.wait(Waiting::Codec, codec_unit())
            }
            Ok(None) => self.stopped(),
            Err(error) => {
                let error = format!("source {:?}: {error}", request.conversions[index].source);
                self.ended(Some(error))
            }
        }
    }

    /// A codec unit is granted: runs the due conversion whole under it, gives
    /// it back once the child has been reaped, and goes on to the next source.
    fn codec_granted(mut self: Box<Self>, execution: &Execution<'_>, unit: Reservation) -> Next {
        let (Some(current), Some(specification), Some(area)) =
            (self.current.take(), self.specification.as_ref(), self.operation.as_ref().and_then(Operation::area))
        else {
            drop(unit);
            return self.ended(Some("a codec unit was granted to no conversion".to_owned()));
        };
        let request = &specification.get().request;
        let index = current.index;
        match render(area, &self.codec, request, current, execution, unit) {
            Ok(Some((candidate, staged))) => {
                self.candidates.push(candidate);
                self.staged.push(staged);
                execution.progress(index as u64 + 1, request.conversions.len() as u64);
                self.next_source(execution)
            }
            Ok(None) => self.stopped(),
            Err(error) => {
                let error = format!("source {:?}: {error}", request.conversions[index].source);
                self.ended(Some(error))
            }
        }
    }

    /// Every source is converted: no source is read any more, so the reads
    /// are given up, and the shared physical execution receives the batch,
    /// which then goes on to its originals. With nothing staged, as every
    /// source was left alone, it goes on to take its private directory away.
    fn complete(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        execution.release_reads();
        let (Some(operation), Some(specification), Some(request), Some(outcomes), Some(structure), Some(report)) = (
            self.operation.take(),
            self.specification.take(),
            self.request.take(),
            self.outcomes.take(),
            self.structure.take(),
            self.report.take(),
        ) else {
            return self.ended(Some("the converted batch is incomplete".to_owned()));
        };
        let staged = std::mem::take(&mut self.staged);
        let images: usize =
            specification.get().request.conversions.iter().zip(&staged).filter(|(_, staged)| staged.is_some()).map(|(conversion, _)| conversion.items()).sum();
        let items = images + specification.get().further();
        let shared = Arc::clone(&specification);
        let batch = Batch {
            kind: W::KIND,
            operation,
            outputs: std::mem::take(&mut self.candidates),
            plan: Validated::shared(specification),
            request,
            outcomes,
            items,
            structure,
        };
        #[cfg(test)]
        let watch = std::mem::take(&mut self.watch);
        let registrar = Box::new(move |ready: Ready| -> Box<dyn Continuation> {
            if staged.iter().all(Option::is_none) {
                return originals::nothing_changed(ready, report);
            }
            let originals = originals::Exchanging::new(ready, shared, staged, images, report);
            #[cfg(test)]
            let originals = originals.watched(watch);
            Box::new(originals)
        });
        let publish = Publish::new(batch, registrar);
        #[cfg(test)]
        let publish = match self.probe.take() {
            Some(probe) => publish.probed(probe),
            None => publish,
        };
        Next::Await(Box::new(publish), Wait::Yield)
    }

    /// Ends the conversion before anything was published: a stop (`None`) or
    /// `error`. Every workspace it holds is removed; its record stays
    /// `preparing` with its marker-bound directory, which recovery clears.
    fn ended(mut self: Box<Self>, error: Option<String>) -> Next {
        let held = self.candidates.drain(..).flatten().map(|candidate| candidate.workspace);
        let held = held.chain(self.current.take().map(|current| current.workspace)).collect::<Vec<_>>();
        let area = self.operation.as_ref().and_then(Operation::area);
        let residue: Vec<String> = held.into_iter().filter_map(|held| remove(area, held).err()).collect();
        if let Some(operation) = &self.operation {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "creatorcrate-native-worker: {} {}: staging {}; its preparation is left to recovery{}",
                W::KIND.operation,
                operation.id().as_str(),
                if error.is_some() { "failed" } else { "stopped" },
                if residue.is_empty() { String::new() } else { format!(", with residue: {}", residue.join("; ")) },
            );
        }
        match error {
            None => Next::Done(Ok(())),
            Some(error) if residue.is_empty() => Next::Done(Err(error)),
            Some(error) => Next::Done(Err(format!("{error}; its private staging is left to recovery: {}", residue.join("; ")))),
        }
    }

    fn stopped(self: Box<Self>) -> Next {
        self.ended(None)
    }

    /// What the Verify transaction finds of everything the conversion was
    /// submitted with, as `w` reads it.
    fn verification(&self, w: &Write<'_>, specification: &ConvertSpecification) -> Result<Verified, PersistenceError> {
        let request = &specification.request;
        let project = &request.project;
        if let Err(stale) = project_current(w, project)? {
            return Ok(Verified::Stale(stale));
        }
        if let Err(stale) = project_owned(w, project, &request.owner)? {
            return Ok(Verified::Stale(stale));
        }
        let mut selected = w.catalogue_selected_assets()?;
        for Conversion { asset, source, .. } in &request.conversions {
            w.check_interrupted()?;
            let stale = match selected.get(project.id, *asset)? {
                None => format!("selected asset {asset} is no longer in the project"),
                Some((_, false)) => format!("selected asset {asset} is marked missing"),
                Some((current, true)) if current.replace('\\', "/") != **source => {
                    format!("selected asset {asset} is no longer at {:?}", specification::shown(source))
                }
                Some(_) => continue,
            };
            return Ok(Verified::Stale(format!("stale authorization: {stale}")));
        }
        drop(selected);
        let mut recorded = w.recorded_assets()?;
        for conversion in request.conversions.iter().filter(|conversion| !conversion.in_place()) {
            w.check_interrupted()?;
            let paths = [Some(&conversion.path), conversion.original.as_ref()];
            if let Some(path) = paths.into_iter().flatten().find_map(|path| recorded.exists(rusqlite::params![project.id, path]).map(|found| found.then_some(path)).transpose()) {
                return Ok(Verified::Stale(format!("an asset is already recorded at {:?}", specification::shown(path?))));
            }
        }
        drop(recorded);
        if request.originals == Originals::Delete {
            let published = w.published_assets(project.id, request.conversions.iter().map(|conversion| conversion.asset))?;
            if !published.is_empty() {
                return Ok(Verified::Stale(published_refusal(&published)));
            }
        }
        let pending = w.first_pending_effect(Some(project.id), self.composition.root_label(), &mut |effect, path, source| {
            crate::archive::resumable::affects(specification, effect, path, source)
        })?;
        Ok(pending.map_or(Verified::Current, Verified::Pending))
    }
}

/// The filesystem half of conversion `index`: its source, opened without
/// following a link at any component, streamed into the codec's prepared
/// input in a new workspace of `area`, and hashed. `None` once a stop was
/// observed, with the workspace removed, as it is for an error.
fn frame(
    area: &WorkspaceArea,
    sources: &ContainedRoot,
    request: &ConvertRequest,
    index: usize,
    execution: &Execution<'_>,
) -> Result<Option<Current>, String> {
    let conversion = &request.conversions[index];
    let fs = |error: FsError| error.to_string();
    let mut source = sources.open_regular_file_nofollow(&conversion.source).map_err(fs)?;
    let len = source.len();
    // The rules, which may be long, are written from where they are held.
    let header = match &request.rules {
        Some(rules) => [format!("{{\"parts\":[{len}],\"options\":").into(), rules.as_str().into(), "}".into()],
        None => {
            let header = json!({
                "parts": [len],
                "sourceExtension": conversion.source_format.extension(),
                "options": { "format": request.format.extension(), "quality": request.quality },
            });
            [Cow::from(header.to_string()), "".into(), "".into()]
        }
    };
    let header_bytes = header.iter().map(|part| part.len() as u64).sum::<u64>();
    let workspace = area.create().map_err(fs)?;
    let mut writer = workspace.create_stage(&format!("input-{index}"), len + header_bytes + 4).map_err(fs)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let streamed = workspace::stream(&mut source, &conversion.source, len, &mut buffer, |chunk| {
        writer.write(chunk)?;
        hasher.update(chunk);
        Ok(if execution.stop_requested() { Flow::Stop } else { Flow::Continue })
    })
    .map_err(fs)?;
    if streamed.stopped {
        return Ok(None);
    }
    if streamed.bytes != len {
        return Err(format!("it ended after {} of the {len} bytes it had when opened", streamed.bytes));
    }
    for chunk in header.iter().flat_map(|part| part.as_bytes().chunks(CHUNK_BYTES)) {
        writer.write(chunk).map_err(fs)?;
    }
    let length = u32::try_from(header_bytes).map_err(|_| "its settings are too long for the codec".to_owned())?;
    writer.write(&length.to_be_bytes()).map_err(fs)?;
    let input = writer.finish().map_err(fs)?;
    let workspace = workspace.hold_expendable().map_err(|_| "its staging workspace could not be held".to_owned())?;
    let source = Source { sha256: hasher.finalize().into(), bytes: len };
    Ok(Some(Current { index, workspace, input: (input, header_bytes), source }))
}

/// Runs the codec for `current` under `unit`, which ends with the run, and
/// completes its image as a closed stage beside the input, which is discarded.
/// `None` once a stop was observed; then, for an error and for a source that is
/// left alone, the workspace is removed.
fn render(
    area: &WorkspaceArea,
    codec: &Codec,
    request: &ConvertRequest,
    current: Current,
    execution: &Execution<'_>,
    unit: Reservation,
) -> Result<Option<(Result<Candidate, Unstaged>, Option<Staged>)>, String> {
    let Current { index, workspace, input: (input, header), source } = current;
    let fs = |error: FsError| error.to_string();
    let workspace: Workspace<'_> =
        workspace.attach(area).map_err(|_| "its staging workspace is not of the operation's directory".to_owned())?;
    if execution.stop_requested() {
        return Ok(None);
    }
    let file = workspace.open_stage(&input).map_err(fs)?.into_std();
    let mut writer = workspace.create_stage(&format!("converted-{index}"), u64::MAX).map_err(fs)?;
    let mut hasher = Sha256::new();
    let mut sink = |chunk: &[u8]| {
        writer.write(chunk)?;
        hasher.update(chunk);
        Ok(())
    };
    let stop = || execution.stop_requested();
    let rendered = match &request.rules {
        None => codec.convert(header, file, &mut sink, &stop).map(|rendered| rendered.map(Ok)),
        Some(_) => codec.edit_prompts(header, file, &mut sink, &stop).map(|edit| edit.map(prompts::edited)),
    };
    drop(unit);
    let conversion = &request.conversions[index];
    let rendered = match rendered? {
        None => return Ok(None),
        Some(Err(why)) => {
            let unstaged = Unstaged { path: conversion.path.clone(), reason: None, detail: why.to_owned() };
            return Ok(Some((Err(unstaged), None)));
        }
        Some(Ok(rendered)) => rendered,
    };
    // What a scan records for the extension, which the file is then named by.
    let classified = matches!(request.format, Format::Gif | Format::Webp);
    if rendered.mime_type != crate::scan::walk::media_type(request.format.extension())
        || rendered.source_animated.is_some() != classified
    {
        return Err(format!("the codec told of another image than a {}: {rendered:?}", request.format.extension()));
    }
    let stage = writer.finish().map_err(fs)?;
    workspace.discard(input).map_err(fs)?;
    let file = workspace.open_stage(&stage).map_err(fs)?.into_std();
    let metadata = file.metadata().map_err(|e| format!("its staged image could not be inspected: {e}"))?;
    drop(file);
    // An original is replaced only while it holds the bytes it was converted
    // from: whatever was saved over it since is not what the user converted.
    let destination =
        if conversion.in_place() { Destination::Incumbent(Incumbent { sha256: source.sha256 }) } else { Destination::Free };
    let workspace = workspace.hold_expendable().map_err(|_| "its staging workspace could not be held".to_owned())?;
    let sha256 = hasher.finalize().into();
    let known = Known { file: (metadata.dev(), metadata.ino()), bytes: rendered.byte_size, sha256 };
    Ok(Some((Ok(Candidate { path: conversion.path.clone(), workspace, stage, sha256, destination }), Some(Staged { rendered, known }))))
}

/// Removes `held` with what it holds, through the operation's directory.
fn remove(area: Option<&WorkspaceArea>, held: HeldWorkspace) -> Result<(), String> {
    let Some(area) = area else {
        // Dropping expendable staging removes its contents through its own handle.
        return Ok(());
    };
    match held.attach(area) {
        Ok(workspace) => workspace.remove().map_err(|e| e.to_string()),
        Err(held) => Err(format!("staging workspace {} is not of the operation's directory", held.name())),
    }
}

impl<W: Work> Continuation for Staging<W> {
    fn kind(&self) -> &'static str {
        W::KIND.operation
    }

    fn specification_claim(&self, declared: Declared) -> u64 {
        ConvertRequest::claim(declared)
    }

    /// No project grant: claims of the names it reads and writes.
    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: self.operation.as_ref().map(|operation| operation.id().as_str().into()),
            phase: match self.waiting {
                Some(Waiting::Settlement) => "authorizing",
                Some(Waiting::Verify) => "verify",
                Some(Waiting::Settle) => "awaiting_settlement",
                Some(Waiting::Identify) => "identify",
                Some(Waiting::Command(command)) => command.name(),
                Some(Waiting::Codec) => "codec",
                None => "staging",
            },
            item: self.current.as_ref().map(|current| current.index as u64),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match (self.waiting.take(), completion) {
            (None, Completion::Authorized(specification)) => self.authorized(execution, specification),
            (Some(Waiting::Settlement), Completion::Reserved(reservation)) => self.verify(execution, reservation),
            (Some(Waiting::Settlement), Completion::Unauthorized) => {
                self.ended(Some(format!("the {}'s claims can never be granted as asked", noun(W::KIND.label))))
            }
            (Some(Waiting::Settle), Completion::Settled) => self.authorize(),
            (Some(Waiting::Settle), Completion::Unowned) => self.unresolved(),
            (Some(Waiting::Codec), Completion::Reserved(unit)) => self.codec_granted(execution, unit),
            (Some(_), Completion::Unreservable(exhausted)) => {
                self.ended(Some(format!("the {}'s capacity can never be reserved: {exhausted}", noun(W::KIND.label))))
            }
            (Some(_), Completion::Stopped | Completion::Retired) => self.stopped(),
            (Some(waiting), Completion::Written(written)) => self.written(execution, waiting, written),
            (None, _) => Next::Done(Err("a conversion is admitted only gated".to_owned())),
            (waiting, completion) => {
                self.ended(Some(format!("the {} waited for {waiting:?} and resumed with {completion:?}", noun(W::KIND.label))))
            }
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let Some(specification) = self.specification.as_ref() else {
            return Err(PersistenceError::Conflict(format!("the {} has no specification", noun(W::KIND.label))));
        };
        let specification = specification.get();
        match self.waiting {
            Some(Waiting::Verify) => self.verification(w, specification).map(Decision::new),
            // The project facts are revalidated under the claims, before
            // anything of the operation is recorded or staged.
            Some(Waiting::Identify) => {
                let request = &specification.request;
                if let Err(stale) = project_current(w, &request.project)? {
                    return Ok(Decision::new(Identified::Stale(stale)));
                }
                if let Err(stale) = project_owned(w, &request.project, &request.owner)? {
                    return Ok(Decision::new(Identified::Stale(stale)));
                }
                let id = resumable::identify(w)?
                    .take::<OperationId>()
                    .ok_or_else(|| PersistenceError::Conflict("no identifier was decided".to_owned()))?;
                Ok(Decision::new(Identified::Operation(id)))
            }
            Some(Waiting::Command(command)) => match self.operation.as_ref() {
                Some(operation) => operation.write(command, None, w),
                None => Err(PersistenceError::Conflict(format!("the {} has no operation", noun(W::KIND.label)))),
            },
            _ => Err(PersistenceError::Conflict(format!("the {} has no pending command", noun(W::KIND.label)))),
        }
    }
}

#[cfg(test)]
mod tests;
