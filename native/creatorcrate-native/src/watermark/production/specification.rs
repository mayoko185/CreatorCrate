//! The execution-time specification of a durable Watermark job and its
//! validated form, shared by the job with its record of the claims it holds.
//!
//! Node.js plans with the existing Watermark rules, which decide every output,
//! archive, name, format and size and leave out what they skip, and delivers
//! (EA-16R):
//!
//! - `scope`, the project, and `owner`, the ownership token of its directory
//!   the operation is submitted under;
//! - `registration`, the operation's registration context, which names the
//!   managed Watermark and the mode every output is registered with;
//! - `watermark`, a path beneath the managed Watermark root; `options`, the
//!   raw renderer options, and `scale_map`, the managed scale map or null for
//!   none, both normalized by the renderer itself;
//! - `sources: { "ids", "paths" }`, the selection, named once;
//! - `outputs: [{ "source", "path", "format", "max_dimension", "incumbent"?,
//!   "registration", "authorization" }]`, whose `source` is its place in the
//!   selection;
//! - `archives: [{ "format", "image_format", "quality", "path", "members": [{
//!   "suffix", "max_dimension" }], "incumbent"?, "registration",
//!   "authorization" }]`: each holds every source in each of its `members`
//!   sizes, rendered from the source itself, so its members are never listed;
//! - `remove_sources`, the places of the sources that are deleted once all of
//!   it is registered.
//!
//! It is decoded from the spans of its text without a tree of it
//! (`crate::specification::json`), within the claim its job was selected with
//! (`crate::specification::archive_claim`). The bound per byte of text of that
//! claim holds here too: an output or archive keeps its plan, its publication
//! and their texts, under 3.5 bytes per byte of a text of at least 190; a
//! source its identifier, the end of its path, its places in two indexes and
//! its path, and while an archive's names are compared two slots and a tag for
//! each of its at most [`MAX_VARIANTS`] members, under 5 of a text of at least
//! 10; and a source that is removed has an output of its own.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use crate::archive::{
    Container, Entries, MemberFormat, STOP_INTERVAL, Sources, accepted, check_entries, count, decode_sources, stem,
    vector_for,
};
use crate::convert::Source;
use crate::durable::{ItemSpec, Names};
use crate::filesystem::workspace;
use crate::generated::{self, Authorization, Context, Publication, SUPERSEDED};
use crate::jobs::{Binding, Engaged, Footprint, authority};
use crate::persistence::records::Effect;
use crate::recovery::job::{Composition, Project};
use crate::specification::json::Node;
use crate::specification::{self, Validated};

/// The most sizes of one source an archive holds: the full one and the resized
/// one, which are all the planner has.
const MAX_VARIANTS: usize = 2;
/// The renderer options hold at most this much canonical text. They are parsed
/// again for every member of an archive, whose settings take the place of some.
const MAX_OPTION_BYTES: usize = generated::MAX_OPERATION_CONTEXT_BYTES;
/// Fewer bytes of text than the smallest valid output or archive.
const MIN_OUTPUT_BYTES: usize = 150;
/// Fewer bytes of text than the smallest valid member size of an archive.
const MIN_VARIANT_BYTES: usize = 30;

/// One planned image, in plan order.
#[derive(Debug)]
pub struct WatermarkOutput {
    /// Its source's place in the selection.
    pub source: u32,
    /// The destination beneath the project directory.
    pub path: String,
    /// The output format, as the existing planner names it; the renderer
    /// decides what it accepts.
    pub format: String,
    /// The output's longest side; `None` keeps the source size.
    pub max_dimension: Option<u64>,
}

/// One size an archive holds its sources in.
#[derive(Debug)]
pub struct Variant {
    /// What its members' names have after their source's.
    pub suffix: String,
    pub max_dimension: Option<u64>,
}

/// One planned archive of watermarked images.
#[derive(Debug)]
pub struct WatermarkArchive {
    pub container: Container,
    pub member: MemberFormat,
    pub path: String,
    pub variants: Vec<Variant>,
}

impl WatermarkArchive {
    /// How many members it holds of `sources` sources.
    pub fn members(&self, sources: &Sources) -> usize {
        sources.len() * self.variants.len()
    }

    /// Of member `index`, its source's place, its size and its name.
    pub fn member<'a>(&'a self, sources: &Sources, index: usize) -> (usize, &'a Variant, String) {
        let (source, variant) = (index / self.variants.len(), &self.variants[index % self.variants.len()]);
        (source, variant, member_name(sources.path(source), &variant.suffix, self.member.extension()))
    }
}

/// The name the existing planner gives a member (`entryFor`,
/// src/services/watermark-archive.js).
fn member_name(source: &str, suffix: &str, extension: &str) -> String {
    let mut name = stem(source);
    for part in [suffix, ".", extension] {
        name.push_str(part);
    }
    name
}

/// The members of a planned archive, as their names are compared.
struct Members<'a>(&'a WatermarkArchive, &'a Sources);

impl Entries for Members<'_> {
    fn count(&self) -> usize {
        self.0.members(self.1)
    }

    fn input(&self, index: usize) -> &str {
        self.1.path(index / self.0.variants.len())
    }

    fn name(&self, index: usize) -> Cow<'_, str> {
        Cow::Owned(self.0.member(self.1, index).2)
    }
}

/// A source that is deleted once its outputs are registered.
#[derive(Debug)]
pub struct Removed {
    /// Its place in the selection.
    pub source: u32,
    /// What every rendering of it was made from, set by the first.
    pub(super) read: OnceLock<Source>,
}

/// The validated specification of a durable Watermark job (see the module
/// documentation).
#[derive(Debug)]
pub struct WatermarkRequest {
    pub project: Project,
    /// The operation's registration context: opaque here.
    pub registration: Context,
    pub watermark: String,
    pub(super) options: Context,
    pub(super) scale_map: Option<Context>,
    pub sources: Sources,
    pub outputs: Vec<WatermarkOutput>,
    pub archives: Vec<WatermarkArchive>,
    /// In the order of the selection.
    pub removed: Vec<Removed>,
    /// Of every output, then of every archive.
    pub publications: Vec<Publication>,
}

/// The place in the selection of `sources` sources that `node` names.
fn place(node: Option<Node<'_>>, sources: &Sources) -> Result<u32, String> {
    node.filter(|node| node.len() <= 10)
        .and_then(|node| node.value().as_u64())
        .filter(|place| *place < sources.len() as u64)
        .map(|place| place as u32)
        .ok_or_else(|| "\"source\" must be the place of a selected source".to_owned())
}

fn max_dimension(node: Option<Node<'_>>) -> Result<Option<u64>, String> {
    let node = node.ok_or("requires \"max_dimension\"")?;
    match node.value() {
        serde_json::Value::Null => Ok(None),
        value => Ok(Some(value.as_u64().filter(|max| *max > 0).ok_or("\"max_dimension\" must be a positive integer or null")?)),
    }
}

fn array<'a>(node: Option<Node<'a>>, name: &str) -> Result<Node<'a>, String> {
    node.filter(Node::is_array).ok_or_else(|| format!("the specification requires an {name:?} array"))
}

fn text(node: Option<Node<'_>>, name: &str) -> Result<String, String> {
    node.and_then(|node| node.string()).ok_or_else(|| format!("requires a string {name:?}"))
}

/// A destination is a path of the project that publication creates and recovery
/// records, so the shared relative-path rules apply.
fn destination(node: Option<Node<'_>>) -> Result<String, String> {
    let path = text(node, "path")?;
    workspace::relative_path(&path).map_err(|e| format!("destination: {e}"))?;
    Ok(path)
}

impl WatermarkRequest {
    /// Parses `bytes` for the job of project grant `grant`.
    #[cfg(test)]
    pub fn parse(bytes: &[u8], grant: &str) -> Result<WatermarkRequest, String> {
        WatermarkRequest::decode(bytes, grant, Names::Exact, &|| false)?.ok_or_else(|| "the decoding was stopped".to_owned())
    }

    /// Decodes and validates `bytes` for the job of project grant `grant`,
    /// whose storage compares names as `names`; `None` once a stop was
    /// observed.
    pub(crate) fn decode(
        bytes: &[u8],
        grant: &str,
        names: Names,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Option<WatermarkRequest>, String> {
        let Some(root) = accepted(bytes, stopped)? else {
            return Ok(None);
        };
        let [scope, owner, registration, watermark, options, scale_map, sources, outputs, archives, removed] = root.fields([
            "scope",
            "owner",
            "registration",
            "watermark",
            "options",
            "scale_map",
            "sources",
            "outputs",
            "archives",
            "remove_sources",
        ]);
        let (project, owner) = crate::convert::granted(scope, owner, grant)?;
        let context = |node, name: &str, limit| Context::decode(node, limit, stopped).map_err(|e| format!("{name:?} {e}"));
        let Some(kept) = context(registration, "registration", generated::MAX_OPERATION_CONTEXT_BYTES)? else {
            return Ok(None);
        };
        let (identifier, mode) = attributed(registration)?;
        let Some(options) = context(options, "options", MAX_OPTION_BYTES)? else {
            return Ok(None);
        };
        let scale_map = match scale_map {
            Some(map) if map.is_object() => match context(Some(map), "scale_map", usize::MAX)? {
                Some(map) => Some(map),
                None => return Ok(None),
            },
            Some(null) if null.value().is_null() && !null.is_array() => None,
            _ => return Err("\"scale_map\" must be an object or null".to_owned()),
        };
        let watermark = text(watermark, "watermark")?;
        workspace::relative_path(&watermark).map_err(|e| format!("watermark: {e}"))?;
        let Some(sources) = sources else {
            return Err("the specification requires its \"sources\"".to_owned());
        };
        let Some(sources) = decode_sources(sources, owner, stopped)? else {
            return Ok(None);
        };
        let (listed, archived, removals) =
            (array(outputs, "outputs")?, array(archives, "archives")?, array(removed, "remove_sources")?);
        let (Some(images), Some(containers), Some(deleted)) =
            (count(listed, stopped), count(archived, stopped), count(removals, stopped))
        else {
            return Ok(None);
        };
        let mut outputs: Vec<WatermarkOutput> = vector_for(listed, images, MIN_OUTPUT_BYTES)?;
        let mut archives: Vec<WatermarkArchive> = vector_for(archived, containers, MIN_OUTPUT_BYTES)?;
        let mut publications = Vec::new();
        publications
            .try_reserve_exact(outputs.capacity() + archives.capacity())
            .map_err(|_| "the publications could not be allocated".to_owned())?;
        let publication = |node, path: &str| -> Result<Option<Publication>, String> {
            let Some(publication) = Publication::decode(node, path, stopped)? else {
                return Ok(None);
            };
            let of = match &publication.authorization {
                Authorization::Watermark(image) => (image.watermark.0, image.mode.as_str()),
                Authorization::Archive(archive) => match &archive.watermark {
                    Some(watermark) => (watermark.id, watermark.mode.as_str()),
                    None => return Err("\"authorization\" is not a Watermark archive's".to_owned()),
                },
                _ => return Err("\"authorization\" is not a Watermark output's".to_owned()),
            };
            if of != (identifier, mode.as_str()) {
                return Err("\"authorization\" is of another Watermark or mode than \"registration\"".to_owned());
            }
            Ok(Some(publication))
        };
        for (index, node) in listed.elements().enumerate() {
            if index % STOP_INTERVAL == 0 && stopped() {
                return Ok(None);
            }
            let decoded = decode_output(node, &sources).and_then(|output| {
                let publication = publication(node, &output.path)?;
                match publication.as_ref().map(|publication| &publication.authorization) {
                    Some(Authorization::Watermark(image)) => {
                        let source = output.source as usize;
                        if (image.source.0, image.source.1.as_str()) != (sources.ids[source], sources.path(source)) {
                            return Err("\"authorization\" is of another source than \"source\"".to_owned());
                        }
                    }
                    Some(_) => return Err("\"authorization\" is not a Watermark image's".to_owned()),
                    None => {}
                }
                Ok((output, publication))
            });
            let (output, Some(kept)) = decoded.map_err(|e| format!("outputs[{index}]: {e}"))? else {
                return Ok(None);
            };
            // The smallest output bounds how many a text holds.
            if outputs.len() == outputs.capacity() {
                return Err("the specification holds more outputs than its size allows".to_owned());
            }
            outputs.push(output);
            publications.push(kept);
        }
        for (index, node) in archived.elements().enumerate() {
            if stopped() {
                return Ok(None);
            }
            let decoded = decode_archive(node).and_then(|archive| {
                if !check_entries(&Members(&archive, &sources), archive.container, stopped)? {
                    return Ok((archive, None));
                }
                let publication = publication(node, &archive.path)?;
                match publication.as_ref().map(|publication| &publication.authorization) {
                    Some(Authorization::Archive(_)) | None => Ok((archive, publication)),
                    Some(_) => Err("\"authorization\" is not a Watermark archive's".to_owned()),
                }
            });
            let (archive, Some(kept)) = decoded.map_err(|e| format!("archives[{index}]: {e}"))? else {
                return Ok(None);
            };
            if archives.len() == archives.capacity() {
                return Err("the specification holds more archives than its size allows".to_owned());
            }
            archives.push(archive);
            publications.push(kept);
        }
        let removed = decode_removed(removals, deleted, &sources, &outputs)?;
        let request = WatermarkRequest {
            project,
            registration: kept,
            watermark,
            options,
            scale_map,
            sources,
            outputs,
            archives,
            removed,
            publications,
        };
        match request.duplicate(names) {
            Some(duplicate) => Err(duplicate),
            None => Ok(Some(request)),
        }
    }

    /// The destination of planned write `index`: of an output, then of an
    /// archive.
    pub fn path(&self, index: usize) -> &str {
        match self.outputs.get(index) {
            Some(output) => &output.path,
            None => &self.archives[index - self.outputs.len()].path,
        }
    }

    /// Every destination in plan order, with the incumbent the application
    /// authorized replacing there.
    pub fn destinations(&self) -> impl ExactSizeIterator<Item = (&str, Option<&generated::Incumbent>)> {
        self.publications.iter().enumerate().map(|(index, publication)| (self.path(index), publication.incumbent.as_ref()))
    }

    /// The paths the request may affect: its destinations, and the sources it
    /// deletes. Everything else is only read.
    pub fn affected_paths(&self) -> usize {
        self.publications.len() + self.removed.len()
    }

    /// The path of the source `removed` names.
    pub fn removed_path(&self, removed: &Removed) -> &str {
        self.sources.path(removed.source as usize)
    }

    /// Where what source `place` is made from is kept, if it is deleted.
    pub(super) fn read_of(&self, place: usize) -> Option<&OnceLock<Source>> {
        let at = self.removed.binary_search_by_key(&(place as u32), |removed| removed.source).ok()?;
        Some(&self.removed[at].read)
    }

    pub(super) fn heap_bytes(&self) -> u64 {
        specification::string(&self.project.directory)
            + self.registration.heap_bytes()
            + specification::string(&self.watermark)
            + self.options.heap_bytes()
            + self.scale_map.as_ref().map_or(0, Context::heap_bytes)
            + self.sources.heap_bytes()
            + specification::vec(&self.outputs)
            + self.outputs.iter().map(|output| specification::string(&output.path) + specification::string(&output.format)).sum::<u64>()
            + specification::vec(&self.archives)
            + self
                .archives
                .iter()
                .map(|archive| {
                    specification::string(&archive.path)
                        + specification::vec(&archive.variants)
                        + archive.variants.iter().map(|variant| specification::string(&variant.suffix)).sum::<u64>()
                })
                .sum::<u64>()
            + specification::vec(&self.removed)
            + specification::vec(&self.publications)
            + self.publications.iter().map(Publication::heap_bytes).sum::<u64>()
    }

    /// Why its destinations cannot be one batch's: two are one file, or one is
    /// a selected source. Names are compared as the storage compares them.
    fn duplicate(&self, names: Names) -> Option<String> {
        let planned = self.publications.len();
        let path = |index: &u32| match (*index as usize).checked_sub(planned) {
            Some(source) => self.sources.path(source),
            None => self.path(*index as usize),
        };
        let called = |index: u32| match (index as usize).checked_sub(self.outputs.len()) {
            Some(archive) => format!("archives[{archive}]"),
            None => format!("outputs[{index}]"),
        };
        let mut order: Vec<u32> = (0..(planned + self.sources.len()) as u32).collect();
        order.sort_unstable_by(|a, b| authority::order(path(a), path(b), names).then(a.cmp(b)));
        let pair = order
            .windows(2)
            .find(|pair| (pair[0] as usize) < planned && authority::relation(path(&pair[0]), path(&pair[1]), names) == authority::Relation::Same)?;
        let shown = specification::shown(path(&pair[1]));
        Some(if pair[1] as usize >= planned {
            format!("{}: destination {shown:?} is a selected source", called(pair[0]))
        } else {
            format!("{}: destination {shown:?} duplicates {}", called(pair[1]), called(pair[0]))
        })
    }
}

/// The managed Watermark and the mode an operation's registration context
/// names.
fn attributed(registration: Option<Node<'_>>) -> Result<(i64, String), String> {
    let [operation, version, identifier, mode] = registration.map_or([None; 4], |context| {
        context.fields(["operation", "version", "watermarkId", "mode"])
    });
    let named = operation.and_then(|operation| operation.string()).is_some_and(|operation| operation == "watermark")
        && version.is_some_and(|version| version.value().as_u64() == Some(2));
    let identifier = identifier.and_then(|identifier| identifier.value().as_i64()).filter(|identifier| *identifier > 0);
    match (identifier, mode.and_then(|mode| mode.string())) {
        (Some(identifier), Some(mode)) if named => Ok((identifier, mode)),
        _ => Err("\"registration\" is not a Watermark operation's".to_owned()),
    }
}

fn decode_output(node: Node<'_>, sources: &Sources) -> Result<WatermarkOutput, String> {
    let [source, path, format, max] = node.fields(["source", "path", "format", "max_dimension"]);
    let source = place(source, sources)?;
    let path = destination(path)?;
    let format = text(format, "format")?;
    if format.is_empty() {
        return Err("requires a non-empty \"format\"".to_owned());
    }
    Ok(WatermarkOutput { source, path, format, max_dimension: max_dimension(max)? })
}

fn decode_archive(node: Node<'_>) -> Result<WatermarkArchive, String> {
    let [format, image, quality, path, members] = node.fields(["format", "image_format", "quality", "path", "members"]);
    let container = Container::parse(&text(format, "format")?)?;
    let quality = quality
        .and_then(|quality| quality.value().as_u64())
        .filter(|quality| (1..=100).contains(quality))
        .ok_or("requires an integer \"quality\" from 1 to 100")? as u8;
    let member = match text(image, "image_format")?.as_str() {
        "jpeg" => MemberFormat::Jpeg { quality },
        // Archived WebP is lossy whatever the images beside it are.
        "webp" => MemberFormat::Webp { quality, lossless: false },
        other => return Err(format!("unsupported image format {:?}", specification::shown(other))),
    };
    let path = destination(path)?;
    if path.rsplit_once('.').map(|(_, extension)| extension) != Some(container.extension()) {
        return Err(format!("destination {path:?} does not end in .{}", container.extension()));
    }
    let members = members.filter(Node::is_array).ok_or("requires a \"members\" array")?;
    let sizes = members.elements().take(MAX_VARIANTS + 1).count();
    if !(1..=MAX_VARIANTS).contains(&sizes) {
        return Err(format!("\"members\" must name 1 to {MAX_VARIANTS} sizes"));
    }
    let mut variants = vector_for(members, sizes, MIN_VARIANT_BYTES)?;
    for size in members.elements() {
        let [suffix, max] = size.fields(["suffix", "max_dimension"]);
        let (suffix, max_dimension) = (text(suffix, "suffix")?, max_dimension(max)?);
        if suffix.contains(['/', '\\']) || suffix.chars().any(char::is_control) {
            return Err("\"suffix\" must be a part of a file name".to_owned());
        }
        if variants.len() == variants.capacity() {
            return Err("\"members\" holds more sizes than its text allows".to_owned());
        }
        variants.push(Variant { suffix, max_dimension });
    }
    Ok(WatermarkArchive { container, member, path, variants })
}

/// The `listed` sources `node` names as deleted, in the order of the
/// selection: each has an output, and the outputs follow the selection too, as
/// the registration that deletes their rows reads both once
/// (`crate::persistence::generated`).
fn decode_removed(node: Node<'_>, listed: usize, sources: &Sources, outputs: &[WatermarkOutput]) -> Result<Vec<Removed>, String> {
    let mut removed: Vec<Removed> = vector_for(node, listed.min(outputs.len()), 1)?;
    if listed > 0 && !outputs.is_sorted_by_key(|output| output.source) {
        return Err("outputs beside \"remove_sources\" must follow the selection".to_owned());
    }
    let mut output = outputs.iter().map(|output| output.source).peekable();
    for (index, node) in node.elements().enumerate() {
        let source = place(Some(node), sources).map_err(|e| format!("remove_sources[{index}]: {e}"))?;
        if removed.last().is_some_and(|last| last.source >= source) {
            return Err(format!("remove_sources[{index}] does not follow the selection"));
        }
        while output.next_if(|made| *made < source).is_some() {}
        if output.peek() != Some(&source) || removed.len() == removed.capacity() {
            return Err(format!("remove_sources[{index}] has no output"));
        }
        removed.push(Removed { source, read: OnceLock::new() });
    }
    Ok(removed)
}

/// The validated specification of a Watermark job as its footprint holds it
/// (see "Exact operation authority" in `crate::jobs`): claims over the
/// request's own paths, never copied. Its reads are its sources; its planned
/// writes are its destinations, one replacing an incumbent vacating it first,
/// and after them the sources it deletes, which it vacates.
pub struct WatermarkSpecification {
    pub request: WatermarkRequest,
    composition: Arc<Composition>,
    /// The project grant its job was admitted with.
    project: String,
    /// The places of its sources, in the order of their paths
    /// ([`authority::order`]).
    sources: Vec<u32>,
    /// Per planned write, whether it is claimed.
    writes: Box<[AtomicBool]>,
    /// How many of `writes` are claimed, so that a footprint with none is
    /// passed over without a walk of them under the engine's lock.
    engaged: AtomicUsize,
    released: AtomicBool,
}

/// The validated specification a Watermark shares with its job's record of the
/// claims it holds: its memory and its specification capacity end together,
/// with its last owner.
pub type Shared = Arc<Validated<WatermarkSpecification>>;

impl WatermarkSpecification {
    pub(super) fn new(request: WatermarkRequest, composition: Arc<Composition>, project: &str) -> WatermarkSpecification {
        let mut sources: Vec<u32> = (0..request.sources.len() as u32).collect();
        // Folded whatever the binding's names: one index serves the exact and
        // the folded comparison of a pair (`authority::holds`).
        sources.sort_unstable_by(|a, b| {
            authority::order(request.sources.path(*a as usize), request.sources.path(*b as usize), Names::Folded)
        });
        WatermarkSpecification {
            composition,
            project: project.to_owned(),
            sources,
            writes: (0..request.affected_paths()).map(|_| AtomicBool::new(false)).collect(),
            engaged: AtomicUsize::new(0),
            released: AtomicBool::new(false),
            request,
        }
    }

    /// What it holds, by the allocation model of `crate::specification`, with
    /// the shared allocation it lives in ([`Shared`]).
    pub(super) fn retained_bytes(&self) -> u64 {
        let shared = 2 * std::mem::size_of::<usize>() + std::mem::size_of::<Validated<WatermarkSpecification>>();
        self.request.heap_bytes()
            + specification::string(&self.project)
            + specification::vec(&self.sources)
            + specification::allocation((self.writes.len() * std::mem::size_of::<AtomicBool>()) as u64)
            + specification::allocation(shared as u64)
    }

    pub(super) fn holds_write(&self, index: usize) -> bool {
        self.writes.get(index).is_some_and(|held| held.load(Ordering::Acquire))
    }
}

impl Footprint for WatermarkSpecification {
    fn binding(&self) -> Binding<'_> {
        Binding {
            project: &self.project,
            root: self.composition.root_label(),
            directory: &self.request.project.directory,
            names: self.composition.names(),
        }
    }

    fn reads(&self, path: &str, beneath: bool, names: Names) -> bool {
        !self.released.load(Ordering::Acquire)
            && authority::holds(&self.sources, |source| self.request.sources.path(*source as usize), path, beneath, names)
    }

    fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        self.engaged.load(Ordering::Acquire) > 0
            && self.writes.iter().enumerate().any(|(index, held)| {
                held.load(Ordering::Acquire) && self.planned(index).is_some_and(|(path, vacates)| visit(path, vacates))
            })
    }

    fn planned(&self, index: usize) -> Option<(&str, bool)> {
        let request = &self.request;
        match request.publications.get(index) {
            Some(publication) => Some((request.path(index), publication.incumbent.is_some())),
            None => request.removed.get(index - request.publications.len()).map(|removed| (request.removed_path(removed), true)),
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
        self.get().holds_write(index)
    }

    fn ownership(&self) -> Option<&str> {
        Some(self.get().request.sources.owner())
    }

    fn following(&self) -> Vec<ItemSpec> {
        let request = &self.get().request;
        let removal = |removed| ItemSpec {
            effect: Effect::Capture,
            path: request.removed_path(removed).to_owned(),
            source_path: None,
            registration_context: Some(SUPERSEDED.to_owned()),
        };
        request.removed.iter().map(removal).collect()
    }

    fn completes(&self) -> bool {
        self.get().request.removed.is_empty()
    }
}
