//! Archive staging as one synchronous loop: what the continuation stagings
//! (`crate::archive::resumable`) are compared with, member by member and byte
//! by byte, and a job that keeps its worker while it waits for a codec unit.

use super::*;

/// A staged archive and what its publication needs of it.
#[derive(Debug)]
pub struct StagedArchive {
    pub path: String,
    pub stage: Stage,
    /// The SHA-256 of the stage's bytes, computed while they were written.
    pub sha256: [u8; 32],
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
}
