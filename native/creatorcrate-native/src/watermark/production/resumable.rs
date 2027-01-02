//! The codec-facing phases of a durable Watermark's staging, executed as
//! continuation steps (AP-01, AP-07): the managed Watermark's preparation, each
//! eligible image's rendering, and then each eligible archive's members and
//! container, from the operation's private directory and the batch's
//! inexpensive destination validation to the owned staging result the shared
//! generated-output execution receives (`crate::generated::resumable::Candidate`).
//!
//! An archive's members are rendered from their sources, in the archive's own
//! format, quality and sizes, as the existing Watermark renders them: never
//! from the images beside it, which may be of another format.
//!
//! - **Codec boundaries.** Reading the managed Watermark or a source and
//!   writing a codec input is filesystem work done in the step that ends
//!   with a wait for one codec unit ([`codec_unit`], `Resource::Codecs`).
//!   The caller suspends holding these phases, which hold only owned
//!   capabilities: the scratch workspace and, while an output waits, its
//!   own workspace, both held as expendable staging of the operation's
//!   directory (`HeldWorkspace`), the completed stages they hold and an
//!   archive's partly written container input. No
//!   borrowed workspace, writable store or synchronous call stack is kept
//!   across the wait. Resumed with the unit ([`Phases::granted`]), the step
//!   attaches its workspaces to the operation's area again, which refuses
//!   any of another area, observes a stop before it launches the codec, runs
//!   that one codec work whole under the unit and gives the unit back once
//!   the codec has been reaped, before anything else.
//! - **Staged outputs.** Every staged output has its own workspace of the
//!   operation's area, as the shared execution's candidates have.
//! - **Failures.** An output whose source is missing, linked or unreadable,
//!   whose rendering fails or returns nothing, or whose stage cannot be
//!   written fails alone. The Watermark's preparation, which every output
//!   needs, fails the batch, and so does any output of a batch that deletes
//!   sources, which is done whole or not at all.
//!
//! These phases end at the staging result; what composes them is
//! [`super::staging`].

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::super::{Format, Part, fs, leading_type, prepare_input};
use super::specification::WatermarkRequest;
use super::{CREATE, run_granted};
use crate::archive::{ContainerInput, HeldContainerInput, PreparedInput, encode_plan};
use crate::codec::{Codec, Operation, Ran};
use crate::convert::Source;
use crate::filesystem::workspace::{CHUNK_BYTES, ContainedRoot, HeldWorkspace, InputFile, Stage, Workspace, WorkspaceArea};
use crate::generated::resumable::Candidate;
use crate::generated::{Destination, Unstaged};
use crate::jobs::{Execution, Reservation};

/// What each step of the phases works with, owned by their caller: the
/// operation's area, whose workspaces are expendable staging of its
/// marker-bound directory; the project's sources; the codec; and the
/// validated request.
pub struct Context<'a> {
    pub area: &'a WorkspaceArea,
    pub sources: &'a ContainedRoot,
    pub codec: &'a Codec,
    pub request: &'a WatermarkRequest,
}

/// What a step of the phases established.
pub enum Phase {
    /// The next codec run waits for a codec unit ([`codec_unit`]): the
    /// caller suspends holding the phases and resumes them with the unit
    /// ([`Phases::granted`]), or ends them ([`Phases::stopped`],
    /// [`Phases::failed`]).
    Codec(Phases),
    /// Every output has its outcome, in plan order: staged, or why it was
    /// not (its refused destination, or its own failure, with nothing of it
    /// left beyond residue its operation accounts for).
    Staged(Vec<Result<Candidate, Unstaged>>),
    /// A stop was observed: nothing of the batch is left.
    Stopped,
    /// The batch failed, or a stop or failure left something that could not
    /// be removed: what remains is the operation directory's to account for.
    Failed(String),
}

/// The codec work a suspended step waits to begin. `index` is an output's
/// place in the plan: the images, then the archives.
enum Pending {
    /// The managed Watermark's preparation, from its codec input.
    Prepare { input: Stage, header: u64 },
    /// An image, from its codec input, into its own workspace.
    Render {
        index: usize,
        input: Stage,
        header: u64,
        target: HeldWorkspace,
    },
    /// A member of an archive, from its codec input, into the archive's
    /// container input in its own workspace.
    Member {
        index: usize,
        member: usize,
        input: Stage,
        header: u64,
        target: HeldWorkspace,
        container: HeldContainerInput,
    },
    /// An archive, from its completed container input.
    Encode { index: usize, target: HeldWorkspace, prepared: PreparedInput },
}

impl Pending {
    fn into_target(self) -> Option<HeldWorkspace> {
        match self {
            Pending::Prepare { .. } => None,
            Pending::Render { target, .. } | Pending::Member { target, .. } | Pending::Encode { target, .. } => Some(target),
        }
    }
}

/// What an output's next codec work waits for, or why it failed, with the
/// workspace it has by then; `None` once a stop was observed.
type Prepared<'a> = Result<Option<Pending>, (Option<Workspace<'a>>, String)>;

/// The Watermark staging phases of one batch (see the module
/// documentation).
pub struct Phases {
    /// The managed Watermark as its composition opened it, until its codec
    /// input is written.
    watermark: Option<InputFile>,
    /// Per output, as the inexpensive validation found its destination.
    destinations: Vec<Result<Destination, Option<Unstaged>>>,
    scratch: Option<HeldWorkspace>,
    /// The Watermark prepared for the batch, in the scratch workspace.
    prepared: Option<Stage>,
    pending: Option<Pending>,
    outputs: Vec<Option<Result<Candidate, Unstaged>>>,
    next: usize,
}

impl Phases {
    /// The phases of a batch rendered with `watermark`, whose outputs'
    /// destinations the inexpensive validation found as `destinations`, in
    /// plan order: an output whose destination it refused is not rendered.
    pub fn new(watermark: InputFile, destinations: Vec<Result<Destination, Unstaged>>) -> Phases {
        Phases {
            watermark: Some(watermark),
            outputs: destinations.iter().map(|_| None).collect(),
            destinations: destinations.into_iter().map(|found| found.map_err(Some)).collect(),
            scratch: None,
            prepared: None,
            pending: None,
            next: 0,
        }
    }

    /// What the next codec run is for.
    pub fn phase(&self) -> &'static str {
        match self.pending {
            Some(Pending::Prepare { .. }) => "prepare",
            Some(Pending::Render { .. }) => "render",
            Some(Pending::Member { .. }) => "member",
            Some(Pending::Encode { .. }) => "encode",
            None => "staging",
        }
    }

    /// The output the next codec run is of, if it is of one.
    pub fn item(&self) -> Option<u64> {
        match self.pending {
            Some(Pending::Render { index, .. } | Pending::Member { index, .. } | Pending::Encode { index, .. }) => Some(index as u64),
            _ => None,
        }
    }

    /// The first step: creates the scratch workspace, checks the managed
    /// Watermark and writes its codec input, then waits for the codec unit
    /// of its preparation.
    pub fn start(mut self, cx: &Context<'_>, execution: &Execution<'_>) -> Phase {
        let outputs = cx.request.publications.len();
        if self.destinations.len() != outputs {
            return Phase::Failed(format!(
                "{} destinations were given for {outputs} outputs",
                self.destinations.len()
            ));
        }
        if outputs == 0 {
            return Phase::Staged(Vec::new());
        }
        let scratch = match cx.area.create() {
            Ok(scratch) => scratch,
            Err(error) => return Phase::Failed(fs(error)),
        };
        execution.progress(0, done(cx, outputs));
        let Some(mut watermark) = self.watermark.take() else {
            return self.end(cx, Some(scratch), None, Some("the managed Watermark was already read".to_owned()));
        };
        match leading_type(&mut watermark, "the managed Watermark") {
            Ok(Some(Format::Png)) => {}
            Ok(_) => {
                return self.end(cx, Some(scratch), None, Some("the managed Watermark is not a PNG image".to_owned()));
            }
            Err(error) => return self.end(cx, Some(scratch), None, Some(error)),
        }
        let mut buffer = vec![0u8; CHUNK_BYTES];
        let prepared = prepare_input(
            &scratch,
            "watermark-input",
            vec![Part::File(watermark, "the managed Watermark")],
            &format!("{{\"options\":{}}}", cx.request.options.as_str()),
            u64::MAX,
            &mut buffer,
            execution,
        );
        match prepared {
            Ok(Some((input, header))) => self.suspend(cx, scratch, Pending::Prepare { input, header }),
            Ok(None) => self.end(cx, Some(scratch), None, None),
            Err(error) => self.end(cx, Some(scratch), None, Some(error)),
        }
    }

    /// A codec unit is granted: revalidates what the pending codec work
    /// works with, runs it whole unless a stop was accepted meanwhile, gives
    /// the unit back once the codec has been reaped, and goes on to the next
    /// codec wait or the staging result.
    pub fn granted(mut self, cx: &Context<'_>, execution: &Execution<'_>, unit: Reservation) -> Phase {
        let (Some(pending), Some(scratch)) = (self.pending.take(), self.scratch.take()) else {
            drop(unit);
            return self.end(cx, None, None, Some("a codec unit was granted to no codec run".to_owned()));
        };
        let scratch = match scratch.attach(cx.area) {
            Ok(scratch) => scratch,
            Err(held) => {
                drop((unit, held));
                return self.end(cx, None, None, Some("the scratch workspace is not of the operation's area".to_owned()));
            }
        };
        if execution.stop_requested() {
            drop(unit);
            let target = pending.into_target().and_then(|target| target.attach(cx.area).ok());
            return self.end(cx, Some(scratch), target, None);
        }
        let stopped = || execution.stop_requested();
        let attached = |target: HeldWorkspace, index: usize| {
            target.attach(cx.area).map_err(|held| {
                drop(held);
                format!("the workspace of output {index} is not of the operation's area")
            })
        };
        match pending {
            Pending::Prepare { input, header } => {
                let ran = run_granted(
                    cx.codec,
                    (Operation::WatermarkPrepare, header),
                    (&scratch, &input),
                    (&scratch, "watermark.png"),
                    &stopped,
                );
                drop(unit);
                let prepared = match ran {
                    Ok(Some((prepared, _))) => prepared,
                    Ok(None) => return self.end(cx, Some(scratch), None, None),
                    Err(error) => return self.end(cx, Some(scratch), None, Some(error)),
                };
                // Nonessential: whatever stays goes with the scratch workspace.
                let _ = scratch.discard(input);
                if prepared.len() == 0 {
                    return self.end(cx, Some(scratch), None, Some("Watermark preparation produced no image".to_owned()));
                }
                execution.progress(1, done(cx, self.outputs.len()));
                self.prepared = Some(prepared);
                self.next_output(cx, scratch, execution)
            }
            Pending::Render { index, input, header, target } => {
                let target = match attached(target, index) {
                    Ok(target) => target,
                    Err(error) => {
                        drop(unit);
                        return self.end(cx, Some(scratch), None, Some(error));
                    }
                };
                let ran = run_granted(
                    cx.codec,
                    (Operation::WatermarkRender, header),
                    (&scratch, &input),
                    (&target, &format!("watermark-{index}")),
                    &stopped,
                );
                drop(unit);
                // Nonessential: whatever stays goes with the scratch workspace.
                let _ = scratch.discard(input);
                let staged = match ran {
                    Ok(Some((stage, _))) if stage.len() == 0 => {
                        let source = cx.request.sources.path(cx.request.outputs[index].source as usize);
                        Err(format!("the Watermark renderer returned no bytes for {source}"))
                    }
                    Ok(Some(staged)) => Ok(staged),
                    Ok(None) => return self.end(cx, Some(scratch), Some(target), None),
                    Err(error) => Err(error),
                };
                self.staged(cx, scratch, target, index, staged, execution)
            }
            Pending::Member { index, member, input, header, target, container } => {
                let target = match attached(target, index) {
                    Ok(target) => target,
                    Err(error) => {
                        drop((unit, container));
                        return self.end(cx, Some(scratch), None, Some(error));
                    }
                };
                let rendered = self.member(cx, &scratch, &target, (index, member), (input, header), container, execution, unit);
                match rendered {
                    Ok(Some(next)) => self.held(cx, scratch, target, index, next, execution),
                    Ok(None) => self.end(cx, Some(scratch), Some(target), None),
                    Err(error) => self.staged(cx, scratch, target, index, Err(error), execution),
                }
            }
            Pending::Encode { index, target, prepared } => {
                let target = match attached(target, index) {
                    Ok(target) => target,
                    Err(error) => {
                        drop(unit);
                        return self.end(cx, Some(scratch), None, Some(error));
                    }
                };
                let container = cx.request.archives[index - cx.request.outputs.len()].container;
                let encoded = encode_plan(&target, cx.codec, container, &prepared, index, &stopped);
                drop(unit);
                // Nonessential: whatever stays goes with the workspace.
                let _ = target.discard(prepared.into_stage());
                match encoded {
                    Ok(Some(encoded)) => self.staged(cx, scratch, target, index, Ok((encoded.stage, encoded.sha256)), execution),
                    Ok(None) => self.end(cx, Some(scratch), Some(target), None),
                    Err(error) => self.staged(cx, scratch, target, index, Err(error), execution),
                }
            }
        }
    }

    /// Ends the phases while they wait for a codec unit, after a stop or the
    /// session's retirement ended that wait: everything they hold is
    /// removed.
    pub fn stopped(mut self, cx: &Context<'_>) -> Phase {
        let (scratch, target) = self.take_pending(cx);
        self.end(cx, scratch, target, None)
    }

    /// Ends the phases while they wait for a codec unit, with `error`, such
    /// as a codec unit that can never be reserved: everything they hold is
    /// removed.
    pub fn failed(mut self, cx: &Context<'_>, error: String) -> Phase {
        let (scratch, target) = self.take_pending(cx);
        self.end(cx, scratch, target, Some(error))
    }

    fn take_pending<'a>(&mut self, cx: &Context<'a>) -> (Option<Workspace<'a>>, Option<Workspace<'a>>) {
        let target = self.pending.take().and_then(Pending::into_target).and_then(|target| target.attach(cx.area).ok());
        let scratch = self.scratch.take().and_then(|scratch| scratch.attach(cx.area).ok());
        (scratch, target)
    }

    /// Output `index` is rendered, or failed: its stage becomes its candidate,
    /// and the next output is taken.
    fn staged(
        mut self,
        cx: &Context<'_>,
        scratch: Workspace<'_>,
        target: Workspace<'_>,
        index: usize,
        staged: Result<(Stage, [u8; 32]), String>,
        execution: &Execution<'_>,
    ) -> Phase {
        let ended = match staged {
            Ok((stage, sha256)) => match self.destinations[index].as_ref().ok().copied() {
                Some(destination) => match target.hold_expendable() {
                    Ok(workspace) => {
                        let path = cx.request.path(index).to_owned();
                        self.outputs[index] = Some(Ok(Candidate { path, workspace, stage, sha256, destination }));
                        Ok(())
                    }
                    Err(target) => self.output_failed(cx, Some(target), index, "its staging workspace could not be held".to_owned()),
                },
                None => self.output_failed(cx, Some(target), index, "its destination was refused".to_owned()),
            },
            Err(error) => self.output_failed(cx, Some(target), index, error),
        };
        if let Err(error) = ended {
            return self.end(cx, Some(scratch), None, Some(error));
        }
        execution.progress(done(cx, index + 1), done(cx, self.outputs.len()));
        self.next_output(cx, scratch, execution)
    }

    /// Holds `target` into the wait for `next`, the further codec work of
    /// archive `index`.
    fn held(
        self,
        cx: &Context<'_>,
        scratch: Workspace<'_>,
        target: Workspace<'_>,
        index: usize,
        next: impl FnOnce(HeldWorkspace) -> Pending,
        execution: &Execution<'_>,
    ) -> Phase {
        match target.hold_expendable() {
            Ok(target) => self.suspend(cx, scratch, next(target)),
            Err(target) => self.staged(cx, scratch, target, index, Err("its staging workspace could not be held".to_owned()), execution),
        }
    }

    /// Prepares the next output whose destination was not refused, in plan
    /// order, and waits for the codec unit of its rendering; or, once every
    /// output has its outcome, removes the scratch workspace and hands over
    /// the staging result.
    fn next_output(mut self, cx: &Context<'_>, scratch: Workspace<'_>, execution: &Execution<'_>) -> Phase {
        loop {
            let index = self.next;
            let Some(found) = self.destinations.get_mut(index) else {
                return self.complete(cx, scratch);
            };
            self.next += 1;
            if let Err(refused) = found {
                self.outputs[index] = refused.take().map(Err);
                continue;
            }
            if execution.stop_requested() {
                return self.end(cx, Some(scratch), None, None);
            }
            let prepared = match index.checked_sub(cx.request.outputs.len()) {
                None => self.prepare(cx, &scratch, index, execution),
                Some(_) => self.begin_archive(cx, &scratch, index, execution),
            };
            match prepared {
                Ok(Some(pending)) => return self.suspend(cx, scratch, pending),
                Ok(None) => return self.end(cx, Some(scratch), None, None),
                Err((target, error)) => {
                    if let Err(error) = self.output_failed(cx, target, index, error) {
                        return self.end(cx, Some(scratch), None, Some(error));
                    }
                    execution.progress(done(cx, index + 1), done(cx, self.outputs.len()));
                }
            }
        }
    }

    /// The filesystem half of image `index`'s rendering: its codec input,
    /// and its own workspace. `None` once a stop was observed. An error is
    /// the output's own failure.
    fn prepare<'a>(&self, cx: &Context<'a>, scratch: &Workspace<'_>, index: usize, execution: &Execution<'_>) -> Prepared<'a> {
        let request = cx.request;
        let output = &request.outputs[index];
        let rendition = (request.options.as_str(), output.format.as_str(), output.max_dimension);
        let framed = self.frame(cx, scratch, &format!("input-{index}"), output.source as usize, rendition, execution);
        let Some((input, header)) = framed.map_err(|error| (None, error))? else {
            return Ok(None);
        };
        let target = cx.area.create().map_err(|error| (None, fs(error)))?;
        match target.hold_expendable() {
            Ok(target) => Ok(Some(Pending::Render { index, input, header, target })),
            Err(target) => {
                // Nonessential: whatever stays goes with the scratch workspace.
                let _ = scratch.discard(input);
                Err((Some(target), "its staging workspace could not be held".to_owned()))
            }
        }
    }

    /// The codec input `name` of a rendition of source `place`: its bytes, read
    /// without following a link at any component, beside the prepared
    /// Watermark, with the renderer's `options`, output format and longest
    /// side. A source that is deleted later is hashed: everything made of it
    /// is made of the same bytes, which are the ones that are then deleted.
    fn frame(
        &self,
        cx: &Context<'_>,
        scratch: &Workspace<'_>,
        name: &str,
        place: usize,
        (options, format, max_dimension): (&str, &str, Option<u64>),
        execution: &Execution<'_>,
    ) -> Result<Option<(Stage, u64)>, String> {
        let request = cx.request;
        let Some(prepared) = &self.prepared else {
            return Err("the managed Watermark was not prepared".to_owned());
        };
        let path = request.sources.path(place);
        let source = cx.sources.open_regular_file_nofollow(path).map_err(fs)?;
        let bytes = source.len();
        let header = format!(
            "{{\"format\":{},\"maxDimension\":{},\"options\":{options},\"scaleMap\":{}}}",
            json!(format),
            json!(max_dimension),
            request.scale_map.as_ref().map_or("null", |map| map.as_str()),
        );
        let mut buffer = vec![0u8; CHUNK_BYTES];
        let mut hasher = Sha256::new();
        let read = request.read_of(place);
        let source = match read {
            Some(_) => Part::Hashed(source, path, &mut hasher),
            None => Part::File(source, path),
        };
        let parts = vec![source, Part::Stage(scratch, prepared)];
        let Some(framed) = prepare_input(scratch, name, parts, &header, u64::MAX, &mut buffer, execution)? else {
            return Ok(None);
        };
        if let Some(read) = read {
            let found = Source { sha256: hasher.finalize().into(), bytes };
            if *read.get_or_init(|| found) != found {
                return Err(format!("source {path:?} changed while it was rendered"));
            }
        }
        Ok(Some(framed))
    }

    /// Begins archive `index` in its own workspace and prepares its first
    /// member.
    fn begin_archive<'a>(&self, cx: &Context<'a>, scratch: &Workspace<'_>, index: usize, execution: &Execution<'_>) -> Prepared<'a> {
        let target = cx.area.create().map_err(|error| (None, fs(error)))?;
        let begun = ContainerInput::create(&target, &format!("members-{index}"))
            .and_then(|container| container.hold().map_err(fs))
            .and_then(|container| Ok(self.frame_member(cx, scratch, (index, 0), execution)?.map(|framed| (container, framed))));
        match begun {
            Ok(Some((container, (input, header)))) => match target.hold_expendable() {
                Ok(target) => Ok(Some(Pending::Member { index, member: 0, input, header, target, container })),
                Err(target) => Err((Some(target), "its staging workspace could not be held".to_owned())),
            },
            Ok(None) => {
                // A workspace that could not be removed is the area's residue.
                let _ = target.remove();
                Ok(None)
            }
            Err(error) => Err((Some(target), error)),
        }
    }

    /// The codec input of member `member` of archive `index`: rendered as the
    /// images are, in the archive's own format and quality, WebP always lossy
    /// (`stageArchiveArtifact`, src/services/asset-processing-service.js).
    fn frame_member(
        &self,
        cx: &Context<'_>,
        scratch: &Workspace<'_>,
        (index, member): (usize, usize),
        execution: &Execution<'_>,
    ) -> Result<Option<(Stage, u64)>, String> {
        let request = cx.request;
        let archive = &request.archives[index - request.outputs.len()];
        let (source, variant, _) = archive.member(&request.sources, member);
        let (format, quality) = match archive.member {
            crate::archive::MemberFormat::Webp { quality, .. } => ("webp", quality),
            crate::archive::MemberFormat::Jpeg { quality } => ("jpeg", quality),
            crate::archive::MemberFormat::Png => return Err("an archive of watermarked images has no PNG members".to_owned()),
        };
        let mut options: Value = serde_json::from_str(request.options.as_str()).map_err(|e| e.to_string())?;
        options["quality"] = quality.into();
        options["webpLossless"] = false.into();
        let rendition = (options.to_string(), format, variant.max_dimension);
        let rendition = (rendition.0.as_str(), rendition.1, rendition.2);
        self.frame(cx, scratch, &format!("input-{index}-{member}"), source, rendition, execution)
    }

    /// Renders member `member` of archive `index` into its `container` input
    /// under `unit`, which ends with the run, and prepares what follows: the
    /// next member, or the container once it is the last.
    #[expect(clippy::too_many_arguments, reason = "what one codec run of an archive needs, owned apart")]
    fn member(
        &self,
        cx: &Context<'_>,
        scratch: &Workspace<'_>,
        target: &Workspace<'_>,
        (index, member): (usize, usize),
        (input, header): (Stage, u64),
        container: HeldContainerInput,
        execution: &Execution<'_>,
        unit: Reservation,
    ) -> Result<Option<Box<dyn FnOnce(HeldWorkspace) -> Pending>>, String> {
        let request = cx.request;
        let archive = &request.archives[index - request.outputs.len()];
        let mut container =
            container.attach(target).map_err(|_| "its container input is not of its staging workspace".to_owned())?;
        let (source, _, name) = archive.member(&request.sources, member);
        let file = scratch.open_stage(&input).map_err(fs)?.into_std();
        // A rendition has no bound of its own beyond the storage.
        let ran = cx.codec.run_expecting(Operation::WatermarkRender, header, file, u64::MAX, &mut |chunk| container.write(chunk), &|| {
            execution.stop_requested()
        });
        drop(unit);
        let Ran::Completed(report) = ran? else {
            return Ok(None);
        };
        if report.output_bytes == 0 {
            return Err(format!("the Watermark renderer returned no bytes for {}", request.sources.path(source)));
        }
        // Nonessential: whatever stays goes with the scratch workspace.
        let _ = scratch.discard(input);
        container.end_member(&name);
        let member = member + 1;
        execution.progress(done(cx, index) + member as u64, done(cx, self.outputs.len()));
        if member == archive.members(&request.sources) {
            let prepared = container.finish()?;
            return Ok(Some(Box::new(move |target| Pending::Encode { index, target, prepared })));
        }
        let container = container.hold().map_err(fs)?;
        let framed = self.frame_member(cx, scratch, (index, member), execution)?;
        Ok(framed.map(|(input, header)| -> Box<dyn FnOnce(HeldWorkspace) -> Pending> {
            Box::new(move |target| Pending::Member { index, member, input, header, target, container })
        }))
    }

    /// Holds the scratch workspace and `pending` into the wait for its codec
    /// unit.
    fn suspend(mut self, cx: &Context<'_>, scratch: Workspace<'_>, pending: Pending) -> Phase {
        match scratch.hold_expendable() {
            Ok(held) => {
                self.scratch = Some(held);
                self.pending = Some(pending);
                Phase::Codec(self)
            }
            Err(scratch) => {
                let target = pending.into_target().and_then(|target| target.attach(cx.area).ok());
                self.end(cx, Some(scratch), target, Some("the scratch workspace could not be held".to_owned()))
            }
        }
    }

    /// Output `index` failed: its workspace, if it has one yet, is
    /// removed, or left at its verified name as residue its operation's
    /// directory accounts for. It fails alone; a workspace that cannot be
    /// accounted for, and any failure of a batch that deletes sources, fails
    /// the batch (`Err`).
    fn output_failed(&mut self, cx: &Context<'_>, target: Option<Workspace<'_>>, index: usize, error: String) -> Result<(), String> {
        let path = cx.request.path(index);
        let error = match target.map(Workspace::remove) {
            None | Some(Ok(())) => error,
            Some(Err(cleanup)) if cx.area.residue().is_none() => {
                format!("{error}; its private stage is left as residue: {cleanup}")
            }
            Some(Err(cleanup)) => {
                return Err(format!("{} {path:?}: {error}; its private stage could not be accounted for: {cleanup}", CREATE.output));
            }
        };
        if !cx.request.removed.is_empty() {
            return Err(format!("{} {path:?}: {error}", CREATE.output));
        }
        self.outputs[index] = Some(Err(Unstaged::failed(path, error)));
        Ok(())
    }

    /// Every output has its outcome: the scratch workspace is removed and
    /// the staging result handed over. Scratch left at its verified name is
    /// harmless residue its operation accounts for and fails nothing;
    /// scratch that cannot be accounted for fails the batch.
    fn complete(mut self, cx: &Context<'_>, scratch: Workspace<'_>) -> Phase {
        if let Err(error) = remove_scratch(cx, scratch) {
            return self.end(cx, None, None, Some(error));
        }
        let outputs: Option<Vec<Result<Candidate, Unstaged>>> = self.outputs.drain(..).collect();
        match outputs {
            Some(outputs) => Phase::Staged(outputs),
            None => self.end(cx, None, None, Some("an output has no staging outcome".to_owned())),
        }
    }

    /// Ends the batch before its result was handed over: a stop (`None`) or
    /// `error`. The scratch workspace, the workspace of a pending output and
    /// every staged output are removed; what cannot be is reported with the
    /// error.
    fn end(
        mut self,
        cx: &Context<'_>,
        scratch: Option<Workspace<'_>>,
        target: Option<Workspace<'_>>,
        error: Option<String>,
    ) -> Phase {
        let removed = scratch.map_or(Ok(()), |scratch| remove_scratch(cx, scratch));
        let mut discarded = target.map_or(Ok(()), |target| target.remove().map_err(|e| e.to_string()));
        for output in self.outputs.drain(..).flatten().flatten() {
            let removed = match output.workspace.attach(cx.area) {
                Ok(workspace) => workspace.remove().map_err(|e| e.to_string()),
                Err(held) => {
                    let name = held.name().to_owned();
                    drop(held);
                    Err(format!("staging workspace {name} is not of the operation's area"))
                }
            };
            if let (Ok(()), Err(error)) = (&discarded, removed) {
                discarded = Err(error);
            }
        }
        let errors: Vec<String> = [
            error,
            removed.err(),
            discarded.err().map(|e| format!("a private stage was not removed: {e}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        if errors.is_empty() {
            Phase::Stopped
        } else {
            Phase::Failed(errors.join("; "))
        }
    }
}

/// The progress of a batch once its first `outputs` outputs are done: one for
/// the prepared Watermark, one for each image, and one for each member of an
/// archive and its container.
fn done(cx: &Context<'_>, outputs: usize) -> u64 {
    let images = outputs.min(cx.request.outputs.len());
    let archives = cx.request.archives.iter().take(outputs - images);
    1 + images as u64 + archives.map(|archive| archive.members(&cx.request.sources) as u64 + 1).sum::<u64>()
}

/// Removes the scratch workspace. Scratch left at its verified name is
/// reported to diagnostics only; scratch that moved away or whose location
/// is unknown latched the area and is returned as an error.
fn remove_scratch(cx: &Context<'_>, scratch: Workspace<'_>) -> Result<(), String> {
    match scratch.remove() {
        Ok(()) => Ok(()),
        Err(error) if cx.area.residue().is_none() => {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "creatorcrate-native-worker: {}: the scratch workspace is left as private residue: {error}",
                CREATE.operation
            );
            Ok(())
        }
        Err(error) => Err(format!("the scratch workspace was not removed: {error}")),
    }
}

#[cfg(test)]
pub(crate) mod tests;
