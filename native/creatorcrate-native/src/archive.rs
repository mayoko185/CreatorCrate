//! Archive staging: ordered members become a ZIP/CBZ or 7z/CB7 container in
//! a Rust-owned private stage, encoded by the fixed codec, with the SHA-256 of
//! the container computed while the stage is written.
//!
//! Rust owns every step: it opens the inputs, decides member order and names,
//! prepares one private container input, admits the codec, streams the encoded
//! output into a stage, and has a closed ZIP stage listed and checked. The
//! codec adapter only renders or encodes what it is given and lists or checks
//! a closed archive; it never sees a project root, an original path or the
//! workspace, and publishes nothing.
//!
//! A container input ([`ContainerInput`]) holds the member bytes back to back,
//! then a JSON manifest `{"entries":[{"name","size"}]}`, then the manifest
//! length as a 4-byte big-endian integer: member sizes are known only once
//! each member is written, and the trailer lets the file be written strictly
//! in order. [`encode`] turns it into the container and is shared by every
//! body that stages an archive; [`check_listing`] validates a ZIP container.
//!
//! Three bodies use them:
//! - production Archive staging ([`resumable::StagePrivately`], the gated
//!   `archive_staging` job, executed as continuation steps): the plans of its
//!   execution-time specification are validated, and each member is a
//!   contained source image rendered by the existing Archive renderer
//!   (`archive_render`), one codec run per member, appended to the container
//!   input. Every planned archive is staged before the job ends. It removes
//!   its stages and publishes, replaces and registers nothing;
//! - durable production Archive ([`run_create`], the gated `archive_create`
//!   job): the same staging inside a durable native operation, then
//!   publication or authorized replacement of every staged archive and the
//!   registration of what was published (see [`run_create`]);
//! - the `archive` qualification workload ([`archive`]): the members are the
//!   inputs themselves, spooled once in the execution lane before codec
//!   admission, and its requests keep the qualification bounds.
//!
//! A codec unit is requested only around codec runs, after their input is
//! prepared, so a slow or blocked source never holds the codec: the
//! continuation steps wait for it holding no worker, while the synchronous
//! bodies still wait keeping theirs ([`Execution::codec_grant`]). Ordinary
//! completion requires a successful codec exit for every member and for the
//! container, the full output in a finished stage and, for ZIP and CBZ, an
//! archive whose directory lists exactly the members, in order, with their
//! sizes; the 7z encoder extracts and compares its container itself before
//! it writes anything. `verify` (qualification only) also decompresses every
//! entry, compares its CRC-32 with one Rust computed from the input, and
//! checks the entry metadata the existing Archive writer sets.

use std::hash::Hasher as _;
use std::io::Write as _;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::codec::{Codec, Operation, Ran, Report};
use crate::durable::{self, OperationDir};
use crate::filesystem::workspace::{
    self, CHUNK_BYTES, ContainedRoot, Flow, FsError, HeldStageWriter, Stage, StageWriter,
    Workspace,
};
use crate::generated::{self, hex};
use crate::jobs::Execution;
use crate::recovery::job::{Composition, Project};
use crate::specification;
use crate::specification::json::{self, Node};
use crate::staging::Staging;

pub mod resumable;

/// Entries of one qualification `archive` request. The protocol frame limit
/// bounds a request to fewer in practice. Production plans are bounded only
/// by their specification.
pub const MAX_ENTRIES: usize = 1000;
/// Qualification bound on the summed size of an `archive` request's inputs.
pub const PAYLOAD_BYTES: u64 = 1 << 30;
/// Production staging writes what its plans need ([`generated::WORKSPACE_BYTES`]).
const STAGING_WORKSPACE_BYTES: u64 = generated::WORKSPACE_BYTES;
/// What the existing Archive writer gives every entry: deflate, mode
/// 0100664, and 1980-01-01T00:00:00Z in the Info-ZIP extended timestamp.
const DEFLATE: u64 = 8;
const ENTRY_MODE: u64 = 0o100_664;
const ENTRY_MTIME: i64 = 315_532_800;
/// `ARCHIVE_SOURCE_IMAGE_EXTENSIONS` (src/services/archive-processing.js):
/// the source extensions the Archive renderer accepts.
const SOURCE_EXTENSIONS: [&str; 8] = ["jpg", "jpeg", "png", "webp", "tif", "tiff", "bmp", "gif"];

/// Upper bound on the encoded size of `members`. Deflate, and the LZMA2 of
/// the 7z encoder, expand data they cannot compress by well under 1/2048 plus
/// a few bytes per entry. Each entry adds a local header, a data descriptor
/// and a central directory record, or its 7z header and block: its name at
/// most twice (two ZIP copies, or one in UTF-16, which takes at most two bytes
/// per UTF-8 byte) and under 2 KiB besides. The end records fit in 64 KiB.
pub fn output_limit(members: &[Member]) -> u64 {
    let payload: u64 = members.iter().map(|member| member.size).sum();
    let entries: u64 = members
        .iter()
        .map(|member| 2048 + 2 * member.name.len() as u64)
        .sum();
    payload + payload / 2048 + entries + (64 << 10)
}

/// The largest name a ZIP header can record: its length field has 16 bits.
const ZIP_NAME_BYTES: usize = 0xffff;
/// The longest member path, in UTF-16 code units, that CreatorCrate's comic
/// readers open (`maxPathLength` of src/services/cbz-page-reader.js and
/// src/services/archive-member-decoder.js).
const COMIC_NAME_UNITS: usize = 1024;

/// Upper bound on the listing of `members`: a member name is never longer
/// than twice its bytes as JSON (control characters and backslashes are not
/// names), and its numeric fields stay within a fixed allowance.
fn listing_limit(members: &[Member]) -> u64 {
    members
        .iter()
        .map(|member| 2 * member.name.len() as u64 + 256)
        .sum::<u64>()
        + 64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Zip,
    /// A ZIP container with the comic book extension; encoded identically.
    Cbz,
    SevenZip,
    /// A 7z container with the comic book extension; encoded identically.
    Cb7,
}

impl Container {
    pub fn parse(format: &str) -> Result<Container, String> {
        match format {
            "zip" => Ok(Container::Zip),
            "cbz" => Ok(Container::Cbz),
            "7z" => Ok(Container::SevenZip),
            "cb7" => Ok(Container::Cb7),
            other => Err(format!("unsupported archive format {:?}", specification::shown(other))),
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Container::Zip => "zip",
            Container::Cbz => "cbz",
            Container::SevenZip => "7z",
            Container::Cb7 => "cb7",
        }
    }

    fn encoder(self) -> Operation {
        if self.listed() {
            Operation::ZipEncode
        } else {
            Operation::SevenZipEncode
        }
    }

    /// A ZIP container, which is listed and checked once staged; the 7z
    /// encoder checks its own container before writing it.
    fn listed(self) -> bool {
        matches!(self, Container::Zip | Container::Cbz)
    }

    /// The longest entry name the container can record. A 7z header has no
    /// such field; the specification's own size bounds its names.
    fn name_limit(self) -> Option<usize> {
        self.listed().then_some(ZIP_NAME_BYTES)
    }

    /// A comic container, which CreatorCrate's comic readers open.
    fn comic(self) -> bool {
        matches!(self, Container::Cbz | Container::Cb7)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveEntry {
    /// Relative to the root the body reads from.
    pub input: String,
    /// The entry's name inside the archive.
    pub name: String,
}

/// The selected sources of a compact specification (EA-16R), in selection
/// order, held once for every plan: each source's full-width asset id and
/// its project-relative path. The paths are concatenated in one string, so a
/// selection of short paths holds little more than its text. The
/// selection's submitted ownership token travels with it.
#[derive(Debug, PartialEq, Eq)]
pub struct Sources {
    pub ids: Vec<i64>,
    paths: String,
    ends: Vec<u32>,
    owner: String,
}

impl Sources {
    /// The project directory ownership token the operation was submitted
    /// under (EA-16R, `"owner"`: 64 lowercase hexadecimal digits), which its
    /// execution requires still bound before it reads anything of the
    /// project.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn len(&self) -> usize {
        self.ends.len()
    }

    /// Source `index`'s path.
    pub fn path(&self, index: usize) -> &str {
        let start = if index == 0 { 0 } else { self.ends[index - 1] as usize };
        &self.paths[start..self.ends[index] as usize]
    }

    fn heap_bytes(&self) -> u64 {
        specification::vec(&self.ids)
            + specification::string(&self.paths)
            + specification::vec(&self.ends)
            + specification::string(&self.owner)
    }
}

/// How a compact plan's members are formed: every selected source, in
/// selection order, named by its path with its extension replaced by the
/// plan's member extension ([`member_name`]), as the existing planner names
/// them (`addPlan`, src/services/archive-processing.js).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Derived {
    pub sources: std::sync::Arc<Sources>,
    pub extension: &'static str,
}

/// One member of a plan as its staging reads it: the source's path and the
/// member's name, derived for a compact plan.
#[derive(Debug, PartialEq, Eq)]
pub struct EntryView<'a> {
    pub input: &'a str,
    pub name: std::borrow::Cow<'a, str>,
}

/// The name the existing planner gives the member of `source` in an archive
/// whose members are `extension` images: `replaceExtension`
/// (src/services/archive-processing.js), the source path with backslashes
/// read as separators and its POSIX `extname` replaced. `extname` is the last
/// component's text from its last dot, where that dot is not the
/// component's first character; a component of only `..` has none. The rest
/// of Node.js's `extname` (trailing separators) concerns paths the shared
/// relative-path rules refuse.
pub(crate) fn member_name(source: &str, extension: &str) -> String {
    let normalized = source.replace('\\', "/");
    let start = normalized.rfind('/').map_or(0, |at| at + 1);
    let base = &normalized[start..];
    let stem = match base.rfind('.') {
        Some(dot) if dot > 0 && base != ".." => start + dot,
        _ => normalized.len(),
    };
    let mut name = String::with_capacity(stem + 1 + extension.len());
    name.push_str(&normalized[..stem]);
    name.push('.');
    name.push_str(extension);
    name
}

/// The members of a plan as validation reads them.
trait Entries {
    fn count(&self) -> usize;
    fn input(&self, index: usize) -> &str;
    fn name(&self, index: usize) -> std::borrow::Cow<'_, str>;
}

impl Entries for [ArchiveEntry] {
    fn count(&self) -> usize {
        self.len()
    }

    fn input(&self, index: usize) -> &str {
        &self[index].input
    }

    fn name(&self, index: usize) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(&self[index].name)
    }
}

impl Entries for Derived {
    fn count(&self) -> usize {
        self.sources.len()
    }

    fn input(&self, index: usize) -> &str {
        self.sources.path(index)
    }

    fn name(&self, index: usize) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Owned(member_name(self.sources.path(index), self.extension))
    }
}

/// Syntax checks of entries, shared by every body. An input is a path of
/// this filesystem and follows the relative-path rules the shared reader
/// applies when it opens one. An entry name is an archive member name, not a
/// filesystem path, so only the existing Archive writer's rules, its
/// container's own name limit and, for a comic, the comic readers' limit
/// apply ([`check_member_name`]). Compared
/// ignoring case so the archive extracts safely on case-insensitive
/// filesystems, as the existing planner compares them, names neither repeat
/// nor name a file that is also another entry's directory. Names are not
/// Unicode-normalized here, for want of normalization tables; the
/// completed-stage validation refuses ZIP names that are equal under NFC.
///
/// Names are compared as `str::to_lowercase` folds them. The folded names
/// are indexed by a keyed hash of their characters ([`Positions`]); a hash
/// only selects candidates, and a name equals or contains another only when
/// their folded characters are compared and found equal. Folding is done
/// character by character without storing it, except for a name with a
/// capital sigma, whose folding depends on its neighbours and is taken from
/// `to_lowercase` itself. `false` once a stop was observed.
fn check_entries<E: Entries + ?Sized>(entries: &E, container: Container, stopped: &dyn Fn() -> bool) -> Result<bool, String> {
    let mut names = Positions::with_capacity(entries.count())?;
    for index in 0..entries.count() {
        if index % STOP_INTERVAL == 0 && stopped() {
            return Ok(false);
        }
        let name = entries.name(index);
        workspace::relative_path(entries.input(index)).map_err(|e| format!("input: {e}"))?;
        check_member_name(&name, container)?;
        let hash = folded(&name, |name| names.hash(name));
        let same = |other: usize| folded(&entries.name(other), |a| folded(&name, |b| a.eq(b)));
        if let Some(other) = names.find(hash, same) {
            return Err(format!(
                "entry names {:?} and {:?} collide ignoring case",
                specification::shown(&entries.name(other)),
                specification::shown(&name)
            ));
        }
        names.insert(hash, index);
    }
    // Every name is known by now, so entry order cannot hide a conflict.
    for index in 0..entries.count() {
        if index % STOP_INTERVAL == 0 && stopped() {
            return Ok(false);
        }
        let entry = entries.name(index);
        // Each folded prefix before a `/` of the folded name, looked up by
        // its hash as it is reached, holding nothing per prefix.
        let conflict = folded(&entry, |name| {
            let mut hasher = names.hasher();
            for (length, character) in name.enumerate() {
                if character == '/' {
                    let directory = |other: usize| {
                        folded(&entries.name(other), |file| folded(&entry, |name| file.eq(name.take(length))))
                    };
                    if let Some(file) = names.find(hasher.clone().finish(), directory) {
                        return Some(file);
                    }
                }
                hasher.write_u32(character as u32);
            }
            None
        });
        if let Some(file) = conflict {
            return Err(format!(
                "entry name {:?} is also a directory of {:?}, ignoring case",
                specification::shown(&entries.name(file)),
                specification::shown(&entry)
            ));
        }
    }
    Ok(true)
}

/// How many entries or plans validation handles between two looks at a
/// stop.
const STOP_INTERVAL: usize = 4096;

/// Calls `with` with the characters of `name` as `str::to_lowercase`
/// folds it, without storing them unless the name holds a capital sigma.
fn folded<R>(name: &str, with: impl FnOnce(&mut dyn Iterator<Item = char>) -> R) -> R {
    if name.contains('Σ') {
        let lower = name.to_lowercase();
        with(&mut lower.chars())
    } else {
        with(&mut name.chars().flat_map(char::to_lowercase))
    }
}

/// An open-addressed index of positions in a sequence, at most half full:
/// two 4-byte slots per position of its capacity and a 4-byte tag per
/// position stored (32 bits of its key's hash), allocated once. It stores no
/// keys: a caller hashes a key with [`Positions::hash`] (keyed per index, so
/// the slots it selects cannot be predicted from the text), and decides
/// whether the item at a candidate position is the one it looks for by
/// comparing the items themselves. The tag only spares comparisons that
/// cannot succeed, such as of a name with its own prefixes; equal tags or
/// hashes never make two items equal.
struct Positions {
    slots: Vec<u32>,
    tags: Vec<u32>,
    state: std::hash::RandomState,
}

impl Positions {
    fn with_capacity(capacity: usize) -> Result<Positions, String> {
        let length = capacity.checked_mul(2).filter(|_| u32::try_from(capacity).is_ok());
        let Some(length) = length else {
            return Err(format!("an index of {capacity} positions cannot be built"));
        };
        let unallocated = |_| format!("an index of {capacity} positions could not be allocated");
        let mut slots = Vec::new();
        slots.try_reserve_exact(length).map_err(unallocated)?;
        slots.resize(length, 0);
        let mut tags = Vec::new();
        tags.try_reserve_exact(capacity).map_err(unallocated)?;
        Ok(Positions {
            slots,
            tags,
            state: std::hash::RandomState::new(),
        })
    }

    fn hasher(&self) -> std::hash::DefaultHasher {
        use std::hash::BuildHasher as _;
        self.state.build_hasher()
    }

    /// The hash of a key given as its characters.
    fn hash(&self, characters: &mut dyn Iterator<Item = char>) -> u64 {
        let mut hasher = self.hasher();
        for character in characters {
            hasher.write_u32(character as u32);
        }
        hasher.finish()
    }

    /// The first position stored under `hash` for which `matches` holds;
    /// `matches` is asked only of a position stored with the same tag.
    fn find(&self, hash: u64, mut matches: impl FnMut(usize) -> bool) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let mut slot = (hash % self.slots.len() as u64) as usize;
        loop {
            match self.slots[slot] {
                0 => return None,
                stored => {
                    let position = stored as usize - 1;
                    if self.tags[position] == hash as u32 && matches(position) {
                        return Some(position);
                    }
                }
            }
            slot = (slot + 1) % self.slots.len();
        }
    }

    /// Stores the next position, `position`, under `hash`; at most the
    /// capacity's positions, in order from 0.
    fn insert(&mut self, hash: u64, position: usize) {
        debug_assert_eq!(position, self.tags.len(), "positions are stored in order");
        let mut slot = (hash % self.slots.len() as u64) as usize;
        while self.slots[slot] != 0 {
            slot = (slot + 1) % self.slots.len();
        }
        self.slots[slot] = position as u32 + 1;
        self.tags.push(hash as u32);
    }
}

/// An archive member name as the existing Archive writer admits one: not
/// empty, not absolute, no drive prefix, control character or backslash
/// (which CreatorCrate's Archive reader refuses), and no empty, `.` or `..`
/// component. It is bounded by what `container` can record and, for a comic,
/// by what the comic readers open, not by the filesystem path limits. A name
/// outside a limit is refused, never shortened.
fn check_member_name(name: &str, container: Container) -> Result<(), String> {
    if let Some(limit) = container.name_limit()
        && name.len() > limit
    {
        return Err(format!(
            "an entry name of {} bytes exceeds the {limit}-byte limit of a .{} archive",
            name.len(),
            container.extension()
        ));
    }
    if container.comic() {
        let units = name.encode_utf16().count();
        if units > COMIC_NAME_UNITS {
            return Err(format!(
                "an entry name of {units} UTF-16 code units exceeds the {COMIC_NAME_UNITS} the comic reader opens in a .{} archive",
                container.extension()
            ));
        }
    }
    let invalid = |reason: &str| Err(format!("entry name {:?} is invalid: {reason}", specification::shown(name)));
    if name.is_empty() {
        return invalid("it is empty");
    }
    if name.starts_with('/') {
        return invalid("it is absolute");
    }
    if let [drive, b':', ..] = name.as_bytes()
        && drive.is_ascii_alphabetic()
    {
        return invalid("it has a drive prefix");
    }
    if name.chars().any(|c| c.is_control() || c == '\\') {
        return invalid("it contains a control character or backslash");
    }
    if name
        .split('/')
        .any(|component| matches!(component, "" | "." | ".."))
    {
        return invalid("it has an empty, \".\" or \"..\" component");
    }
    Ok(())
}

/// One member of a container input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub size: u64,
}

/// A container input being written in member order.
pub struct ContainerInput<'w> {
    writer: StageWriter<'w>,
    members: Vec<Member>,
    /// Bytes of the member being written.
    pending: u64,
}

/// A container input held between the steps of a resumable job, beyond the
/// borrow of its workspace ([`ContainerInput::hold`]): its partly written
/// stage stays open and owned, and continues only in the workspace that
/// created it ([`HeldContainerInput::attach`]).
pub struct HeldContainerInput {
    writer: HeldStageWriter,
    members: Vec<Member>,
    pending: u64,
}

/// A completed container input.
pub struct PreparedInput {
    stage: Stage,
    members: Vec<Member>,
    payload: u64,
    /// The length of the manifest written, which the encoder is told.
    manifest_bytes: u32,
}

impl<'w> ContainerInput<'w> {
    /// Creates the container input stage `name`. Its size follows from its
    /// members, so only the workspace bounds it.
    pub fn create(workspace: &'w Workspace<'_>, name: &str) -> Result<ContainerInput<'w>, String> {
        Ok(ContainerInput {
            writer: workspace.create_stage(name, u64::MAX).map_err(fs)?,
            members: Vec::new(),
            pending: 0,
        })
    }

    /// Appends bytes of the member being written.
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), FsError> {
        self.writer.write(bytes)?;
        self.pending += bytes.len() as u64;
        Ok(())
    }

    /// Ends the member being written as `name`: its size is everything
    /// written since the previous member ended.
    pub fn end_member(&mut self, name: &str) {
        let size = std::mem::take(&mut self.pending);
        self.members.push(Member {
            name: name.to_owned(),
            size,
        });
    }

    /// Holds the input beyond the borrow of its workspace, between members.
    /// Fails only if the workspace cannot be observed; the incomplete stage
    /// is then left to the workspace.
    pub(crate) fn hold(self) -> Result<HeldContainerInput, FsError> {
        Ok(HeldContainerInput {
            writer: self.writer.hold()?,
            members: self.members,
            pending: self.pending,
        })
    }

    /// Appends the manifest and its length and completes the stage.
    pub fn finish(mut self) -> Result<PreparedInput, String> {
        let manifest = json!({
            "entries": self
                .members
                .iter()
                .map(|member| json!({ "name": member.name, "size": member.size }))
                .collect::<Vec<_>>(),
        })
        .to_string();
        let length = u32::try_from(manifest.len()).map_err(|_| {
            "the archive manifest is longer than its 4-byte length can record".to_owned()
        })?;
        self.writer.write(manifest.as_bytes()).map_err(fs)?;
        self.writer.write(&length.to_be_bytes()).map_err(fs)?;
        let stage = self.writer.finish().map_err(fs)?;
        let payload = self.members.iter().map(|member| member.size).sum();
        Ok(PreparedInput {
            stage,
            members: self.members,
            payload,
            manifest_bytes: length,
        })
    }
}

impl HeldContainerInput {
    /// The input again, written in `workspace`, which must be the workspace
    /// it was held from (`HeldStageWriter::attach`); otherwise it is handed
    /// back unchanged.
    pub(crate) fn attach<'w>(
        self,
        workspace: &'w Workspace<'w>,
    ) -> Result<ContainerInput<'w>, HeldContainerInput> {
        let HeldContainerInput {
            writer,
            members,
            pending,
        } = self;
        match writer.attach(workspace) {
            Ok(writer) => Ok(ContainerInput {
                writer,
                members,
                pending,
            }),
            Err(writer) => Err(HeldContainerInput {
                writer,
                members,
                pending,
            }),
        }
    }
}

/// A container staged by [`encode`]: the closed stage and the SHA-256 of
/// exactly the bytes written to it, computed as they were written.
pub struct Encoded {
    pub stage: Stage,
    pub sha256: [u8; 32],
    pub report: Report,
}

/// Encodes `input` as `container` into the new stage `name` of `workspace`.
/// The caller holds a codec grant until this returns. Each encoded chunk is
/// written to the stage and then hashed, so the digest covers exactly the
/// bytes the completed stage holds; `progress` receives the bytes encoded so
/// far. Returns `None` if a stop was observed once the stages were opened,
/// before the codec starts, or ended the codec; the incomplete stage is then
/// never reported and goes with the workspace.
pub fn encode(
    workspace: &Workspace<'_>,
    codec: &Codec,
    container: Container,
    input: &PreparedInput,
    name: &str,
    stopped: &(dyn Fn() -> bool + Sync),
    mut progress: impl FnMut(u64),
) -> Result<Option<Encoded>, String> {
    let limit = output_limit(&input.members);
    let mut writer = workspace.create_stage(name, limit).map_err(fs)?;
    let file = workspace.open_stage(&input.stage).map_err(fs)?.into_std();
    if stopped() {
        return Ok(None);
    }
    let mut hasher = Sha256::new();
    let mut encoded = 0u64;
    let ran = codec.run_expecting(
        container.encoder(),
        u64::from(input.manifest_bytes),
        file,
        limit,
        &mut |chunk| {
            writer.write(chunk)?;
            hasher.update(chunk);
            encoded += chunk.len() as u64;
            progress(encoded);
            Ok(())
        },
        stopped,
    )?;
    let Ran::Completed(report) = ran else {
        return Ok(None);
    };
    let stage = writer.finish().map_err(fs)?;
    let mut sha256 = [0u8; 32];
    sha256.copy_from_slice(&hasher.finalize());
    Ok(Some(Encoded {
        stage,
        sha256,
        report,
    }))
}

/// Lists the closed ZIP `archive` of `workspace` with the codec, which the
/// caller holds a grant for, and checks the listing against `members`; with
/// `crcs` the codec also decompresses every entry (`zip_verify`) and the
/// CRC-32 and entry metadata are checked too. The codec is told how many
/// entries to expect and refuses an archive that declares another count
/// before it lists any entry. Returns the operation that listed it, or `None`
/// if a stop was observed before the codec started or ended it.
pub fn check_listing(
    workspace: &Workspace<'_>,
    codec: &Codec,
    archive: &Stage,
    members: &[Member],
    crcs: Option<&[u32]>,
    stopped: &(dyn Fn() -> bool + Sync),
) -> Result<Option<Operation>, String> {
    let operation = if crcs.is_some() {
        Operation::ZipVerify
    } else {
        Operation::ZipInspect
    };
    let mut report = Vec::new();
    let file = workspace.open_stage(archive).map_err(fs)?.into_std();
    if stopped() {
        return Ok(None);
    }
    let ran = codec.run_expecting(
        operation,
        members.len() as u64,
        file,
        listing_limit(members),
        &mut |chunk| {
            report.extend_from_slice(chunk);
            Ok(())
        },
        stopped,
    )?;
    let Ran::Completed(_) = ran else {
        return Ok(None);
    };
    check_report(&report, members, crcs)
        .map_err(|e| format!("archive validation failed: {e}"))?;
    Ok(Some(operation))
}

/// Checks the validator's listing against the prepared members.
fn check_report(report: &[u8], members: &[Member], crcs: Option<&[u32]>) -> Result<(), String> {
    let report: Value =
        serde_json::from_slice(report).map_err(|e| format!("the report is not JSON: {e}"))?;
    let entries = report
        .get("entries")
        .and_then(Value::as_array)
        .ok_or("the report lists no entries")?;
    if entries.len() != members.len() {
        return Err(format!(
            "the archive holds {} entries, not {}",
            entries.len(),
            members.len()
        ));
    }
    for (index, (actual, expected)) in entries.iter().zip(members).enumerate() {
        let field = |name: &str| actual.get(name).and_then(Value::as_u64);
        let name = actual.get("name").and_then(Value::as_str);
        if name != Some(expected.name.as_str()) {
            return Err(format!(
                "entry {index} is {name:?}, not {:?}",
                expected.name
            ));
        }
        if field("size") != Some(expected.size) {
            return Err(format!(
                "entry {:?} holds {:?} bytes, not {}",
                expected.name,
                field("size"),
                expected.size
            ));
        }
        if let Some(crcs) = crcs {
            let crc = u64::from(crcs[index]);
            let checks = [
                ("crc32", field("crc32"), Some(crc)),
                ("method", field("method"), Some(DEFLATE)),
                ("mode", field("mode"), Some(ENTRY_MODE)),
            ];
            for (what, actual, expected_value) in checks {
                if actual != expected_value {
                    return Err(format!(
                        "entry {:?} has {what} {actual:?}, not {expected_value:?}",
                        expected.name
                    ));
                }
            }
            let mtime = actual.get("mtime").and_then(Value::as_i64);
            if mtime != Some(ENTRY_MTIME) {
                return Err(format!(
                    "entry {:?} has mtime {mtime:?}, not {ENTRY_MTIME}",
                    expected.name
                ));
            }
        }
    }
    Ok(())
}

/// The member image format of an Archive plan and its settings, as
/// `deriveArchivePlans` (src/services/archive-processing.js) sets them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberFormat {
    Jpeg { quality: u8 },
    Webp { quality: u8, lossless: bool },
    Png,
}

impl MemberFormat {
    /// The renderer options `archive_render` takes.
    fn options(self) -> Value {
        match self {
            MemberFormat::Jpeg { quality } => json!({ "imageFormat": "jpeg", "quality": quality }),
            MemberFormat::Webp { quality, lossless } => {
                json!({ "imageFormat": "webp", "quality": quality, "lossless": lossless })
            }
            MemberFormat::Png => json!({ "imageFormat": "png" }),
        }
    }
}

/// One planned archive: its container, member format, project-relative
/// destination and members in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivePlan {
    pub container: Container,
    pub member: MemberFormat,
    pub path: String,
    /// Each `input` is a source's path beneath the project directory. Empty
    /// for a compact plan, whose members are `derived`.
    pub entries: Vec<ArchiveEntry>,
    /// A compact plan's members, derived from the specification's selected
    /// sources ([`Derived`]); `None` for a plan that lists its entries.
    pub derived: Option<Derived>,
}

impl ArchivePlan {
    /// How many members it has.
    pub fn members(&self) -> usize {
        self.derived.as_ref().map_or(self.entries.len(), Entries::count)
    }

    /// Member `index`: its source's path and its name, derived for a compact
    /// plan as it is needed, never stored.
    pub fn entry(&self, index: usize) -> EntryView<'_> {
        match &self.derived {
            Some(derived) => EntryView {
                input: derived.input(index),
                name: derived.name(index),
            },
            None => EntryView {
                input: &self.entries[index].input,
                name: std::borrow::Cow::Borrowed(&self.entries[index].name),
            },
        }
    }
}

/// The extension a member rendered as `member` is named with, as the existing
/// planner names it (`deriveArchivePlans`: `jpeg` is written `jpg`).
fn member_extension(member: MemberFormat) -> &'static str {
    match member {
        MemberFormat::Jpeg { .. } => "jpg",
        MemberFormat::Webp { .. } => "webp",
        MemberFormat::Png => "png",
    }
}

/// The validated execution-time specification of an `archive_staging` job:
/// `{ "scope": { "project_id", "directory", "archived" }, "archives": [{
/// "format", "image_format", "quality"?, "lossless"?, "path", "entries": [{
/// "source", "name" }] }] }`, built by Node.js with the existing Archive
/// planning functions once the job holds its grants. Rust checks syntax,
/// safety and the plans' own consistency; it never derives names, which the
/// existing planner decides.
#[derive(Debug, PartialEq, Eq)]
pub struct StagingRequest {
    pub project: Project,
    pub plans: Vec<ArchivePlan>,
}

/// Fewer bytes of text than the smallest valid plan of a specification,
/// `{"format":"7z","image_format":"png","path":".7z","entries":[{"source":"x.png","name":"y"}]}`
/// (91 bytes): a format, an image format without settings, a path of a
/// container extension and one entry of a source image. Escaped keys,
/// whitespace and other members only add bytes, so a plan vector allocated
/// for its text's length divided by this holds every plan the text can
/// hold.
const MIN_PLAN_BYTES: usize = 90;
/// The fewest bytes of text an entry is decoded from, before it is
/// validated: `{"source":"","name":""}`.
const MIN_ENTRY_BYTES: usize = 23;

/// Checks `bytes` as JSON ([`json::validate`]) and returns their one value;
/// `None` once a stop was observed.
fn accepted<'a>(bytes: &'a [u8], stopped: &dyn Fn() -> bool) -> Result<Option<Node<'a>>, String> {
    match json::validate(bytes, stopped) {
        Ok(()) => Ok(Some(Node::root(bytes))),
        Err(json::Invalid::Stopped) => Ok(None),
        Err(json::Invalid::Syntax(e)) => Err(format!("the specification is not JSON: {e}")),
        Err(json::Invalid::TooLong) => Err("the specification is too long to decode".to_owned()),
    }
}

/// The value of a decoding that observed no stop, which one that is never
/// stopped always is.
fn unstopped<T>(decoded: Result<Option<T>, String>) -> Result<T, String> {
    decoded?.ok_or_else(|| "the decoding was stopped".to_owned())
}

/// The number of elements of `array`, and whether a stop was observed
/// while counting them.
fn count(array: Node<'_>, stopped: &dyn Fn() -> bool) -> Option<usize> {
    let mut count = 0;
    for _ in array.elements() {
        if count % STOP_INTERVAL == 0 && stopped() {
            return None;
        }
        count += 1;
    }
    Some(count)
}

/// A vector for the elements of `array`, of which each item kept decodes
/// from at least `min_bytes` of its text: allocated once, for the elements
/// or for as many as its text can hold, whichever is fewer.
fn vector_for<T>(array: Node<'_>, elements: usize, min_bytes: usize) -> Result<Vec<T>, String> {
    let mut items = Vec::new();
    items
        .try_reserve_exact(elements.min(array.len() / min_bytes))
        .map_err(|_| format!("a vector of {elements} elements could not be allocated"))?;
    Ok(items)
}

impl StagingRequest {
    /// Parses `bytes` for the job of project grant `grant`, observing no
    /// stop.
    #[cfg(test)]
    pub fn parse(bytes: &[u8], grant: &str) -> Result<StagingRequest, String> {
        unstopped(StagingRequest::decode(bytes, grant, &|| false))
    }

    /// [`StagingRequest::parse`], consulting `stopped` at bounded intervals:
    /// `None` once a stop was observed.
    pub(crate) fn decode(
        bytes: &[u8],
        grant: &str,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Option<StagingRequest>, String> {
        let Some(root) = accepted(bytes, stopped)? else {
            return Ok(None);
        };
        StagingRequest::from_node(root, grant, stopped, false)
    }

    /// The request a specification's accepted text holds, built from the
    /// spans of the text ([`json::Node`]) without a tree of it. With
    /// `compact`, a specification may name its selected sources once
    /// (`"sources": { "ids", "paths" }`), and its plans then derive their
    /// members from them instead of listing `"entries"`.
    fn from_node(
        root: Node<'_>,
        grant: &str,
        stopped: &dyn Fn() -> bool,
        compact: bool,
    ) -> Result<Option<StagingRequest>, String> {
        let [scope, archives, sources, owner] = root.fields(["scope", "archives", "sources", "owner"]);
        let sources = match (sources, owner) {
            (None, None) => None,
            (Some(_), _) if !compact => {
                return Err("this specification lists its entries; \"sources\" is not accepted".to_owned());
            }
            // A staging request lists its entries and carries no owner;
            // its own validation never read the member.
            (None, Some(_)) if !compact => None,
            (None, Some(_)) => return Err("\"owner\" is carried only with \"sources\"".to_owned()),
            (Some(_), None) => return Err("a specification that names its sources requires its \"owner\"".to_owned()),
            (Some(sources), Some(owner)) => {
                let owner = owner
                    .string()
                    .filter(|owner| owner.len() == 64 && owner.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
                    .ok_or("\"owner\" must be 64 lowercase hexadecimal digits")?;
                match decode_sources(sources, String::from(owner), stopped)? {
                    Some(sources) => Some(std::sync::Arc::new(sources)),
                    None => return Ok(None),
                }
            }
        };
        let scope = scope.map(|scope| scope.pruned(&Project::SHAPE));
        let project = Project::parse(scope.as_ref())?;
        if project.grant() != grant {
            return Err(format!(
                "the specification is for project {}, not the job's project {grant:?}",
                project.id
            ));
        }
        if project.archived {
            return Err("archived projects cannot be processed".to_owned());
        }
        let archives = archives
            .filter(Node::is_array)
            .ok_or("the specification requires an \"archives\" array")?;
        let Some(elements) = count(archives, stopped) else {
            return Ok(None);
        };
        let mut plans: Vec<ArchivePlan> = vector_for(archives, elements, MIN_PLAN_BYTES)?;
        // Exact, as the existing planner compares destinations on the Linux
        // hosts the worker runs on: names that differ only by case are
        // distinct there. Whether storage folds them together is for
        // publication to establish at the destination itself.
        let mut destinations = Positions::with_capacity(plans.capacity())?;
        for (index, archive) in archives.elements().enumerate() {
            if index % STOP_INTERVAL == 0 && stopped() {
                return Ok(None);
            }
            let Some(plan) =
                decode_plan(archive, stopped, sources.as_ref()).map_err(|e| format!("archives[{index}]: {e}"))?
            else {
                return Ok(None);
            };
            let hash = destinations.hash(&mut plan.path.chars());
            if let Some(other) = destinations.find(hash, |other| plans[other].path == plan.path) {
                return Err(format!(
                    "archives[{index}]: destination {:?} duplicates archives[{other}]",
                    plan.path
                ));
            }
            if plans.len() == plans.capacity() {
                // `MIN_PLAN_BYTES` bounds the plans a text holds.
                return Err("the specification holds more plans than its size allows".to_owned());
            }
            destinations.insert(hash, plans.len());
            plans.push(plan);
        }
        if sources.is_some() && plans.is_empty() {
            return Err("a specification that names its sources requires at least one archive".to_owned());
        }
        Ok(Some(StagingRequest { project, plans }))
    }

    /// The selected sources of a compact specification, which every plan
    /// shares (a specification has at least one plan); `None` for one whose
    /// plans list their entries. They are held by the plans rather than
    /// beside them, so the request's own value, which the approved
    /// structure capacity counts inline, keeps its width.
    pub fn sources(&self) -> Option<&std::sync::Arc<Sources>> {
        self.plans.first()?.derived.as_ref().map(|derived| &derived.sources)
    }

    /// The paths the request may affect: its destinations. Sources are only
    /// read.
    pub fn affected_paths(&self) -> usize {
        self.plans.len()
    }

    /// What the validated request holds, by the allocation model of
    /// `crate::specification`: its own value and its heap.
    pub fn retained_bytes(&self) -> u64 {
        std::mem::size_of::<StagingRequest>() as u64 + self.heap_bytes()
    }

    /// The heap the validated request holds, by the allocation model of
    /// `crate::specification`.
    pub fn heap_bytes(&self) -> u64 {
        let plans = self.plans.iter().map(|plan| {
            specification::string(&plan.path)
                + specification::vec(&plan.entries)
                + plan
                    .entries
                    .iter()
                    .map(|entry| specification::string(&entry.input) + specification::string(&entry.name))
                    .sum::<u64>()
        });
        // Shared by every compact plan: counted once, with its shared
        // allocation's two counts.
        let sources = self.sources().map_or(0, |sources| {
            specification::allocation((2 * std::mem::size_of::<usize>() + std::mem::size_of::<Sources>()) as u64)
                + sources.heap_bytes()
        });
        specification::string(&self.project.directory)
            + specification::vec(&self.plans)
            + plans.sum::<u64>()
            + sources
    }
}

/// The fewest bytes of text one selected source of a compact specification
/// is decoded from: its id's one digit and separator, and its quoted path
/// of at least five bytes (`a.png`) and separator.
const MIN_SOURCE_BYTES: usize = 10;

/// The selected sources of a compact specification, `{ "ids": [...],
/// "paths": [...] }`: as many positive integer ids, each named once, as
/// relative paths of supported source images; `None` once a stop was
/// observed. Storage is allocated once, from the text's size.
fn decode_sources(sources: Node<'_>, owner: String, stopped: &dyn Fn() -> bool) -> Result<Option<Sources>, String> {
    let [ids, paths] = sources.fields(["ids", "paths"]);
    let (Some(ids), Some(paths)) = (ids.filter(Node::is_array), paths.filter(Node::is_array)) else {
        return Err("\"sources\" requires \"ids\" and \"paths\" arrays".to_owned());
    };
    let (Some(count), Some(paths_count)) = (count(ids, stopped), count(paths, stopped)) else {
        return Ok(None);
    };
    if count != paths_count {
        return Err(format!("\"sources\" has {count} ids and {paths_count} paths"));
    }
    if count == 0 {
        return Err("an archive needs at least one source".to_owned());
    }
    let bound = count.min(sources.len() / MIN_SOURCE_BYTES + 1);
    let mut kept_ids: Vec<i64> = Vec::new();
    let mut ends: Vec<u32> = Vec::new();
    kept_ids
        .try_reserve_exact(bound)
        .and_then(|()| ends.try_reserve_exact(bound))
        .map_err(|_| format!("the {count} sources could not be allocated"))?;
    let mut text = String::new();
    text.try_reserve_exact(paths.len())
        .map_err(|_| "the source paths could not be allocated".to_owned())?;
    let mut seen = Positions::with_capacity(bound)?;
    for (index, (id, path)) in ids.elements().zip(paths.elements()).enumerate() {
        if index % STOP_INTERVAL == 0 && stopped() {
            return Ok(None);
        }
        let id = id
            .value()
            .as_i64()
            .filter(|id| (1..=9_007_199_254_740_991).contains(id))
            .ok_or_else(|| format!("sources.ids[{index}] must be an asset id from 1 to 2^53-1"))?;
        let path = path.string().ok_or_else(|| format!("sources.paths[{index}] must be a string"))?;
        workspace::relative_path(&path).map_err(|e| format!("sources.paths[{index}]: {e}"))?;
        source_extension(&path)?;
        if kept_ids.len() == kept_ids.capacity() || text.len() + path.len() > text.capacity() {
            return Err("the specification holds more sources than its size allows".to_owned());
        }
        let hash = seen.hash(&mut id.to_string().chars());
        if seen.find(hash, |other| kept_ids[other] == id).is_some() {
            return Err(format!("sources.ids[{index}]: asset {id} is selected twice"));
        }
        seen.insert(hash, kept_ids.len());
        text.push_str(&path);
        let end = u32::try_from(text.len()).map_err(|_| "the source paths are too long".to_owned())?;
        kept_ids.push(id);
        ends.push(end);
    }
    drop(seen);
    Ok(Some(Sources {
        ids: kept_ids,
        paths: text,
        ends,
        owner,
    }))
}

/// One plan of accepted specification text, decoded and validated exactly as
/// its members are read from a parsed tree; `None` once a stop was
/// observed.
fn decode_plan(
    plan: Node<'_>,
    stopped: &dyn Fn() -> bool,
    sources: Option<&std::sync::Arc<Sources>>,
) -> Result<Option<ArchivePlan>, String> {
    let [format, image_format, quality, lossless, path, entries] =
        plan.fields(["format", "image_format", "quality", "lossless", "path", "entries"]);
    let text = |field: Option<Node<'_>>, name: &str| {
        field
            .and_then(|field| field.string())
            .ok_or_else(|| format!("requires a string {name:?}"))
    };
    let container = Container::parse(&text(format, "format")?)?;
    let setting = || {
        quality
            .and_then(|quality| quality.value().as_u64())
            .filter(|quality| (1..=100).contains(quality))
            .map(|quality| quality as u8)
            .ok_or("requires an integer \"quality\" from 1 to 100")
    };
    let member = match text(image_format, "image_format")?.as_str() {
        "jpeg" if lossless.is_none() => MemberFormat::Jpeg {
            quality: setting()?,
        },
        "webp" => MemberFormat::Webp {
            quality: setting()?,
            lossless: lossless
                .and_then(|lossless| lossless.value().as_bool())
                .ok_or("a WebP plan requires a boolean \"lossless\"")?,
        },
        "png" if quality.is_none() && lossless.is_none() => MemberFormat::Png,
        "jpeg" | "png" => {
            return Err("has settings its image format does not take".to_owned());
        }
        other => return Err(format!("unsupported image format {:?}", specification::shown(other))),
    };
    let path = text(path, "path")?;
    // A destination is a path of the project that publication creates and
    // recovery records, so the shared relative-path rules apply to it.
    workspace::relative_path(&path).map_err(|e| format!("destination: {e}"))?;
    if path.rsplit_once('.').map(|(_, extension)| extension) != Some(container.extension()) {
        return Err(format!(
            "destination {path:?} does not end in .{}",
            container.extension()
        ));
    }
    if let Some(sources) = sources {
        if entries.is_some() {
            return Err("a plan of a specification that names its sources lists no \"entries\"".to_owned());
        }
        let derived = Derived {
            sources: std::sync::Arc::clone(sources),
            extension: member_extension(member),
        };
        if !check_entries(&derived, container, stopped)? {
            return Ok(None);
        }
        return Ok(Some(ArchivePlan {
            container,
            member,
            path,
            entries: Vec::new(),
            derived: Some(derived),
        }));
    }
    let Some(entries) = entries.filter(Node::is_array) else {
        return Err("requires an \"entries\" array".to_owned());
    };
    let Some(elements) = count(entries, stopped) else {
        return Ok(None);
    };
    if elements == 0 {
        return Err("an archive needs at least one entry".to_owned());
    }
    let mut decoded: Vec<ArchiveEntry> = vector_for(entries, elements, MIN_ENTRY_BYTES)?;
    for (index, entry) in entries.elements().enumerate() {
        if index % STOP_INTERVAL == 0 && stopped() {
            return Ok(None);
        }
        let [input, name] = entry.fields(["source", "name"]);
        let (Some(input), Some(name)) = (input.and_then(|input| input.string()), name.and_then(|name| name.string()))
        else {
            return Err("each entry requires a string \"source\" and \"name\"".to_owned());
        };
        if decoded.len() == decoded.capacity() {
            // `MIN_ENTRY_BYTES` bounds the entries a text holds.
            return Err("the plan holds more entries than its size allows".to_owned());
        }
        decoded.push(ArchiveEntry { input, name });
    }
    if !check_entries(decoded.as_slice(), container, stopped)? {
        return Ok(None);
    }
    for entry in &decoded {
        source_extension(&entry.input)?;
    }
    Ok(Some(ArchivePlan {
        container,
        member,
        path,
        entries: decoded,
        derived: None,
    }))
}

/// The lower-case extension of a source's file name, which selects the
/// renderer's decoder as `deriveExtensionFromFilename` does in production.
fn source_extension(path: &str) -> Result<String, String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    if let Some(dot) = name.rfind('.').filter(|dot| *dot > 0) {
        let extension = name[dot + 1..].to_lowercase();
        if SOURCE_EXTENSIONS.contains(&extension.as_str()) {
            return Ok(extension);
        }
    }
    Err(format!(
        "source {path:?} is not a supported Archive source image"
    ))
}

/// A staged archive and what its publication needs of it.
#[derive(Debug)]
pub struct StagedArchive {
    pub path: String,
    pub stage: Stage,
    /// The SHA-256 of the stage's bytes, computed while they were written.
    pub sha256: [u8; 32],
}

/// The synchronous staging loop of the outgoing `archive_create` body
/// ([`Stager`]), kept for the tests as the reference the continuation
/// stagings are compared with.
///
/// Stages every plan, in order, each in its own workspace of `workspaces`,
/// which holds one per plan, so that each staged archive can be published
/// or replace an incumbent on its own. Each member's source is
/// read through `sources`, rendered with the plan's member format and
/// appended to the plan's container input, which is then encoded and, for
/// ZIP and CBZ, listed and checked. A render input and a container input are
/// discarded once used. Returns `None` once a stop was observed; a stop is
/// checked before each member's source is opened and, once a codec run's
/// files are open, immediately before it starts, so a stop accepted between
/// steps starts no further read or codec work, but a filesystem operation
/// already under way finishes first. Otherwise every planned
/// archive is staged when this returns, so nothing can follow for only part
/// of a batch. Sources are only read.
#[cfg(test)]
pub fn stage_archives(
    sources: &ContainedRoot,
    workspaces: &[Workspace<'_>],
    codec: &Codec,
    plans: &[ArchivePlan],
    execution: &Execution,
) -> Result<Option<Vec<StagedArchive>>, String> {
    if workspaces.len() != plans.len() {
        return Err(format!(
            "{} workspaces were given for {} plans",
            workspaces.len(),
            plans.len()
        ));
    }
    let mut progress = Progress::of(plans.iter());
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let mut staged = Vec::with_capacity(plans.len());
    for (index, (plan, workspace)) in plans.iter().zip(workspaces).enumerate() {
        let stager = Stager {
            sources,
            codec,
            execution,
        };
        let Some(archive) = stager.stage(index, plan, workspace, &mut buffer, &mut progress)? else {
            return Ok(None);
        };
        staged.push(archive);
    }
    Ok(Some(staged))
}

/// The staging progress of a batch: one unit per member and one per
/// container of the plans being staged.
struct Progress {
    done: u64,
    total: u64,
}

impl Progress {
    fn of<'p>(plans: impl Iterator<Item = &'p ArchivePlan>) -> Progress {
        Progress {
            done: 0,
            total: plans.map(|plan| plan.members() as u64 + 1).sum(),
        }
    }

    fn advance(&mut self, execution: &Execution) {
        self.done += 1;
        execution.progress(self.done, self.total);
    }
}

/// Where a batch's plans are staged from: their sources, the codec and the
/// job.
struct Stager<'a, 'e> {
    sources: &'a ContainedRoot,
    codec: &'a Codec,
    execution: &'a Execution<'e>,
}

impl Stager<'_, '_> {
    /// Stages the plan numbered `index` in `workspace`, which holds nothing
    /// of another plan, as [`stage_archives`] describes. `None` once a stop
    /// was observed. On a failure, what the plan wrote stays in `workspace`.
    fn stage(
        &self,
        index: usize,
        plan: &ArchivePlan,
        workspace: &Workspace<'_>,
        buffer: &mut [u8],
        progress: &mut Progress,
    ) -> Result<Option<StagedArchive>, String> {
        let (codec, execution) = (self.codec, self.execution);
        let stopped = || execution.stop_requested();
        let mut input = ContainerInput::create(workspace, &format!("input-{index}"))?;
        for n in 0..plan.members() {
            if execution.stop_requested() {
                return Ok(None);
            }
            let entry = plan.entry(n);
            let render = Render {
                sources: self.sources,
                workspace,
                codec,
                member: plan.member,
                stage: format!("render-{index}-{n}"),
            };
            if render.member(entry.input, &mut input, buffer, execution)?.is_none() {
                return Ok(None);
            }
            input.end_member(&entry.name);
            progress.advance(execution);
        }
        let prepared = input.finish()?;
        // Held until both codec runs have been reaped.
        let Some(_grant) = execution.codec_grant() else {
            return Ok(None);
        };
        let Some(encoded) =
            encode_plan(workspace, codec, plan.container, &prepared, index, &stopped)?
        else {
            return Ok(None);
        };
        // Nonessential: whatever stays goes with the workspace.
        let _ = workspace.discard(prepared.stage);
        progress.advance(execution);
        Ok(Some(StagedArchive {
            path: plan.path.clone(),
            stage: encoded.stage,
            sha256: encoded.sha256,
        }))
    }
}

/// Encodes the completed container input `prepared` of the plan numbered
/// `index` as `container` into its stage `archive-<index>.<extension>` of
/// `workspace` and, for ZIP and CBZ, lists and checks it, as one codec unit's
/// work: the caller holds the unit until this returns. `None` if a stop was
/// observed before a codec run started or ended one.
fn encode_plan(
    workspace: &Workspace<'_>,
    codec: &Codec,
    container: Container,
    prepared: &PreparedInput,
    index: usize,
    stopped: &(dyn Fn() -> bool + Sync),
) -> Result<Option<Encoded>, String> {
    let name = format!("archive-{index}.{}", container.extension());
    let Some(encoded) = encode(workspace, codec, container, prepared, &name, stopped, |_| {})?
    else {
        return Ok(None);
    };
    if container.listed() {
        let listed = check_listing(
            workspace,
            codec,
            &encoded.stage,
            &prepared.members,
            None,
            stopped,
        )?;
        if listed.is_none() {
            return Ok(None);
        }
    }
    Ok(Some(encoded))
}

/// How one member of a plan is rendered: where its source is read from, the
/// workspace and the name of its render input stage, the codec and the
/// plan's member format.
struct Render<'a, 'w> {
    sources: &'a ContainedRoot,
    workspace: &'a Workspace<'w>,
    codec: &'a Codec,
    member: MemberFormat,
    stage: String,
}

impl Render<'_, '_> {
    /// Renders the source of `entry` into the member being written to
    /// `input`: the source is streamed through `buffer` into the render
    /// input stage, framed as `archive_render` takes it, and only then is the
    /// codec requested. Returns the member's size, or `None` once a stop was
    /// observed.
    fn member(
        &self,
        source: &str,
        input: &mut ContainerInput<'_>,
        buffer: &mut [u8],
        execution: &Execution,
    ) -> Result<Option<u64>, String> {
        let Some(framed) = self.frame(source, buffer, execution)? else {
            return Ok(None);
        };
        let Some(_grant) = execution.codec_grant() else {
            return Ok(None);
        };
        self.render(source, framed, input, execution)
    }

    /// The filesystem half of [`Render::member`]: streams the source of
    /// `entry` through `buffer` into the render input stage, framed as
    /// `archive_render` takes it. No codec is involved. `None` once a stop
    /// was observed.
    fn frame(
        &self,
        input: &str,
        buffer: &mut [u8],
        execution: &Execution,
    ) -> Result<Option<Stage>, String> {
        let workspace = self.workspace;
        // As the existing Archive reads its sources: a symbolic link at any
        // component is refused, even one that stays inside the project.
        let mut source = self
            .sources
            .open_regular_file_nofollow(input)
            .map_err(fs)?;
        let len = source.len();
        let header = json!({
            "parts": [len],
            "sourceExtension": source_extension(input)?,
            "options": self.member.options(),
        })
        .to_string();
        let mut writer = workspace
            .create_stage(&self.stage, len + header.len() as u64 + 4)
            .map_err(fs)?;
        let streamed = workspace::stream(&mut source, input, len, buffer, |chunk| {
            writer.write(chunk)?;
            Ok(if execution.stop_requested() {
                Flow::Stop
            } else {
                Flow::Continue
            })
        })
        .map_err(fs)?;
        if streamed.stopped {
            return Ok(None);
        }
        if streamed.bytes != len {
            return Err(format!(
                "input {input} ended after {} of the {len} bytes it had when opened",
                streamed.bytes
            ));
        }
        drop(source);
        writer.write(header.as_bytes()).map_err(fs)?;
        writer
            .write(&(header.len() as u32).to_be_bytes())
            .map_err(fs)?;
        writer.finish().map(Some).map_err(fs)
    }

    /// The codec half of [`Render::member`]: renders the framed source
    /// `framed` of `entry` into the member being written to `input`, under a
    /// codec unit the caller holds until this returns, and discards the
    /// framed source. Returns the member's size, or `None` once a stop was
    /// observed.
    fn render(
        &self,
        source: &str,
        framed: Stage,
        input: &mut ContainerInput<'_>,
        execution: &Execution,
    ) -> Result<Option<u64>, String> {
        let workspace = self.workspace;
        let stopped = || execution.stop_requested();
        let file = workspace.open_stage(&framed).map_err(fs)?.into_std();
        if stopped() {
            return Ok(None);
        }
        // A rendition has no bound of its own beyond the storage.
        let ran = self.codec.run(
            Operation::ArchiveRender,
            file,
            u64::MAX,
            &mut |chunk| input.write(chunk),
            &stopped,
        )?;
        let Ran::Completed(report) = ran else {
            return Ok(None);
        };
        // As production refuses an empty member before it stages the archive.
        if report.output_bytes == 0 {
            return Err(format!("the Archive renderer returned no bytes for {source}"));
        }
        // Nonessential: whatever stays goes with the workspace.
        let _ = workspace.discard(framed);
        Ok(Some(report.output_bytes))
    }
}

/// The publication of plan `index` of an `archive_create` specification,
/// which must authorize an Archive; `None` once a stop was observed.
fn archive_publication(
    index: usize,
    archive: Node<'_>,
    plan: &ArchivePlan,
    stopped: &dyn Fn() -> bool,
) -> Result<Option<generated::Publication>, String> {
    if index % STOP_INTERVAL == 0 && stopped() {
        return Ok(None);
    }
    let Some(publication) = generated::Publication::decode(archive, &plan.path, stopped)
        .map_err(|e| format!("archives[{index}]: {e}"))?
    else {
        return Ok(None);
    };
    match &publication.authorization {
        generated::Authorization::Archive(_) => Ok(Some(publication)),
        generated::Authorization::Watermark(_) => Err(format!("archives[{index}]: \"authorization\" is not an Archive's")),
    }
}

/// What a durable Archive operation is called where it is recorded and
/// reported.
pub(crate) const CREATE: generated::Kind = generated::Kind {
    label: "Archive",
    operation: "archive_create",
    output: "archive",
    outputs: "archives",
};

/// The validated execution-time specification of an `archive_create` job:
/// that of `archive_staging` ([`StagingRequest`]), with an operation-level
/// `"registration"` object and, on every plan, a `"registration"` object and
/// optionally `"incumbent": { "sha256" }`, the replacement authorization of
/// [`generated::Incumbent`] ([`generated::Publication`]).
#[derive(Debug, PartialEq, Eq)]
pub struct CreateRequest {
    pub staging: StagingRequest,
    pub registration: generated::Context,
    /// One per plan, in plan order.
    pub publications: Vec<generated::Publication>,
}

impl CreateRequest {
    /// Parses `bytes` for the job of project grant `grant`.
    pub fn parse(bytes: &[u8], grant: &str) -> Result<CreateRequest, String> {
        unstopped(CreateRequest::decode(bytes, grant, &|| false))
    }

    /// [`CreateRequest::parse`], consulting `stopped` at bounded intervals:
    /// `None` once a stop was observed. The whole staging request is
    /// validated first, then the operation's context, then every plan's
    /// publication, so the first error found is the one a tree's validation
    /// reports. The publications are validated once before their vector is
    /// allocated and decoded again into it, so it is allocated only for
    /// plans that each hold a valid publication.
    pub(crate) fn decode(
        bytes: &[u8],
        grant: &str,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Option<CreateRequest>, String> {
        let Some(root) = accepted(bytes, stopped)? else {
            return Ok(None);
        };
        let Some(staging) = StagingRequest::from_node(root, grant, stopped, true)? else {
            return Ok(None);
        };
        let [registration, archives] = root.fields(["registration", "archives"]);
        let Some(registration) =
            generated::Context::decode(registration, generated::MAX_OPERATION_CONTEXT_BYTES, stopped)
                .map_err(|e| format!("\"registration\" {e}"))?
        else {
            return Ok(None);
        };
        let Some(archives) = archives else {
            return Err("the specification requires an \"archives\" array".to_owned());
        };
        for (index, (archive, plan)) in archives.elements().zip(&staging.plans).enumerate() {
            if archive_publication(index, archive, plan, stopped)?.is_none() {
                return Ok(None);
            }
        }
        let mut publications = Vec::new();
        publications
            .try_reserve_exact(staging.plans.len())
            .map_err(|_| "the publications could not be allocated".to_owned())?;
        for (index, (archive, plan)) in archives.elements().zip(&staging.plans).enumerate() {
            let Some(decoded) = archive_publication(index, archive, plan, stopped)? else {
                return Ok(None);
            };
            publications.push(decoded);
        }
        Ok(Some(CreateRequest {
            staging,
            registration,
            publications,
        }))
    }

    /// The project directory ownership token the operation was submitted
    /// under (EA-16R), carried with a compact specification's selected
    /// sources ([`Sources::owner`]); `None` for one that lists its entries.
    pub fn owner(&self) -> Option<&str> {
        self.staging.sources().map(|sources| sources.owner())
    }

    /// What the validated request holds, by the allocation model of
    /// `crate::specification`: its own value and its heap.
    pub fn retained_bytes(&self) -> u64 {
        let publications = self.publications.iter().map(|publication| publication.heap_bytes());
        std::mem::size_of::<CreateRequest>() as u64
            + self.staging.heap_bytes()
            + self.registration.heap_bytes()
            + specification::vec(&self.publications)
            + publications.sum::<u64>()
    }
}

/// Runs an `archive_create` job of project grant `grant`: Archive as one
/// durable native operation ([`generated::create`]).
///
/// The specification delivered at the gate is validated against the paths it
/// declared, and the composition's scope grant of its project taken. Inside
/// the operation's private directory, the batch's inexpensive validation
/// runs before anything is rendered ([`generated::eligible`]): a destination
/// that is neither free nor a regular file the application authorized
/// replacing refuses only its own archive, which is not rendered. Every
/// other plan is then staged in its own workspace of that directory
/// ([`stage_for_publication`]): sources are only read, through the no-follow
/// open of the member that needs them, so a missing, linked or unreadable
/// member fails only the archive it belongs to, and each archive's
/// SHA-256 is computed while its stage is written, and a plan whose staging
/// fails is that archive's failure alone. Every staged archive is then
/// published or replaced, registered and cleaned up as
/// [`generated::create`] describes: a destination's missing directories are
/// created only once its publication is admitted, and an incumbent is
/// replaced only if it holds the recorded bytes when it is captured, read
/// once there.
///
/// The job retains a [`generated::CreateOutcome`] once staging completed,
/// whatever it settles as, an error after the intent was recorded included.
/// Its settlement follows from what it established ([`generated::settle`]):
/// once every archive was published and registered, the job succeeds, even if a stop arrives or a later step, its cleanup pass, its
/// bookkeeping or the closing of its database connection, fails; that error
/// is reported to diagnostics and left to recovery. Otherwise it fails on
/// such an error, if an archive was refused or its outcome is uncertain, or
/// if the registration of what was published did not commit. A stop leaves
/// the archives it reached before their publication, or their registration
/// round before its presentation, unapplied and settles the job as
/// cancelled.
pub fn run_create(
    composition: &Composition,
    codec: &Codec,
    grant: &str,
    execution: &Execution,
) -> Result<(), String> {
    let specification = execution
        .specification()
        .ok_or("the job received no specification")?;
    let request = CreateRequest::parse(&specification.bytes, grant)?;
    // Only the resumable staging revalidates a compact specification's
    // original authorization at execution (EA-16R); this body never does.
    if request.staging.sources().is_some() {
        return Err("a specification that names its sources is executed only by the resumable staging".to_owned());
    }
    let affected = request.staging.affected_paths();
    if affected > specification.declared.paths {
        return Err(format!(
            "the specification affects {affected} paths, more than the {} it declared",
            specification.declared.paths
        ));
    }
    drop(specification);
    let scope =
        composition.project_scope(&request.staging.project, STAGING_WORKSPACE_BYTES)?;
    let mut store = composition.store()?;
    let publications: Vec<&generated::Publication> = request.publications.iter().collect();
    let result = generated::create(
        &mut store,
        &scope,
        &CREATE,
        &request.registration,
        &publications,
        execution,
        |dir| stage_for_publication(&scope, dir, codec, &request, execution),
    );
    generated::settle(execution, store, result)
}

/// Runs the batch's inexpensive validation ([`generated::eligible`]), then
/// stages every plan whose destination it did not refuse, each in its own
/// workspace of the area of `dir`. A plan whose staging fails is that
/// archive's failure alone ([`generated::Unstaged`]): its workspace is
/// removed with what it wrote, and the other plans go on. `None` once a stop
/// was observed. Nothing public changes.
fn stage_for_publication<'d>(
    scope: &durable::Scope,
    dir: &'d OperationDir<'_>,
    codec: &Codec,
    request: &CreateRequest,
    execution: &Execution,
) -> Result<Option<Vec<Result<generated::Output<'d>, generated::Unstaged>>>, String> {
    let plans = &request.staging.plans;
    let Some(destinations) = generated::eligible(
        scope.root(),
        &CREATE,
        plans
            .iter()
            .zip(&request.publications)
            .map(|(plan, publication)| (plan.path.as_str(), publication.incumbent.as_ref())),
        execution,
    )?
    else {
        return Ok(None);
    };
    let mut progress = Progress::of(
        plans
            .iter()
            .zip(&destinations)
            .filter(|(_, destination)| destination.is_ok())
            .map(|(plan, _)| plan),
    );
    let stager = Stager {
        sources: scope.root(),
        codec,
        execution,
    };
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let mut outputs = Vec::with_capacity(plans.len());
    for (index, (plan, destination)) in plans.iter().zip(destinations).enumerate() {
        let destination = match destination {
            Ok(destination) => destination,
            Err(refused) => {
                outputs.push(Err(refused));
                continue;
            }
        };
        if execution.stop_requested() {
            return Ok(None);
        }
        let workspace = match dir.area().create() {
            Ok(workspace) => workspace,
            Err(error) => {
                outputs.push(Err(generated::Unstaged::failed(&plan.path, error.to_string())));
                continue;
            }
        };
        match stager.stage(index, plan, &workspace, &mut buffer, &mut progress) {
            Ok(Some(archive)) => outputs.push(Ok(generated::Output {
                path: archive.path,
                stage: archive.stage,
                sha256: archive.sha256,
                destination,
                workspace: Some(workspace),
            })),
            Ok(None) => return Ok(None),
            Err(error) => {
                // The plan's own workspace holds only what it wrote, inside
                // the operation directory its marker binds to the operation:
                // if it cannot be removed, it stays there as harmless
                // private residue, which keeps the directory and settles the
                // operation `resolved_with_residue`, so it protects no public
                // path and does not fail the archives independent of it.
                // A workspace that moved away or whose location is unknown
                // is not accounted for: the area refuses new workspaces, and
                // the batch fails as before.
                let error = match workspace.remove() {
                    Ok(()) => error,
                    Err(cleanup) if dir.area().residue().is_none() => {
                        format!("{error}; its private staging is left as residue: {cleanup}")
                    }
                    Err(cleanup) => {
                        return Err(format!(
                            "archive {:?}: {error}; its private staging could not be accounted for: {cleanup}",
                            plan.path
                        ));
                    }
                };
                outputs.push(Err(generated::Unstaged::failed(&plan.path, error)));
            }
        }
    }
    Ok((!execution.stop_requested()).then_some(outputs))
}

/// A validated qualification `archive` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveJob {
    container: Container,
    entries: Vec<ArchiveEntry>,
    verify: bool,
}

impl ArchiveJob {
    /// Syntax checks only ([`check_entries`]); inputs are opened in the
    /// execution lane. The qualification workload keeps its bounds and its
    /// ZIP containers, whose listing it validates.
    pub fn new(
        container: Container,
        entries: Vec<ArchiveEntry>,
        verify: bool,
    ) -> Result<ArchiveJob, String> {
        if !container.listed() {
            return Err(format!(
                "archive format \"{}\" is not supported by the archive qualification workload",
                container.extension()
            ));
        }
        if entries.is_empty() || entries.len() > MAX_ENTRIES {
            return Err(format!("an archive needs 1 to {MAX_ENTRIES} entries"));
        }
        check_entries(entries.as_slice(), container, &|| false)?;
        Ok(ArchiveJob {
            container,
            entries,
            verify,
        })
    }
}

/// Runs a qualification `archive` job. A stop is observed between input
/// chunks, while waiting for the codec, and by the codec supervision. The
/// workspace is removed after every handle in it is closed and the codec is
/// reaped; a cleanup failure is returned as an error, which settles the job
/// as failed even after a stop.
pub fn archive(
    staging: &Staging,
    codec: &Codec,
    request: &ArchiveJob,
    execution: &Execution,
) -> Result<(), String> {
    let workspace = staging.workspaces.create().map_err(|e| e.to_string())?;
    let outcome = archive_in(staging, codec, request, &workspace, execution);
    let used = workspace.used();
    match (outcome, workspace.remove()) {
        (Ok(()), Ok(())) => {
            let _ = writeln!(
                std::io::stderr(),
                "creatorcrate-native-worker: archive: {used} workspace bytes written; workspace removed"
            );
            Ok(())
        }
        (Err(e), Ok(())) => Err(e),
        (Ok(()), Err(cleanup)) => Err(format!("archive ended, but cleanup failed: {cleanup}")),
        (Err(e), Err(cleanup)) => Err(format!("{e}; cleanup failed: {cleanup}")),
    }
}

fn archive_in(
    staging: &Staging,
    codec: &Codec,
    request: &ArchiveJob,
    workspace: &Workspace,
    execution: &Execution,
) -> Result<(), String> {
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let Some((prepared, crcs)) = prepare(staging, request, workspace, &mut buffer, execution)?
    else {
        return Ok(());
    };
    drop(buffer);
    let stopped = || execution.stop_requested();
    // Held until both codec runs have been reaped.
    let Some(_grant) = execution.codec_grant() else {
        return Ok(());
    };

    let payload = prepared.payload;
    let total = 2 * payload;
    let name = format!("archive.{}", request.container.extension());
    // Encoded bytes stand in for input consumed, which only the codec sees;
    // capped so progress stays below its total until validated.
    let progress = |encoded: u64| {
        execution.progress(payload + encoded.min(payload.saturating_sub(1)), total);
    };
    let Some(encoded) = encode(
        workspace,
        codec,
        request.container,
        &prepared,
        &name,
        &stopped,
        progress,
    )?
    else {
        return Ok(());
    };
    if execution.stop_requested() {
        return Ok(());
    }
    let crcs = request.verify.then_some(crcs.as_slice());
    let Some(operation) = check_listing(
        workspace,
        codec,
        &encoded.stage,
        &prepared.members,
        crcs,
        &stopped,
    )?
    else {
        return Ok(());
    };
    execution.progress(total, total);
    let _ = writeln!(
        std::io::stderr(),
        "creatorcrate-native-worker: archive: {} entries, {} payload bytes prepared, {} archive bytes encoded and validated ({}), sha256 {}, codec peak rss {}",
        request.entries.len(),
        payload,
        encoded.stage.len(),
        operation.name(),
        hex(&encoded.sha256),
        encoded
            .report
            .peak_rss_kib
            .map_or("unavailable".to_owned(), |kib| format!("{kib} kB")),
    );
    Ok(())
}

/// Spools every input, in request order, into the container input. Returns
/// `None` if a stop was observed. The CRC-32 of each input is computed only
/// for `verify`.
fn prepare(
    staging: &Staging,
    request: &ArchiveJob,
    workspace: &Workspace,
    buffer: &mut [u8],
    execution: &Execution,
) -> Result<Option<(PreparedInput, Vec<u32>)>, String> {
    let mut input = ContainerInput::create(workspace, "prepared")?;
    let mut crcs = Vec::new();
    let mut payload = 0u64;
    for entry in &request.entries {
        let mut source = staging.inputs.open_regular_file(&entry.input).map_err(fs)?;
        let len = source.len();
        if len > staging.limits.input_bytes {
            return Err(format!(
                "input {} is {len} bytes, above the {}-byte limit",
                entry.input, staging.limits.input_bytes
            ));
        }
        if payload + len > PAYLOAD_BYTES {
            return Err(format!(
                "archive inputs exceed the {PAYLOAD_BYTES}-byte payload limit at {}",
                entry.input
            ));
        }
        let base = payload;
        payload += len;
        // The total grows as inputs are opened: their sizes are not known
        // before.
        let total = 2 * payload;
        let mut crc = Crc32::new();
        let mut done = 0u64;
        let streamed = workspace::stream(&mut source, &entry.input, len, buffer, |chunk| {
            input.write(chunk)?;
            if request.verify {
                crc.update(chunk);
            }
            done += chunk.len() as u64;
            execution.progress(base + done, total);
            Ok(if execution.stop_requested() {
                Flow::Stop
            } else {
                Flow::Continue
            })
        })
        .map_err(fs)?;
        if streamed.stopped {
            return Ok(None);
        }
        if streamed.bytes != len {
            return Err(format!(
                "input {} ended after {} of the {len} bytes it had when opened",
                entry.input, streamed.bytes
            ));
        }
        input.end_member(&entry.name);
        if request.verify {
            crcs.push(crc.finish());
        }
        if execution.stop_requested() {
            return Ok(None);
        }
    }
    Ok(Some((input.finish()?, crcs)))
}

fn fs(error: FsError) -> String {
    error.to_string()
}

/// CRC-32 (IEEE), the checksum ZIP stores per entry.
struct Crc32(u32);

impl Crc32 {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut n = 0;
        while n < 256 {
            let mut c = n as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                k += 1;
            }
            table[n] = c;
            n += 1;
        }
        table
    };

    fn new() -> Crc32 {
        Crc32(!0)
    }

    fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = Self::TABLE[((self.0 ^ u32::from(byte)) & 0xff) as usize] ^ (self.0 >> 8);
        }
    }

    fn finish(&self) -> u32 {
        !self.0
    }
}

#[cfg(test)]
pub(crate) mod tests {
    mod decoding;
    mod resumable;

    use super::*;
    use crate::filesystem::movement::DisposalMode;
    use crate::generated::{
        CreateOutcome, MAX_OUTPUT_CONTEXT_BYTES, OutputResult, OutputState, SUPERSEDED, completed,
        disposition, incomplete, summary,
    };
    use crate::persistence::Store;
    use crate::persistence::records::{Effect, Phase};
    use crate::codec::tests::script;
    use crate::filesystem::workspace::tests::Scratch;
    use crate::jobs::{Declared, Engine, GateView, JobState, Limits as EngineLimits, Snapshot, Work};
    use crate::jobs::{Completion, Continuation, Identity, Next};
    use crate::persistence::records::OperationId;
    use crate::persistence::tests::{GENERATION, application_database};
    use crate::staging::tests::{Roots, pattern};
    use std::io::Read as _;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    const WAIT: Duration = Duration::from_secs(20);
    const EFFECTS_SQL: &str = include_str!("../schema/effects.sql");

    fn engine() -> Arc<Engine> {
        Arc::new(Engine::new(EngineLimits::QUALIFICATION).unwrap())
    }

    fn write(roots: &Roots, name: &str, bytes: &[u8]) {
        let path = roots.scratch.path.join("in").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn crc(bytes: &[u8]) -> u32 {
        let mut crc = Crc32::new();
        crc.update(bytes);
        crc.finish()
    }

    /// The listing the real validator would give for `entries`.
    fn report(entries: &[(&str, &[u8])]) -> String {
        json!({
            "entries": entries.iter().map(|(name, bytes)| json!({
                "name": name, "size": bytes.len(), "crc32": crc(bytes),
                "method": DEFLATE, "mode": ENTRY_MODE, "mtime": ENTRY_MTIME,
            })).collect::<Vec<_>>(),
        })
        .to_string()
    }

    /// Single-quotes `text` for the shell.
    fn quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }

    /// A stand-in codec: `zip_encode` runs `encode`, then copies the prepared
    /// input to its output and to `copy`; the listing operations print
    /// `listing`.
    fn codec(encode: &str, copy: &Path, listing: &str) -> Arc<Codec> {
        Arc::new(script(
            &format!(
                "case \"$1\" in zip_encode) {encode}; tee {} ;; zip_inspect|zip_verify) printf '%s' {} ;; *) exit 64 ;; esac",
                quote(&copy.display().to_string()),
                quote(listing)
            ),
            Duration::from_secs(30),
        ))
    }

    fn job(roots: &Roots, codec: &Arc<Codec>, entries: &[(&str, &str)], verify: bool) -> Work {
        let entries = entries
            .iter()
            .map(|(input, name)| ArchiveEntry {
                input: (*input).into(),
                name: (*name).into(),
            })
            .collect();
        Work::Archive {
            staging: Arc::clone(&roots.staging),
            codec: Arc::clone(codec),
            request: ArchiveJob::new(Container::Cbz, entries, verify).unwrap(),
        }
    }

    fn settled(engine: &Engine, id: u64) -> Snapshot {
        assert!(engine.wait_settled(WAIT).settled());
        engine.status(id).unwrap()
    }

    fn failure(snapshot: Snapshot) -> String {
        match snapshot.state {
            JobState::Failed(message) => message,
            other => panic!("{other:?}"),
        }
    }

    fn workspaces(roots: &Roots) -> Vec<String> {
        roots.scratch.names("work")
    }

    fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !condition() {
            assert!(Instant::now() < deadline, "{what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    struct Pages {
        first: Vec<u8>,
        second: Vec<u8>,
    }

    fn page_bytes() -> Pages {
        Pages {
            first: pattern(2 * CHUNK_BYTES + 17),
            second: b"second page".to_vec(),
        }
    }

    fn pages(roots: &Roots) -> Pages {
        let pages = page_bytes();
        write(roots, "pages/b.jpg", &pages.first);
        write(roots, "pages/a.jpg", &pages.second);
        write(roots, "pages/empty.jpg", b"");
        pages
    }

    /// Request order, not input names, decides entry order.
    const ENTRIES: [(&str, &str); 3] = [
        ("pages/b.jpg", "001.jpg"),
        ("pages/empty.jpg", "002 empty.jpg"),
        ("pages/a.jpg", "nested/003.jpg"),
    ];

    fn correct_listing(pages: &Pages) -> String {
        report(&[
            ("001.jpg", &pages.first),
            ("002 empty.jpg", b""),
            ("nested/003.jpg", &pages.second),
        ])
    }

    #[test]
    fn inputs_are_prepared_in_order_encoded_validated_and_the_workspace_removed() {
        let roots = Roots::new();
        let pages = pages(&roots);
        let copy = roots.scratch.path.join("prepared-copy");
        let codec = codec("true", &copy, &correct_listing(&pages));
        let engine = engine();
        engine
            .submit(1, "p", job(&roots, &codec, &ENTRIES, true))
            .unwrap();
        engine
            .submit(2, "p", job(&roots, &codec, &ENTRIES, false))
            .unwrap();
        let done = settled(&engine, 1);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        assert_eq!(done.kind, "archive");
        let payload = (pages.first.len() + pages.second.len()) as u64;
        assert_eq!(
            (done.progress.completed, done.progress.total),
            (2 * payload, 2 * payload)
        );
        assert_eq!(engine.status(2).unwrap().state, JobState::Succeeded);
        assert!(workspaces(&roots).is_empty());
        assert_eq!(engine.summary().codec, 0);

        // The prepared input: entry bytes in request order, the manifest,
        // its length.
        let prepared = std::fs::read(&copy).unwrap();
        let (data, trailer) = prepared.split_at(prepared.len() - 4);
        let manifest_len = u32::from_be_bytes(trailer.try_into().unwrap()) as usize;
        let (entries, manifest) = data.split_at(data.len() - manifest_len);
        assert_eq!(entries, [&pages.first[..], &pages.second[..]].concat());
        assert_eq!(
            serde_json::from_slice::<Value>(manifest).unwrap(),
            json!({ "entries": [
                { "name": "001.jpg", "size": pages.first.len() },
                { "name": "002 empty.jpg", "size": 0 },
                { "name": "nested/003.jpg", "size": pages.second.len() },
            ]})
        );
        // Inputs are only read.
        assert_eq!(
            std::fs::read(roots.scratch.path.join("in/pages/b.jpg")).unwrap(),
            pages.first
        );
    }

    #[test]
    fn a_listing_that_differs_from_the_request_fails_the_job() {
        let roots = Roots::new();
        let pages = pages(&roots);
        let copy = roots.scratch.path.join("copy");
        let correct = [
            ("001.jpg", &pages.first[..]),
            ("002 empty.jpg", &b""[..]),
            ("nested/003.jpg", &pages.second[..]),
        ];
        let mut corrupted = pages.second.clone();
        corrupted[0] ^= 1;
        let cases = [
            (report(&correct[..2]), true, "holds 2 entries, not 3"),
            (
                report(&[correct[1], correct[0], correct[2]]),
                false,
                "entry 0 is Some(\"002 empty.jpg\"), not \"001.jpg\"",
            ),
            (
                report(&[correct[0], correct[1], ("nested/003.jpg", &pages.first)]),
                false,
                "entry \"nested/003.jpg\" holds",
            ),
            (
                report(&[correct[0], correct[1], ("nested/003.jpg", &corrupted)]),
                true,
                "entry \"nested/003.jpg\" has crc32",
            ),
            ("not json".to_owned(), false, "the report is not JSON"),
            (
                report(&correct).replace("33204", "33188"),
                true,
                "has mode Some(33188), not Some(33204)",
            ),
            (
                report(&correct).replace("315532800", "315532801"),
                true,
                "has mtime Some(315532801)",
            ),
        ];
        let engine = engine();
        for (n, (listing, verify, expected)) in cases.iter().enumerate() {
            let codec = codec("true", &copy, listing);
            let id = engine
                .submit(n as u64, "p", job(&roots, &codec, &ENTRIES, *verify))
                .unwrap()
                .id;
            let message = failure(settled(&engine, id));
            assert!(
                message.starts_with("archive validation failed: ") && message.contains(expected),
                "{message}"
            );
            assert!(workspaces(&roots).is_empty());
        }
        // The CRC-mismatched listing without verify passes: CRC and metadata
        // checks are qualification checks.
        let codec = codec("true", &copy, &cases[3].0);
        let id = engine
            .submit(100, "p", job(&roots, &codec, &ENTRIES, false))
            .unwrap()
            .id;
        assert_eq!(settled(&engine, id).state, JobState::Succeeded);
    }

    #[test]
    fn codec_input_and_limit_failures_fail_the_job_without_residue() {
        let roots = Roots::with_limits(crate::staging::Limits {
            input_bytes: 4 << 20,
            ..crate::staging::Limits::QUALIFICATION
        });
        let _ = pages(&roots);
        write(&roots, "big.jpg", &vec![0u8; (4 << 20) + 1]);
        std::fs::create_dir(roots.scratch.path.join("in/dir")).unwrap();
        let copy = roots.scratch.path.join("copy");
        let failing = codec("echo 'encoder exploded' >&2; exit 3", &copy, "");
        let flooding = Arc::new(script("head -c 300000 /dev/zero", Duration::from_secs(30)));
        let fine = codec("true", &copy, &report(&[("x", b"second page")]));
        let engine = engine();
        let cases: [(Work, &str); 5] = [
            (
                job(&roots, &failing, &ENTRIES, false),
                "codec zip_encode: exited with status 3; stderr: encoder exploded",
            ),
            (
                job(&roots, &flooding, &[("pages/a.jpg", "a")], false),
                "codec zip_encode: output failed: read codec output: more than 67597 bytes",
            ),
            (
                job(
                    &roots,
                    &fine,
                    &[("pages/a.jpg", "x"), ("missing.jpg", "y")],
                    false,
                ),
                "open input missing.jpg: not found",
            ),
            (
                job(&roots, &fine, &[("dir", "x")], false),
                "not a regular file",
            ),
            (
                job(&roots, &fine, &[("big.jpg", "x")], false),
                "is 4194305 bytes, above the 4194304-byte limit",
            ),
        ];
        for (n, (work, expected)) in cases.into_iter().enumerate() {
            let id = engine.submit(n as u64, "p", work).unwrap().id;
            let message = failure(settled(&engine, id));
            assert!(message.contains(expected), "{message}");
            assert!(workspaces(&roots).is_empty(), "{message}");
            assert!(roots.staging.workspaces.residue().is_none());
        }
        assert_eq!(engine.summary().codec, 0);
    }

    /// A codec whose `zip_encode` waits for `release` to exist, so the test
    /// controls how long it holds the codec grant.
    fn held_codec(roots: &Roots, release: &Path) -> Arc<Codec> {
        codec(
            &format!(
                "while [ ! -e {} ]; do sleep 0.01; done",
                quote(&release.display().to_string())
            ),
            &roots.scratch.path.join("copy"),
            &correct_listing(&page_bytes()),
        )
    }

    #[test]
    fn one_job_uses_the_codec_while_another_prepares_waits_and_can_be_cancelled() {
        let roots = Roots::new();
        let _ = pages(&roots);
        let release: PathBuf = roots.scratch.path.join("release");
        let codec = held_codec(&roots, &release);
        let engine = engine();
        engine
            .submit(1, "a", job(&roots, &codec, &ENTRIES, true))
            .unwrap();
        wait_until("job 1 holds the codec", || engine.summary().codec == 1);
        engine
            .submit(2, "b", job(&roots, &codec, &ENTRIES, true))
            .unwrap();
        // Job 2 prepares its input beside job 1, then waits for the codec.
        wait_until("job 2 prepared", || {
            let job = engine.status(2).unwrap();
            job.progress.total > 0 && job.progress.completed == job.progress.total / 2
        });
        thread::sleep(Duration::from_millis(50));
        let summary = engine.summary();
        assert_eq!((summary.running, summary.codec), (2, 1));
        assert_eq!(workspaces(&roots).len(), 2);

        // Cancelling the waiter ends its wait; its workspace is removed and
        // job 1 keeps the codec.
        assert!(engine.cancel(2).unwrap().stop_requested);
        wait_until("job 2 cancelled", || {
            engine.status(2).unwrap().state == JobState::Cancelled
        });
        assert_eq!(workspaces(&roots).len(), 1);
        assert_eq!(engine.summary().codec, 1);

        std::fs::write(&release, b"").unwrap();
        assert_eq!(settled(&engine, 1).state, JobState::Succeeded);
        assert!(workspaces(&roots).is_empty());
    }

    #[test]
    fn cancelling_a_job_during_encoding_kills_the_codec_and_cleans_up() {
        let roots = Roots::new();
        let _ = pages(&roots);
        let codec = held_codec(&roots, &roots.scratch.path.join("never"));
        let engine = engine();
        engine
            .submit(1, "p", job(&roots, &codec, &ENTRIES, false))
            .unwrap();
        engine
            .submit(2, "p", job(&roots, &codec, &ENTRIES, false))
            .unwrap();
        wait_until("job 1 holds the codec", || engine.summary().codec == 1);
        thread::sleep(Duration::from_millis(50));
        assert!(engine.cancel(1).unwrap().stop_requested);
        wait_until("job 1 settled", || {
            engine.status(1).unwrap().state == JobState::Cancelled
        });
        // Project order: job 2 started only after job 1 settled, and now
        // holds the codec itself.
        wait_until("job 2 holds the codec", || engine.summary().codec == 1);
        assert_eq!(engine.status(2).unwrap().state, JobState::Running);
        engine.cancel(2).unwrap();
        assert_eq!(settled(&engine, 2).state, JobState::Cancelled);
        assert!(workspaces(&roots).is_empty());
        assert_eq!(engine.summary().codec, 0);
    }

    #[test]
    fn requests_are_validated_without_filesystem_access() {
        let entry = |input: &str, name: &str| ArchiveEntry {
            input: input.into(),
            name: name.into(),
        };
        assert!(ArchiveJob::new(Container::Zip, vec![entry("a", "b")], false).is_ok());
        for entries in [
            vec![],
            (0..=MAX_ENTRIES)
                .map(|n| entry("a", &n.to_string()))
                .collect(),
            vec![entry("../a", "a")],
            vec![entry("a", "")],
            vec![entry("a", "x/../y")],
            vec![entry("a", "ü.jpg"), entry("b", "Ü.JPG")],
        ] {
            assert!(ArchiveJob::new(Container::Zip, entries, false).is_err());
        }
        // The qualification workload keeps its ZIP containers.
        for container in [Container::SevenZip, Container::Cb7] {
            assert!(
                ArchiveJob::new(container, vec![entry("a", "b")], false)
                    .unwrap_err()
                    .contains("not supported by the archive qualification workload")
            );
        }
        assert!(Container::parse("rar").is_err());
        assert_eq!(Container::parse("cbz"), Ok(Container::Cbz));
        let member = |name: &str| Member {
            name: name.into(),
            size: 0,
        };
        assert_eq!(output_limit(&[member("a")]), 2048 + 2 + 65536);
        // Names are bounded by their actual length, not an assumed maximum.
        let long = "n".repeat(70_000);
        assert_eq!(output_limit(&[member(&long)]), 2048 + 140_000 + 65536);
    }

    #[test]
    fn entry_names_must_not_conflict_on_case_insensitive_or_reader_paths() {
        let request = |names: &[&str]| {
            let entries = names
                .iter()
                .map(|name| ArchiveEntry {
                    input: "a".into(),
                    name: (*name).into(),
                })
                .collect();
            ArchiveJob::new(Container::Cbz, entries, false)
        };
        for names in [
            &["a.jpg", "a.jpg"][..],
            &["Page.JPG", "page.jpg"],
            &["pages", "pages/001.jpg"],
            &["pages/001.jpg", "pages"],
            &["pages", "Pages/001.jpg"],
            &["Pages/001.jpg", "pages"],
            &["a/b/c/d.jpg", "a/B"],
            &["A/b", "x.jpg", "a/B/c/d.jpg"],
            &["a/b/c", "a/b/c/d/e.jpg"],
            &["ÄÖ/x.jpg", "äö"],
            &["C:/abs.jpg"],
            &["c:abs.jpg"],
            &["a:b.jpg"],
            &["z:"],
        ] {
            assert!(request(names).is_err(), "{names:?} was accepted");
        }
        for names in [
            &["a/b.jpg", "a/c.jpg", "a/b/c.jpg", "b/b/b.jpg"][..],
            &["page", "pages/001.jpg", "page.jpg/x"],
            &["ü/ä.jpg", "ü/ö.jpg", "日本/頁.jpg", "Ü-2/ä.jpg"],
            &["1:/x.jpg", "dir/C:/x.jpg", "ab:c.jpg"],
            // NFC "é" beside NFD "e" + U+0301: Rust admission does not
            // normalize; the completed-stage validation rejects the pair.
            &["caf\u{e9}.jpg", "cafe\u{301}.jpg"],
        ] {
            assert!(request(names).is_ok(), "{names:?} was rejected");
        }
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc(b""), 0);
    }

    // Production Archive staging.

    /// The ownership token project 7's directory is bound with.
    pub(crate) const OWNER_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// Project 7 (`7-p`) beneath a projects root, a separate native
    /// workspace area, and the stand-in codec's call log beside them.
    struct Staging7 {
        scratch: Scratch,
        composition: Arc<Composition>,
    }

    impl Staging7 {
        fn new() -> Staging7 {
            let scratch = Scratch::new();
            let projects = scratch.subdir("projects");
            std::fs::create_dir(projects.join("7-p")).unwrap();
            let native = scratch.subdir("native");
            // Only the durable body opens it.
            let database = application_database(&scratch, "app.db", Some(EFFECTS_SQL));
            // The project the native registration writes catalogue rows for,
            // with the directory its specifications are authorized for.
            let conn = rusqlite::Connection::open(&database).unwrap();
            conn.execute(
                "INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (7, 'p', '7-p', 'tbd', 'images', '7-p')",
                [],
            )
            .unwrap();
            // Its directory bound to it as the application binds one: the
            // bound ownership row and the marker inside the directory.
            conn.execute(
                "INSERT INTO project_directory_ownership (project_id, token, state) VALUES (7, ?1, 'bound')",
                [OWNER_TOKEN],
            )
            .unwrap();
            drop(conn);
            std::fs::write(
                projects.join("7-p/.creatorcrate-owner"),
                format!("creatorcrate-owner/1 {OWNER_TOKEN}\n"),
            )
            .unwrap();
            let composition =
                Composition::open(&database, GENERATION, &projects, &native, "projects").unwrap();
            Staging7 {
                scratch,
                composition: Arc::new(composition),
            }
        }

        fn project(&self) -> PathBuf {
            self.scratch.path.join("projects/7-p")
        }

        fn write(&self, path: &str, bytes: &[u8]) {
            let path = self.project().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }

        fn native(&self) -> Vec<String> {
            self.scratch.names("native")
        }

        fn calls(&self) -> Vec<String> {
            std::fs::read_to_string(self.scratch.path.join("calls"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        /// A stand-in codec: every run appends its arguments (the operation
        /// and any expected value) to the call log; `archive_render` runs
        /// `render`, the encoders run `encode` (`cat` copies the input to the
        /// output), and `zip_inspect` prints `listing`.
        fn codec(&self, render: &str, encode: &str, listing: &str) -> Arc<Codec> {
            let calls = quote(&self.scratch.path.join("calls").display().to_string());
            Arc::new(script(
                &format!(
                    "echo \"$*\" >> {calls}; case \"$1\" in archive_render) {render} ;; zip_encode|sevenzip_encode) {encode} ;; zip_inspect) printf '%s' {} ;; *) exit 64 ;; esac",
                    quote(listing)
                ),
                Duration::from_secs(30),
            ))
        }

        /// The private staging of `project`, as the production composition
        /// submits an `archive_staging` job.
        fn work(&self, codec: &Arc<Codec>, project: &str) -> Work {
            Work::Continuation(Box::new(self.staging(codec, project)))
        }

        fn staging(&self, codec: &Arc<Codec>, project: &str) -> crate::archive::resumable::StagePrivately {
            crate::archive::resumable::StagePrivately::new(
                Arc::clone(&self.composition),
                Arc::clone(codec),
                project.to_owned(),
            )
        }

        /// A synchronous body staging `specification` privately with
        /// [`stage_archives`], as the outgoing synchronous bodies stage: it
        /// keeps its worker while it waits for each codec unit.
        fn synchronous(&self, codec: &Arc<Codec>, specification: Vec<u8>, grant: &'static str) -> Work {
            let composition = Arc::clone(&self.composition);
            let codec = Arc::clone(codec);
            Work::Test(Box::new(move |execution| {
                let request = StagingRequest::parse(&specification, grant)?;
                let scope = composition.project_scope(&request.project, STAGING_WORKSPACE_BYTES)?;
                let workspaces = request
                    .plans
                    .iter()
                    .map(|_| scope.native().create())
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(fs)?;
                let staged = stage_archives(scope.root(), &workspaces, &codec, &request.plans, execution);
                let removed = workspaces.into_iter().map(Workspace::remove).collect::<Result<(), _>>();
                staged?;
                removed.map_err(fs)
            }))
        }
    }

    /// Every file beneath `root`, by relative path, with its bytes; a
    /// symbolic link with its target.
    fn files(root: &Path) -> Vec<(String, Vec<u8>)> {
        let mut found = Vec::new();
        let mut pending = vec![PathBuf::new()];
        while let Some(relative) = pending.pop() {
            for entry in std::fs::read_dir(root.join(&relative)).unwrap() {
                let entry = entry.unwrap();
                let path = relative.join(entry.file_name());
                let kind = entry.file_type().unwrap();
                if kind.is_dir() {
                    pending.push(path);
                } else if kind.is_symlink() {
                    let target = std::fs::read_link(root.join(&path)).unwrap();
                    found.push((path.display().to_string(), target.into_os_string().into_encoded_bytes()));
                } else {
                    let bytes = std::fs::read(root.join(&path)).unwrap();
                    found.push((path.display().to_string(), bytes));
                }
            }
        }
        found.sort();
        found
    }

    fn specification(project_id: u64, directory: &str, archived: bool, archives: Value) -> Vec<u8> {
        json!({
            "scope": { "project_id": project_id, "directory": directory, "archived": archived },
            "archives": archives,
        })
        .to_string()
        .into_bytes()
    }

    struct Sources {
        b: Vec<u8>,
        a: Vec<u8>,
        c: Vec<u8>,
    }

    fn sources(fx: &Staging7) -> Sources {
        let sources = Sources {
            b: pattern(2 * CHUNK_BYTES + 17),
            a: b"BM small".to_vec(),
            c: b"GIF89a tiny".to_vec(),
        };
        fx.write("pages/b.png", &sources.b);
        fx.write("pages/a.BMP", &sources.a);
        fx.write("c.gif", &sources.c);
        sources
    }

    /// A CBZ of JPEG members and a 7z of WebP members, as the existing
    /// planner names them; entry order is the request's.
    fn two_plans() -> Value {
        json!([
            {
                "format": "cbz", "image_format": "jpeg", "quality": 80, "path": "out/set_jpg_q80.cbz",
                "entries": [
                    { "source": "pages/b.png", "name": "pages/b.jpg" },
                    { "source": "pages/a.BMP", "name": "pages/a.jpg" },
                ],
            },
            {
                "format": "7z", "image_format": "webp", "quality": 90, "lossless": false,
                "path": "set_webp_q90.7z",
                "entries": [
                    { "source": "c.gif", "name": "c.webp" },
                    { "source": "pages/b.png", "name": "pages/b.webp" },
                ],
            },
        ])
    }

    /// The `archive_render` input of `source`.
    fn framed(source: &[u8], extension: &str, options: Value) -> Vec<u8> {
        let header = json!({
            "parts": [source.len()],
            "sourceExtension": extension,
            "options": options,
        })
        .to_string();
        [source, header.as_bytes(), &(header.len() as u32).to_be_bytes()].concat()
    }

    /// The manifest of the encoder input of `members`.
    fn manifest(members: &[(&str, Vec<u8>)]) -> String {
        json!({
            "entries": members
                .iter()
                .map(|(name, bytes)| json!({ "name": name, "size": bytes.len() }))
                .collect::<Vec<_>>(),
        })
        .to_string()
    }

    /// The encoder input of `members`.
    fn container(members: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let manifest = manifest(members);
        let mut bytes: Vec<u8> = members.iter().flat_map(|(_, member)| member.clone()).collect();
        bytes.extend_from_slice(manifest.as_bytes());
        bytes.extend_from_slice(&(manifest.len() as u32).to_be_bytes());
        bytes
    }

    fn listing(members: &[(&str, Vec<u8>)]) -> String {
        json!({
            "entries": members
                .iter()
                .map(|(name, bytes)| json!({ "name": name, "size": bytes.len() }))
                .collect::<Vec<_>>(),
        })
        .to_string()
    }

    /// The members of [`two_plans`] when the renderer returns its input.
    fn two_plan_members(sources: &Sources) -> [Vec<(&'static str, Vec<u8>)>; 2] {
        let jpeg = json!({ "imageFormat": "jpeg", "quality": 80 });
        let webp = json!({ "imageFormat": "webp", "quality": 90, "lossless": false });
        [
            vec![
                ("pages/b.jpg", framed(&sources.b, "png", jpeg.clone())),
                ("pages/a.jpg", framed(&sources.a, "bmp", jpeg)),
            ],
            vec![
                ("c.webp", framed(&sources.c, "gif", webp.clone())),
                ("pages/b.webp", framed(&sources.b, "png", webp)),
            ],
        ]
    }

    /// The codec runs of [`two_plans`]: each encoder is told the length of
    /// the manifest Rust wrote, and the listing the plan's member count.
    fn two_plan_calls(members: &[Vec<(&str, Vec<u8>)>; 2]) -> Vec<String> {
        [
            "archive_render".to_owned(),
            "archive_render".to_owned(),
            format!("zip_encode {}", manifest(&members[0]).len()),
            "zip_inspect 2".to_owned(),
            "archive_render".to_owned(),
            "archive_render".to_owned(),
            format!("sevenzip_encode {}", manifest(&members[1]).len()),
        ]
        .into()
    }

    fn test_work(body: impl FnOnce(&Execution) -> Result<(), String> + Send + 'static) -> Work {
        Work::Test(Box::new(body))
    }

    /// A staged archive as a test reads it back from its stage.
    struct Captured {
        path: String,
        container: Container,
        entries: usize,
        len: u64,
        sha256: [u8; 32],
        bytes: Vec<u8>,
    }

    /// Stages `specification` for project 7 with [`stage_archives`] directly,
    /// reads every staged archive back and lists the workspace before
    /// removing it.
    fn stage_directly(
        fx: &Staging7,
        codec: &Arc<Codec>,
        specification: Vec<u8>,
    ) -> (Snapshot, Vec<Captured>, Vec<String>) {
        let captured = Arc::new(Mutex::new((Vec::new(), Vec::new())));
        let composition = Arc::clone(&fx.composition);
        let body_codec = Arc::clone(codec);
        let out = Arc::clone(&captured);
        let area = fx.scratch.path.join("native");
        let body = test_work(move |execution| {
            let request = StagingRequest::parse(&specification, "7")?;
            let scope = composition.project_scope(&request.project, STAGING_WORKSPACE_BYTES)?;
            let workspaces = request
                .plans
                .iter()
                .map(|_| scope.native().create())
                .collect::<Result<Vec<_>, _>>()
                .map_err(fs)?;
            let staged = stage_archives(scope.root(), &workspaces, &body_codec, &request.plans, execution)?
                .ok_or("stopped")?;
            let mut out = out.lock().unwrap();
            out.1 = files(&area)
                .into_iter()
                .map(|(path, _)| path.rsplit('/').next().unwrap().to_owned())
                .collect();
            out.1.sort();
            for ((archive, workspace), plan) in staged.iter().zip(&workspaces).zip(&request.plans) {
                let mut bytes = Vec::new();
                workspace
                    .open_stage(&archive.stage)
                    .map_err(fs)?
                    .into_std()
                    .read_to_end(&mut bytes)
                    .map_err(|e| e.to_string())?;
                out.0.push(Captured {
                    path: archive.path.clone(),
                    container: plan.container,
                    entries: plan.entries.len(),
                    len: archive.stage.len(),
                    sha256: archive.sha256,
                    bytes,
                });
            }
            drop(out);
            workspaces
                .into_iter()
                .map(Workspace::remove)
                .collect::<Result<(), _>>()
                .map_err(fs)
        });
        let engine = engine();
        let id = engine.submit(1, "7", body).unwrap().id;
        let snapshot = settled(&engine, id);
        assert_eq!(engine.summary().codec, 0);
        let (archives, stages) = std::mem::take(&mut *captured.lock().unwrap());
        (snapshot, archives, stages)
    }

    fn assert_digest(archive: &Captured) {
        assert_eq!(archive.len, archive.bytes.len() as u64, "{}", archive.path);
        assert_eq!(
            archive.sha256[..],
            Sha256::digest(&archive.bytes)[..],
            "{}",
            archive.path
        );
    }

    #[test]
    fn every_plan_is_rendered_in_order_encoded_and_staged_with_its_digest() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let (done, archives, stages) =
            stage_directly(&fx, &codec, specification(7, "7-p", false, two_plans()));
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        // Each member is rendered from its own framed source in request order,
        // then its container is encoded and, for ZIP, listed.
        assert_eq!(fx.calls(), two_plan_calls(&members));
        // Render inputs and container inputs are discarded once used.
        assert_eq!(stages, ["archive-0.cbz", "archive-1.7z"]);

        assert_eq!(archives.len(), 2);
        let expected = [
            ("out/set_jpg_q80.cbz", Container::Cbz),
            ("set_webp_q90.7z", Container::SevenZip),
        ];
        for ((archive, (path, kind)), members) in archives.iter().zip(expected).zip(&members) {
            assert_eq!((archive.path.as_str(), archive.container), (path, kind));
            assert_eq!(archive.entries, members.len());
            // The stand-in encoder copies its input: the staged bytes are
            // the rendered members in order, then the manifest.
            assert_eq!(archive.bytes, container(members), "{path}");
            assert_digest(archive);
        }
    }

    pub(crate) fn gated_engine() -> Arc<Engine> {
        Arc::new(
            Engine::new(EngineLimits {
                specification_bytes: 1 << 20,
                affected_paths: 100,
                ..EngineLimits::QUALIFICATION
            })
            .unwrap(),
        )
    }

    pub(crate) fn waiting_token(engine: &Engine, id: u64) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(GateView::Waiting { token, .. }) = engine.status(id).unwrap().gate {
                return token;
            }
            assert!(Instant::now() < deadline, "job {id} never reached its gate");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Submits an `archive_staging` job for `project` and, at its gate,
    /// delivers `specification` declaring `paths` and authorizes it.
    fn submit_staging(
        engine: &Engine,
        fx: &Staging7,
        codec: &Arc<Codec>,
        submission: u64,
        project: &str,
        specification: &[u8],
        paths: usize,
    ) -> u64 {
        let id = engine
            .submit_gated(submission, project, fx.work(codec, project))
            .unwrap()
            .id;
        let token = waiting_token(engine, id);
        let declared = Declared {
            bytes: specification.len(),
            paths,
        };
        engine
            .proceed(id, &token, Some(declared), 0, specification, true)
            .unwrap();
        id
    }

    #[test]
    fn a_staging_job_stages_every_plan_at_its_gate_and_publishes_nothing() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let before = files(&fx.project());
        let engine = gated_engine();
        let spec = specification(7, "7-p", false, two_plans());
        let id = submit_staging(&engine, &fx, &codec, 1, "7", &spec, 2);
        let done = settled(&engine, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        assert_eq!(done.kind, "archive_staging");
        // One unit per member and per container.
        assert_eq!((done.progress.completed, done.progress.total), (6, 6));
        assert_eq!(done.result, None);
        assert!(fx.native().is_empty());
        assert_eq!(files(&fx.project()), before);
        assert_eq!(engine.summary().codec, 0);
    }

    #[test]
    fn a_staging_job_refuses_its_footprint_or_scope_before_reading_a_source() {
        let fx = Staging7::new();
        let _ = sources(&fx);
        let codec = fx.codec("cat", "cat", "");
        let before = files(&fx.project());
        let engine = gated_engine();
        let cases: [(&str, Vec<u8>, usize, &str); 5] = [
            (
                "7",
                specification(7, "7-p", false, two_plans()),
                1,
                "the specification affects 2 paths, more than the 1 it declared",
            ),
            (
                "7",
                specification(8, "8-q", false, two_plans()),
                2,
                "the specification is for project 8, not the job's project \"7\"",
            ),
            (
                "7",
                specification(7, "7-p", true, two_plans()),
                2,
                "archived projects cannot be processed",
            ),
            (
                "9",
                specification(9, "9-x", false, two_plans()),
                2,
                "the project directory cannot be opened",
            ),
            ("7", b"{".to_vec(), 2, "the specification is not JSON"),
        ];
        for (n, (project, spec, paths, expected)) in cases.into_iter().enumerate() {
            let id = submit_staging(&engine, &fx, &codec, n as u64 + 1, project, &spec, paths);
            let message = failure(settled(&engine, id));
            assert!(message.contains(expected), "{message}");
        }
        assert!(fx.calls().is_empty());
        assert!(fx.native().is_empty());
        assert_eq!(files(&fx.project()), before);
    }

    #[test]
    fn render_encode_and_listing_failures_fail_the_staging_job_without_residue() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let good = listing(&members[0]);
        // Links inside the project, which the existing Archive refuses too.
        std::os::unix::fs::symlink("b.png", fx.project().join("pages/link.png")).unwrap();
        std::os::unix::fs::symlink("pages", fx.project().join("linked")).unwrap();
        let before = files(&fx.project());
        let engine = gated_engine();
        let seven = json!([two_plans()[1]]);
        let with_source = |source: &str| {
            let mut plans = two_plans();
            plans[0]["entries"][1]["source"] = json!(source);
            plans
        };
        let cases = [
            (
                fx.codec("echo 'decoder exploded' >&2; exit 3", "cat", &good),
                two_plans(),
                "codec archive_render: exited with status 3; stderr: decoder exploded",
            ),
            (
                fx.codec("cat > /dev/null", "cat", &good),
                two_plans(),
                "the Archive renderer returned no bytes for pages/b.png",
            ),
            (
                fx.codec("cat", "cat > /dev/null; echo 'encoder exploded' >&2; exit 3", &good),
                two_plans(),
                "codec zip_encode: exited with status 3; stderr: encoder exploded",
            ),
            (
                fx.codec("cat", "cat > /dev/null; echo 'encoder exploded' >&2; exit 3", &good),
                seven,
                "codec sevenzip_encode: exited with status 3; stderr: encoder exploded",
            ),
            (
                fx.codec("cat", "cat", &listing(&members[0][..1])),
                two_plans(),
                "archive validation failed: the archive holds 1 entries, not 2",
            ),
            (
                fx.codec("cat", "cat", &good),
                with_source("pages/missing.png"),
                "open input pages/missing.png: not found",
            ),
            (
                fx.codec("cat", "cat", &good),
                with_source("pages/link.png"),
                "\"link.png\" is a symbolic link",
            ),
            (
                fx.codec("cat", "cat", &good),
                with_source("linked/b.png"),
                "\"linked\" is a symbolic link",
            ),
        ];
        for (n, (codec, plans, expected)) in cases.into_iter().enumerate() {
            let spec = specification(7, "7-p", false, plans);
            let id = submit_staging(&engine, &fx, &codec, n as u64 + 1, "7", &spec, 2);
            let message = failure(settled(&engine, id));
            assert!(message.contains(expected), "{message}");
            assert!(fx.native().is_empty(), "{message}");
            assert_eq!(files(&fx.project()), before, "{message}");
            assert_eq!(engine.summary().codec, 0);
        }
        let listings = fx.calls().iter().filter(|call| *call == "zip_inspect 2").count();
        assert_eq!(listings, 1, "only the mismatched listing was started");
    }

    /// Delegates to `inner`, but first cancels its own job when its first
    /// step is authorized, so the step begins with the stop accepted.
    struct CancelledAtStart {
        inner: Option<Box<dyn Continuation>>,
        engine: Arc<Engine>,
        id: std::sync::mpsc::Receiver<u64>,
    }

    impl Continuation for CancelledAtStart {
        fn kind(&self) -> &'static str {
            self.inner.as_ref().map_or("cancelled", |inner| inner.kind())
        }

        fn identity(&self) -> Identity {
            self.inner.as_ref().map(|inner| inner.identity()).unwrap_or_default()
        }

        fn specification_claim(&self, declared: Declared) -> u64 {
            self.inner.as_ref().map_or(0, |inner| inner.specification_claim(declared))
        }

        fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
            if matches!(completion, Completion::Authorized(_)) {
                let id = self.id.recv_timeout(WAIT).unwrap();
                assert!(self.engine.cancel(id).unwrap().stop_requested);
            }
            match self.inner.take() {
                Some(inner) => inner.resume(execution, completion),
                None => Next::Done(Err("nothing to resume".to_owned())),
            }
        }
    }

    /// A stop the staging accepts once its gate authorized it, before its
    /// first step's work: the specification is not decoded, the member's
    /// source is never opened (opening this missing one would fail the job
    /// rather than cancel it), no workspace is left and no codec runs.
    #[test]
    fn a_stop_accepted_before_a_member_opens_no_source_and_runs_no_codec() {
        let fx = Staging7::new();
        let _ = sources(&fx);
        let codec = fx.codec("cat", "cat", "");
        let before = files(&fx.project());
        let mut plans = two_plans();
        plans[0]["entries"][0]["source"] = json!("pages/missing.png");
        let spec = specification(7, "7-p", false, plans);
        let engine = gated_engine();
        let (id_sender, id) = std::sync::mpsc::channel();
        let body = Work::Continuation(Box::new(CancelledAtStart {
            inner: Some(Box::new(fx.staging(&codec, "7"))),
            engine: Arc::clone(&engine),
            id,
        }));
        let job = engine.submit_gated(1, "7", body).unwrap().id;
        id_sender.send(job).unwrap();
        let declared = Declared {
            bytes: spec.len(),
            paths: 2,
        };
        let token = waiting_token(&engine, job);
        engine.proceed(job, &token, Some(declared), 0, &spec, true).unwrap();
        assert_eq!(settled(&engine, job).state, JobState::Cancelled);
        assert!(fx.calls().is_empty());
        assert!(fx.native().is_empty());
        assert_eq!(files(&fx.project()), before);
        assert_eq!(engine.summary().codec, 0);
    }

    /// A stop observed once a codec run's files are open launches neither
    /// the encoder nor the listing; both end as stopped.
    #[test]
    fn a_stop_observed_after_preparation_launches_no_codec() {
        let fx = Staging7::new();
        let codec = fx.codec("cat", "cat", "");
        let request = StagingRequest::parse(&specification(7, "7-p", false, json!([])), "7").unwrap();
        let scope = fx.composition.project_scope(&request.project, STAGING_WORKSPACE_BYTES).unwrap();
        let workspace = scope.native().create().map_err(fs).unwrap();
        let mut input = ContainerInput::create(&workspace, "input").unwrap();
        input.write(b"member").unwrap();
        input.end_member("a.jpg");
        let prepared = input.finish().unwrap();
        let stopped = || true;
        assert!(encode(&workspace, &codec, Container::Zip, &prepared, "a.zip", &stopped, |_| {})
            .unwrap()
            .is_none());
        assert!(check_listing(&workspace, &codec, &prepared.stage, &prepared.members, None, &stopped)
            .unwrap()
            .is_none());
        assert!(fx.calls().is_empty());
        workspace.remove().map_err(fs).unwrap();
    }

    #[test]
    fn staging_specifications_are_validated_and_keep_no_qualification_bound() {
        let parse = |archives: Value| StagingRequest::parse(&specification(7, "7-p", false, archives), "7");
        let plan = |changes: Value| {
            let mut plan = json!({
                "format": "zip", "image_format": "jpeg", "quality": 80, "path": "a.zip",
                "entries": [{ "source": "a.png", "name": "a.jpg" }],
            });
            for (key, value) in changes.as_object().unwrap() {
                if value.is_null() {
                    plan.as_object_mut().unwrap().remove(key);
                } else {
                    plan[key] = value.clone();
                }
            }
            plan
        };
        let request = parse(json!([
            plan(json!({})),
            plan(json!({ "format": "cbz", "path": "b/a.cbz" })),
            plan(json!({ "format": "7z", "path": "a.7z", "image_format": "webp", "lossless": true })),
            plan(json!({ "format": "cb7", "path": "a.cb7", "image_format": "png", "quality": null })),
        ]))
        .unwrap();
        assert_eq!(request.project.id, 7);
        assert_eq!(request.affected_paths(), 4);
        assert_eq!(
            request.plans.iter().map(|plan| (plan.container, plan.member)).collect::<Vec<_>>(),
            [
                (Container::Zip, MemberFormat::Jpeg { quality: 80 }),
                (Container::Cbz, MemberFormat::Jpeg { quality: 80 }),
                (Container::SevenZip, MemberFormat::Webp { quality: 80, lossless: true }),
                (Container::Cb7, MemberFormat::Png),
            ]
        );

        // No inherited qualification bound: more entries than a qualification
        // request may name, and listings beyond the former report ceiling.
        let many: Vec<Value> = (0..1500)
            .map(|n| json!({ "source": format!("p/{n}.png"), "name": format!("p/{n}.jpg") }))
            .collect();
        let request = parse(json!([plan(json!({ "entries": many }))])).unwrap();
        assert_eq!(request.plans[0].entries.len(), 1500);
        let long = vec![
            Member {
                name: "n".repeat(1024),
                size: 1,
            };
            1100
        ];
        assert!(listing_limit(&long) > 2 << 20);
        // Member names are archive names, not filesystem paths: no 1024-byte
        // path or 255-byte component bound, only a ZIP header's own limit.
        let name = format!("{}/{}.webp", "頁".repeat(400), "p".repeat(300));
        assert!(parse(json!([plan(json!({ "entries": [{ "source": "a.png", "name": name }] }))])).is_ok());
        let oversized = json!([{ "source": "a.png", "name": "n".repeat(ZIP_NAME_BYTES + 1) }]);
        assert!(
            parse(json!([plan(json!({ "entries": oversized }))]))
                .unwrap_err()
                .contains("exceeds the 65535-byte limit of a .zip archive")
        );
        assert!(parse(json!([plan(json!({ "format": "7z", "path": "a.7z", "entries": oversized }))])).is_ok());
        // A comic is also bounded by what the comic readers open: 1024 UTF-16
        // code units, which a supplementary character takes two of. Plain
        // ZIP and 7z keep their own limits.
        let entries = |name: String| json!([{ "source": "a.png", "name": name }]);
        let fits = format!("{}.jpg", "頁".repeat(1020));
        let beyond = format!("{}.jpg", "𝄞".repeat(511));
        for (format, path) in [("cbz", "a.cbz"), ("cb7", "a.cb7")] {
            let comic = |name: &String| plan(json!({ "format": format, "path": path, "entries": entries(name.clone()) }));
            assert!(parse(json!([comic(&fits)])).is_ok(), "{format}");
            let message = parse(json!([comic(&beyond)])).unwrap_err();
            assert!(
                message.contains(&format!("an entry name of 1026 UTF-16 code units exceeds the 1024 the comic reader opens in a .{format} archive")),
                "{message}"
            );
        }
        for (format, path) in [("zip", "a.zip"), ("7z", "a.7z")] {
            assert!(parse(json!([plan(json!({ "format": format, "path": path, "entries": entries(beyond.clone()) }))])).is_ok());
        }

        for (changes, expected) in [
            (json!({ "format": "rar" }), "unsupported archive format \"rar\""),
            (json!({ "path": "a.cbz" }), "does not end in .zip"),
            (json!({ "path": "../a.zip" }), "destination:"),
            (json!({ "image_format": "gif" }), "unsupported image format \"gif\""),
            (json!({ "quality": 0 }), "\"quality\" from 1 to 100"),
            (json!({ "quality": 101 }), "\"quality\" from 1 to 100"),
            (json!({ "quality": null }), "\"quality\" from 1 to 100"),
            (json!({ "lossless": false }), "settings its image format does not take"),
            (json!({ "image_format": "png" }), "settings its image format does not take"),
            (json!({ "image_format": "webp" }), "boolean \"lossless\""),
            (json!({ "entries": [] }), "at least one entry"),
            (
                json!({ "entries": [{ "source": "a.txt", "name": "a.jpg" }] }),
                "not a supported Archive source image",
            ),
            (
                json!({ "entries": [{ "source": "a.png", "name": "A.jpg" }, { "source": "b.png", "name": "a.jpg" }] }),
                "collide ignoring case",
            ),
            (json!({ "entries": [{ "source": "../a.png", "name": "a.jpg" }] }), "input:"),
            (json!({ "entries": [{ "source": "a.png" }] }), "requires a string \"source\""),
        ] {
            let message = parse(json!([plan(changes.clone())])).unwrap_err();
            assert!(
                message.starts_with("archives[0]: ") && message.contains(expected),
                "{changes}: {message}"
            );
        }
        // Destinations are compared exactly, as the existing planner does on
        // Linux: names that differ only by case are distinct.
        let destinations = |second: &str| {
            parse(json!([plan(json!({ "path": "x/a.zip" })), plan(json!({ "path": second }))]))
        };
        assert!(destinations("X/a.zip").is_ok());
        assert!(
            destinations("x/a.zip")
                .unwrap_err()
                .contains("archives[1]: destination \"x/a.zip\" duplicates archives[0]")
        );
        let refusals = [
            (
                StagingRequest::parse(&specification(7, "7-p", false, json!([])), "8"),
                "not the job's project \"8\"",
            ),
            (
                StagingRequest::parse(&specification(7, "7-p", true, json!([])), "7"),
                "archived projects",
            ),
            (
                StagingRequest::parse(&specification(7, ".creatorcrate-native", false, json!([])), "7"),
                "reserved native workspace",
            ),
            (
                StagingRequest::parse(json!({ "scope": { "project_id": 7, "directory": "7-p", "archived": false } }).to_string().as_bytes(), "7"),
                "requires an \"archives\" array",
            ),
        ];
        for (outcome, expected) in refusals {
            let message = outcome.unwrap_err();
            assert!(message.contains(expected), "{message}");
        }
    }

    // Durable production Archive.

    impl Staging7 {
        fn create(&self, codec: &Arc<Codec>) -> Work {
            Work::ArchiveCreate {
                composition: Arc::clone(&self.composition),
                codec: Arc::clone(codec),
                project: "7".to_owned(),
            }
        }

        fn store(&self) -> Store {
            Store::open_expecting(&self.scratch.path.join("app.db"), GENERATION).unwrap()
        }

        fn operations(&self) -> Vec<(String, Option<String>)> {
            operations(&self.scratch.path.join("app.db"))
        }

        fn drop_trigger(&self, name: &str) {
            rusqlite::Connection::open(self.scratch.path.join("app.db"))
                .unwrap()
                .execute_batch(&format!("DROP TRIGGER {name}"))
                .unwrap();
        }

        /// The one native operation recorded.
        fn operation(&self) -> OperationId {
            let id: String = rusqlite::Connection::open(self.scratch.path.join("app.db"))
                .unwrap()
                .query_row("SELECT operation_id FROM native_operations", [], |row| row.get(0))
                .unwrap();
            OperationId::parse(&id).unwrap()
        }

        /// Runs `during` on a connection of the database once the job's
        /// operation is recorded and while the rendering waits for `release`,
        /// then lets the rendering go on.
        fn while_rendering(&self, release: &Path, during: impl FnOnce(&rusqlite::Connection, &OperationId)) {
            let deadline = Instant::now() + WAIT;
            while operations(&self.scratch.path.join("app.db")).is_empty() {
                assert!(Instant::now() < deadline, "no operation was recorded");
                thread::sleep(Duration::from_millis(1));
            }
            let conn = rusqlite::Connection::open(self.scratch.path.join("app.db")).unwrap();
            during(&conn, &self.operation());
            std::fs::write(release, b"").unwrap();
        }
    }

    /// Every operation recorded in the database at `path`, with its phase
    /// and outcome.
    pub(crate) fn operations(path: &Path) -> Vec<(String, Option<String>)> {
        let conn = rusqlite::Connection::open(path).unwrap();
        let mut statement = conn
            .prepare("SELECT phase, outcome FROM native_operations ORDER BY rowid")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn sha256(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    /// The application's authorization to replace the generated archive at
    /// `path` of project 7: its recorded digest.
    fn incumbent(fx: &Staging7, path: &str) -> Value {
        json!({ "sha256": sha256(&std::fs::read(fx.project().join(path)).unwrap()) })
    }

    /// The output provenance of the file at `path` of project 7, as the
    /// catalogue records it.
    fn provenance(fx: &Staging7, path: &str) -> Value {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = std::fs::metadata(fx.project().join(path)).unwrap();
        let birth = metadata.created().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap();
        json!(format!("v1:{}:{}:{}", metadata.dev(), metadata.ino(), birth.as_nanos()))
    }

    /// An `archive_create` specification of `plans` (registration context
    /// version 2), each given its path as its registration context and, unless it has one, the business
    /// authorization the application would plan: a new artifact, or the
    /// owned artifact `ARTIFACT_IDS + index` recording the incumbent's digest
    /// ([`catalogue`] records it).
    /// Members are named as the existing planner names them (`replaceExtension`,
    /// POSIX `extname`): the last component's last dot, never its first
    /// character, with backslashes read as separators; Unicode kept.
    #[test]
    fn member_names_follow_the_planners_extension_rule() {
        for (source, extension, expected) in [
            ("a/x.png", "jpg", "a/x.jpg"),
            ("x.tar.png", "webp", "x.tar.webp"),
            (".hidden.png", "png", ".hidden.png"),
            (".png", "jpg", ".png.jpg"),
            ("dir.d/x", "jpg", "dir.d/x.jpg"),
            ("x.", "jpg", "x.jpg"),
            ("...", "jpg", "...jpg"),
            ("..x", "jpg", "..jpg"),
            ("a\\b.PNG", "jpg", "a/b.jpg"),
            ("ß/É.JPEG", "webp", "ß/É.webp"),
            ("😀/\u{1}x.gif", "png", "😀/\u{1}x.png"),
        ] {
            assert_eq!(member_name(source, extension), expected, "{source:?}");
        }
    }

    /// EA-16R, G2: a compact `archive_create` specification names its
    /// selection once (full-width asset ids and paths, in selection order)
    /// with its submitted ownership token; each plan's members are derived
    /// from it exactly as the listed form names them, never stored; its text
    /// is smaller than the listed form's for any real selection; and every
    /// malformed selection is refused. The private staging's request never
    /// Connected: the compact specifications the Node staging
    /// builder emits (`tests/native-archive-create.test.js`, written where
    /// `CC_COMPACT_FIXTURES` names) decode with this decoder into exactly the
    /// selection they name, the submitted owner and, per plan, the members
    /// the expanded planner lists for the same selection, in order.
    #[test]
    #[ignore = "reads the Node builder's specifications named by CC_COMPACT_FIXTURES"]
    fn node_compact_specifications_decode_to_their_expanded_members() {
        let path = std::env::var("CC_COMPACT_FIXTURES").expect("CC_COMPACT_FIXTURES names the fixture file");
        let fixtures: Vec<Value> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(!fixtures.is_empty());
        for fixture in &fixtures {
            let text = fixture["specification"].as_str().unwrap();
            let submitted: Value = serde_json::from_str(text).unwrap();
            let request = CreateRequest::parse(text.as_bytes(), fixture["project"].as_str().unwrap()).unwrap();
            assert_eq!(request.owner(), submitted["owner"].as_str());
            let selection = request.staging.sources().map(|sources| &**sources).unwrap();
            let ids: Vec<i64> = submitted["sources"]["ids"].as_array().unwrap().iter().map(|id| id.as_i64().unwrap()).collect();
            assert_eq!(selection.ids, ids);
            for (index, path) in submitted["sources"]["paths"].as_array().unwrap().iter().enumerate() {
                assert_eq!(selection.path(index), path.as_str().unwrap());
            }
            let expected = fixture["members"].as_array().unwrap();
            assert_eq!(request.staging.plans.len(), expected.len());
            for (plan, members) in request.staging.plans.iter().zip(expected) {
                let derived: Vec<String> = (0..plan.members()).map(|m| plan.entry(m).name.into_owned()).collect();
                let listed: Vec<String> = members.as_array().unwrap().iter().map(|name| name.as_str().unwrap().to_owned()).collect();
                assert_eq!(derived, listed, "plan {}", plan.path);
                assert!(plan.entries.is_empty());
            }
            println!("decoded {} sources, {} plans, {} bytes", ids.len(), expected.len(), text.len());
        }
    }

    /// takes the compact form.
    #[test]
    fn compact_specifications_derive_members_and_keep_the_selection() {
        let compact = |sources: &Value, plans: &Value, owner: Option<&str>| {
            let mut spec: Value = serde_json::from_slice(&create_specification(plans.clone())).unwrap();
            spec["sources"] = sources.clone();
            if let Some(owner) = owner {
                spec["owner"] = owner.into();
            }
            spec.to_string().into_bytes()
        };
        let plans = json!([
            { "format": "cbz", "image_format": "jpeg", "quality": 80, "path": "out/set_jpg_q80.cbz" },
            { "format": "7z", "image_format": "webp", "quality": 90, "lossless": false, "path": "set_webp_q90.7z" },
        ]);
        let owner = "a".repeat(64);
        let sources = json!({ "ids": [11, 9_007_199_254_740_991i64], "paths": ["pages/b.png", "ß/É.BMP"] });
        let request = CreateRequest::parse(&compact(&sources, &plans, Some(&owner)), "7").unwrap();
        assert_eq!(request.owner(), Some(owner.as_str()));
        let selection = request.staging.sources().map(|sources| &**sources).unwrap();
        assert_eq!(selection.ids, [11, 9_007_199_254_740_991]);
        assert_eq!((selection.path(0), selection.path(1)), ("pages/b.png", "ß/É.BMP"));
        let names = |plan: &ArchivePlan| (0..plan.members()).map(|m| plan.entry(m).name.into_owned()).collect::<Vec<_>>();
        assert_eq!(names(&request.staging.plans[0]), ["pages/b.jpg", "ß/É.jpg"]);
        assert_eq!(names(&request.staging.plans[1]), ["pages/b.webp", "ß/É.webp"]);
        assert!(request.staging.plans.iter().all(|plan| plan.entries.is_empty()));

        // A real selection: the same members as its listed form, in less text.
        let paths: Vec<String> = (0..300).map(|n| format!("chapter 1/page_{n:03}.png")).collect();
        let many = json!({ "ids": (1..=300).collect::<Vec<i64>>(), "paths": paths });
        let compact_text = compact(&many, &plans, Some(&owner));
        let derived = CreateRequest::parse(&compact_text, "7").unwrap();
        let mut listed_plans = plans.clone();
        for (plan, extension) in listed_plans.as_array_mut().unwrap().iter_mut().zip(["jpg", "webp"]) {
            plan["entries"] = paths
                .iter()
                .map(|path| json!({ "source": path, "name": member_name(path, extension) }))
                .collect();
        }
        let listed_text = create_specification(listed_plans);
        let listed = CreateRequest::parse(&listed_text, "7").unwrap();
        for (derived, listed) in derived.staging.plans.iter().zip(&listed.staging.plans) {
            assert_eq!(derived.members(), listed.members());
            for member in 0..derived.members() {
                assert_eq!(derived.entry(member), listed.entry(member));
            }
        }
        assert!(compact_text.len() < listed_text.len(), "{} >= {}", compact_text.len(), listed_text.len());
        assert!(derived.retained_bytes() < listed.retained_bytes());

        for (sources, owner, expected) in [
            (json!({ "ids": [1, 1], "paths": ["a.png", "b.png"] }), Some(owner.clone()), "selected twice"),
            (json!({ "ids": [1], "paths": ["a.png", "b.png"] }), Some(owner.clone()), "1 ids and 2 paths"),
            (json!({ "ids": [0], "paths": ["a.png"] }), Some(owner.clone()), "asset id from 1"),
            (json!({ "ids": [1], "paths": ["a.txt"] }), Some(owner.clone()), "not a supported"),
            (json!({ "ids": [1], "paths": ["../a.png"] }), Some(owner.clone()), "sources.paths[0]"),
            (json!({ "ids": [1, 2], "paths": ["a.png", "A.jpg"] }), Some(owner.clone()), "collide ignoring case"),
            (json!({ "ids": [], "paths": [] }), Some(owner.clone()), "at least one source"),
            (sources.clone(), None, "requires its \"owner\""),
            (sources.clone(), Some("A".repeat(64)), "64 lowercase"),
        ] {
            let error = CreateRequest::parse(&compact(&sources, &plans, owner.as_deref()), "7").unwrap_err();
            assert!(error.contains(expected), "{expected}: {error}");
        }
        let mut with_entries = plans.clone();
        with_entries[0]["entries"] = json!([{ "source": "a.png", "name": "a.jpg" }]);
        let error = CreateRequest::parse(&compact(&sources, &with_entries, Some(&owner)), "7").unwrap_err();
        assert!(error.contains("lists no \"entries\""), "{error}");
        let error = StagingRequest::parse(&compact(&sources, &plans, None), "7").unwrap_err();
        assert!(error.contains("\"sources\" is not accepted"), "{error}");
    }

    fn create_specification(mut plans: Value) -> Vec<u8> {
        for (index, plan) in plans.as_array_mut().unwrap().iter_mut().enumerate() {
            plan["registration"] = json!({ "relativePath": plan["path"] });
            if plan.get("authorization").is_none() {
                let artifact = plan.get("incumbent").map(|incumbent| {
                    json!({ "id": ARTIFACT_IDS + index as i64, "sha256": incumbent["sha256"], "output_provenance": null })
                });
                let path = plan["path"].as_str().unwrap().to_ascii_lowercase();
                let mut archive = json!({ "kind": plan["format"], "artifact": artifact });
                if ["cbz", "cbr", "cb7"].iter().any(|comic| path.ends_with(&format!(".{comic}"))) {
                    archive["comic"] = Value::Null;
                }
                plan["authorization"] = json!({ "archive": archive });
            }
        }
        let mut specification: Value =
            serde_json::from_slice(&specification(7, "7-p", false, plans)).unwrap();
        specification["registration"] = json!({ "operation": "archives", "version": 2 });
        specification.to_string().into_bytes()
    }

    /// The first artifact identifier [`create_specification`] plans.
    const ARTIFACT_IDS: i64 = 100;

    /// Records in the catalogue of project 7 the owned artifact each plan of
    /// `specification` expects to update, as the application recorded it.
    fn catalogue(fx: &Staging7, specification: &[u8]) {
        let specification: Value = serde_json::from_slice(specification).unwrap();
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        // Catalogue rows only: the fixture has no projects row to reference.
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        for plan in specification["archives"].as_array().into_iter().flatten() {
            let Some(archive) = plan.get("authorization").and_then(|a| a.get("archive")) else {
                continue;
            };
            let Some(artifact) = archive.get("artifact").filter(|a| !a.is_null()) else {
                continue;
            };
            conn.execute(
                "INSERT OR IGNORE INTO generated_artifacts
                    (id, project_id, relative_path, kind, generated_by, generated_mode, sha256, size_bytes,
                     output_provenance)
                 VALUES (?1, 7, ?2, ?3, 'archives', 'standalone', ?4, 0, ?5)",
                rusqlite::params![
                    artifact["id"].as_i64().unwrap(),
                    plan["path"].as_str().unwrap(),
                    archive["kind"].as_str().unwrap(),
                    artifact["sha256"].as_str().unwrap(),
                    artifact["output_provenance"].as_str(),
                ],
            )
            .unwrap();
        }
    }

    /// Submits an `archive_create` job and authorizes `specification` at
    /// its gate, its expected catalogue rows recorded first ([`catalogue`]).
    fn submit_create(
        engine: &Engine,
        fx: &Staging7,
        codec: &Arc<Codec>,
        submission: u64,
        specification: &[u8],
        paths: usize,
    ) -> u64 {
        catalogue(fx, specification);
        let id = engine.submit_gated(submission, "7", fx.create(codec)).unwrap().id;
        let token = waiting_token(engine, id);
        let declared = Declared {
            bytes: specification.len(),
            paths,
        };
        engine
            .proceed(id, &token, Some(declared), 0, specification, true)
            .unwrap();
        id
    }

    /// The registration round job `id` waits for, with its gate token.
    pub(crate) fn presented(engine: &Engine, id: u64) -> (String, crate::jobs::Registration) {
        let deadline = Instant::now() + WAIT;
        loop {
            match engine.status(id).unwrap().gate {
                Some(GateView::Registration {
                    token,
                    registration,
                }) => return (token, registration),
                _ => {
                    assert!(Instant::now() < deadline, "job {id} presented nothing");
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    fn result(snapshot: &Snapshot) -> Value {
        summary(snapshot.result.as_ref().expect("a retained outcome")).expect("an Archive outcome")
    }

    /// Both plans in one durable operation: the CBZ is published beneath a
    /// directory that did not exist, and the 7z replaces the generated
    /// archive the application recorded there, verified by its digest. The
    /// round registers both with their published facts; once its receipt
    /// committed, the captured incumbent is disposed of and the operation
    /// settles with nothing private left. Sources are only read.
    #[test]
    fn a_create_job_publishes_replaces_and_registers_in_one_durable_operation() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        fx.write("set_webp_q90.7z", b"the archive CreatorCrate published");
        let mut plans = two_plans();
        plans[1]["incumbent"] = incumbent(&fx, "set_webp_q90.7z");
        let before = files(&fx.project());
        let engine = gated_engine();
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(plans), 2);

        // The round is registered natively: nothing is presented to the client.
        let done = settled(&engine, id);
        assert!(!matches!(done.gate, Some(GateView::Registration { .. })), "{done:?}");
        let operation = fx.operation();
        let items = fx.store().items(&operation).unwrap();
        let kinds: Vec<_> = items.iter().map(|item| (item.effect, item.path.as_str())).collect();
        assert_eq!(
            kinds,
            [
                (Effect::Publish, "out/set_jpg_q80.cbz"),
                (Effect::Capture, "set_webp_q90.7z"),
                (Effect::Replace, "set_webp_q90.7z"),
            ]
        );
        assert_eq!(items[1].registration_context.as_deref(), Some(SUPERSEDED));
        let contexts: Vec<Value> = items
            .iter()
            .filter(|item| item.effect != Effect::Capture)
            .filter_map(|item| item.registration_context.as_deref())
            .map(|context| serde_json::from_str(context).unwrap())
            .collect();
        for (context, (index, members)) in contexts.iter().zip(members.iter().enumerate()) {
            let bytes = container(members);
            assert_eq!(context["plan"], json!({ "relativePath": (["out/set_jpg_q80.cbz", "set_webp_q90.7z"])[index] }));
            assert_eq!(context["sha256"], json!(sha256(&bytes)));
            assert_eq!(context["size_bytes"], json!(bytes.len()));
            assert!(context["modified"]["seconds"].is_i64());
        }
        assert_eq!(contexts.len(), 2);

        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        assert_eq!(done.kind, "archive_create");
        // The new artifact was inserted and the owned one updated, with the
        // round's receipt, in one transaction.
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        let artifacts: Vec<(String, String, i64)> = conn
            .prepare("SELECT relative_path, sha256, size_bytes FROM generated_artifacts ORDER BY relative_path")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let artifact = |members: &[(&str, Vec<u8>)]| {
            let bytes = container(members);
            (sha256(&bytes), bytes.len() as i64)
        };
        assert_eq!(
            artifacts,
            [
                ("out/set_jpg_q80.cbz".to_owned(), artifact(&members[0]).0, artifact(&members[0]).1),
                ("set_webp_q90.7z".to_owned(), artifact(&members[1]).0, artifact(&members[1]).1),
            ]
        );
        let receipt: String = conn
            .query_row("SELECT reply FROM native_registration_receipts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(receipt, crate::persistence::generated::committed_reply(2, 2));
        let outcome = result(&done);
        assert_eq!(outcome["phase"], "settled");
        assert_eq!(outcome["registered"], true);
        let states: Vec<_> = outcome["archives"]
            .as_array()
            .unwrap()
            .iter()
            .map(|archive| (archive["path"].as_str().unwrap(), archive["state"].as_str().unwrap()))
            .collect();
        assert_eq!(
            states,
            [("out/set_jpg_q80.cbz", "published"), ("set_webp_q90.7z", "replaced")]
        );
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);

        let mut expected: Vec<_> = before
            .into_iter()
            .filter(|(path, _)| path != "set_webp_q90.7z")
            .chain([
                ("out/set_jpg_q80.cbz".to_owned(), container(&members[0])),
                ("set_webp_q90.7z".to_owned(), container(&members[1])),
            ])
            .collect();
        expected.sort();
        assert_eq!(files(&fx.project()), expected);
        // The recorded provenance is that of the public objects themselves.
        for (context, path) in contexts.iter().zip(["out/set_jpg_q80.cbz", "set_webp_q90.7z"]) {
            assert_eq!(context["provenance"], provenance(&fx, path), "{path}");
        }
        assert!(fx.native().is_empty());
        assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
        assert_eq!(engine.summary().codec, 0);
    }

    /// A stop accepted once every archive is public and registered changes
    /// nothing of the job's outcome, and only the capture the operation
    /// recorded as superseded was disposable: the job's own cleanup pass
    /// disposed of it once the replacement's registration committed.
    #[test]
    fn a_stop_after_completion_settles_succeeded_and_only_the_superseded_capture_is_disposable() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        fx.write("set_webp_q90.7z", b"the archive CreatorCrate published");
        let mut plans = two_plans();
        plans[1]["incumbent"] = incumbent(&fx, "set_webp_q90.7z");
        let engine = gated_engine();
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(plans), 2);

        let done = settled(&engine, id);
        assert!(!engine.cancel(id).unwrap().stop_requested);
        assert_eq!(engine.status(id).unwrap().state, JobState::Succeeded);
        let outcome = result(&done);
        assert_eq!(outcome["registered"], true);
        assert_eq!(outcome["phase"], "settled");
        assert!(fx.native().is_empty(), "the captured incumbent was disposed of");
        assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());

        let operation = fx.operation();
        let store = fx.store();
        let record = store.operation(&operation).unwrap().unwrap();
        let mut items = store.items(&operation).unwrap();
        store.close().unwrap();
        assert_eq!(disposition(&record, &items[1]), Some(DisposalMode::File));
        assert_eq!(disposition(&record, &items[2]), None);
        let mut unrecorded = items.swap_remove(1);
        unrecorded.registration_context = None;
        assert_eq!(disposition(&record, &unrecorded), None);
        assert_eq!(
            std::fs::read(fx.project().join("set_webp_q90.7z")).unwrap(),
            container(&members[1])
        );
    }

    /// A persistence error once archives are public fails the job with that
    /// error, and its retained result still states what was published, with
    /// the round's receipt status unknown rather than committed or refused.
    #[test]
    fn an_error_after_publication_fails_the_job_and_retains_what_was_published() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let release = fx.scratch.path.join("release");
        let render = format!(
            "while [ ! -e {} ]; do sleep 0.01; done; cat",
            quote(&release.display().to_string())
        );
        let codec = fx.codec(&render, "cat", &listing(&members[0]));
        fx.write("set_webp_q90.7z", b"the archive CreatorCrate published");
        let mut plans = two_plans();
        plans[1]["incumbent"] = incumbent(&fx, "set_webp_q90.7z");
        let engine = gated_engine();
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(plans), 2);

        // A receipt of the first round under another permit is contradictory
        // evidence the round cannot be registered or settled from.
        fx.while_rendering(&release, |conn, operation| {
            conn.execute(
                "INSERT INTO native_registration_receipts
                    (operation_id, registration_round, permit_token, reply, committed_at)
                 VALUES (?1, 1, ?2, '{}', 1)",
                rusqlite::params![operation.as_str(), "0".repeat(32)],
            )
            .unwrap();
        });

        let done = settled(&engine, id);
        let failure = failure(done.clone());
        assert!(failure.contains("committed under another permit"), "{failure}");
        assert_eq!(fx.operations(), [("registering".to_owned(), None)]);
        let outcome = result(&done);
        assert_eq!(outcome["registered"], Value::Null);
        assert_eq!(outcome["phase"], Value::Null);
        let states: Vec<_> = outcome["archives"]
            .as_array()
            .unwrap()
            .iter()
            .map(|archive| archive["state"].as_str().unwrap())
            .collect();
        assert_eq!(states, ["published", "replaced"]);
        assert_eq!(
            std::fs::read(fx.project().join("out/set_jpg_q80.cbz")).unwrap(),
            container(&members[0])
        );
        assert!(!fx.store().pending(Some(7), "projects").unwrap().is_empty());
    }

    impl Staging7 {
        /// Publishes `bytes` at `path` of project 7 in a durable operation
        /// whose publication stays pending (awaiting its registration) and
        /// that no job owns once this returns; returns its identifier.
        fn pending_publication(&self, path: &str, bytes: &[u8]) -> OperationId {
            use crate::durable::{ItemSpec, OperationSpec, prepare_unsupervised};
            let request = StagingRequest::parse(&specification(7, "7-p", false, json!([])), "7").unwrap();
            let scope = self.composition.project_scope(&request.project, 1 << 24).unwrap();
            std::fs::create_dir_all(self.project().join(path).parent().unwrap()).unwrap();
            let id = OperationId::parse(&"e".repeat(32)).unwrap();
            let mut store = self.store();
            let spec = OperationSpec {
                id: id.clone(),
                label: "Watermark".to_owned(),
                registration_context: Some("{}".to_owned()),
            };
            let (prepared, dir) = prepare_unsupervised(&mut store, &scope, spec, 1 << 24).unwrap();
            let mut executing = prepared
                .begin(vec![ItemSpec {
                    effect: Effect::Publish,
                    path: path.to_owned(),
                    source_path: None,
                    registration_context: Some("{}".to_owned()),
                }])
                .unwrap();
            let mut writer = dir.workspace().create_stage("published", bytes.len() as u64).unwrap();
            writer.write(bytes).unwrap();
            let stage = writer.finish().unwrap();
            let executed = executing.publish(&dir, dir.workspace(), stage).unwrap();
            executed.recorded.unwrap();
            assert!(executed.outcome.is_ok());
            executing.finish().unwrap();
            drop(dir);
            store.close().unwrap();
            id
        }
    }

    /// The business rows, the receipt and the round's settlement commit
    /// together: a round whose operation cannot move on commits none of them,
    /// which is an error and never a refusal. The job fails with every
    /// archive public and its registration unknown; the operation stays
    /// `registering`, protected, and a later recovery check registers the
    /// same round exactly once.
    #[test]
    fn a_round_whose_operation_cannot_move_on_commits_nothing_and_stays_due() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let release = fx.scratch.path.join("release");
        let render = format!(
            "while [ ! -e {} ]; do sleep 0.01; done; cat",
            quote(&release.display().to_string())
        );
        let codec = fx.codec(&render, "cat", &listing(&members[0]));
        let engine = gated_engine();
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(two_plans()), 2);
        fx.while_rendering(&release, |conn, _| {
            conn.execute_batch(
                "CREATE TRIGGER refuse_advance BEFORE UPDATE OF phase ON native_operations
                 WHEN OLD.phase = 'registering'
                 BEGIN SELECT RAISE(ABORT, 'advance refused'); END;",
            )
            .unwrap();
        });
        let done = settled(&engine, id);
        let failure = failure(done.clone());
        assert!(failure.contains("advance refused"), "{failure}");
        let outcome = result(&done);
        assert_eq!(outcome["registered"], Value::Null);
        assert_eq!(outcome["phase"], Value::Null);
        assert_eq!(fx.operations(), [("registering".to_owned(), None)]);
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        let rows = |table: &str| -> i64 {
            conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0)).unwrap()
        };
        assert_eq!((rows("generated_artifacts"), rows("native_registration_receipts")), (0, 0));

        // Recovery registers the same round from the records, once.
        fx.drop_trigger("refuse_advance");
        assert!(!fx.store().pending(Some(7), "projects").unwrap().is_empty());
        let check = json!({
            "kind": "recovery",
            "project": "7",
            "scope": { "project_id": 7, "directory": "7-p", "archived": false },
            "action": "check",
        });
        let request = crate::recovery::job::parse(check.as_object().unwrap(), "7", &engine).unwrap();
        let composition = Composition::open(
            &fx.scratch.path.join("app.db"),
            GENERATION,
            &fx.scratch.path.join("projects"),
            &fx.scratch.path.join("native"),
            "projects",
        )
        .unwrap()
        .with_dispositions(disposition);
        crate::recovery::generated::writing(&engine, &fx.scratch.path.join("app.db"));
        let work = Work::Recovery {
            composition: Arc::new(composition),
            request,
        };
        let check = engine.submit(2, "7", work).unwrap().id;
        assert_eq!(settled(&engine, check).state, JobState::Succeeded);
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
        assert_eq!((rows("generated_artifacts"), rows("native_registration_receipts")), (2, 1));
        assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
    }

    /// An archive whose publication outcome cannot be recorded keeps the
    /// state its filesystem call established: it is reported published, not
    /// uncertain. Nothing further is attempted, the job fails, and the
    /// unrecorded item stays planned and protected for recovery.
    #[test]
    fn an_unrecordable_publication_stays_published() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        // Rendering waits for the test, so the refusal is installed once the
        // job has opened its database: an open refuses a foreign trigger.
        let release = fx.scratch.path.join("release");
        let render = format!(
            "while [ ! -e {} ]; do sleep 0.01; done; cat",
            quote(&release.display().to_string())
        );
        let codec = fx.codec(&render, "cat", &listing(&members[0]));
        let engine = gated_engine();
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(two_plans()), 2);
        wait_until("the job renders", || engine.summary().codec == 1);
        rusqlite::Connection::open(fx.scratch.path.join("app.db"))
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER refuse_outcome BEFORE UPDATE ON native_operation_items
                 WHEN NEW.state <> 'planned'
                 BEGIN SELECT RAISE(ABORT, 'outcome refused'); END;",
            )
            .unwrap();
        std::fs::write(&release, b"").unwrap();

        let done = settled(&engine, id);
        let failure = failure(done.clone());
        assert!(failure.contains("could not be recorded"), "{failure}");
        let outcome = result(&done);
        assert_eq!(outcome["registered"], Value::Null);
        let states: Vec<_> = outcome["archives"]
            .as_array()
            .unwrap()
            .iter()
            .map(|archive| archive["state"].as_str().unwrap())
            .collect();
        assert_eq!(states, ["published", "not_attempted"]);
        assert_eq!(
            std::fs::read(fx.project().join("out/set_jpg_q80.cbz")).unwrap(),
            container(&members[0])
        );
        assert!(!fx.project().join("set_webp_q90.7z").exists());
        assert_eq!(fx.operations(), [("executing".to_owned(), None)]);
        fx.drop_trigger("refuse_outcome");
        assert!(!fx.store().pending(Some(7), "projects").unwrap().is_empty());
    }

    /// A stop is the outcome of the archives it left unapplied, never a
    /// failure; a refusal or uncertainty is one, and only a batch entirely
    /// public and registered completed, which no later error undoes.
    #[test]
    fn a_stop_settles_as_the_stop_and_only_complete_batches_complete() {
        let settlement = |outcome: &CreateOutcome, stopped: bool| {
            let done = completed(outcome);
            let failure = crate::jobs::processing_failure(done, outcome.failure.as_deref(), || {
                incomplete(outcome, stopped)
            });
            (done, failure)
        };
        let outcome = |states: &[OutputState], registered: Option<bool>| CreateOutcome {
            kind: &CREATE,
            operation_id: String::new(),
            outputs: states
                .iter()
                .map(|&state| OutputResult {
                    path: "a.cbz".to_owned(),
                    state,
                    size_bytes: 0,
                    sha256: Some([0; 32]),
                    reason: None,
                    detail: None,
                })
                .collect(),
            registered,
            refusal: None,
            phase: Some(Phase::Cleanup),
            failure: None,
            unrecorded: None,
        };
        use OutputState::{NotAttempted, NotPublished, Published, Replaced, Stopped, Uncertain};
        let complete = outcome(&[Published, Replaced], Some(true));
        assert_eq!(settlement(&complete, true), (true, None));
        assert_eq!(settlement(&complete, false), (true, None));
        for states in [&[Published, Stopped][..], &[Stopped, NotAttempted], &[Replaced, NotAttempted]] {
            assert_eq!(settlement(&outcome(states, Some(true)), true), (false, None), "{states:?}");
        }
        assert_eq!(settlement(&outcome(&[Stopped], None), true), (false, None));
        for state in [NotPublished, Uncertain] {
            let (completed, failure) = settlement(&outcome(&[Published, state], Some(true)), true);
            assert!(!completed && failure.unwrap().contains(state.name()));
        }
        // An uncommitted round is a failure, a stop or not; a refused one
        // names its refusal.
        let (completed, failure) = settlement(&outcome(&[Published, Replaced], Some(false)), true);
        assert!(!completed && failure.unwrap().contains("did not commit"));
        let mut refused = outcome(&[Published, Replaced], Some(false));
        refused.refusal = Some("stale".to_owned());
        assert!(settlement(&refused, true).1.unwrap().contains("was refused: stale"));
        // An error after a complete batch, of its cleanup, bookkeeping or
        // connection, leaves the work complete; before completion it is the
        // job's failure, even beside a stop.
        let mut outstanding = outcome(&[Published, Replaced], Some(true));
        outstanding.failure = Some("the native database connection did not close".to_owned());
        assert_eq!(settlement(&outstanding, false), (true, None));
        for (states, registered) in [(&[Published, Replaced][..], None), (&[Published, Stopped], Some(true))] {
            let mut failed = outcome(states, registered);
            failed.failure = Some("an outcome could not be recorded".to_owned());
            for stopped in [true, false] {
                let (completed, failure) = settlement(&failed, stopped);
                assert!(!completed && failure.unwrap().contains("could not be recorded"));
            }
        }
    }

    /// The settled job `id`, whose round, if any, it registered natively.
    fn commit_and_settle(engine: &Engine, _: &Staging7, id: u64) -> Snapshot {
        settled(engine, id)
    }

    /// The validation before rendering refuses only the archive whose
    /// destination is occupied by something the application did not
    /// authorize replacing, is not a regular file reached without following
    /// a link, or lies beneath a file: that archive is not rendered and is
    /// reported not published with its classification, while the other is
    /// rendered, published and registered, and the job fails. A missing
    /// member source fails only the archive it belongs to, at its own
    /// no-follow open, so the independent archive still publishes.
    #[test]
    fn an_ineligible_destination_or_a_missing_member_refuses_only_its_own_archive() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let engine = gated_engine();
        let authorized = {
            let mut plans = two_plans();
            plans[1]["incumbent"] = json!({ "sha256": sha256(b"anything") });
            plans
        };
        let target = fx.project().join("set_webp_q90.7z");
        let out = fx.project().join("out");
        let cases: [(&dyn Fn(), Value, usize, &str, &str); 4] = [
            (
                &|| std::fs::write(&target, "a file the application never published").unwrap(),
                two_plans(),
                1,
                "occupied",
                "the destination already exists and replacing it is not authorized",
            ),
            (
                &|| std::fs::create_dir(&target).unwrap(),
                authorized.clone(),
                1,
                "wrong_type",
                "occupied by something CreatorCrate may not replace",
            ),
            (
                &|| std::os::unix::fs::symlink("c.gif", &target).unwrap(),
                authorized,
                1,
                "link",
                "occupied by something CreatorCrate may not replace",
            ),
            (
                &|| std::fs::write(&out, "a file named like the directory").unwrap(),
                two_plans(),
                0,
                "wrong_type",
                "archive \"out/set_jpg_q80.cbz\"",
            ),
        ];
        for (n, (occupy, plans, refused, reason, expected)) in cases.into_iter().enumerate() {
            let published = 1 - refused;
            let codec = fx.codec("cat", "cat", &listing(&members[0]));
            let _ = std::fs::remove_file(fx.scratch.path.join("calls"));
            occupy();
            let id = submit_create(&engine, &fx, &codec, n as u64 + 1, &create_specification(plans), 2);
            let done = commit_and_settle(&engine, &fx, id);
            let outcome = result(&done);
            let message = failure(done);
            assert!(message.contains("was not published"), "{message}");
            let archives = outcome["archives"].as_array().unwrap();
            assert_eq!(archives[published]["state"], "published");
            assert_eq!(archives[refused]["state"], "not_published");
            assert_eq!(archives[refused]["reason"], reason);
            assert_eq!(archives[refused]["sha256"], Value::Null);
            let detail = archives[refused]["detail"].as_str().unwrap();
            assert!(detail.contains(expected), "{detail}");
            assert_eq!(outcome["registered"], true);
            // Only the published archive's members were rendered.
            let renders = fx.calls().iter().filter(|call| call.starts_with("archive_render")).count();
            assert_eq!(renders, 2, "{:?}", fx.calls());
            let path = if published == 0 { "out/set_jpg_q80.cbz" } else { "set_webp_q90.7z" };
            assert_eq!(
                std::fs::read(fx.project().join(path)).unwrap(),
                container(&members[published])
            );
            assert!(fx.native().is_empty());
            assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
            // Each case plans against its own catalogue: an owned row another
            // case recorded would correctly refuse a new artifact here.
            rusqlite::Connection::open(fx.scratch.path.join("app.db"))
                .unwrap()
                .execute("DELETE FROM generated_artifacts", [])
                .unwrap();
            for path in [&target, &out] {
                let _ = std::fs::remove_dir_all(path);
                let _ = std::fs::remove_file(path);
            }
        }
        assert_eq!(fx.operations(), vec![("settled".to_owned(), Some("resolved".to_owned())); 4]);

        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let _ = std::fs::remove_file(fx.scratch.path.join("calls"));
        let mut missing = two_plans();
        missing[1]["entries"][0]["source"] = json!("art/missing.png");
        let id = submit_create(&engine, &fx, &codec, 5, &create_specification(missing), 2);
        let done = commit_and_settle(&engine, &fx, id);
        let outcome = result(&done);
        let message = failure(done);
        assert!(message.contains("art/missing.png"), "{message}");
        let archives = outcome["archives"].as_array().unwrap();
        assert_eq!(archives[0]["state"], "published");
        assert_eq!(outcome["registered"], true);
        assert_eq!(archives[1]["state"], "not_published");
        assert_eq!(archives[1]["sha256"], Value::Null);
        assert!(archives[1]["detail"].as_str().unwrap().contains("art/missing.png"));
        assert_eq!(
            std::fs::read(fx.project().join("out/set_jpg_q80.cbz")).unwrap(),
            container(&members[0])
        );
        assert!(!fx.project().join("set_webp_q90.7z").exists());
        assert!(fx.native().is_empty());
        assert_eq!(fx.operations()[4], ("settled".to_owned(), Some("resolved".to_owned())));
        assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
        let renders = fx.calls().iter().filter(|call| call.starts_with("archive_render")).count();
        assert_eq!(renders, 2, "only the independent archive's members are rendered: {:?}", fx.calls());
    }

    /// An authorized replacement is decided where the incumbent is captured,
    /// by the recorded bytes alone, read once there: not before rendering.
    /// Rendering protects no destination. An incumbent edited while the
    /// batch renders, as by another operation that completed meanwhile, is
    /// refused at the capture with nothing captured: it stays as it is, the
    /// replacement settles not applied and protects nothing, and the
    /// independent archive is published and registered. An incumbent that
    /// held other bytes when the job began, and holds the recorded bytes in
    /// another file by the time it is captured, is replaced: the earlier look
    /// authorized nothing, and identity is not compared.
    #[test]
    fn an_incumbent_is_replaced_only_while_it_holds_the_recorded_bytes_where_it_is_captured() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let release = fx.scratch.path.join("release");
        let render = format!(
            "while [ ! -e {} ]; do sleep 0.01; done; cat",
            quote(&release.display().to_string())
        );
        let codec = fx.codec(&render, "cat", &listing(&members[0]));
        let engine = gated_engine();
        let recorded = b"the archive CreatorCrate published";
        let destination = fx.project().join("set_webp_q90.7z");
        let mut plans = two_plans();
        plans[1]["incumbent"] = json!({ "sha256": sha256(recorded) });
        let specification = create_specification(plans);
        let rendering = |id: u64| {
            wait_until("the job renders", || engine.summary().codec == 1);
            assert!(engine.status(id).unwrap().state == JobState::Running);
            // Private rendering holds no destination: nothing is protected.
            assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
        };

        // Edited while the batch renders.
        fx.write("set_webp_q90.7z", recorded);
        let id = submit_create(&engine, &fx, &codec, 1, &specification, 2);
        rendering(id);
        std::fs::write(&destination, b"edited by another operation meanwhile").unwrap();
        std::fs::write(&release, b"").unwrap();
        let done = commit_and_settle(&engine, &fx, id);
        let outcome = result(&done);
        let message = failure(done);
        assert!(message.contains("no longer holds the generated output"), "{message}");
        assert_eq!(outcome["archives"][0]["state"], "published");
        assert_eq!(outcome["archives"][1]["state"], "not_published");
        assert_eq!(outcome["archives"][1]["reason"], "changed");
        assert_eq!(outcome["registered"], true);
        assert_eq!(std::fs::read(&destination).unwrap(), b"edited by another operation meanwhile");
        assert_eq!(
            std::fs::read(fx.project().join("out/set_jpg_q80.cbz")).unwrap(),
            container(&members[0])
        );
        assert!(fx.native().is_empty());
        assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
        // Only the published archive joined the committed round; the refused
        // replacement's items settled not applied, protecting nothing.
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        let items: Vec<(String, String, i64, Option<i64>)> = conn
            .prepare("SELECT effect, state, pending, registered_round FROM native_operation_items ORDER BY ordinal")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let item = |effect: &str, state: &str, round| (effect.to_owned(), state.to_owned(), 0, round);
        assert_eq!(
            items,
            [
                item("publish", "applied", Some(1)),
                item("capture", "not_applied", None),
                item("replace", "not_applied", None),
            ]
        );
        drop(conn);

        // Other bytes at the start, the recorded bytes in another file by
        // the capture.
        std::fs::remove_dir_all(fx.project().join("out")).unwrap();
        // The application forgets the archive it registered there with its file.
        rusqlite::Connection::open(fx.scratch.path.join("app.db"))
            .unwrap()
            .execute("DELETE FROM generated_artifacts WHERE relative_path = 'out/set_jpg_q80.cbz'", [])
            .unwrap();
        std::fs::remove_file(&release).unwrap();
        let id = submit_create(&engine, &fx, &codec, 2, &specification, 2);
        rendering(id);
        let copy = fx.project().join("copy");
        std::fs::write(&copy, recorded).unwrap();
        std::fs::rename(&copy, &destination).unwrap();
        std::fs::write(&release, b"").unwrap();
        let done = commit_and_settle(&engine, &fx, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        let outcome = result(&done);
        assert_eq!(outcome["archives"][1]["state"], "replaced");
        assert_eq!(outcome["archives"][1]["reason"], Value::Null);
        assert_eq!(std::fs::read(&destination).unwrap(), container(&members[1]));
        assert!(fx.native().is_empty());
        assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
    }

    /// The business authorization of each archive is checked against the
    /// catalogue in its admission transaction, not before rendering and not
    /// after its physical effect (WP3-D1, WP3-D2). While the batch renders,
    /// protecting nothing: (1) another operation registers an artifact where
    /// the new CBZ was planned, and the replaced 7z's row gets a descriptive
    /// refresh (size, update time). The CBZ is refused at admission, its
    /// `out/` directory never created; the 7z is still replaced, and only
    /// its items join the committed round. (2) The 7z's row changes owner
    /// facts (its output provenance): the replacement is refused at
    /// admission, before its incumbent is read or captured, and the
    /// independent CBZ is published and registered. (3) The CBZ is planned
    /// to update the comic indexed at its destination, which a refresh
    /// leaves at a source generation the registration cannot advance: the
    /// CBZ is refused at admission and the 7z replaced; one below that
    /// limit, the CBZ is published (RC-02-WP3-C2A).
    #[test]
    fn business_authorization_is_checked_at_admission_and_survives_a_descriptive_refresh() {
        let recorded = b"the archive CreatorCrate published";
        let mut plans = two_plans();
        plans[1]["incumbent"] = json!({ "sha256": sha256(recorded) });
        let specification = create_specification(plans.clone());
        plans[0]["authorization"] = json!({ "archive": { "kind": "cbz", "artifact": null, "comic": 300 } });
        let companion = create_specification(plans);
        let run_with = |specification: &[u8], during: &dyn Fn(&rusqlite::Connection)| {
            let fx = Staging7::new();
            let sources = sources(&fx);
            let members = two_plan_members(&sources);
            let release = fx.scratch.path.join("release");
            let render = format!(
                "while [ ! -e {} ]; do sleep 0.01; done; cat",
                quote(&release.display().to_string())
            );
            let codec = fx.codec(&render, "cat", &listing(&members[0]));
            let engine = gated_engine();
            fx.write("set_webp_q90.7z", recorded);
            let id = submit_create(&engine, &fx, &codec, 1, specification, 2);
            wait_until("the job renders", || engine.summary().codec == 1);
            assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
            let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
            conn.pragma_update(None, "foreign_keys", false).unwrap();
            during(&conn);
            std::fs::write(&release, b"").unwrap();
            let done = commit_and_settle(&engine, &fx, id);
            let items: Vec<(String, String, i64, Option<i64>, Option<String>)> = conn
                .prepare("SELECT effect, state, pending, registered_round, detail FROM native_operation_items ORDER BY ordinal")
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert!(fx.native().is_empty());
            assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
            (fx, members, result(&done), done, items)
        };
        let run = |during: &dyn Fn(&rusqlite::Connection)| {
            let (fx, members, outcome, done, items) = run_with(&specification, during);
            (fx, members, outcome, failure(done), items)
        };

        let (fx, members, outcome, message, items) = run(&|conn| {
            conn.execute_batch(
                "INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
                     VALUES (7, 'out/set_jpg_q80.cbz', 'cbz', 'archives', 'ff', 1);
                 UPDATE generated_artifacts SET size_bytes = 99, updated_at = datetime('now', '+1 day')
                     WHERE id = 101;",
            )
            .unwrap();
        });
        assert!(message.contains("set_jpg_q80.cbz"), "{message}");
        assert_eq!(outcome["archives"][0]["state"], "not_published");
        assert_eq!(outcome["archives"][0]["reason"], "not_admitted");
        let detail = outcome["archives"][0]["detail"].as_str().unwrap();
        assert!(detail.contains("not authorized") && detail.contains("now recorded"), "{detail}");
        assert!(!fx.project().join("out").exists(), "no public directory for a refused output");
        assert_eq!(outcome["archives"][1]["state"], "replaced");
        assert_eq!(outcome["registered"], true);
        assert_eq!(std::fs::read(fx.project().join("set_webp_q90.7z")).unwrap(), container(&members[1]));
        let states: Vec<_> = items.iter().map(|(e, s, p, r, _)| (e.as_str(), s.as_str(), *p, *r)).collect();
        assert_eq!(
            states,
            [("publish", "not_applied", 0, None), ("capture", "applied", 0, Some(1)), ("replace", "applied", 0, Some(1))]
        );
        assert!(items[0].4.as_deref().unwrap().contains("not authorized"));

        let (fx, members, outcome, message, items) = run(&|conn| {
            conn.execute("UPDATE generated_artifacts SET output_provenance = 'v1:1:2:3' WHERE id = 101", [])
                .unwrap();
        });
        assert!(message.contains("set_webp_q90.7z"), "{message}");
        assert_eq!(outcome["archives"][0]["state"], "published");
        assert_eq!(outcome["archives"][1]["state"], "not_published");
        assert_eq!(outcome["archives"][1]["reason"], "not_admitted");
        assert_eq!(outcome["registered"], true);
        // Never captured: the incumbent is where it was, as it was.
        assert_eq!(std::fs::read(fx.project().join("set_webp_q90.7z")).unwrap(), recorded);
        assert_eq!(
            std::fs::read(fx.project().join("out/set_jpg_q80.cbz")).unwrap(),
            container(&members[0])
        );
        let states: Vec<_> = items.iter().map(|(e, s, p, r, _)| (e.as_str(), s.as_str(), *p, *r)).collect();
        assert_eq!(
            states,
            [("publish", "applied", 0, Some(1)), ("capture", "not_applied", 0, None), ("replace", "not_applied", 0, None)]
        );

        for (generation, admitted) in [(9_007_199_254_740_991_i64, false), (9_007_199_254_740_990, true)] {
            let (fx, _, outcome, done, items) = run_with(&companion, &|conn| {
                conn.execute(
                    "INSERT INTO assets (id, project_id, relative_path, filename, extension, source_generation)
                     VALUES (300, 7, 'out/set_jpg_q80.cbz', 'set_jpg_q80.cbz', 'cbz', ?1)",
                    [generation],
                )
                .unwrap();
            });
            assert_eq!(outcome["archives"][1]["state"], "replaced");
            assert_eq!(outcome["registered"], true);
            if admitted {
                assert_eq!(done.state, JobState::Succeeded, "{done:?}");
                assert_eq!(outcome["archives"][0]["state"], "published");
                continue;
            }
            assert!(failure(done).contains("set_jpg_q80.cbz"));
            assert_eq!(outcome["archives"][0]["reason"], "not_admitted");
            let detail = outcome["archives"][0]["detail"].as_str().unwrap();
            assert!(detail.contains("source generation its registration cannot advance"), "{detail}");
            assert!(!fx.project().join("out").exists(), "no public directory for a refused output");
            assert_eq!((items[0].1.as_str(), items[0].2, items[0].3), ("not_applied", 0, None));
        }
    }

    /// A stop accepted once the operation is prepared, before its first
    /// member: no source is opened and no codec runs, the bound staging is
    /// removed and the preparation settles as abandoned.
    #[test]
    fn a_stop_during_staging_abandons_the_preparation_without_residue() {
        let fx = Staging7::new();
        let _ = sources(&fx);
        let codec = fx.codec("cat", "cat", "");
        let before = files(&fx.project());
        let spec = create_specification(two_plans());
        let engine = gated_engine();
        let (id_sender, id) = std::sync::mpsc::channel();
        let own = Arc::clone(&engine);
        let composition = Arc::clone(&fx.composition);
        let body_codec = Arc::clone(&codec);
        let body = test_work(move |execution| {
            assert!(own.cancel(id.recv().unwrap()).unwrap().stop_requested);
            run_create(&composition, &body_codec, "7", execution)
        });
        let job = engine.submit_gated(1, "7", body).unwrap().id;
        id_sender.send(job).unwrap();
        let declared = Declared {
            bytes: spec.len(),
            paths: 2,
        };
        let token = waiting_token(&engine, job);
        engine.proceed(job, &token, Some(declared), 0, &spec, true).unwrap();
        assert_eq!(settled(&engine, job).state, JobState::Cancelled);
        assert!(fx.calls().is_empty());
        assert!(fx.native().is_empty());
        assert_eq!(files(&fx.project()), before);
        assert_eq!(
            fx.operations(),
            [("settled".to_owned(), Some(crate::durable::ABANDONED.to_owned()))]
        );
    }

    #[test]
    fn create_specifications_require_registration_and_well_formed_authority() {
        let parse = |plans: Value| CreateRequest::parse(&create_specification(plans), "7");
        let request = parse(two_plans()).unwrap();
        assert_eq!(request.registration.as_str(), json!({ "operation": "archives", "version": 2 }).to_string());
        assert_eq!(request.publications.len(), 2);
        assert!(request.publications.iter().all(|p| p.incumbent.is_none()));
        let mut plans = two_plans();
        plans[1]["incumbent"] = json!({ "sha256": sha256(b"x") });
        assert_eq!(
            parse(plans).unwrap().publications[1].incumbent,
            Some(generated::Incumbent { sha256: Sha256::digest(b"x").into() })
        );
        for (incumbent, expected) in [
            (json!({ "sha256": sha256(b"x").to_uppercase() }), "64 lower-case"),
            (json!({ "provenance": "v1:1:2:3" }), "64 lower-case"),
            (json!(sha256(b"x")), "must be an object"),
        ] {
            let mut plans = two_plans();
            plans[0]["incumbent"] = incumbent;
            let error = parse(plans).unwrap_err();
            assert!(error.contains(expected) && error.starts_with("archives[0]: \"incumbent\""), "{error}");
        }
        let without = specification(7, "7-p", false, two_plans());
        assert!(CreateRequest::parse(&without, "7").unwrap_err().contains("\"registration\""));
        let mut plans = two_plans();
        plans[0]["registration"] = json!({ "big": "x".repeat(MAX_OUTPUT_CONTEXT_BYTES) });
        let mut spec: Value = serde_json::from_slice(&specification(7, "7-p", false, plans)).unwrap();
        spec["registration"] = json!({});
        spec["archives"][1]["registration"] = json!({});
        let error = CreateRequest::parse(spec.to_string().as_bytes(), "7").unwrap_err();
        assert!(error.contains("exceeds"), "{error}");
    }

    /// A `width` x `height` RGB PNG, its image data in one stored deflate
    /// block.
    pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
        let mut raw = Vec::new();
        for y in 0..height {
            raw.push(0);
            for x in 0..width {
                raw.extend([(x * 60) as u8, (y * 60) as u8, 128]);
            }
        }
        let length = raw.len() as u16;
        let mut zlib = vec![0x78, 0x01, 0x01];
        zlib.extend(length.to_le_bytes());
        zlib.extend((!length).to_le_bytes());
        zlib.extend(&raw);
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in &raw {
            a = (a + u32::from(byte)) % 65521;
            b = (b + a) % 65521;
        }
        zlib.extend(((b << 16) | a).to_be_bytes());
        fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
            out.extend((data.len() as u32).to_be_bytes());
            let mut crc = Crc32::new();
            crc.update(kind);
            crc.update(data);
            out.extend(kind);
            out.extend(data);
            out.extend(crc.finish().to_be_bytes());
        }
        let mut header = Vec::new();
        header.extend(width.to_be_bytes());
        header.extend(height.to_be_bytes());
        header.extend([8, 2, 0, 0, 0]);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut out, b"IHDR", &header);
        chunk(&mut out, b"IDAT", &zlib);
        chunk(&mut out, b"IEND", &[]);
        out
    }

    /// A `width` x `height` 24-bit bottom-up BMP.
    fn bmp(width: u32, height: u32) -> Vec<u8> {
        let row = (width * 3 + 3) & !3;
        let data = row * height;
        let mut out = b"BM".to_vec();
        out.extend((54 + data).to_le_bytes());
        out.extend([0u8; 4]);
        out.extend(54u32.to_le_bytes());
        out.extend(40u32.to_le_bytes());
        out.extend(width.to_le_bytes());
        out.extend(height.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(24u16.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(data.to_le_bytes());
        out.extend(2835u32.to_le_bytes());
        out.extend(2835u32.to_le_bytes());
        out.extend([0u8; 8]);
        for y in 0..height {
            for x in 0..width {
                out.extend([200, (y * 60) as u8, (x * 60) as u8]);
            }
            out.extend(vec![0u8; (row - width * 3) as usize]);
        }
        out
    }

    /// The real codec adapter, when `CREATORCRATE_CODEC_NODE` and
    /// `CREATORCRATE_CODEC_ADAPTER` name it: renders PNG and BMP sources as
    /// JPEG and WebP members, encodes a CBZ (listed and checked by the
    /// adapter) and a 7z (checked by the encoder before it writes), and
    /// records each digest over exactly the staged bytes.
    #[test]
    fn the_real_codec_adapter_stages_zip_and_7z_archives() {
        let (Some(node), Some(adapter)) = (
            std::env::var_os("CREATORCRATE_CODEC_NODE"),
            std::env::var_os("CREATORCRATE_CODEC_ADAPTER"),
        ) else {
            eprintln!("skipped: CREATORCRATE_CODEC_NODE and CREATORCRATE_CODEC_ADAPTER are not set");
            return;
        };
        let codec = Arc::new(Codec::node(Path::new(&node), Path::new(&adapter), None).unwrap());
        let fx = Staging7::new();
        fx.write("pages/01.png", &png(4, 3));
        fx.write("pages/02.bmp", &bmp(5, 3));
        let before = files(&fx.project());
        let plans = json!([
            {
                "format": "cbz", "image_format": "jpeg", "quality": 80, "path": "set_jpg_q80.cbz",
                "entries": [
                    { "source": "pages/01.png", "name": "pages/01.jpg" },
                    { "source": "pages/02.bmp", "name": "pages/02.jpg" },
                ],
            },
            {
                "format": "7z", "image_format": "webp", "quality": 80, "lossless": false,
                "path": "set_webp_q80.7z",
                "entries": [
                    { "source": "pages/02.bmp", "name": "pages/02.webp" },
                    { "source": "pages/01.png", "name": "pages/01.webp" },
                ],
            },
        ]);
        let (done, archives, stages) =
            stage_directly(&fx, &codec, specification(7, "7-p", false, plans));
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        assert_eq!(stages, ["archive-0.cbz", "archive-1.7z"]);
        assert_eq!(archives.len(), 2);
        assert!(archives[0].bytes.starts_with(b"PK\x03\x04"));
        assert!(archives[1].bytes.starts_with(&[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C]));
        for archive in &archives {
            assert_eq!(archive.entries, 2);
            assert_digest(archive);
            eprintln!(
                "real adapter: {} ({:?}): {} bytes, sha256 {}",
                archive.path,
                archive.container,
                archive.len,
                hex(&archive.sha256)
            );
        }
        assert!(fx.native().is_empty());
        assert_eq!(files(&fx.project()), before);
    }
    /// The durable body with the real codec adapter, under the same
    /// environment gate: a CBZ published beneath a directory it creates and
    /// a 7z replacing the generated archive recorded at its destination,
    /// registered in one committed round, with every published byte the
    /// digest the operation recorded.
    #[test]
    fn the_real_codec_adapter_creates_publishes_and_registers_archives() {
        let (Some(node), Some(adapter)) = (
            std::env::var_os("CREATORCRATE_CODEC_NODE"),
            std::env::var_os("CREATORCRATE_CODEC_ADAPTER"),
        ) else {
            eprintln!("skipped: CREATORCRATE_CODEC_NODE and CREATORCRATE_CODEC_ADAPTER are not set");
            return;
        };
        let codec = Arc::new(Codec::node(Path::new(&node), Path::new(&adapter), None).unwrap());
        let fx = Staging7::new();
        fx.write("pages/01.png", &png(4, 3));
        fx.write("pages/02.bmp", &bmp(5, 3));
        fx.write("set_webp_q80.7z", b"the archive CreatorCrate published");
        let recorded = incumbent(&fx, "set_webp_q80.7z");
        let sources = [
            ("pages/01.png".to_owned(), png(4, 3)),
            ("pages/02.bmp".to_owned(), bmp(5, 3)),
        ];
        let plans = json!([
            {
                "format": "cbz", "image_format": "jpeg", "quality": 80, "path": "out/set_jpg_q80.cbz",
                "entries": [
                    { "source": "pages/01.png", "name": "pages/01.jpg" },
                    { "source": "pages/02.bmp", "name": "pages/02.jpg" },
                ],
            },
            {
                "format": "7z", "image_format": "webp", "quality": 80, "lossless": false,
                "path": "set_webp_q80.7z",
                "entries": [
                    { "source": "pages/02.bmp", "name": "pages/02.webp" },
                    { "source": "pages/01.png", "name": "pages/01.webp" },
                ],
            },
        ]);
        let mut plans = plans;
        plans[1]["incumbent"] = recorded;
        let engine = gated_engine();
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(plans), 2);
        let done = settled(&engine, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        let outcome = result(&done);
        assert_eq!((outcome["phase"].as_str(), outcome["registered"].as_bool()), (Some("settled"), Some(true)));
        for (archive, (state, magic)) in outcome["archives"].as_array().unwrap().iter().zip([
            ("published", &b"PK\x03\x04"[..]),
            ("replaced", &[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C][..]),
        ]) {
            let path = archive["path"].as_str().unwrap();
            let bytes = std::fs::read(fx.project().join(path)).unwrap();
            assert_eq!(archive["state"], state);
            assert!(bytes.starts_with(magic), "{path}");
            assert_eq!(archive["sha256"], json!(sha256(&bytes)));
            assert_eq!(archive["size_bytes"], json!(bytes.len()));
            eprintln!(
                "real adapter: {path} {state}: {} bytes, sha256 {}",
                bytes.len(),
                archive["sha256"].as_str().unwrap()
            );
        }
        for (path, bytes) in &sources {
            assert_eq!(&std::fs::read(fx.project().join(path)).unwrap(), bytes);
        }
        assert!(fx.native().is_empty());
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
    }

    /// Records, under the store's generation, an Archive operation of project
    /// 7 whose one publication at `path` was applied and recorded with its
    /// facts, its round issued: what a producer leaves `registering` when its
    /// registration did not commit. Nothing of it is on storage.
    fn registering_archive(store: &mut Store, n: u8, path: &str) -> crate::persistence::registration::RegistrationRequest {
        let facts = json!({
            "plan": { "relativePath": path },
            "authorization": { "archive": { "kind": "zip", "artifact": null } },
            "sha256": "a".repeat(64),
            "size_bytes": 10,
            "modified": { "seconds": 1_700_000_000, "nanoseconds": 0 },
            "provenance": null,
        });
        registering_generated(store, n, path, json!({ "operation": "archives", "version": 2 }), facts)
    }

    /// As [`registering_archive`], with the operation's registration
    /// `context` and the publication's recorded `facts`.
    fn registering_generated(
        store: &mut Store,
        n: u8,
        path: &str,
        context: Value,
        facts: Value,
    ) -> crate::persistence::registration::RegistrationRequest {
        use crate::persistence::records::{ItemOutcome, ItemState, NewItem, NewOperation};
        let id = OperationId::parse(&format!("{n:032x}")).unwrap();
        store
            .write(|w| {
                w.insert_operation(&NewOperation {
                    id: id.clone(),
                    label: CREATE.label.to_owned(),
                    project_id: Some(7),
                    root_label: "projects".to_owned(),
                    private_dir: crate::durable::private_dir(&id),
                    registration_context: Some(context.to_string()),
                })?;
                w.advance(&id, Phase::Preparing, Phase::Executing)?;
                w.insert_item(
                    &id,
                    &NewItem {
                        ordinal: 0,
                        effect: Effect::Publish,
                        path: path.to_owned(),
                        source_path: None,
                        registration_context: Some(facts.to_string()),
                    },
                )?;
                w.admit_item(&id, 0)?;
                w.record_item(
                    &id,
                    0,
                    &ItemOutcome {
                        state: ItemState::Applied,
                        stage_name: None,
                        stage_length: None,
                        retained_slot: None,
                        retained_kind: None,
                        pending: true,
                        detail: None,
                    },
                )?;
                Ok(w.issue_registration(&id)?.expect("an eligible round"))
            })
            .unwrap()
    }

    /// E1-R1 F2 and REG-01: one operation's registration failure is its
    /// own. The project's first operation's round has lost its members
    /// (contradictory durable evidence): its registration attempt fails
    /// persistently, which is no refusal, and the check reports it on that
    /// operation, which stays `registering` and protected. The second meets
    /// a receipt of its round under another permit already in the pass's
    /// settlement of its round, reported on it as a database failure of its
    /// own. The check still registers and settles the independent operation
    /// after both, and the job succeeds: nothing unrelated is reported
    /// failed.
    #[test]
    fn one_operations_registration_failure_never_withholds_another_operations_registration() {
        let fx = Staging7::new();
        let mut store = fx.store();
        let blocked = registering_archive(&mut store, 1, "out/a.zip");
        let contradicted = registering_archive(&mut store, 2, "out/c.zip");
        let eligible = registering_archive(&mut store, 3, "out/b.zip");
        store.close().unwrap();
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        conn.execute(
            "UPDATE native_operation_items SET registered_round = NULL WHERE operation_id = ?1",
            [blocked.operation_id.as_str()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO native_registration_receipts
                (operation_id, registration_round, permit_token, reply, committed_at)
             VALUES (?1, ?2, ?3, '{}', 1)",
            rusqlite::params![contradicted.operation_id.as_str(), contradicted.round, "f".repeat(32)],
        )
        .unwrap();
        drop(conn);

        let engine = gated_engine();
        let check = json!({
            "kind": "recovery",
            "project": "7",
            "scope": { "project_id": 7, "directory": "7-p", "archived": false },
            "action": "check",
        });
        let request = crate::recovery::job::parse(check.as_object().unwrap(), "7", &engine).unwrap();
        crate::recovery::generated::writing(&engine, &fx.scratch.path.join("app.db"));
        let work = Work::Recovery {
            composition: Arc::clone(&fx.composition),
            request,
        };
        let id = engine.submit(1, "7", work).unwrap().id;
        let done = settled(&engine, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");

        assert_eq!(
            fx.operations(),
            [
                ("registering".to_owned(), None),
                ("registering".to_owned(), None),
                ("settled".to_owned(), Some("resolved".to_owned())),
            ]
        );
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        let registered: Vec<String> = conn
            .prepare("SELECT relative_path FROM generated_artifacts ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(registered, ["out/b.zip"]);
        // The blocked operation's published path stays protected; the
        // settled one protects nothing.
        let pending: Vec<String> = fx
            .store()
            .pending(Some(7), "projects")
            .unwrap()
            .into_iter()
            .map(|pending| pending.path)
            .collect();
        assert_eq!(pending, ["out/a.zip", "out/c.zip"]);

        use crate::recovery::Condition;
        let retained = done.result.as_ref().unwrap();
        let Some(crate::recovery::job::Outcome::Checked {
            reports,
            unfinished,
            registrations,
            ..
        }) = retained.0.downcast_ref()
        else {
            panic!("a check outcome")
        };
        assert_eq!(*unfinished, None);
        assert_eq!((registrations.delivered, registrations.committed), (2, 1));
        let report = |id: &OperationId| reports.iter().find(|report| &report.operation_id == id).unwrap();
        let conditions = &report(&blocked.operation_id).conditions;
        assert!(
            conditions.iter().any(|condition| matches!(
                condition,
                Condition::RegistrationUnresolved { failure: "conflict", recoverable: false, uncertain: false, .. }
            )),
            "{conditions:?}"
        );
        assert!(!conditions.iter().any(|condition| matches!(condition, Condition::RegistrationRefused { .. })));
        let conditions = &report(&contradicted.operation_id).conditions;
        assert!(
            matches!(conditions.as_slice(), [Condition::DatabaseFailure { failure: "conflict", recoverable: false, .. }]),
            "{conditions:?}"
        );
        assert_eq!(report(&eligible.operation_id).phase, Phase::Settled);
    }

    /// The recovery check a test runs for project 7, with the composition's
    /// disposal authority.
    fn recovery_check(fx: &Staging7, engine: &Engine, submission: u64) -> Snapshot {
        recovery_job(fx, engine, submission, json!({ "action": "check" }))
    }

    /// The recovery job of project 7 whose action and its arguments are
    /// `action`, as [`recovery_check`] runs it.
    fn recovery_job(fx: &Staging7, engine: &Engine, submission: u64, action: Value) -> Snapshot {
        let id = submit_recovery(fx, engine, submission, action);
        settled(engine, id)
    }

    /// Submits the recovery job [`recovery_job`] runs, without waiting.
    fn submit_recovery(fx: &Staging7, engine: &Engine, submission: u64, action: Value) -> u64 {
        let mut job = json!({
            "kind": "recovery",
            "project": "7",
            "scope": { "project_id": 7, "directory": "7-p", "archived": false },
        });
        job.as_object_mut().unwrap().extend(action.as_object().unwrap().clone());
        let request = crate::recovery::job::parse(job.as_object().unwrap(), "7", engine).unwrap();
        let composition = Composition::open(
            &fx.scratch.path.join("app.db"),
            GENERATION,
            &fx.scratch.path.join("projects"),
            &fx.scratch.path.join("native"),
            "projects",
        )
        .unwrap()
        .with_dispositions(disposition);
        crate::recovery::generated::writing(&engine, &fx.scratch.path.join("app.db"));
        let work = Work::Recovery {
            composition: Arc::new(composition),
            request,
        };
        engine.submit(submission, "7", work).unwrap().id
    }

    /// E1-R1 F4 A: the producer ends between publication and registration
    /// (its round cannot be settled, as when the worker ends there) with
    /// the incumbent it replaced retained as superseded. Nothing of the
    /// round committed and the capture is kept; the later recovery check
    /// registers the round once and only then disposes of the superseded
    /// capture, settling the operation with nothing private left.
    #[test]
    fn an_interrupted_registration_keeps_the_superseded_capture_until_recovery_registers_it() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let release = fx.scratch.path.join("release");
        let render = format!(
            "while [ ! -e {} ]; do sleep 0.01; done; cat",
            quote(&release.display().to_string())
        );
        let codec = fx.codec(&render, "cat", &listing(&members[0]));
        fx.write("set_webp_q90.7z", b"the archive CreatorCrate published");
        let mut plans = two_plans();
        plans[1]["incumbent"] = incumbent(&fx, "set_webp_q90.7z");
        let engine = gated_engine();
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(plans), 2);
        fx.while_rendering(&release, |conn, _| {
            conn.execute_batch(
                "CREATE TRIGGER refuse_advance BEFORE UPDATE OF phase ON native_operations
                 WHEN OLD.phase = 'registering'
                 BEGIN SELECT RAISE(ABORT, 'advance refused'); END;",
            )
            .unwrap();
        });
        let done = settled(&engine, id);
        assert!(matches!(done.state, JobState::Failed(_)), "{done:?}");
        let states: Vec<_> = result(&done)["archives"]
            .as_array()
            .unwrap()
            .iter()
            .map(|archive| archive["state"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(states, ["published", "replaced"]);
        assert_eq!(fx.operations(), [("registering".to_owned(), None)]);
        // A store refuses to open on a database with a foreign trigger.
        fx.drop_trigger("refuse_advance");
        let operation = fx.operation();
        let capture = &fx.store().items(&operation).unwrap()[1];
        assert_eq!((capture.effect, capture.state), (Effect::Capture, crate::persistence::records::ItemState::Applied));
        assert!(capture.retained_slot.is_some() && capture.retained_kind.is_some(), "the superseded original is kept");
        assert!(!fx.native().is_empty());
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        let rows = |sql: &str| -> i64 { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
        assert_eq!(rows("SELECT count(*) FROM native_registration_receipts"), 0);

        let check = recovery_check(&fx, &engine, 2);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
        assert_eq!(rows("SELECT count(*) FROM native_registration_receipts"), 1);
        let replaced: String = conn
            .query_row(
                "SELECT sha256 FROM generated_artifacts WHERE relative_path = 'set_webp_q90.7z'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(replaced, sha256(&container(&members[1])));
        assert!(fx.native().is_empty(), "the superseded capture was disposed of after the commit");
        assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
        assert_eq!(std::fs::read(fx.project().join("set_webp_q90.7z")).unwrap(), container(&members[1]));
    }

    /// A continuation that ends at once.
    struct EndsAtOnce;

    impl crate::jobs::Continuation for EndsAtOnce {
        fn kind(&self) -> &'static str {
            "ending"
        }

        fn identity(&self) -> crate::jobs::Identity {
            crate::jobs::Identity::default()
        }

        fn resume(self: Box<Self>, _: &crate::jobs::Execution<'_>, _: crate::jobs::Completion) -> crate::jobs::Next {
            crate::jobs::Next::Done(Ok(()))
        }
    }

    /// D3-1-C1 B1 (D3-DEC06, D3-DEC07): result slots are no execution
    /// resource. With every result slot held by a retained result, only new
    /// result-bearing work is refused: an actual recovery check
    /// (`Work::Recovery`) is selected, enters the round its producer left
    /// `registering` as a protected child job, which registers it, and settles
    /// the operation, exactly as with slots free; the result keeps its slot
    /// until it is released, and nothing else stays held.
    #[test]
    fn an_actual_recovery_enters_and_settles_while_every_result_slot_is_held() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let release = fx.scratch.path.join("release");
        let render = format!(
            "while [ ! -e {} ]; do sleep 0.01; done; cat",
            quote(&release.display().to_string())
        );
        let codec = fx.codec(&render, "cat", &listing(&members[0]));
        fx.write("set_webp_q90.7z", b"the archive CreatorCrate published");
        let mut plans = two_plans();
        plans[1]["incumbent"] = incumbent(&fx, "set_webp_q90.7z");
        let engine = Arc::new(
            Engine::new(EngineLimits {
                specification_bytes: 1 << 20,
                affected_paths: 100,
                result_slots: 1,
                ..EngineLimits::QUALIFICATION
            })
            .unwrap(),
        );
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(plans), 2);
        fx.while_rendering(&release, |conn, _| {
            conn.execute_batch(
                "CREATE TRIGGER refuse_advance BEFORE UPDATE OF phase ON native_operations
                 WHEN OLD.phase = 'registering'
                 BEGIN SELECT RAISE(ABORT, 'advance refused'); END;",
            )
            .unwrap();
        });
        assert!(matches!(settled(&engine, id).state, JobState::Failed(_)));
        assert_eq!(fx.operations(), [("registering".to_owned(), None)]);
        fx.drop_trigger("refuse_advance");

        // Every result slot held by an accepted, retained result.
        let held = engine
            .submit_result_bearing(3, "held", Work::Continuation(Box::new(EndsAtOnce)))
            .unwrap()
            .id;
        engine.cancel(held).unwrap();
        assert_eq!(settled(&engine, held).state, JobState::Cancelled);
        assert_eq!(engine.result_slots_taken(), 1);
        assert!(matches!(
            engine.submit_result_bearing(4, "new", Work::Continuation(Box::new(EndsAtOnce))),
            Err(crate::jobs::AdmissionError::CapacityReached)
        ));

        let check = recovery_check(&fx, &engine, 5);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        let receipts: i64 = conn
            .query_row("SELECT count(*) FROM native_registration_receipts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(receipts, 1, "registered once, by the protected entry");
        assert!(fx.native().is_empty());
        assert_eq!(std::fs::read(fx.project().join("set_webp_q90.7z")).unwrap(), container(&members[1]));
        use crate::jobs::{Need, Resource};
        for resource in [Resource::Continuations, Resource::DatabaseRequests, Resource::Outcomes, Resource::Structures] {
            assert_eq!(engine.resources().in_use(resource), Need::default(), "{}", resource.name());
        }
        assert_eq!(engine.result_slots_taken(), 1, "the retained result keeps its slot");

        let (result, _) = engine.result_status(held).unwrap().unwrap();
        assert_eq!(
            engine.release_result(held, result, crate::jobs::Released::Surrendered),
            Ok(crate::jobs::Released::Surrendered)
        );
        assert_eq!(engine.result_slots_taken(), 0);
        assert!(engine.join().settled());
    }

    /// E1-R1 F4 B: an actual live registration refusal, end to end. Once the
    /// archives are admitted and published, another row comes to hold the
    /// first archive's destination in the catalogue (a trigger inserts it in
    /// the registration's own transaction, just before the registration's
    /// insertion): the destination's uniqueness refuses the whole round, so
    /// nothing of it is kept, neither rows nor receipt, and the operation
    /// waits in `attention` with its archives public and protected. The job
    /// fails with the refusal, which is no infrastructure failure, and the
    /// round is offered for an explicit retry.
    #[test]
    fn a_live_registration_refusal_keeps_nothing_of_the_round_and_waits_for_a_decision() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let release = fx.scratch.path.join("release");
        let render = format!(
            "while [ ! -e {} ]; do sleep 0.01; done; cat",
            quote(&release.display().to_string())
        );
        let codec = fx.codec(&render, "cat", &listing(&members[0]));
        let engine = gated_engine();
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(two_plans()), 2);
        fx.while_rendering(&release, |conn, _| {
            conn.execute_batch(
                "CREATE TRIGGER hold_destination BEFORE INSERT ON generated_artifacts
                 WHEN NEW.relative_path = 'out/set_jpg_q80.cbz' AND NEW.size_bytes > 0
                 BEGIN
                     INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
                     VALUES (NEW.project_id, NEW.relative_path, 'cbz', 'other', NEW.sha256, 0);
                 END;",
            )
            .unwrap();
        });
        let done = settled(&engine, id);
        let failure = failure(done.clone());
        assert!(failure.contains("was refused") && failure.contains("held by another row"), "{failure}");
        let outcome = result(&done);
        assert_eq!(outcome["registered"], false);
        let states: Vec<_> = outcome["archives"]
            .as_array()
            .unwrap()
            .iter()
            .map(|archive| archive["state"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(states, ["published", "published"]);
        fx.drop_trigger("hold_destination");
        assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        let rows = |table: &str| -> i64 {
            conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0)).unwrap()
        };
        assert_eq!((rows("generated_artifacts"), rows("native_registration_receipts")), (0, 0));
        assert_eq!(fx.store().pending(Some(7), "projects").unwrap().len(), 2, "both public archives stay protected");
        assert_eq!(std::fs::read(fx.project().join("out/set_jpg_q80.cbz")).unwrap(), container(&members[0]));

        // The refusal is presented as one, with its retry, never as a
        // database failure.
        let check = recovery_check(&fx, &engine, 2);
        let Some(crate::recovery::job::Outcome::Checked { reports, .. }) =
            check.result.as_ref().unwrap().0.downcast_ref()
        else {
            panic!("a check outcome")
        };
        let conditions = &reports[0].conditions;
        assert!(
            conditions.iter().any(|condition| matches!(condition, crate::recovery::Condition::RegistrationRefused { round: 1 })),
            "{conditions:?}"
        );
        assert!(!conditions.iter().any(|condition| matches!(
            condition,
            crate::recovery::Condition::RegistrationUnresolved { .. } | crate::recovery::Condition::DatabaseFailure { .. }
        )));
    }

    /// E1-R1 F4 D: a historical version 1 Archive round left `registering`
    /// is registered through an actual recovery job, inserting its new
    /// artifact under its recorded plan.
    #[test]
    fn a_historical_archive_round_is_registered_by_a_recovery_job() {
        let fx = Staging7::new();
        let mut store = fx.store();
        let facts = json!({
            "plan": { "relativePath": "out/old.cbz", "kind": "cbz" },
            "sha256": "b".repeat(64),
            "size_bytes": 21,
            "modified": { "seconds": 1_700_000_000, "nanoseconds": 499_878 },
            "provenance": null,
        });
        registering_generated(&mut store, 1, "out/old.cbz", json!({ "operation": "archives", "version": 1 }), facts);
        store.close().unwrap();
        let engine = gated_engine();
        let check = recovery_check(&fx, &engine, 1);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        let row: (String, String, i64) = conn
            .query_row(
                "SELECT kind, generated_by, size_bytes FROM generated_artifacts WHERE relative_path = 'out/old.cbz'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, ("cbz".to_owned(), "archives".to_owned(), 21));
        let receipts: i64 = conn.query_row("SELECT count(*) FROM native_registration_receipts", [], |row| row.get(0)).unwrap();
        assert_eq!(receipts, 1);
    }

    /// Runs `inspect` on the report of `operation` in a check's outcome.
    fn with_report<R>(check: &Snapshot, operation: &OperationId, inspect: impl FnOnce(&crate::recovery::Report) -> R) -> R {
        let Some(crate::recovery::job::Outcome::Checked { reports, .. }) = check.result.as_ref().unwrap().0.downcast_ref()
        else {
            panic!("a check outcome: {check:?}")
        };
        inspect(reports.iter().find(|report| &report.operation_id == operation).expect("a report of the operation"))
    }

    fn archive_operation(n: u8) -> crate::persistence::records::NewOperation {
        let id = OperationId::parse(&format!("{n:032x}")).unwrap();
        crate::persistence::records::NewOperation {
            label: CREATE.label.to_owned(),
            project_id: Some(7),
            root_label: "projects".to_owned(),
            private_dir: crate::durable::private_dir(&id),
            registration_context: Some(json!({ "operation": "archives", "version": 2 }).to_string()),
            id,
        }
    }

    /// Records an Archive operation of project 7 interrupted while
    /// `executing`: its one publication at `path` admitted, and recorded as
    /// applied only where `applied`. No round is issued.
    fn executing_archive(store: &mut Store, n: u8, path: &str, applied: bool) -> OperationId {
        executing_archives(store, n, &[path], applied)
    }

    /// As [`executing_archive`], with one publication at each of `paths`.
    fn executing_archives(store: &mut Store, n: u8, paths: &[&str], applied: bool) -> OperationId {
        use crate::persistence::records::{ItemOutcome, ItemState, NewItem};
        let operation = archive_operation(n);
        let id = operation.id.clone();
        store
            .write(|w| {
                w.insert_operation(&operation)?;
                w.advance(&id, Phase::Preparing, Phase::Executing)?;
                for (ordinal, path) in (0..).zip(paths) {
                    let facts = json!({
                        "plan": { "relativePath": path },
                        "authorization": { "archive": { "kind": "zip", "artifact": null } },
                        "sha256": "a".repeat(64),
                        "size_bytes": 10,
                        "modified": { "seconds": 1_700_000_000, "nanoseconds": 0 },
                        "provenance": null,
                    });
                    w.insert_item(
                        &id,
                        &NewItem {
                            ordinal,
                            effect: Effect::Publish,
                            path: (*path).to_owned(),
                            source_path: None,
                            registration_context: Some(facts.to_string()),
                        },
                    )?;
                    w.admit_item(&id, ordinal)?;
                    if applied {
                        w.record_item(
                            &id,
                            ordinal,
                            &ItemOutcome {
                                state: ItemState::Applied,
                                stage_name: None,
                                stage_length: None,
                                retained_slot: None,
                                retained_kind: None,
                                pending: true,
                                detail: None,
                            },
                        )?;
                    }
                }
                Ok(())
            })
            .unwrap();
        id
    }

    /// E2D-B2-WP3-C1 (interrupted phases): the check's continuation clears a
    /// recovered preparation of this generation. A private directory its
    /// marker binds is removed with what it staged and the operation settles
    /// abandoned, as does one whose directory is absent; a directory that
    /// holds data and is not bound to it is left exactly as it is, reported
    /// unadopted, and its operation is not settled.
    #[test]
    fn recovered_preparations_are_cleared_only_where_their_directory_is_bound() {
        use crate::durable::{OPERATION_MARKER, marker_text, private_dir};
        let fx = Staging7::new();
        let mut store = fx.store();
        let operations: Vec<OperationId> = (1..=3)
            .map(|n| {
                let operation = archive_operation(n);
                store.write(|w| w.insert_operation(&operation)).unwrap();
                operation.id
            })
            .collect();
        store.close().unwrap();
        let native = fx.scratch.path.join("native");
        let bound = native.join(private_dir(&operations[0]));
        std::fs::create_dir_all(bound.join("stage")).unwrap();
        std::fs::write(bound.join(OPERATION_MARKER), marker_text(GENERATION, &operations[0])).unwrap();
        std::fs::write(bound.join("stage/part"), b"staged").unwrap();
        let unbound = native.join(private_dir(&operations[1]));
        std::fs::create_dir(&unbound).unwrap();
        std::fs::write(unbound.join("data"), b"not this operation's").unwrap();

        let engine = gated_engine();
        let check = recovery_check(&fx, &engine, 1);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        let phases = fx.operations();
        assert_eq!(phases[0], ("settled".to_owned(), Some("abandoned".to_owned())));
        assert_ne!(phases[1].0, "settled");
        assert_eq!(phases[2], ("settled".to_owned(), Some("abandoned".to_owned())));
        assert!(!bound.exists(), "the bound preparation is cleared");
        assert_eq!(std::fs::read(unbound.join("data")).unwrap(), b"not this operation's");
        with_report(&check, &operations[1], |report| {
            assert!(report.conditions.contains(&crate::recovery::Condition::UnadoptedDirectory), "{report:?}");
        });
        assert!(engine.owned_operations(GENERATION).is_empty());
    }

    /// E2D-B2-WP3-C1 (interrupted phases): an execution interrupted with
    /// its effect recorded as applied and no round issued is classified as
    /// the synchronous pass does: its round is issued and registered by the
    /// check's continuation, and it settles. One interrupted with its effect
    /// possibly issued is left uncertain and protected, and its round is
    /// never issued.
    #[test]
    fn an_interrupted_execution_is_classified_then_registered_or_left_protected() {
        let fx = Staging7::new();
        let mut store = fx.store();
        let applied = executing_archive(&mut store, 1, "out/a.zip", true);
        let uncertain = executing_archive(&mut store, 2, "out/b.zip", false);
        store.close().unwrap();

        let engine = gated_engine();
        let check = recovery_check(&fx, &engine, 1);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        let phases = fx.operations();
        assert_eq!(phases[0], ("settled".to_owned(), Some("resolved".to_owned())));
        assert_ne!(phases[1].0, "settled");
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        let registered: Vec<String> = conn
            .prepare("SELECT relative_path FROM generated_artifacts")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(registered, ["out/a.zip"]);
        let store = fx.store();
        assert_eq!(store.operation(&uncertain).unwrap().unwrap().registration_round, 0);
        let pending: Vec<String> = store.pending(Some(7), "projects").unwrap().into_iter().map(|p| p.path).collect();
        assert_eq!(pending, ["out/b.zip"]);
        with_report(&check, &applied, |report| assert_eq!(report.phase, Phase::Settled));
        with_report(&check, &uncertain, |report| {
            assert!(
                report.conditions.iter().any(|c| matches!(c, crate::recovery::Condition::Uncertain { ordinal: 0, .. })),
                "{report:?}"
            );
        });
    }

    /// E2D-B2-WP3-C1 (Retry, J2): a round the catalogue refused waits for a
    /// decision; "Retry registration" hands its job over to the recovered
    /// registration and the shared cleanup, which commit it and settle the
    /// operation. A retry of an operation whose registration evidence
    /// contradicts itself is refused by the write itself, whatever was
    /// offered: nothing is written and the operation keeps its protection.
    #[test]
    fn a_retry_registers_through_the_shared_cleanup_and_a_contradiction_withholds_it() {
        let fx = Staging7::new();
        let mut store = fx.store();
        let retried = registering_archive(&mut store, 1, "out/a.zip");
        let withheld = registering_archive(&mut store, 2, "out/c.zip");
        store.close().unwrap();
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER hold_destination BEFORE INSERT ON generated_artifacts
             WHEN NEW.size_bytes > 0
             BEGIN
                 INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
                 VALUES (NEW.project_id, NEW.relative_path, 'zip', 'other', NEW.sha256, 0);
             END;",
        )
        .unwrap();
        let engine = gated_engine();
        let check = recovery_check(&fx, &engine, 1);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        for operation in [&retried.operation_id, &withheld.operation_id] {
            with_report(&check, operation, |report| {
                assert!(
                    report.conditions.contains(&crate::recovery::Condition::RegistrationRefused { round: 1 }),
                    "{report:?}"
                );
            });
        }
        fx.drop_trigger("hold_destination");
        assert_eq!(fx.operations(), [("attention".to_owned(), None), ("attention".to_owned(), None)]);
        conn.execute(
            "INSERT INTO native_registration_receipts
                (operation_id, registration_round, permit_token, reply, committed_at)
             VALUES (?1, ?2, ?3, '{}', 1)",
            rusqlite::params![withheld.operation_id.as_str(), withheld.round, "f".repeat(32)],
        )
        .unwrap();

        let retry = |submission, operation: &OperationId| {
            recovery_job(
                &fx,
                &engine,
                submission,
                json!({ "action": "retry_registration", "operation_id": operation.as_str() }),
            )
        };
        let done = retry(2, &retried.operation_id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        let refused = failure(retry(3, &withheld.operation_id));
        assert!(refused.contains("refused") && refused.contains("contradict"), "{refused}");
        assert_eq!(
            fx.operations(),
            [("settled".to_owned(), Some("resolved".to_owned())), ("attention".to_owned(), None)]
        );
        let rows = |sql: &str| -> i64 { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
        assert_eq!(rows("SELECT count(*) FROM generated_artifacts"), 1);
        assert_eq!(rows("SELECT count(*) FROM generated_artifacts WHERE relative_path = 'out/a.zip'"), 1);
        let pending: Vec<String> =
            fx.store().pending(Some(7), "projects").unwrap().into_iter().map(|pending| pending.path).collect();
        assert_eq!(pending, ["out/c.zip"]);
        assert!(engine.owned_operations(GENERATION).is_empty());
    }

    /// E2D-B2-WP3-C1 REC-01, REC-03; E2D-B2-WP3-C2 K2: a check is bounded by
    /// what the protected share has free, and by no count of its own. With
    /// the provisional production continuations (200, 50 protected) and all
    /// but ten protected units held elsewhere, a check over twelve
    /// operations enters ten at once while another connection holds the
    /// database's write lock (real SQLite contention), so each stays
    /// outstanding with its unit; the other two are deferred holding
    /// nothing. Ordinary work and protected settlement go on meanwhile. Once
    /// the lock is released every round commits, each delivered result's
    /// unit is released as the check takes it, and the deferred two enter
    /// with the capacity so freed, with no new check: all twelve settle,
    /// and nothing stays owned or reserved.
    #[test]
    fn a_check_enters_as_many_operations_as_the_protected_share_holds() {
        use crate::jobs::{Class, Need, Resource};
        let fx = Staging7::new();
        let mut store = fx.store();
        let count = 12;
        for n in 1..=count {
            registering_archive(&mut store, n, &format!("out/{n}.zip"));
        }
        store.close().unwrap();
        let engine = Arc::new(
            Engine::new(EngineLimits {
                waiting_jobs: 100,
                specification_bytes: 1 << 20,
                affected_paths: 100,
                ..EngineLimits::QUALIFICATION
            })
            .unwrap(),
        );
        let continuations = engine.resources().capacities().get(Resource::Continuations);
        assert_eq!((continuations.total.count, continuations.protected.count), (200, 50));
        let mut held = Vec::new();
        while let Ok(unit) = engine.resources().reserve(Class::Entry, &[(Resource::Continuations, Need::count(1))]) {
            held.push(unit);
        }
        assert_eq!(held.len(), 50);
        held.truncate(40);

        let holder = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let check = submit_recovery(&fx, &engine, 1, json!({ "action": "check" }));
        let in_use = |resource| engine.resources().in_use(resource).count;
        // The check's own unit, and one for each of the ten entered.
        let deadline = Instant::now() + WAIT;
        while in_use(Resource::Continuations) != 40 + 1 + 10 || engine.continuations().3 != 11 {
            assert!(Instant::now() < deadline, "ten were never outstanding at once: {}", in_use(Resource::Continuations));
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(in_use(Resource::DatabaseRequests), 10, "a request unit each");
        assert_eq!(engine.status(check).unwrap().state, JobState::Running);
        assert!(fx.operations().iter().all(|(phase, _)| phase == "registering"), "nothing committed under the lock");
        assert_eq!(engine.owned_operations(GENERATION).len(), 10, "the deferred two are not owned");
        let ordinary = engine.submit(2, "other", Work::Test(Box::new(|_| Ok(())))).unwrap().id;
        while engine.status(ordinary).unwrap().state != JobState::Succeeded {
            assert!(Instant::now() < deadline + WAIT, "ordinary work was held up");
            thread::sleep(Duration::from_millis(5));
        }
        let protected = engine.resources().reserve(Class::Protected, &[(Resource::Continuations, Need::count(1))]);
        assert!(protected.is_ok(), "protected settlement is never kept out by entries");
        drop(protected);

        holder.execute_batch("ROLLBACK").unwrap();
        drop(holder);
        let done = settled(&engine, check);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        let phases = fx.operations();
        assert_eq!(phases.len(), usize::from(count));
        assert!(phases.iter().all(|phase| phase == &("settled".to_owned(), Some("resolved".to_owned()))), "{phases:?}");
        let Some(crate::recovery::job::Outcome::Checked { entries, registrations, .. }) =
            done.result.as_ref().unwrap().0.downcast_ref()
        else {
            panic!("a check outcome")
        };
        assert_eq!((entries.entered, entries.settled, entries.deferred, entries.lost), (usize::from(count), usize::from(count), 0, 0));
        assert_eq!((registrations.delivered, registrations.committed), (usize::from(count), usize::from(count)));
        assert!(engine.owned_operations(GENERATION).is_empty());
        assert_eq!(in_use(Resource::Continuations), 40, "only the units held here");
        drop(held);
        for resource in [Resource::Continuations, Resource::Outcomes, Resource::DatabaseRequests] {
            assert_eq!(engine.resources().in_use(resource), Need::default(), "{resource:?}");
        }
    }

    /// E2D-B2-WP3-C2 K1 (composed): a check is never terminal before the
    /// operations it entered. Under real SQLite contention each entered
    /// operation's job waits for its registration write; the session's
    /// retirement then begins with a short deadline, so its drain ends
    /// while they still wait. The write owner ends their held writes
    /// unsettled at the drain, each job ends from that, and only then does
    /// the check settle: whenever it is seen terminal, no job of the session
    /// is still running. Nothing was registered, and every operation stays
    /// as protected as the records left it.
    #[test]
    fn a_check_is_never_terminal_before_the_operations_it_entered() {
        let fx = Staging7::new();
        let mut store = fx.store();
        for n in 1..=3 {
            registering_archive(&mut store, n, &format!("out/{n}.zip"));
        }
        store.close().unwrap();
        let engine = gated_engine();
        let holder = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let check = submit_recovery(&fx, &engine, 1, json!({ "action": "check" }));
        let deadline = Instant::now() + WAIT;
        while engine.summary().writing < 3 {
            assert!(Instant::now() < deadline, "the entered operations never waited for their writes");
            thread::sleep(Duration::from_millis(5));
        }
        engine.retire_by(Instant::now() + Duration::from_millis(300));
        loop {
            if engine.status(check).unwrap().state != JobState::Running {
                assert_eq!(engine.summary().running, 0, "the check settled before an operation it entered");
                break;
            }
            assert!(Instant::now() < deadline + WAIT, "the check never settled");
            thread::sleep(Duration::from_millis(1));
        }
        holder.execute_batch("ROLLBACK").unwrap();
        drop(holder);
        assert!(fx.operations().iter().all(|(phase, _)| phase == "registering"), "{:?}", fx.operations());
        let receipts: i64 = rusqlite::Connection::open(fx.scratch.path.join("app.db"))
            .unwrap()
            .query_row("SELECT count(*) FROM native_registration_receipts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(receipts, 0);
        assert!(engine.join_by(Instant::now() + WAIT).settled());
    }

    /// E2D-B2-WP3-C1 REC-01 (WP2-R1 F6): an obligation that does not fit the
    /// free protected share now is deferred holding nothing, and never holds
    /// up an independent later sibling that fits: with all but two units of
    /// the entry share held elsewhere, an interrupted execution of three
    /// publications (sized as three outcomes) is deferred while the later
    /// one-outcome round is entered, registered and settled. The check stays
    /// running meanwhile, waiting for the deferred one's capacity without
    /// holding it partially, and once the share is free enters and settles it.
    #[test]
    fn a_deferred_obligation_never_holds_up_an_independent_sibling_that_fits() {
        use crate::jobs::{Class, Need, Resource};
        let fx = Staging7::new();
        let mut store = fx.store();
        let large = executing_archives(&mut store, 1, &["out/a.zip", "out/b.zip", "out/c.zip"], true);
        let small = registering_archive(&mut store, 2, "out/d.zip");
        store.close().unwrap();
        let engine = gated_engine();
        let mut held = Vec::new();
        while let Ok(unit) = engine.resources().reserve(Class::Entry, &[(Resource::Outcomes, Need::count(1))]) {
            held.push(unit);
        }
        assert!(held.len() >= 3, "the entry share holds a maximal operation");
        held.truncate(held.len() - 2);

        let check = submit_recovery(&fx, &engine, 1, json!({ "action": "check" }));
        let phase = |operation: &OperationId| fx.store().operation(operation).unwrap().unwrap().phase;
        let deadline = Instant::now() + WAIT;
        while phase(&small.operation_id) != Phase::Settled {
            assert!(Instant::now() < deadline, "the sibling that fits was held up");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(phase(&large), Phase::Executing, "the deferred one is untouched");
        assert_eq!(engine.status(check).unwrap().state, JobState::Running);
        assert!(!engine.owned_operations(GENERATION).contains(large.as_str()), "deferred holding nothing");

        drop(held);
        let done = settled(&engine, check);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        assert_eq!(
            fx.operations(),
            [("settled".to_owned(), Some("resolved".to_owned())), ("settled".to_owned(), Some("resolved".to_owned()))]
        );
        let Some(crate::recovery::job::Outcome::Checked { entries, .. }) = done.result.as_ref().unwrap().0.downcast_ref()
        else {
            panic!("a check outcome")
        };
        assert_eq!((entries.entered, entries.settled, entries.lost), (2, 2, 0));
    }

    /// Makes every directory of `path`'s tree read-only (`writable` false)
    /// or writable again, so that removing anything in it fails.
    fn writable_tree(path: &Path, writable: bool) {
        use std::os::unix::fs::PermissionsExt;
        let mode = if writable { 0o755 } else { 0o555 };
        let mut directories = vec![path.to_path_buf()];
        while let Some(directory) = directories.pop() {
            if writable {
                std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(mode)).unwrap();
            }
            for entry in std::fs::read_dir(&directory).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    directories.push(entry.path());
                }
            }
            if !writable {
                std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(mode)).unwrap();
            }
        }
    }

    /// E2D-B2-WP3-C1 (Dispose): the explicit disposal of a retained
    /// original runs through the shared cleanup restricted to that one item.
    /// The check registers the round but cannot dispose of the superseded
    /// capture while storage refuses its removal; a disposal of an item
    /// that is no retained original, or in a mode its operation does not
    /// authorize, or of no such item, is refused with nothing changed; once
    /// storage allows it, the authorized disposal removes the capture and
    /// settles the operation.
    #[test]
    fn a_disposal_runs_through_the_shared_cleanup_restricted_to_its_item() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let release = fx.scratch.path.join("release");
        let render = format!(
            "while [ ! -e {} ]; do sleep 0.01; done; cat",
            quote(&release.display().to_string())
        );
        let codec = fx.codec(&render, "cat", &listing(&members[0]));
        fx.write("set_webp_q90.7z", b"the archive CreatorCrate published");
        let mut plans = two_plans();
        plans[1]["incumbent"] = incumbent(&fx, "set_webp_q90.7z");
        let engine = gated_engine();
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(plans), 2);
        fx.while_rendering(&release, |conn, _| {
            conn.execute_batch(
                "CREATE TRIGGER refuse_advance BEFORE UPDATE OF phase ON native_operations
                 WHEN OLD.phase = 'registering'
                 BEGIN SELECT RAISE(ABORT, 'advance refused'); END;",
            )
            .unwrap();
        });
        assert!(matches!(settled(&engine, id).state, JobState::Failed(_)));
        fx.drop_trigger("refuse_advance");
        let operation = fx.operation();
        let private = fx.scratch.path.join("native").join(crate::durable::private_dir(&operation));
        writable_tree(&private, false);
        let check = recovery_check(&fx, &engine, 2);
        writable_tree(&private, true);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
        let receipts: i64 = conn.query_row("SELECT count(*) FROM native_registration_receipts", [], |row| row.get(0)).unwrap();
        assert_eq!(receipts, 1, "the round is registered");
        assert_ne!(fx.operations()[0].0, "settled", "{check:?}");
        assert!(!fx.native().is_empty(), "the capture is kept while its removal fails");

        let dispose = |submission, ordinal: u32, mode: &str| {
            recovery_job(
                &fx,
                &engine,
                submission,
                json!({ "action": "dispose", "operation_id": operation.as_str(), "ordinal": ordinal, "mode": mode }),
            )
        };
        for (submission, ordinal, mode, why) in [
            (3, 0, "file", "only a retained original whose registration committed"),
            (4, 1, "tree", "authorizes only"),
            (5, 9, "file", "no such item"),
        ] {
            let refused = failure(dispose(submission, ordinal, mode));
            assert!(refused.contains(why), "{refused}");
            assert!(!fx.native().is_empty());
        }
        let done = dispose(6, 1, "file");
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        // As the synchronous disposal does, it disposes of its one item and
        // settles nothing: the next check settles what is left.
        let capture = &fx.store().items(&operation).unwrap()[1];
        assert_eq!(capture.retained_slot, None, "{capture:?}");
        assert_eq!(fx.operations(), [("attention".to_owned(), None)]);
        let check = recovery_check(&fx, &engine, 7);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
        assert!(fx.native().is_empty(), "the capture is disposed of");
        assert_eq!(std::fs::read(fx.project().join("set_webp_q90.7z")).unwrap(), container(&members[1]));
        assert!(engine.owned_operations(GENERATION).is_empty());
    }
}
