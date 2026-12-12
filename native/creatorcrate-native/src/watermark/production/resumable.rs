//! The codec-facing phases of permanent Watermark staging, executed as
//! continuation steps (AP-01, AP-07): the managed Watermark's preparation
//! and each eligible output's rendering, from the operation's private
//! directory and the batch's inexpensive destination validation to the
//! owned staging result the shared generated-output execution receives
//! (`crate::generated::resumable::Candidate`).
//!
//! It stages what [`super::stage_watermarks`] stages, with the same codec
//! inputs (the managed Watermark's options header, each output's source and
//! prepared Watermark with its options, scale map, format and size), the
//! same stage names, the SHA-256 computed as each output is written, the
//! same output order, per-output failures and batch failures, and the same
//! progress. What differs is how it waits and what it holds:
//!
//! - **Codec boundaries.** Reading the managed Watermark or a source and
//!   writing a codec input is filesystem work done in the step that ends
//!   with a wait for one codec unit ([`codec_unit`], `Resource::Codecs`).
//!   The caller suspends holding these phases, which hold only owned
//!   capabilities: the scratch workspace and, while an output waits, its
//!   own workspace, both held as expendable staging of the operation's
//!   directory (`HeldWorkspace`), and the completed stages they hold. No
//!   borrowed workspace, writable store or synchronous call stack is kept
//!   across the wait. Resumed with the unit ([`Phases::granted`]), the step
//!   attaches its workspaces to the operation's area again, which refuses
//!   any of another area, observes a stop before it launches the codec, runs
//!   that one codec run whole under the unit and gives the unit back once
//!   the codec has been reaped, before anything else.
//! - **Staged outputs.** Every staged output has its own workspace of the
//!   operation's area, as the shared execution's candidates have, where the
//!   synchronous staging writes an output to a free destination into the
//!   operation directory itself.
//!
//! These phases end at the staging result: publication, registration,
//! cleanup and the job's result belong to the permanent Watermark execution
//! that composes them (with its gate, specification decoding and durable
//! preparation), which no composition submits yet; `watermark_create` is
//! still the synchronous body [`super::run_create`].

#![cfg_attr(
    not(test),
    expect(dead_code, reason = "composed by the permanent Watermark execution, which is not activated yet")
)]

use serde_json::json;

use super::super::{Format, Part, fs, leading_type, prepare_input};
use super::{CREATE, WatermarkRequest, run_granted};
use crate::codec::{Codec, Operation};
use crate::filesystem::workspace::{
    CHUNK_BYTES, ContainedRoot, HeldWorkspace, InputFile, Stage, Workspace, WorkspaceArea,
};
use crate::generated::resumable::Candidate;
use crate::generated::{Destination, Unstaged};
use crate::jobs::{Class, Execution, Need, Reservation, Resource, Wait};

/// The codec unit one codec run waits for (`Resource::Codecs`).
pub fn codec_unit() -> Wait {
    Wait::Reserve {
        class: Class::Ordinary,
        needs: vec![(Resource::Codecs, Need::count(1))],
    }
}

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

/// The codec run a suspended step waits to begin.
enum Pending {
    /// The managed Watermark's preparation, from its codec input.
    Prepare { input: Stage, header: u64 },
    /// Output `index`, from its codec input, into its own workspace.
    Render {
        index: usize,
        input: Stage,
        header: u64,
        target: HeldWorkspace,
    },
}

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
    total: u64,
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
            total: 0,
        }
    }

    /// What the next codec run is for.
    pub fn phase(&self) -> &'static str {
        match self.pending {
            Some(Pending::Prepare { .. }) => "prepare",
            Some(Pending::Render { .. }) => "render",
            None => "staging",
        }
    }

    /// The output the next codec run renders, if it renders one.
    pub fn item(&self) -> Option<u64> {
        match self.pending {
            Some(Pending::Render { index, .. }) => Some(index as u64),
            _ => None,
        }
    }

    /// The first step: creates the scratch workspace, checks the managed
    /// Watermark and writes its codec input, then waits for the codec unit
    /// of its preparation.
    pub fn start(mut self, cx: &Context<'_>, execution: &Execution<'_>) -> Phase {
        let outputs = cx.request.outputs.len();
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
        self.total = 1 + outputs as u64;
        execution.progress(0, self.total);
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
            json!({ "options": cx.request.options }),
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

    /// A codec unit is granted: revalidates what the pending codec run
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
            let target = match pending {
                Pending::Render { target, .. } => target.attach(cx.area).ok(),
                Pending::Prepare { .. } => None,
            };
            return self.end(cx, Some(scratch), target, None);
        }
        let stopped = || execution.stop_requested();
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
                execution.progress(1, self.total);
                self.prepared = Some(prepared);
                self.next_output(cx, scratch, execution)
            }
            Pending::Render {
                index,
                input,
                header,
                target,
            } => {
                let target = match target.attach(cx.area) {
                    Ok(target) => target,
                    Err(held) => {
                        drop((unit, held));
                        return self.end(cx, Some(scratch), None, Some(format!(
                            "the workspace of output {index} is not of the operation's area"
                        )));
                    }
                };
                let name = format!("watermark-{index}");
                let ran = run_granted(
                    cx.codec,
                    (Operation::WatermarkRender, header),
                    (&scratch, &input),
                    (&target, &name),
                    &stopped,
                );
                drop(unit);
                // Nonessential: whatever stays goes with the scratch workspace.
                let _ = scratch.discard(input);
                let output = &cx.request.outputs[index];
                let staged = match ran {
                    Ok(Some((stage, _))) if stage.len() == 0 => Err(format!(
                        "the Watermark renderer returned no bytes for {}",
                        output.source
                    )),
                    Ok(Some(staged)) => Ok(staged),
                    Ok(None) => return self.end(cx, Some(scratch), Some(target), None),
                    Err(error) => Err(error),
                };
                let ended = match staged {
                    Ok((stage, sha256)) => match self.destinations[index].as_ref().ok().copied() {
                        Some(destination) => match target.hold_expendable() {
                            Ok(workspace) => {
                                self.outputs[index] = Some(Ok(Candidate {
                                    path: output.path.clone(),
                                    workspace,
                                    stage,
                                    sha256,
                                    destination,
                                }));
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
                execution.progress(2 + index as u64, self.total);
                self.next_output(cx, scratch, execution)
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
        let target = match self.pending.take() {
            Some(Pending::Render { target, .. }) => target.attach(cx.area).ok(),
            _ => None,
        };
        let scratch = self.scratch.take().and_then(|scratch| scratch.attach(cx.area).ok());
        (scratch, target)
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
            match self.prepare(cx, &scratch, index, execution) {
                Ok(Some(pending)) => return self.suspend(cx, scratch, pending),
                Ok(None) => return self.end(cx, Some(scratch), None, None),
                Err(error) => {
                    if let Err(error) = self.output_failed(cx, None, index, error) {
                        return self.end(cx, Some(scratch), None, Some(error));
                    }
                    execution.progress(2 + index as u64, self.total);
                }
            }
        }
    }

    /// The filesystem half of output `index`'s rendering: reads its source,
    /// without following a link at any component, into its codec input
    /// beside the prepared Watermark, and creates its own workspace. `None`
    /// once a stop was observed. An error is the output's own failure.
    fn prepare(
        &self,
        cx: &Context<'_>,
        scratch: &Workspace<'_>,
        index: usize,
        execution: &Execution<'_>,
    ) -> Result<Option<Pending>, String> {
        let request = cx.request;
        let output = &request.outputs[index];
        let Some(prepared) = &self.prepared else {
            return Err("the managed Watermark was not prepared".to_owned());
        };
        let source = cx.sources.open_regular_file_nofollow(&output.source).map_err(fs)?;
        let header = json!({
            "options": request.options,
            "scaleMap": request.scale_map,
            "format": output.format,
            "maxDimension": output.max_dimension,
        });
        let mut buffer = vec![0u8; CHUNK_BYTES];
        let Some((input, header)) = prepare_input(
            scratch,
            &format!("input-{index}"),
            vec![Part::File(source, &output.source), Part::Stage(scratch, prepared)],
            header,
            u64::MAX,
            &mut buffer,
            execution,
        )?
        else {
            return Ok(None);
        };
        let target = cx.area.create().map_err(fs).and_then(|target| {
            target
                .hold_expendable()
                .map_err(|_| "its staging workspace could not be held".to_owned())
        });
        match target {
            Ok(target) => Ok(Some(Pending::Render {
                index,
                input,
                header,
                target,
            })),
            Err(error) => {
                // Nonessential: whatever stays goes with the scratch workspace.
                let _ = scratch.discard(input);
                Err(error)
            }
        }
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
                let target = match pending {
                    Pending::Render { target, .. } => target.attach(cx.area).ok(),
                    Pending::Prepare { .. } => None,
                };
                self.end(cx, Some(scratch), target, Some("the scratch workspace could not be held".to_owned()))
            }
        }
    }

    /// Output `index` failed alone: its workspace, if it has one yet, is
    /// removed, or left at its verified name as residue its operation's
    /// directory accounts for. A workspace that cannot be accounted for
    /// fails the batch (`Err`).
    fn output_failed(&mut self, cx: &Context<'_>, target: Option<Workspace<'_>>, index: usize, error: String) -> Result<(), String> {
        let path = &cx.request.outputs[index].path;
        let error = match target.map(Workspace::remove) {
            None | Some(Ok(())) => error,
            Some(Err(cleanup)) if cx.area.residue().is_none() => {
                format!("{error}; its private stage is left as residue: {cleanup}")
            }
            Some(Err(cleanup)) => {
                return Err(format!("{} {path:?}: {error}; its private stage could not be accounted for: {cleanup}", CREATE.output));
            }
        };
        self.outputs[index] = Some(Err(Unstaged::failed(path, error)));
        Ok(())
    }

    /// Every output has its outcome: the scratch workspace is removed and
    /// the staging result handed over. Scratch left at its verified name is
    /// harmless residue its operation accounts for and fails nothing, as in
    /// the synchronous staging; scratch that cannot be accounted for fails
    /// the batch.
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
    /// error, as the synchronous staging reports it.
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
