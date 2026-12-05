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
//! - production Archive staging ([`run_staging`], the gated `archive_staging`
//!   job): the plans of its execution-time specification are validated, and
//!   each member is a contained source image rendered by the existing Archive
//!   renderer (`archive_render`), one codec run per member, appended to the
//!   container input. Every planned archive is staged before the body ends.
//!   It removes its stages and publishes, replaces and registers nothing;
//! - durable production Archive ([`run_create`], the gated `archive_create`
//!   job): the same staging inside a durable native operation, then
//!   publication or authorized replacement of every staged archive and the
//!   registration of what was published (see [`run_create`]);
//! - the `archive` qualification workload ([`archive`]): the members are the
//!   inputs themselves, spooled once in the execution lane before codec
//!   admission, and its requests keep the qualification bounds.
//!
//! A codec grant is requested only around codec runs, after their input is
//! prepared, so a slow or blocked source never holds the codec. Ordinary
//! completion requires a successful codec exit for every member and for the
//! container, the full output in a finished stage and, for ZIP and CBZ, an
//! archive whose directory lists exactly the members, in order, with their
//! sizes; the 7z encoder extracts and compares its container itself before
//! it writes anything. `verify` (qualification only) also decompresses every
//! entry, compares its CRC-32 with one Rust computed from the input, and
//! checks the entry metadata the existing Archive writer sets.

use std::collections::HashMap;
use std::io::Write as _;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::codec::{Codec, Operation, Ran, Report};
use crate::durable::{self, OperationDir};
use crate::filesystem::directory::create_directories;
use crate::filesystem::workspace::{
    self, CHUNK_BYTES, ContainedRoot, Flow, FsError, Stage, StageWriter, Workspace,
};
use crate::generated::{self, hex};
use crate::jobs::Execution;
use crate::recovery::job::{Composition, Project};
use crate::staging::Staging;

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
            other => Err(format!("unsupported archive format {other:?}")),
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
fn check_entries(entries: &[ArchiveEntry], container: Container) -> Result<(), String> {
    let mut names = HashMap::new();
    for entry in entries {
        workspace::relative_path(&entry.input).map_err(|e| format!("input: {e}"))?;
        check_member_name(&entry.name, container)?;
        if let Some(other) = names.insert(entry.name.to_lowercase(), &entry.name) {
            return Err(format!(
                "entry names {other:?} and {:?} collide ignoring case",
                entry.name
            ));
        }
    }
    // Every name is known by now, so entry order cannot hide a conflict.
    for entry in entries {
        let folded = entry.name.to_lowercase();
        for (end, _) in folded.match_indices('/') {
            if let Some(file) = names.get(&folded[..end]) {
                return Err(format!(
                    "entry name {file:?} is also a directory of {:?}, ignoring case",
                    entry.name
                ));
            }
        }
    }
    Ok(())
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
    let invalid = |reason: &str| Err(format!("entry name {name:?} is invalid: {reason}"));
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
    /// Each `input` is a source's path beneath the project directory.
    pub entries: Vec<ArchiveEntry>,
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

impl StagingRequest {
    /// Parses `bytes` for the job of project grant `grant`.
    pub fn parse(bytes: &[u8], grant: &str) -> Result<StagingRequest, String> {
        StagingRequest::from_value(&json_value(bytes)?, grant)
    }

    fn from_value(value: &Value, grant: &str) -> Result<StagingRequest, String> {
        let project = Project::parse(value.get("scope"))?;
        if project.grant() != grant {
            return Err(format!(
                "the specification is for project {}, not the job's project {grant:?}",
                project.id
            ));
        }
        if project.archived {
            return Err("archived projects cannot be processed".to_owned());
        }
        let archives = value
            .get("archives")
            .and_then(Value::as_array)
            .ok_or("the specification requires an \"archives\" array")?;
        let mut plans = Vec::with_capacity(archives.len());
        // Exact, as the existing planner compares destinations on the Linux
        // hosts the worker runs on: names that differ only by case are
        // distinct there. Whether storage folds them together is for
        // publication to establish at the destination itself.
        let mut destinations = HashMap::new();
        for (index, archive) in archives.iter().enumerate() {
            let plan = parse_plan(archive).map_err(|e| format!("archives[{index}]: {e}"))?;
            if let Some(other) = destinations.insert(plan.path.clone(), index) {
                return Err(format!(
                    "archives[{index}]: destination {:?} duplicates archives[{other}]",
                    plan.path
                ));
            }
            plans.push(plan);
        }
        Ok(StagingRequest { project, plans })
    }

    /// The paths the request may affect: its destinations. Sources are only
    /// read.
    pub fn affected_paths(&self) -> usize {
        self.plans.len()
    }
}

fn json_value(bytes: &[u8]) -> Result<Value, String> {
    serde_json::from_slice(bytes).map_err(|e| format!("the specification is not JSON: {e}"))
}

fn parse_plan(plan: &Value) -> Result<ArchivePlan, String> {
    let text = |name: &str| {
        plan.get(name)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("requires a string {name:?}"))
    };
    let container = Container::parse(text("format")?)?;
    let quality = || {
        plan.get("quality")
            .and_then(Value::as_u64)
            .filter(|quality| (1..=100).contains(quality))
            .map(|quality| quality as u8)
            .ok_or("requires an integer \"quality\" from 1 to 100")
    };
    let lossless = plan.get("lossless");
    let member = match text("image_format")? {
        "jpeg" if lossless.is_none() => MemberFormat::Jpeg {
            quality: quality()?,
        },
        "webp" => MemberFormat::Webp {
            quality: quality()?,
            lossless: lossless
                .and_then(Value::as_bool)
                .ok_or("a WebP plan requires a boolean \"lossless\"")?,
        },
        "png" if plan.get("quality").is_none() && lossless.is_none() => MemberFormat::Png,
        "jpeg" | "png" => {
            return Err("has settings its image format does not take".to_owned());
        }
        other => return Err(format!("unsupported image format {other:?}")),
    };
    let path = text("path")?;
    // A destination is a path of the project that publication creates and
    // recovery records, so the shared relative-path rules apply to it.
    workspace::relative_path(path).map_err(|e| format!("destination: {e}"))?;
    if path.rsplit_once('.').map(|(_, extension)| extension) != Some(container.extension()) {
        return Err(format!(
            "destination {path:?} does not end in .{}",
            container.extension()
        ));
    }
    let Some(Value::Array(entries)) = plan.get("entries") else {
        return Err("requires an \"entries\" array".to_owned());
    };
    if entries.is_empty() {
        return Err("an archive needs at least one entry".to_owned());
    }
    let entries = entries
        .iter()
        .map(|entry| {
            let field = |name| entry.get(name).and_then(Value::as_str).map(str::to_owned);
            match (field("source"), field("name")) {
                (Some(input), Some(name)) => Ok(ArchiveEntry { input, name }),
                _ => Err("each entry requires a string \"source\" and \"name\"".to_owned()),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    check_entries(&entries, container)?;
    for entry in &entries {
        source_extension(&entry.input)?;
    }
    Ok(ArchivePlan {
        container,
        member,
        path: path.to_owned(),
        entries,
    })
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
    pub container: Container,
    pub entries: usize,
    pub stage: Stage,
    /// The SHA-256 of the stage's bytes, computed while they were written.
    pub sha256: [u8; 32],
}

/// Runs an `archive_staging` job of project grant `grant`: validates the
/// specification delivered at its gate against the paths it declared, takes
/// the composition's scope grant of the project it names, stages every plan
/// in its own private workspace of the native area ([`stage_archives`]), and
/// removes those workspaces. A stop is observed between chunks, before each
/// member and codec run, while waiting for the codec, and by the codec
/// supervision. A cleanup
/// failure is returned as an error, which settles the job as failed even
/// after a stop.
pub fn run_staging(
    composition: &Composition,
    codec: &Codec,
    grant: &str,
    execution: &Execution,
) -> Result<(), String> {
    let specification = execution
        .specification()
        .ok_or("the job received no specification")?;
    let request = StagingRequest::parse(&specification.bytes, grant)?;
    let affected = request.affected_paths();
    if affected > specification.declared.paths {
        return Err(format!(
            "the specification affects {affected} paths, more than the {} it declared",
            specification.declared.paths
        ));
    }
    drop(specification);
    let scope = composition.project_scope(&request.project, STAGING_WORKSPACE_BYTES)?;
    let workspaces = request
        .plans
        .iter()
        .map(|_| scope.native().create())
        .collect::<Result<Vec<_>, _>>()
        .map_err(fs)?;
    let outcome = stage_archives(scope.root(), &workspaces, codec, &request.plans, execution);
    let used: u64 = workspaces.iter().map(Workspace::used).sum();
    let cleanup = workspaces
        .into_iter()
        .map(Workspace::remove)
        .find_map(Result::err);
    let staged = match (outcome, cleanup) {
        (Ok(staged), None) => staged,
        (Err(e), None) => return Err(e),
        (Ok(_), Some(cleanup)) => {
            return Err(format!(
                "archive staging ended, but cleanup failed: {cleanup}"
            ));
        }
        (Err(e), Some(cleanup)) => return Err(format!("{e}; cleanup failed: {cleanup}")),
    };
    let mut log = std::io::stderr();
    for archive in staged.iter().flatten() {
        let _ = writeln!(
            log,
            "creatorcrate-native-worker: archive_staging: staged {:?} ({}, {} members): {} bytes, sha256 {}",
            archive.path,
            archive.container.extension(),
            archive.entries,
            archive.stage.len(),
            hex(&archive.sha256),
        );
    }
    let _ = writeln!(
        log,
        "creatorcrate-native-worker: archive_staging: {used} workspace bytes written; {}; workspaces removed, nothing published",
        if staged.is_some() {
            "every planned archive staged"
        } else {
            "stopped"
        },
    );
    Ok(())
}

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
    let stopped = || execution.stop_requested();
    // One unit per member and one per container.
    let total = plans.iter().map(|plan| plan.entries.len() as u64 + 1).sum();
    let mut done = 0u64;
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let mut staged = Vec::with_capacity(plans.len());
    for (index, (plan, workspace)) in plans.iter().zip(workspaces).enumerate() {
        let mut input = ContainerInput::create(workspace, &format!("input-{index}"))?;
        for (n, entry) in plan.entries.iter().enumerate() {
            if execution.stop_requested() {
                return Ok(None);
            }
            let render = Render {
                sources,
                workspace,
                codec,
                member: plan.member,
                stage: format!("render-{index}-{n}"),
            };
            if render.member(entry, &mut input, &mut buffer, execution)?.is_none() {
                return Ok(None);
            }
            input.end_member(&entry.name);
            done += 1;
            execution.progress(done, total);
        }
        let prepared = input.finish()?;
        let name = format!("archive-{index}.{}", plan.container.extension());
        // Held until both codec runs have been reaped.
        let Some(_grant) = execution.codec_grant() else {
            return Ok(None);
        };
        let Some(encoded) =
            encode(workspace, codec, plan.container, &prepared, &name, &stopped, |_| {})?
        else {
            return Ok(None);
        };
        if plan.container.listed() {
            let listed = check_listing(
                workspace,
                codec,
                &encoded.stage,
                &prepared.members,
                None,
                &stopped,
            )?;
            if listed.is_none() {
                return Ok(None);
            }
        }
        // Nonessential: whatever stays goes with the workspace.
        let _ = workspace.discard(prepared.stage);
        done += 1;
        execution.progress(done, total);
        staged.push(StagedArchive {
            path: plan.path.clone(),
            container: plan.container,
            entries: plan.entries.len(),
            stage: encoded.stage,
            sha256: encoded.sha256,
        });
    }
    Ok(Some(staged))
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
        entry: &ArchiveEntry,
        input: &mut ContainerInput<'_>,
        buffer: &mut [u8],
        execution: &Execution,
    ) -> Result<Option<u64>, String> {
        let workspace = self.workspace;
        // As the existing Archive reads its sources: a symbolic link at any
        // component is refused, even one that stays inside the project.
        let mut source = self
            .sources
            .open_regular_file_nofollow(&entry.input)
            .map_err(fs)?;
        let len = source.len();
        let header = json!({
            "parts": [len],
            "sourceExtension": source_extension(&entry.input)?,
            "options": self.member.options(),
        })
        .to_string();
        let mut writer = workspace
            .create_stage(&self.stage, len + header.len() as u64 + 4)
            .map_err(fs)?;
        let streamed = workspace::stream(&mut source, &entry.input, len, buffer, |chunk| {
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
                "input {} ended after {} of the {len} bytes it had when opened",
                entry.input, streamed.bytes
            ));
        }
        drop(source);
        writer.write(header.as_bytes()).map_err(fs)?;
        writer
            .write(&(header.len() as u32).to_be_bytes())
            .map_err(fs)?;
        let framed = writer.finish().map_err(fs)?;
        let stopped = || execution.stop_requested();
        let Some(_grant) = execution.codec_grant() else {
            return Ok(None);
        };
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
            return Err(format!(
                "the Archive renderer returned no bytes for {}",
                entry.input
            ));
        }
        // Nonessential: whatever stays goes with the workspace.
        let _ = workspace.discard(framed);
        Ok(Some(report.output_bytes))
    }
}

/// What a durable Archive operation is called where it is recorded and
/// reported.
const CREATE: generated::Kind = generated::Kind {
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
    pub registration: Value,
    /// One per plan, in plan order.
    pub publications: Vec<generated::Publication>,
}

impl CreateRequest {
    /// Parses `bytes` for the job of project grant `grant`.
    pub fn parse(bytes: &[u8], grant: &str) -> Result<CreateRequest, String> {
        let value = json_value(bytes)?;
        let staging = StagingRequest::from_value(&value, grant)?;
        let registration = generated::registration_context(
            value.get("registration"),
            generated::MAX_OPERATION_CONTEXT_BYTES,
        )
        .map_err(|e| format!("\"registration\" {e}"))?;
        let archives = value.get("archives").and_then(Value::as_array);
        let publications = archives
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, archive)| {
                generated::Publication::parse(archive)
                    .map_err(|e| format!("archives[{index}]: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(CreateRequest {
            staging,
            registration,
            publications,
        })
    }
}

/// Runs an `archive_create` job of project grant `grant`: Archive as one
/// durable native operation ([`generated::create`]).
///
/// The specification delivered at the gate is validated against the paths it
/// declared, and the composition's scope grant of its project taken. Inside
/// the operation's private directory, the batch's eligibility is established
/// before anything is rendered ([`generated::eligible`]): every source opens
/// as a regular file reached without following a link, and every destination
/// is free or holds the generated archive the application authorized
/// replacing, hashed once. Any refusal refuses the whole job before codec
/// work or public change. Every plan is then staged in its own workspace of
/// that directory ([`stage_archives`]): sources are only read, and each
/// archive's SHA-256 is computed while its stage is written. Each
/// destination's missing directories are then created
/// ([`create_directories`]; empty directories are not durable effects), and
/// every archive published or replaced, registered and cleaned up as
/// [`generated::create`] describes.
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
    let contexts: Vec<&Value> = request
        .publications
        .iter()
        .map(|publication| &publication.registration)
        .collect();
    let result = generated::create(
        &mut store,
        &scope,
        &CREATE,
        &request.registration,
        &contexts,
        execution,
        |dir, decide| stage_for_publication(&scope, dir, codec, &request, execution, decide),
    );
    generated::settle(execution, store, result)
}

/// Establishes the batch's eligibility ([`generated::eligible`]), then
/// stages every plan in its own workspace of the area of `dir` and creates
/// each destination's missing directories. `None` once a stop was observed.
/// Nothing public changes but the creation of empty directories.
fn stage_for_publication<'d>(
    scope: &durable::Scope,
    dir: &'d OperationDir<'_>,
    codec: &Codec,
    request: &CreateRequest,
    execution: &Execution,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<Option<Vec<generated::Output<'d>>>, String> {
    let plans = &request.staging.plans;
    let Some(destinations) = generated::eligible(
        scope.root(),
        &CREATE,
        plans
            .iter()
            .flat_map(|plan| &plan.entries)
            .map(|entry| entry.input.as_str()),
        plans
            .iter()
            .zip(&request.publications)
            .map(|(plan, publication)| (plan.path.as_str(), publication.incumbent.as_ref())),
        execution,
    )?
    else {
        return Ok(None);
    };
    let workspaces = plans
        .iter()
        .map(|_| dir.area().create())
        .collect::<Result<Vec<_>, _>>()
        .map_err(fs)?;
    let Some(staged) = stage_archives(scope.root(), &workspaces, codec, plans, execution)? else {
        return Ok(None);
    };
    for plan in plans {
        if let Some((parent, _)) = plan.path.rsplit_once('/')
            && create_directories(scope.root(), parent, &mut *decide)
                .map_err(|e| format!("archive {:?}: {e}", plan.path))?
                .is_none()
        {
            return Ok(None);
        }
    }
    let outputs = staged
        .into_iter()
        .zip(workspaces)
        .zip(destinations)
        .map(|((archive, workspace), destination)| generated::Output {
            path: archive.path,
            stage: archive.stage,
            sha256: archive.sha256,
            destination,
            workspace: Some(workspace),
        })
        .collect();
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
        check_entries(&entries, container)?;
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
    use crate::jobs::Attempt;
    use crate::persistence::records::OperationId;
    use crate::persistence::tests::{GENERATION, database};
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
            let database = database(&scratch, "app.db", Some(EFFECTS_SQL));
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

        fn work(&self, codec: &Arc<Codec>, project: &str) -> Work {
            Work::ArchiveStaging {
                composition: Arc::clone(&self.composition),
                codec: Arc::clone(codec),
                project: project.to_owned(),
            }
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
            for (archive, workspace) in staged.iter().zip(&workspaces) {
                let mut bytes = Vec::new();
                workspace
                    .open_stage(&archive.stage)
                    .map_err(fs)?
                    .into_std()
                    .read_to_end(&mut bytes)
                    .map_err(|e| e.to_string())?;
                out.0.push(Captured {
                    path: archive.path.clone(),
                    container: archive.container,
                    entries: archive.entries,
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

    /// A stop the staging body accepts after its gate and workspace, before
    /// its first member: the member's source is never opened (opening this
    /// missing one would fail the job rather than cancel it), no codec runs,
    /// and the workspace is removed.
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
        let own = Arc::clone(&engine);
        let composition = Arc::clone(&fx.composition);
        let body_codec = Arc::clone(&codec);
        let body = test_work(move |execution| {
            assert!(own.cancel(id.recv().unwrap()).unwrap().stop_requested);
            run_staging(&composition, &body_codec, "7", execution)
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

        fn commit(&self, registration: &crate::jobs::Registration) {
            commit(&self.scratch.path.join("app.db"), registration);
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

    /// Writes the round's receipt to the database at `path` as the Node.js
    /// registration transaction does.
    pub(crate) fn commit(path: &Path, registration: &crate::jobs::Registration) {
        rusqlite::Connection::open(path)
            .unwrap()
            .execute(
                "INSERT INTO native_registration_receipts
                    (operation_id, registration_round, permit_token, reply, committed_at)
                 VALUES (?1, ?2, ?3, '{}', 1)",
                rusqlite::params![registration.operation_id, registration.round, registration.permit_token],
            )
            .unwrap();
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

    /// An `archive_create` specification of `plans`, each given its index
    /// as its registration context.
    fn create_specification(mut plans: Value) -> Vec<u8> {
        for (index, plan) in plans.as_array_mut().unwrap().iter_mut().enumerate() {
            plan["registration"] = json!({ "plan": index });
        }
        let mut specification: Value =
            serde_json::from_slice(&specification(7, "7-p", false, plans)).unwrap();
        specification["registration"] = json!({ "operation": "archives", "version": 1 });
        specification.to_string().into_bytes()
    }

    /// Submits an `archive_create` job and authorizes `specification` at
    /// its gate.
    fn submit_create(
        engine: &Engine,
        fx: &Staging7,
        codec: &Arc<Codec>,
        submission: u64,
        specification: &[u8],
        paths: usize,
    ) -> u64 {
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

        let (token, registration) = presented(&engine, id);
        let operation = OperationId::parse(&registration.operation_id).unwrap();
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
            assert_eq!(context["plan"], json!({ "plan": index }));
            assert_eq!(context["sha256"], json!(sha256(&bytes)));
            assert_eq!(context["size_bytes"], json!(bytes.len()));
            assert!(context["modified"]["seconds"].is_i64());
        }
        assert_eq!(contexts.len(), 2);
        fx.commit(&registration);
        engine
            .registered(id, &token, &registration.operation_id, registration.round, Attempt::Committed)
            .unwrap();

        let done = settled(&engine, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        assert_eq!(done.kind, "archive_create");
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

    /// A stop accepted while the job waits for its registration report
    /// interrupts nothing: every archive is already public, so once the round
    /// commits the job succeeds. Its stopped cleanup pass leaves the captured
    /// incumbent retained, and recovery after a restart, with the
    /// composition's disposal authority, disposes of it as the job's own pass
    /// would have.
    #[test]
    fn a_stop_after_completion_settles_succeeded_and_recovery_disposes_the_capture() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        fx.write("set_webp_q90.7z", b"the archive CreatorCrate published");
        let mut plans = two_plans();
        plans[1]["incumbent"] = incumbent(&fx, "set_webp_q90.7z");
        let engine = gated_engine();
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(plans), 2);

        let (token, registration) = presented(&engine, id);
        assert!(engine.cancel(id).unwrap().stop_requested);
        fx.commit(&registration);
        engine
            .registered(id, &token, &registration.operation_id, registration.round, Attempt::Committed)
            .unwrap();
        let done = settled(&engine, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        let outcome = result(&done);
        assert_eq!(outcome["registered"], true);
        assert_eq!(outcome["phase"], "cleanup");
        assert_eq!(fx.operations(), [("cleanup".to_owned(), None)]);
        assert_eq!(fx.native().len(), 1, "the captured incumbent is retained");
        let retained = fx.store().pending(Some(7), "projects").unwrap();
        assert!(!retained.is_empty());

        // Only the capture the operation recorded as superseded is disposable.
        let operation = OperationId::parse(&registration.operation_id).unwrap();
        let store = fx.store();
        let record = store.operation(&operation).unwrap().unwrap();
        let mut items = store.items(&operation).unwrap();
        store.close().unwrap();
        assert_eq!(disposition(&record, &items[1]), Some(DisposalMode::File));
        assert_eq!(disposition(&record, &items[2]), None);
        let mut unrecorded = items.swap_remove(1);
        unrecorded.registration_context = None;
        assert_eq!(disposition(&record, &unrecorded), None);

        let composition = Composition::open(
            &fx.scratch.path.join("app.db"),
            GENERATION,
            &fx.scratch.path.join("projects"),
            &fx.scratch.path.join("native"),
            "projects",
        )
        .unwrap()
        .with_dispositions(disposition);
        let check = json!({
            "kind": "recovery",
            "project": "7",
            "scope": { "project_id": 7, "directory": "7-p", "archived": false },
            "action": "check",
        });
        let request = crate::recovery::job::parse(check.as_object().unwrap(), "7", &engine).unwrap();
        let work = Work::Recovery {
            composition: Arc::new(composition),
            request,
        };
        let check = engine.submit(2, "7", work).unwrap().id;
        assert_eq!(settled(&engine, check).state, JobState::Succeeded);
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("resolved".to_owned()))]);
        assert!(fx.native().is_empty());
        assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
        assert_eq!(
            std::fs::read(fx.project().join("set_webp_q90.7z")).unwrap(),
            container(&members[1])
        );
    }

    /// A persistence error once archives are public fails the job with that
    /// error, and its retained result still states what was published, with
    /// the round's receipt status unknown rather than committed.
    #[test]
    fn an_error_after_publication_fails_the_job_and_retains_what_was_published() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        fx.write("set_webp_q90.7z", b"the archive CreatorCrate published");
        let mut plans = two_plans();
        plans[1]["incumbent"] = incumbent(&fx, "set_webp_q90.7z");
        let engine = gated_engine();
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(plans), 2);

        let (token, registration) = presented(&engine, id);
        // A receipt for another permit is a corrupted record the round
        // cannot settle from.
        let mut corrupted = registration.clone();
        corrupted.permit_token = "0".repeat(32);
        fx.commit(&corrupted);
        engine
            .registered(id, &token, &registration.operation_id, registration.round, Attempt::Committed)
            .unwrap();

        let done = settled(&engine, id);
        let failure = failure(done.clone());
        assert!(failure.contains("does not match its permit"), "{failure}");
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

    /// A committed receipt is the registration even when the operation then
    /// cannot move on: every archive is public and registered, so the job
    /// succeeds and reports them registered; the operation stays
    /// `registering`, protected, for recovery to settle from that receipt.
    #[test]
    fn a_committed_round_whose_operation_cannot_move_on_completes_the_job() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let engine = gated_engine();
        let id = submit_create(&engine, &fx, &codec, 1, &create_specification(two_plans()), 2);

        let (token, registration) = presented(&engine, id);
        rusqlite::Connection::open(fx.scratch.path.join("app.db"))
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER refuse_advance BEFORE UPDATE OF phase ON native_operations
                 BEGIN SELECT RAISE(ABORT, 'advance refused'); END;",
            )
            .unwrap();
        fx.commit(&registration);
        engine
            .registered(id, &token, &registration.operation_id, registration.round, Attempt::Committed)
            .unwrap();
        let done = settled(&engine, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        let outcome = result(&done);
        assert_eq!(outcome["registered"], true);
        assert_eq!(outcome["phase"], Value::Null);
        assert_eq!(fx.operations(), [("registering".to_owned(), None)]);
        fx.drop_trigger("refuse_advance");
        assert!(!fx.store().pending(Some(7), "projects").unwrap().is_empty());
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
                    sha256: [0; 32],
                    detail: None,
                })
                .collect(),
            registered,
            withheld: false,
            phase: Some(Phase::Cleanup),
            failure: None,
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
        // An uncommitted round is a failure unless a stop withheld it: a
        // retirement, or a stop once it was presented, is not a withholding.
        let (completed, failure) = settlement(&outcome(&[Published, Replaced], Some(false)), true);
        assert!(!completed && failure.unwrap().contains("did not commit"));
        let mut withheld = outcome(&[Published, Replaced], Some(false));
        withheld.withheld = true;
        assert_eq!(settlement(&withheld, true), (false, None));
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

    /// An occupant of the later plan's destination that the application did
    /// not authorize replacing, or that is not a regular file reached without
    /// following a link, and a missing source or a destination beneath a file
    /// refuse the whole batch at its eligibility: no codec runs, nothing
    /// public changes, the staging is removed and the preparation settles as
    /// abandoned.
    #[test]
    fn a_create_job_refuses_an_ineligible_batch_before_codec_work_or_public_change() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let engine = gated_engine();
        let authorized = {
            let mut plans = two_plans();
            plans[1]["incumbent"] = json!({ "sha256": sha256(b"anything") });
            plans
        };
        let target = fx.project().join("set_webp_q90.7z");
        let missing = {
            let mut plans = two_plans();
            plans[1]["entries"][0]["source"] = json!("art/missing.png");
            plans
        };
        let cases: [(&dyn Fn(), Value, &str); 6] = [
            (
                &|| std::fs::write(&target, "a file the application never published").unwrap(),
                two_plans(),
                "the destination already exists and replacing it is not authorized",
            ),
            (
                &|| std::fs::write(&target, "other bytes than the recorded archive").unwrap(),
                authorized.clone(),
                "no longer holds the generated output CreatorCrate recorded there",
            ),
            (
                &|| std::fs::create_dir(&target).unwrap(),
                authorized.clone(),
                "occupied by something CreatorCrate may not replace",
            ),
            (
                &|| std::os::unix::fs::symlink("c.gif", &target).unwrap(),
                authorized,
                "occupied by something CreatorCrate may not replace",
            ),
            (
                &|| std::fs::write(fx.project().join("out"), "a file named like the directory").unwrap(),
                two_plans(),
                "archive \"out/set_jpg_q80.cbz\"",
            ),
            (&|| (), missing, "art/missing.png"),
        ];
        for (n, (occupy, plans, expected)) in cases.into_iter().enumerate() {
            occupy();
            let before = files(&fx.project());
            let id = submit_create(&engine, &fx, &codec, n as u64 + 1, &create_specification(plans), 2);
            let done = settled(&engine, id);
            let message = failure(done);
            assert!(message.contains(expected), "{message}");
            assert_eq!(files(&fx.project()), before);
            assert!(fx.native().is_empty());
            let _ = std::fs::remove_dir(&target);
            let _ = std::fs::remove_file(&target);
            let _ = std::fs::remove_file(fx.project().join("out"));
            let _ = std::fs::remove_dir(fx.project().join("out"));
        }
        let abandoned = ("settled".to_owned(), Some(crate::durable::ABANDONED.to_owned()));
        assert_eq!(fx.operations(), vec![abandoned; 6]);
        assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
        assert!(fx.calls().is_empty(), "{:?}", fx.calls());
        assert_eq!(engine.summary().codec, 0);
    }

    /// An authorized replacement is decided by the recorded bytes alone, read
    /// once before any codec work: an incumbent edited since is refused with
    /// nothing rendered, changed or registered, while a byte-identical copy
    /// substituted for it between operations, another file, is replaced.
    #[test]
    fn an_incumbent_is_replaced_only_while_it_holds_the_recorded_bytes() {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[1]));
        let engine = gated_engine();
        let published = b"the archive CreatorCrate published";
        let destination = fx.project().join("set_webp_q90.7z");
        let mut plans = json!([two_plans()[1]]);
        plans[0]["incumbent"] = json!({ "sha256": sha256(published) });
        let specification = create_specification(plans);

        // Edited in place: the same file, other bytes.
        fx.write("set_webp_q90.7z", published);
        std::fs::write(&destination, b"edited by the user since").unwrap();
        let before = files(&fx.project());
        let done = settled(&engine, submit_create(&engine, &fx, &codec, 1, &specification, 1));
        let message = failure(done);
        assert!(message.contains("no longer holds the generated output"), "{message}");
        assert_eq!(files(&fx.project()), before);
        assert!(fx.calls().is_empty(), "{:?}", fx.calls());

        // Replaced by a copy: the same bytes, another file.
        let copy = fx.project().join("copy");
        std::fs::write(&copy, published).unwrap();
        std::fs::rename(&copy, &destination).unwrap();
        let id = submit_create(&engine, &fx, &codec, 2, &specification, 1);
        let (token, registration) = presented(&engine, id);
        fx.commit(&registration);
        engine
            .registered(id, &token, &registration.operation_id, registration.round, Attempt::Committed)
            .unwrap();
        let done = settled(&engine, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        assert_eq!(result(&done)["archives"][0]["state"], "replaced");
        assert_eq!(std::fs::read(&destination).unwrap(), container(&members[1]));
        assert!(fx.native().is_empty());
        assert!(fx.store().pending(Some(7), "projects").unwrap().is_empty());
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
        assert_eq!(request.registration, json!({ "operation": "archives", "version": 1 }));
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
        let (token, registration) = presented(&engine, id);
        fx.commit(&registration);
        engine
            .registered(id, &token, &registration.operation_id, registration.round, Attempt::Committed)
            .unwrap();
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
}
