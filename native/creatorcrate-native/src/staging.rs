//! Private staging qualification workload: a contained regular-file input is
//! streamed into an exclusive stage inside a Rust-owned workspace, completed,
//! optionally compared with the input, and the workspace is removed.
//!
//! This is the typed body behind the `stage_file` job of the job
//! qualification composition. It only composes the shared functions of
//! `workspace`; it is not a Copy operation, publishes nothing and never
//! writes outside its workspace.

use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use crate::jobs::Execution;
use crate::workspace::{
    self, CHUNK_BYTES, ContainedRoot, Flow, FsError, FsErrorKind, Stage, Workspace, WorkspaceArea,
};

const WORKSPACE_PREFIX: &str = "creatorcrate-stage";
const STAGE_NAME: &str = "stage";

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub input_bytes: u64,
    pub workspace_bytes: u64,
}

impl Limits {
    /// Qualification bounds, not production limits. 1 GiB per input admits
    /// the representative 512 MiB workload (itself just above the observed
    /// 509,519,333-byte archive) with headroom. A `stage_file` workspace holds
    /// one stage of at most one input. An `archive` workspace holds its
    /// prepared input (at most `archive::PAYLOAD_BYTES` plus its manifest)
    /// and the encoded archive (bounded by `archive::output_limit`), which
    /// together stay below 2 GiB + 6 MiB; see `archive`. Two execution slots
    /// can therefore hold at most about 4 GiB of disposable private bytes at
    /// once.
    pub const QUALIFICATION: Limits = Limits {
        input_bytes: 1 << 30,
        workspace_bytes: (2 << 30) + (16 << 20),
    };
}

/// The authorized roots of the qualification composition: where inputs may
/// be read and where workspaces are allocated. Requests name only relative
/// inputs beneath `inputs`.
pub struct Staging {
    pub(crate) inputs: ContainedRoot,
    pub(crate) workspaces: WorkspaceArea,
    pub(crate) limits: Limits,
}

impl Staging {
    /// Binds the two disposable roots. They must be distinct and neither may
    /// contain the other, so no input path can reach a workspace.
    pub fn open(input_root: &Path, workspace_root: &Path, limits: Limits) -> io::Result<Staging> {
        let input = std::fs::canonicalize(input_root)?;
        let parent = std::fs::canonicalize(workspace_root)?;
        if input.starts_with(&parent) || parent.starts_with(&input) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the input root and the workspace root must not contain each other",
            ));
        }
        let inputs = ContainedRoot::open_ambient(&input)?;
        let parent_dir = ContainedRoot::open_ambient(&parent)?.into_dir();
        Ok(Staging {
            inputs,
            workspaces: WorkspaceArea::new(
                parent_dir,
                parent,
                WORKSPACE_PREFIX,
                limits.workspace_bytes,
            ),
            limits,
        })
    }
}

/// A validated `stage_file` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageFile {
    pub input: String,
    /// Compare the completed stage with the input before cleanup. This is
    /// qualification evidence, not part of ordinary staging.
    pub verify: bool,
}

impl StageFile {
    /// Syntax checks only; the input is opened in the execution lane.
    pub fn new(input: &str, verify: bool) -> Result<StageFile, FsError> {
        workspace::relative_path(input)?;
        Ok(StageFile {
            input: input.to_owned(),
            verify,
        })
    }
}

/// Runs a `stage_file` job. A stop request is observed between chunks; the
/// workspace is removed only after every handle in it has been released, and
/// a cleanup failure is always returned as an error, which the engine settles
/// as `failed` even after a stop.
pub fn stage_file(
    staging: &Staging,
    request: &StageFile,
    execution: &Execution,
) -> Result<(), String> {
    let mut input = staging
        .inputs
        .open_regular_file(&request.input)
        .map_err(|e| e.to_string())?;
    let len = input.len();
    stage_input(staging, &mut input, len, request.verify, execution)
}

/// The body after the input is open, generic over the input so tests can
/// control when its reads return.
pub fn stage_input(
    staging: &Staging,
    input: &mut (impl Read + Seek),
    len: u64,
    verify: bool,
    execution: &Execution,
) -> Result<(), String> {
    if len > staging.limits.input_bytes {
        return Err(format!(
            "input is {len} bytes, above the {}-byte limit",
            staging.limits.input_bytes
        ));
    }
    let total = if verify { len.saturating_mul(2) } else { len };
    execution.progress(0, total);
    let workspace = staging.workspaces.create().map_err(|e| e.to_string())?;
    let outcome = stage_in(&workspace, input, len, verify, total, execution);
    match (outcome, workspace.remove()) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(e), Ok(())) => Err(e.to_string()),
        (Ok(()), Err(cleanup)) => Err(format!("staging ended, but cleanup failed: {cleanup}")),
        (Err(e), Err(cleanup)) => Err(format!("{e}; cleanup failed: {cleanup}")),
    }
}

/// Everything that happens inside the workspace. Returns once every stage
/// handle is closed, so the caller can remove the workspace.
fn stage_in(
    workspace: &Workspace,
    input: &mut (impl Read + Seek),
    len: u64,
    verify: bool,
    total: u64,
    execution: &Execution,
) -> Result<(), FsError> {
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let mut writer = workspace.create_stage(STAGE_NAME, len)?;
    let mut done = 0u64;
    let streamed = workspace::stream(input, "input", len, &mut buffer, |chunk| {
        writer.write(chunk)?;
        done += chunk.len() as u64;
        execution.progress(done, total);
        Ok(flow(execution))
    })?;
    if streamed.stopped {
        return Ok(());
    }
    if streamed.bytes != len {
        return Err(changed(format!(
            "input ended after {} of the {len} bytes it had when opened",
            streamed.bytes
        )));
    }
    let stage = writer.finish()?;
    if verify {
        input
            .seek(SeekFrom::Start(0))
            .map_err(|e| workspace::classify("rewind input", e))?;
        compare(workspace, &stage, input, &mut buffer, |compared| {
            execution.progress(len + compared, total);
            flow(execution)
        })?;
    }
    Ok(())
}

fn flow(execution: &Execution) -> Flow {
    if execution.stop_requested() {
        Flow::Stop
    } else {
        Flow::Continue
    }
}

/// Compares the completed stage with `expected` chunk by chunk; nothing is
/// hashed or held beyond two buffers.
fn compare(
    workspace: &Workspace,
    stage: &Stage,
    expected: &mut impl Read,
    buffer: &mut [u8],
    mut on_chunk: impl FnMut(u64) -> Flow,
) -> Result<(), FsError> {
    let mut staged = workspace.open_stage(stage)?;
    let mut other = vec![0u8; buffer.len()];
    let mut offset = 0u64;
    let streamed = workspace::stream(&mut staged, "stage", stage.len(), buffer, |chunk| {
        let other = &mut other[..chunk.len()];
        expected
            .read_exact(other)
            .map_err(|e| workspace::classify(format_args!("read input at byte {offset}"), e))?;
        if chunk != other {
            return Err(changed(format!(
                "stage differs from the input within {} bytes at byte {offset}",
                chunk.len()
            )));
        }
        offset += chunk.len() as u64;
        Ok(on_chunk(offset))
    })?;
    if !streamed.stopped && streamed.bytes != stage.len() {
        return Err(changed(format!(
            "stage read back {} of its {} bytes",
            streamed.bytes,
            stage.len()
        )));
    }
    Ok(())
}

fn changed(message: String) -> FsError {
    FsError::new(FsErrorKind::Changed, message)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::jobs::{Engine, JobState, Limits as EngineLimits, Work};
    use crate::workspace::tests::Scratch;
    use std::io::Cursor;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Arc;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::thread;
    use std::time::{Duration, Instant};

    const WAIT: Duration = Duration::from_secs(20);

    /// Disposable `in` and `work` roots inside one scratch directory.
    pub(crate) struct Roots {
        pub(crate) scratch: Scratch,
        pub(crate) staging: Arc<Staging>,
    }

    impl Roots {
        pub(crate) fn new() -> Roots {
            Roots::with_limits(Limits::QUALIFICATION)
        }

        pub(crate) fn with_limits(limits: Limits) -> Roots {
            let scratch = Scratch::new();
            let input = scratch.subdir("in");
            let work = scratch.subdir("work");
            let staging = Arc::new(Staging::open(&input, &work, limits).unwrap());
            Roots { scratch, staging }
        }

        fn write_input(&self, name: &str, bytes: &[u8]) {
            std::fs::write(self.scratch.path.join("in").join(name), bytes).unwrap();
        }

        fn workspaces(&self) -> Vec<String> {
            self.scratch.names("work")
        }
    }

    fn engine(threads: usize) -> Arc<Engine> {
        Arc::new(
            Engine::new(EngineLimits {
                execution_threads: threads,
                ..EngineLimits::QUALIFICATION
            })
            .unwrap(),
        )
    }

    fn stage_job(roots: &Roots, input: &str, verify: bool) -> Work {
        Work::StageFile {
            staging: Arc::clone(&roots.staging),
            request: StageFile::new(input, verify).unwrap(),
        }
    }

    fn settled(engine: &Engine, id: u64) -> crate::jobs::Snapshot {
        assert!(engine.wait_settled(WAIT).settled());
        engine.status(id).unwrap()
    }

    /// Deterministic content that is not a repeating chunk pattern.
    pub(crate) fn pattern(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    #[test]
    fn roots_must_be_separate_existing_directories() {
        let scratch = Scratch::new();
        let input = scratch.subdir("in");
        let nested = input.join("work");
        std::fs::create_dir(&nested).unwrap();
        for (a, b) in [(&input, &nested), (&nested, &input), (&input, &input)] {
            let error = Staging::open(a, b, Limits::QUALIFICATION).err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
        let missing = scratch.path.join("missing");
        assert!(Staging::open(&input, &missing, Limits::QUALIFICATION).is_err());
    }

    #[test]
    fn requests_are_validated_without_filesystem_access() {
        assert!(StageFile::new("a/b.bin", true).is_ok());
        for bad in ["", "/abs", "../up", "a/../b"] {
            assert_eq!(
                StageFile::new(bad, false).unwrap_err().kind,
                FsErrorKind::InvalidPath
            );
        }
    }

    #[test]
    fn a_contained_input_is_staged_verified_and_its_workspace_removed() {
        let roots = Roots::new();
        // Not a multiple of the chunk size, so the last chunk is short.
        let content = pattern(3 * CHUNK_BYTES + 12_345);
        roots.write_input("large.bin", &content);
        roots.write_input("empty.bin", b"");
        std::fs::write(roots.scratch.path.join("work/unrelated"), b"keep").unwrap();
        let engine = engine(1);
        engine
            .submit(1, "p", stage_job(&roots, "large.bin", true))
            .unwrap();
        engine
            .submit(2, "p", stage_job(&roots, "empty.bin", true))
            .unwrap();
        engine
            .submit(3, "p", stage_job(&roots, "large.bin", false))
            .unwrap();
        let first = settled(&engine, 1);
        assert_eq!(first.state, JobState::Succeeded, "{first:?}");
        assert_eq!(first.kind, "stage_file");
        let total = 2 * content.len() as u64;
        assert_eq!(
            (first.progress.completed, first.progress.total),
            (total, total)
        );
        assert_eq!(engine.status(2).unwrap().state, JobState::Succeeded);
        let third = engine.status(3).unwrap();
        assert_eq!(third.state, JobState::Succeeded);
        assert_eq!(third.progress.total, content.len() as u64);
        assert_eq!(roots.workspaces(), ["unrelated"]);
        assert_eq!(
            std::fs::read(roots.scratch.path.join("in/large.bin")).unwrap(),
            content
        );
    }

    #[test]
    fn the_completed_stage_holds_exactly_the_input_bytes() {
        // Checks the stage against the generator directly, independently of
        // the body's own comparison with the input.
        let roots = Roots::new();
        let content = pattern(2 * CHUNK_BYTES + 7);
        roots.write_input("f", &content);
        let mut input = roots.staging.inputs.open_regular_file("f").unwrap();
        let workspace = roots.staging.workspaces.create().unwrap();
        let mut writer = workspace.create_stage("stage", input.len()).unwrap();
        let mut buffer = vec![0u8; CHUNK_BYTES];
        workspace::stream(
            &mut input,
            "input",
            content.len() as u64,
            &mut buffer,
            |chunk| {
                writer.write(chunk)?;
                Ok(Flow::Continue)
            },
        )
        .unwrap();
        let stage = writer.finish().unwrap();
        let mut staged = Vec::new();
        workspace
            .open_stage(&stage)
            .unwrap()
            .read_to_end(&mut staged)
            .unwrap();
        assert_eq!(staged, content);

        // The comparison used by `verify` notices one changed byte.
        let mut changed = content.clone();
        changed[CHUNK_BYTES + 5] ^= 1;
        let error = compare(
            &workspace,
            &stage,
            &mut Cursor::new(changed),
            &mut buffer,
            |_| Flow::Continue,
        )
        .unwrap_err();
        assert_eq!(error.kind, FsErrorKind::Changed);
        assert!(
            error
                .to_string()
                .contains(&format!("at byte {CHUNK_BYTES}")),
            "{error}"
        );
        workspace.remove().unwrap();
        assert!(roots.workspaces().is_empty());
    }

    #[test]
    fn input_failures_are_ordinary_failures_without_residue() {
        let roots = Roots::with_limits(Limits {
            input_bytes: 10,
            workspace_bytes: 10,
        });
        roots.write_input("big", &[0u8; 11]);
        std::fs::create_dir(roots.scratch.path.join("in/dir")).unwrap();
        let engine = engine(1);
        for (n, input) in ["missing", "dir", "big"].into_iter().enumerate() {
            engine
                .submit(n as u64, "p", stage_job(&roots, input, false))
                .unwrap();
        }
        assert!(engine.wait_settled(WAIT).settled());
        let failure = |id| match engine.status(id).unwrap().state {
            JobState::Failed(message) => message,
            other => panic!("job {id}: {other:?}"),
        };
        assert!(
            failure(1).contains("open input missing: not found"),
            "{}",
            failure(1)
        );
        assert!(failure(2).contains("not a regular file"), "{}", failure(2));
        assert!(
            failure(3).contains("above the 10-byte limit"),
            "{}",
            failure(3)
        );
        assert!(roots.workspaces().is_empty());
        assert!(roots.staging.workspaces.residue().is_none());
    }

    /// An input whose reads return only when the test releases them, standing
    /// in for a read that is slow or blocked. It is a gate in this test, not a
    /// blocked system call.
    struct GatedInput {
        data: Cursor<Vec<u8>>,
        started: Sender<()>,
        release: Receiver<()>,
        gated_reads: usize,
    }

    impl Read for GatedInput {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.gated_reads > 0 {
                self.gated_reads -= 1;
                let _ = self.started.send(());
                if self.release.recv_timeout(WAIT).is_err() {
                    return Err(io::Error::other("gate dropped"));
                }
            }
            // Short reads: at most a quarter chunk at a time.
            let n = buf.len().min(CHUNK_BYTES / 4);
            self.data.read(&mut buf[..n])
        }
    }

    impl Seek for GatedInput {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.data.seek(position)
        }
    }

    struct Gate {
        started: Receiver<()>,
        release: Sender<()>,
    }

    fn gated_job(roots: &Roots, len: usize, gated_reads: usize) -> (Work, Gate) {
        let (started_tx, started) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let staging = Arc::clone(&roots.staging);
        let body = Work::Test(Box::new(move |execution| {
            let mut input = GatedInput {
                data: Cursor::new(pattern(len)),
                started: started_tx,
                release: release_rx,
                gated_reads,
            };
            stage_input(&staging, &mut input, len as u64, true, execution)
        }));
        (body, Gate { started, release })
    }

    fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !condition() {
            assert!(Instant::now() < deadline, "{what}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Runs a control call on another thread and fails if it does not answer
    /// promptly while a body is held inside a read.
    fn control<T: Send + 'static>(
        engine: &Arc<Engine>,
        call: impl FnOnce(&Engine) -> T + Send + 'static,
    ) -> T {
        let engine = Arc::clone(engine);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(call(&engine));
        });
        rx.recv_timeout(Duration::from_millis(500))
            .expect("control call answered within 500 ms while staging reads are held")
    }

    #[test]
    fn a_stop_while_a_read_is_held_keeps_slot_grant_and_workspace_until_it_returns() {
        let roots = Roots::new();
        let engine = engine(1);
        let len = 4 * CHUNK_BYTES;
        // The second read is held: one chunk is already staged by then.
        let (body, gate) = gated_job(&roots, len, 2);
        engine.submit(1, "p", body).unwrap();
        gate.started.recv_timeout(WAIT).unwrap();
        gate.release.send(()).unwrap();
        gate.started.recv_timeout(WAIT).unwrap();
        engine
            .submit(2, "p", stage_job(&roots, "missing", false))
            .unwrap();
        engine
            .submit(3, "q", stage_job(&roots, "missing", false))
            .unwrap();

        let answer = control(&engine, |e| e.cancel(1).unwrap());
        assert_eq!(answer.state, JobState::Running);
        assert!(answer.stop_requested);
        assert!(answer.progress.completed > 0 && answer.progress.completed < answer.progress.total);
        let summary = control(&engine, |e| e.summary());
        assert_eq!(
            (summary.running, summary.stopping, summary.queued),
            (1, 1, 2)
        );
        assert_eq!(
            control(&engine, |e| e.status(2).unwrap().state),
            JobState::Queued
        );
        assert_eq!(
            control(&engine, |e| e.cancel(3).unwrap().state),
            JobState::Cancelled
        );
        // The body is still inside its read: the workspace and its partial
        // stage remain.
        let workspaces = roots.workspaces();
        assert_eq!(workspaces.len(), 1);
        assert_eq!(
            roots.scratch.names(&format!("work/{}", workspaces[0])),
            ["stage"]
        );

        gate.release.send(()).unwrap();
        let stopped = settled(&engine, 1);
        assert_eq!(stopped.state, JobState::Cancelled);
        assert!(stopped.progress.completed < stopped.progress.total);
        assert!(roots.workspaces().is_empty());
        // The project grant passed to job 2 only after job 1 settled.
        assert!(matches!(
            engine.status(2).unwrap().state,
            JobState::Failed(_)
        ));
    }

    #[test]
    fn control_requests_are_answered_while_both_slots_hold_staging_reads() {
        let roots = Roots::new();
        let engine = engine(2);
        let (a, gate_a) = gated_job(&roots, CHUNK_BYTES, 1);
        let (b, gate_b) = gated_job(&roots, CHUNK_BYTES, 1);
        engine.submit(1, "a", a).unwrap();
        engine.submit(2, "b", b).unwrap();
        gate_a.started.recv_timeout(WAIT).unwrap();
        gate_b.started.recv_timeout(WAIT).unwrap();
        engine
            .submit(3, "c", stage_job(&roots, "missing", false))
            .unwrap();
        let summary = control(&engine, |e| e.summary());
        assert_eq!((summary.running, summary.queued), (2, 1));
        assert_eq!(
            control(&engine, |e| e.status(1).unwrap().state),
            JobState::Running
        );
        assert_eq!(
            control(&engine, |e| e.cancel(3).unwrap().state),
            JobState::Cancelled
        );
        assert!(control(&engine, |e| e.cancel(2).unwrap().stop_requested));
        assert_eq!(
            control(&engine, |e| e.drain().admission),
            crate::jobs::Admission::Draining
        );
        gate_a.release.send(()).unwrap();
        gate_b.release.send(()).unwrap();
        assert!(engine.wait_settled(WAIT).settled());
        assert_eq!(engine.status(1).unwrap().state, JobState::Succeeded);
        assert_eq!(engine.status(2).unwrap().state, JobState::Cancelled);
        assert!(roots.workspaces().is_empty());
    }

    /// Requires an unprivileged identity: a read-only workspace root denies
    /// removing the workspace.
    #[test]
    fn a_cleanup_failure_after_a_stop_settles_as_failed_and_fences_the_area() {
        let roots = Roots::new();
        let engine = engine(1);
        let (body, gate) = gated_job(&roots, 2 * CHUNK_BYTES, 1);
        engine.submit(1, "p", body).unwrap();
        gate.started.recv_timeout(WAIT).unwrap();
        let work = roots.scratch.path.join("work");
        wait_until("workspace created", || roots.workspaces().len() == 1);
        let residue = work.join(&roots.workspaces()[0]);
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(engine.cancel(1).unwrap().stop_requested);
        gate.release.send(()).unwrap();
        let failed = settled(&engine, 1);
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o700)).unwrap();
        let JobState::Failed(message) = failed.state else {
            panic!("a stop concealed a cleanup failure: {failed:?}");
        };
        assert!(
            message.starts_with("staging ended, but cleanup failed: remove workspace"),
            "{message}"
        );
        assert!(
            message.contains(&residue.display().to_string()),
            "{message}"
        );
        assert!(residue.exists());

        // The fenced area refuses further work instead of adding residue.
        roots.write_input("small", b"small");
        engine
            .submit(2, "p", stage_job(&roots, "small", false))
            .unwrap();
        let refused = settled(&engine, 2);
        let JobState::Failed(message) = refused.state else {
            panic!("{refused:?}");
        };
        assert!(message.contains("refuses new workspaces"), "{message}");
        assert_eq!(roots.workspaces().len(), 1);
    }

    /// Requires an unprivileged identity: a workspace root without search
    /// permission keeps cleanup from establishing where the moved workspace
    /// is.
    #[test]
    fn a_cleanup_failure_with_an_unknown_location_does_not_claim_the_original_path() {
        let roots = Roots::new();
        let engine = engine(1);
        let (body, gate) = gated_job(&roots, 2 * CHUNK_BYTES, 1);
        engine.submit(1, "p", body).unwrap();
        gate.started.recv_timeout(WAIT).unwrap();
        let work = roots.scratch.path.join("work");
        let original = work.join(&roots.workspaces()[0]);
        std::fs::rename(&original, work.join("moved")).unwrap();
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(engine.cancel(1).unwrap().stop_requested);
        gate.release.send(()).unwrap();
        let failed = settled(&engine, 1);
        roots.write_input("small", b"small");
        engine
            .submit(2, "p", stage_job(&roots, "small", false))
            .unwrap();
        let refused = settled(&engine, 2);
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o700)).unwrap();

        let JobState::Failed(message) = failed.state else {
            panic!("a stop concealed a cleanup failure: {failed:?}");
        };
        let original = original.display().to_string();
        assert!(
            message.contains(&format!("originally created at {original}"))
                && message.contains("current location unknown")
                && message.contains("PermissionDenied"),
            "{message}"
        );
        assert!(
            !message.contains("stay there") && !message.contains("remains at"),
            "{message}"
        );
        assert!(!std::path::Path::new(&original).exists());
        assert!(work.join("moved").is_dir());

        let JobState::Failed(message) = refused.state else {
            panic!("the fenced area accepted new work: {refused:?}");
        };
        assert!(
            message.contains("refuses new workspaces")
                && message.contains("current location unknown"),
            "{message}"
        );
        assert!(!message.contains("remains at"), "{message}");
        assert_eq!(roots.workspaces(), ["moved"]);
    }

    /// Holds a staging job inside its first read, renames its workspace to
    /// `moved` and puts an unrelated directory holding `foreign.txt` under the
    /// original name; `stop` also cancels the job before its read returns.
    fn replace_workspace_while_staging(stop: bool) {
        let roots = Roots::new();
        let engine = engine(1);
        let (body, gate) = gated_job(&roots, 2 * CHUNK_BYTES, 1);
        engine.submit(1, "p", body).unwrap();
        gate.started.recv_timeout(WAIT).unwrap();
        let work = roots.scratch.path.join("work");
        let original = work.join(&roots.workspaces()[0]);
        std::fs::rename(&original, work.join("moved")).unwrap();
        std::fs::create_dir(&original).unwrap();
        std::fs::write(original.join("foreign.txt"), b"foreign").unwrap();
        if stop {
            assert!(engine.cancel(1).unwrap().stop_requested);
        }
        gate.release.send(()).unwrap();
        let settled = settled(&engine, 1);
        let JobState::Failed(message) = settled.state else {
            panic!("a replaced workspace settled as {settled:?}");
        };
        assert!(
            message.contains("cleanup failed") && message.contains("unknown"),
            "{message}"
        );
        assert_eq!(
            std::fs::read(original.join("foreign.txt")).unwrap(),
            b"foreign"
        );
        assert!(work.join("moved").is_dir());

        roots.write_input("small", b"small");
        engine
            .submit(2, "p", stage_job(&roots, "small", false))
            .unwrap();
        let JobState::Failed(message) = settled_state(&engine, 2) else {
            panic!("the fenced area accepted new work");
        };
        assert!(message.contains("refuses new workspaces"), "{message}");
    }

    fn settled_state(engine: &Engine, id: u64) -> JobState {
        settled(engine, id).state
    }

    #[test]
    fn a_workspace_replaced_while_staging_fails_the_job_and_keeps_the_replacement() {
        replace_workspace_while_staging(false);
    }

    #[test]
    fn a_workspace_replaced_after_a_stop_fails_the_job_instead_of_cancelling_it() {
        replace_workspace_while_staging(true);
    }

    /// Requires an unprivileged identity.
    #[test]
    fn a_workspace_that_cannot_be_created_fails_the_job_without_residue() {
        let roots = Roots::new();
        roots.write_input("small", b"small");
        let work = roots.scratch.path.join("work");
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o500)).unwrap();
        let engine = engine(1);
        engine
            .submit(1, "p", stage_job(&roots, "small", false))
            .unwrap();
        let failed = settled(&engine, 1);
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o700)).unwrap();
        let JobState::Failed(message) = failed.state else {
            panic!("{failed:?}");
        };
        assert!(
            message.contains("create workspace") && message.contains("permission denied"),
            "{message}"
        );
        assert!(roots.workspaces().is_empty());
        assert!(roots.staging.workspaces.residue().is_none());
    }
}
