//! The synchronous staging of watermarked images, for the tests alone: what the
//! continuation steps ([`super::resumable`]) are compared with. A free
//! destination's output is staged in the operation directory itself, an
//! incumbent's replacement in a workspace of its own.

use std::io::ErrorKind;

use serde_json::{Value, json};

use super::super::{Format, Part, fs, leading_type, prepare_input};
use super::specification::{WatermarkOutput, WatermarkRequest};
use super::{CREATE, run_granted};
use crate::codec::{Codec, Operation};
use crate::durable::OperationDir;
use crate::filesystem::workspace::{self, CHUNK_BYTES, ContainedRoot, FsError, InputFile, Stage, Workspace};
use crate::generated::Destination;
use crate::jobs::Execution;

/// A staged output and what its publication needs: its destination, the
/// completed stage of exactly its rendered bytes and their SHA-256,
/// computed as they were written. An output to a free destination is
/// staged in the operation directory itself; one that replaces the
/// authorized incumbent is staged in its own candidate workspace of the
/// operation's area, which the shared replacement takes.
pub struct StagedWatermark<'d> {
    pub path: String,
    pub stage: Stage,
    pub sha256: [u8; 32],
    pub candidate: Option<Workspace<'d>>,
}

/// How staging ended for one output: staged, failed while it was
/// rendered, with nothing of it left in the operation directory, or not
/// rendered because its destination was refused before rendering.
pub enum Rendition<'d> {
    Staged(StagedWatermark<'d>),
    Failed(String),
    Skipped,
}

/// What staging has written to the operation directory so far.
struct Staged<'d> {
    outputs: Vec<Rendition<'d>>,
    /// The output stage being written to the operation directory.
    unfinished: Option<String>,
}

/// Stages the outputs of `request`, in order, in the private directory
/// of `dir`, whose operation was prepared under the project scope whose
/// root `sources` is. `watermark` is the managed Watermark as the
/// composition opened it, read as it is now: it must be a PNG, as Scan
/// admits, and the renderer decides whether it is a valid image.
/// `destinations` is how each output's destination is to be published,
/// as the inexpensive validation before any rendering found it
/// ([`generated::eligibility`]), which decides where the output is
/// staged; an output whose destination it refused (`None`) is not
/// rendered.
///
/// One scratch workspace of the operation's area holds the Watermark's
/// codec input, the Watermark prepared once for the batch and the codec
/// input of the output being rendered, each discarded once used; it is
/// removed before this returns. Each source is read without following a
/// link at any component, as the existing Archive reads its sources, and
/// is only read. A codec grant is requested only around each codec run,
/// once its input is prepared. Each output's SHA-256 is computed while
/// its stage is written, and the renderer's own check of its format and
/// size is the only validation: nothing is decoded or read back.
///
/// An output whose source is missing, linked or unreadable, whose
/// rendering fails or returns nothing, or whose stage cannot be written
/// fails alone: what it wrote is removed, or left as residue the
/// operation accounts for if it cannot be, and the next output is
/// rendered. The Watermark's preparation, which every output needs, fails
/// the batch.
///
/// Returns `None` once a stop was observed, checked before each output
/// and immediately before each codec run, which a stop also ends. On a
/// stop or a failure of the batch, every stage this wrote is removed, so
/// the operation directory holds nothing of the batch; a removal failure
/// is reported with the error. Otherwise every output has its
/// [`Rendition`] when this returns, in plan order, even if the scratch
/// workspace stays behind as residue.
pub fn stage_watermarks<'d>(
    sources: &ContainedRoot,
    watermark: InputFile,
    dir: &'d OperationDir<'_>,
    codec: &Codec,
    request: &WatermarkRequest,
    destinations: &[Option<Destination>],
    execution: &Execution,
) -> Result<Option<Vec<Rendition<'d>>>, String> {
    if destinations.len() != request.outputs.len() {
        return Err(format!(
            "{} destinations were given for {} outputs",
            destinations.len(),
            request.outputs.len()
        ));
    }
    if request.outputs.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let scratch = dir.area().create().map_err(fs)?;
    let mut staged = Staged {
        outputs: Vec::with_capacity(request.outputs.len()),
        unfinished: None,
    };
    let outcome = stage_in(
        (sources, watermark, dir, &scratch),
        codec,
        request,
        destinations,
        execution,
        &mut staged,
    );
    // Scratch left at its verified name in the operation directory is
    // harmless private residue its operation accounts for, settling with
    // residue; it discards no staged output. Scratch that moved away or
    // whose location is unknown latched the area and is not accounted
    // for, so it still fails the batch.
    let removed = match scratch.remove() {
        Err(error) if dir.area().residue().is_none() => {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "creatorcrate-native-worker: {}: the scratch workspace is left as private residue: {error}",
                CREATE.operation
            );
            Ok(())
        }
        removed => removed,
    };
    let (outcome, removed) = match (outcome, removed) {
        (Ok(true), Ok(())) => return Ok(Some(staged.outputs)),
        other => other,
    };
    let discarded = discard(dir, staged);
    let errors: Vec<String> = [
        outcome.err(),
        removed
            .err()
            .map(|e| format!("the scratch workspace was not removed: {e}")),
        discarded
            .err()
            .map(|e| format!("a private stage was not removed: {e}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if errors.is_empty() {
        Ok(None)
    } else {
        Err(errors.join("; "))
    }
}

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).expect("canonical text")
}

/// Returns whether every output was staged; `false` once a stop was
/// observed.
fn stage_in<'d>(
    (sources, mut watermark, dir, scratch): (
        &ContainedRoot,
        InputFile,
        &'d OperationDir<'_>,
        &Workspace<'d>,
    ),
    codec: &Codec,
    request: &WatermarkRequest,
    destinations: &[Option<Destination>],
    execution: &Execution,
    staged: &mut Staged<'d>,
) -> Result<bool, String> {
    let total = 1 + request.outputs.len() as u64;
    execution.progress(0, total);
    let mut buffer = vec![0u8; CHUNK_BYTES];
    if leading_type(&mut watermark, "the managed Watermark")? != Some(Format::Png) {
        return Err("the managed Watermark is not a PNG image".to_owned());
    }
    let header = json!({ "options": parsed(request.options.as_str()) });
    let Some((input, header_bytes)) = prepare_input(
        scratch,
        "watermark-input",
        vec![Part::File(watermark, "the managed Watermark")],
        &header.to_string(),
        u64::MAX,
        &mut buffer,
        execution,
    )?
    else {
        return Ok(false);
    };
    let Some((prepared, _)) = run_to_stage(
        codec,
        (Operation::WatermarkPrepare, header_bytes),
        (scratch, &input),
        (scratch, "watermark.png"),
        execution,
    )?
    else {
        return Ok(false);
    };
    // Nonessential: whatever stays goes with the scratch workspace.
    let _ = scratch.discard(input);
    if prepared.len() == 0 {
        return Err("Watermark preparation produced no image".to_owned());
    }
    execution.progress(1, total);

    for (index, (output, destination)) in
        request.outputs.iter().zip(destinations).enumerate()
    {
        let Some(destination) = destination else {
            staged.outputs.push(Rendition::Skipped);
            continue;
        };
        if execution.stop_requested() {
            return Ok(false);
        }
        let rendered = render(
            (sources, dir, scratch, &prepared),
            codec,
            request,
            (index, output, *destination),
            &mut buffer,
            execution,
            &mut staged.unfinished,
        );
        match rendered {
            Ok(Some(watermark)) => staged.outputs.push(Rendition::Staged(watermark)),
            Ok(None) => return Ok(false),
            Err(error) => {
                // Its candidate workspace went as it was dropped; an
                // unfinished stage of the operation directory goes now.
                // One that cannot be removed stays in the directory its
                // marker binds to the operation, harmless private residue
                // with which the operation settles, so it fails only this
                // output, never the outputs independent of it.
                let error = match remove_unfinished(dir, &mut staged.unfinished) {
                    Ok(()) => error,
                    Err(cleanup) => {
                        format!("{error}; its private stage is left as residue: {cleanup}")
                    }
                };
                staged.outputs.push(Rendition::Failed(error));
            }
        }
        execution.progress(2 + index as u64, total);
    }
    Ok(true)
}

/// Renders output `index` of the batch to its stage: in its own new
/// candidate workspace to replace an incumbent, otherwise in the
/// operation directory, its stage's name held in `unfinished` until it
/// is complete. `None` once a stop was observed, with the incomplete
/// stage left for the caller. On a failure the candidate workspace is
/// removed as it is dropped, and a completed but empty stage of the
/// operation directory is discarded.
fn render<'d>(
    (sources, dir, scratch, prepared): (
        &ContainedRoot,
        &'d OperationDir<'_>,
        &Workspace<'d>,
        &Stage,
    ),
    codec: &Codec,
    request: &WatermarkRequest,
    (index, output, destination): (usize, &WatermarkOutput, Destination),
    buffer: &mut [u8],
    execution: &Execution,
    unfinished: &mut Option<String>,
) -> Result<Option<StagedWatermark<'d>>, String> {
    let path = request.sources.path(output.source as usize);
    let source = sources.open_regular_file_nofollow(path).map_err(fs)?;
    let header = json!({
        "options": parsed(request.options.as_str()),
        "scaleMap": request.scale_map.as_ref().map(|map| parsed(map.as_str())),
        "format": output.format,
        "maxDimension": output.max_dimension,
    });
    let Some((input, header_bytes)) = prepare_input(
        scratch,
        &format!("input-{index}"),
        vec![
            Part::File(source, path),
            Part::Stage(scratch, prepared),
        ],
        &header.to_string(),
        u64::MAX,
        buffer,
        execution,
    )?
    else {
        return Ok(None);
    };
    let candidate = match destination {
        Destination::Free => None,
        Destination::Incumbent(_) => Some(dir.area().create().map_err(fs)?),
    };
    let name = format!("watermark-{index}");
    if candidate.is_none() {
        *unfinished = Some(name.clone());
    }
    let target: &Workspace<'_> = match &candidate {
        Some(candidate) => candidate,
        None => dir.workspace(),
    };
    let rendered = run_to_stage(
        codec,
        (Operation::WatermarkRender, header_bytes),
        (scratch, &input),
        (target, &name),
        execution,
    );
    // Nonessential: whatever stays goes with the scratch workspace.
    let _ = scratch.discard(input);
    let Some((stage, sha256)) = rendered? else {
        return Ok(None);
    };
    if stage.len() == 0 {
        return Err(format!("the Watermark renderer returned no bytes for {path}"));
    }
    *unfinished = None;
    Ok(Some(StagedWatermark {
        path: output.path.clone(),
        stage,
        sha256,
        candidate,
    }))
}

/// Removes the unfinished stage `unfinished` names from the operation
/// directory, if any; one already gone is not an error.
fn remove_unfinished(dir: &OperationDir<'_>, unfinished: &mut Option<String>) -> Result<(), FsError> {
    let Some(name) = unfinished.take() else {
        return Ok(());
    };
    match dir.workspace().dir().remove_file(&name) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(workspace::classify(format_args!("remove stage {name}"), e)),
    }
}

/// Runs `operation`, told the header length of its input, on the
/// completed `input` under a codec grant, writing its output to the new
/// stage `name` of `target` and hashing exactly the bytes written.
/// `None` once a stop was observed; the incomplete stage stays for the
/// caller to remove.
fn run_to_stage(
    codec: &Codec,
    run: (Operation, u64),
    input: (&Workspace<'_>, &Stage),
    output: (&Workspace<'_>, &str),
    execution: &Execution,
) -> Result<Option<(Stage, [u8; 32])>, String> {
    let Some(_grant) = execution.codec_grant() else {
        return Ok(None);
    };
    run_granted(codec, run, input, output, &|| execution.stop_requested())
}

/// Removes what staging wrote to the operation directory, through its
/// own handle: every completed output stage and the one being written.
/// A candidate workspace is removed with everything in it.
fn discard(dir: &OperationDir<'_>, mut staged: Staged<'_>) -> Result<(), FsError> {
    let mut first = None;
    for output in std::mem::take(&mut staged.outputs) {
        let Rendition::Staged(output) = output else {
            continue;
        };
        let removed = match output.candidate {
            Some(candidate) => candidate.remove(),
            None => dir.workspace().discard(output.stage),
        };
        if let Err(error) = removed {
            first.get_or_insert(error);
        }
    }
    if let Err(error) = remove_unfinished(dir, &mut staged.unfinished) {
        first.get_or_insert(error);
    }
    first.map_or(Ok(()), Err)
}
