//! Native-owned execution of one fixed codec operation in a supervised,
//! one-shot child process.
//!
//! The composition names the trusted program and its fixed leading arguments
//! (the Node.js executable and the codec adapter script); a caller chooses only
//! an `Operation`, where the operation takes one the number it expects of the
//! input, the file the child reads as its standard input, and the sink that
//! receives its standard output. That file is a private stage, or a source
//! document itself, opened for reading only: the child gets the open
//! descriptor, never a path, and has no access to the database. Nothing a job
//! request supplies can select a program, a script, an argument or a
//! filesystem root, and no shell is involved. The child gets an empty
//! environment and `/` as its working directory.
//!
//! Two threads share one invocation. A supervision thread spawns the child and
//! is its only lifetime owner: it watches for exit, collects a bounded tail of
//! the child's standard error, enforces the deadline of a composition that
//! sets one, kills the child on a stop request or an output failure, and reaps
//! it. The calling thread reads the
//! child's standard output in bounded chunks into the sink; while the sink
//! blocks (a slow or stalled destination), the pipe fills and the child blocks
//! writing, which is the backpressure, and the supervision thread can still
//! kill and reap it. `run` returns only after the child has been reaped and its
//! output has been read to the end or abandoned, so a caller that releases
//! resources after `run` never releases them while the child lives.
//!
//! Termination is a single SIGKILL: the codec has no effects beyond its
//! standard output, so a graceful phase would protect nothing. A signal sent
//! is not taken as proof of exit; only reaping is. Supervision decides to kill
//! only a child it has just observed still running, so an end the child
//! reached on its own is reported as it happened. Once the kill is sent, the
//! status the kernel reports cannot say whose SIGKILL ended the child: one
//! from elsewhere arriving between that last observation and the kill is
//! attributed to the kill.
//!
//! The child asks the kernel to SIGKILL it when the thread that spawned it
//! exits, which covers an aborted or killed worker. That thread is the
//! supervision thread, which exits only after reaping the child, so the signal
//! never fires during an ordinary run.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::panic;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::OFlags;
use rustix::process::{Signal, getpid, getppid, set_parent_process_death_signal};
use serde_json::Value;

use crate::filesystem::workspace::{self, CHUNK_BYTES, Flow, FsError, FsErrorKind};

/// How often the supervision thread checks for exit, stop and deadline.
const POLL: Duration = Duration::from_millis(10);
/// Standard-error reads per supervision cycle (each at most 4 KiB), so a
/// child that writes diagnostics continuously cannot hold supervision away
/// from its exit, stop, output and deadline checks. A child writing faster
/// than this fills its pipe and blocks, delaying only itself.
const DRAIN_READS: usize = 32;
/// The most recent standard-error bytes kept from one codec run.
pub const DIAGNOSTIC_BYTES: usize = 4096;
/// The part of that tail quoted in a failure message, which the job engine
/// bounds again.
const QUOTED_DIAGNOSTIC_BYTES: usize = 240;

/// The fixed codec operations. Each reads its whole input from the descriptor
/// it is given as standard input: a container, an image, a document, or what
/// Rust prepared of them, which ends with a manifest or a header. The name is
/// the adapter's first argument; [`Codec::run_expecting`] adds the one value
/// some operations check that input against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    /// Encodes the entries of a prepared input file as a ZIP container.
    ZipEncode,
    /// Lists a ZIP container from its central directory and local headers.
    ZipInspect,
    /// Lists a ZIP container and decompresses every entry, checking its CRC.
    ZipVerify,
    /// Prepares a watermark image for compositing (trim or alpha) as PNG.
    WatermarkPrepare,
    /// Renders one watermarked image from a prepared source and watermark.
    WatermarkRender,
    /// Decodes one closed image and reports its format, geometry, metadata
    /// and a digest of its decoded pixels.
    ImageInspect,
    /// Renders one Archive member from a prepared source image with the
    /// existing Archive renderer, as JPEG, WebP or PNG.
    ArchiveRender,
    /// Converts a prepared source image with the existing Convert renderer, to
    /// PNG, JPEG, BMP, GIF or WebP, and tells of the image it wrote
    /// ([`Codec::convert`]).
    ConvertRender,
    /// Edits the prompt in the textual metadata of a prepared source PNG as
    /// Workflow Prompt does, every other chunk kept, and tells what it changed
    /// ([`Codec::edit_prompts`]).
    PromptEdit,
    /// Encodes the entries of a prepared input file as a 7z container with
    /// the existing 7z encoder. It holds the whole container in memory and
    /// writes nothing until the container is complete.
    SevenZipEncode,
    /// Tells which image a Krita document, its input itself, holds, reading
    /// it as the application does. A document it cannot read is an answer,
    /// not a failure.
    KritaMergedProbe,
}

impl Operation {
    pub fn name(self) -> &'static str {
        match self {
            Operation::ZipEncode => "zip_encode",
            Operation::ZipInspect => "zip_inspect",
            Operation::ZipVerify => "zip_verify",
            Operation::WatermarkPrepare => "watermark_prepare",
            Operation::WatermarkRender => "watermark_render",
            Operation::ImageInspect => "image_inspect",
            Operation::ArchiveRender => "archive_render",
            Operation::ConvertRender => "convert_render",
            Operation::PromptEdit => "prompt_edit",
            Operation::SevenZipEncode => "sevenzip_encode",
            Operation::KritaMergedProbe => "krita_merged_probe",
        }
    }
}

/// The trusted codec program bound by the composition.
pub struct Codec {
    program: PathBuf,
    args: Vec<OsString>,
    /// The elapsed-time budget of one run, set only by qualification
    /// compositions. Production sets none: a slow run over large or remote
    /// media is not a failure, so a run ends only by exit, stop or output
    /// failure, and a hung codec needs an authorized stop or a restart.
    deadline: Option<Duration>,
    /// Kill requests that fail before the real one is made.
    #[cfg(test)]
    failing_kills: std::sync::atomic::AtomicUsize,
}

/// What a codec run that ended without failing observed. Callers so far read
/// only its measurements; tests also check the reaped process.
#[derive(Debug)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "pid and status are read by tests")
)]
pub struct Report {
    pub pid: u32,
    pub status: ExitStatus,
    /// The child's peak resident set (`VmHWM`) from its last sample before it
    /// exited; the final few milliseconds are not sampled.
    pub peak_rss_kib: Option<u64>,
    pub output_bytes: u64,
}

#[derive(Debug)]
pub enum Ran {
    /// Exit status 0 and output read to its end.
    Completed(Report),
    /// A stop was requested and the child was killed for it, or finished
    /// successfully before the kill took effect; the output is not complete.
    #[cfg_attr(not(test), expect(dead_code, reason = "read by tests"))]
    Stopped(Report),
}

/// The most bytes the codec may tell of an image it wrote: several times what
/// the facts of a conversion take, and more than those of a prompt edit do with
/// the longest metadata keyword, every byte of it escaped.
const FACTS_BYTES: usize = 1024;

/// What the codec tells of an image before it writes it.
trait Facts: Sized {
    /// What they are of, and what they are not where they cannot be read.
    const OF: (&'static str, &'static str);

    fn parse(facts: &[u8]) -> Option<Self>;

    /// How many bytes of the image follow them.
    fn image_bytes(&self) -> u64;
}

/// What `convert_render` tells of the image it wrote, read back from that
/// image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversion {
    pub width: u32,
    pub height: u32,
    pub byte_size: u64,
    pub mime_type: String,
    /// The classification a scan makes of the image (`crate::scan`): whether a
    /// GIF or WebP is animated, and nothing for any other format.
    pub source_animated: Option<bool>,
}

impl Facts for Conversion {
    const OF: (&'static str, &'static str) = ("conversion", "they are not the five of an image");

    fn image_bytes(&self) -> u64 {
        self.byte_size
    }

    fn parse(facts: &[u8]) -> Option<Conversion> {
        let facts: Value = serde_json::from_slice(facts).ok()?;
        let side = |name: &str| facts.get(name)?.as_u64().and_then(|side| u32::try_from(side).ok()).filter(|side| *side > 0);
        Some(Conversion {
            width: side("width")?,
            height: side("height")?,
            byte_size: facts.get("byte_size")?.as_u64().filter(|bytes| *bytes > 0)?,
            mime_type: facts.get("mime_type")?.as_str()?.to_owned(),
            source_animated: match facts.get("source_animated")? {
                Value::Null => None,
                Value::Bool(animated) => Some(*animated),
                _ => return None,
            },
        })
    }
}

/// What `prompt_edit` tells of the PNG it read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    /// The keyword of the metadata that holds the prompt; `None` where the
    /// image has no prompt that can be edited.
    pub metadata_key: Option<String>,
    /// The edited image, which the codec wrote; `None` where the rules change
    /// nothing, and nothing was written.
    pub image: Option<EditedImage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditedImage {
    pub byte_size: u64,
    /// As its header says, which an edit never changes and nobody checks.
    pub width: u32,
    pub height: u32,
    /// Whether the positive and the negative prompt changed: one did.
    pub changed: (bool, bool),
}

impl Facts for Edit {
    const OF: (&'static str, &'static str) = ("prompt edit", "they are not those of an edit");

    fn image_bytes(&self) -> u64 {
        self.image.map_or(0, |image| image.byte_size)
    }

    fn parse(facts: &[u8]) -> Option<Edit> {
        let facts: Value = serde_json::from_slice(facts).ok()?;
        let flag = |name: &str| facts.get(name)?.as_bool();
        let number = |name: &str| facts.get(name)?.as_u64();
        let metadata_key = match facts.get("metadata_key")? {
            Value::Null => None,
            Value::String(key) => Some(key.clone()),
            _ => return None,
        };
        let changed = (flag("positive_changed")?, flag("negative_changed")?);
        let edited = flag("changed")?;
        let image = EditedImage {
            byte_size: number("byte_size")?,
            width: u32::try_from(number("width")?).ok()?,
            height: u32::try_from(number("height")?).ok()?,
            changed,
        };
        // A change is of a prompt, of one of its sides, and has an image; and
        // nothing else has any of them.
        let whole = edited == (changed.0 || changed.1) && edited == (image.byte_size > 0) && (!edited || metadata_key.is_some());
        whole.then(|| Edit { metadata_key, image: edited.then_some(image) })
    }
}

/// The output of an operation that tells of the image it writes, taken apart as
/// it arrives: the length of its facts, the facts, and exactly as many bytes of
/// the image as they say, which alone are passed on.
struct ImageOutput<F> {
    /// What arrived before the facts were complete.
    head: Vec<u8>,
    facts: Option<F>,
    image_bytes: u64,
}

impl<F: Facts> ImageOutput<F> {
    fn new() -> ImageOutput<F> {
        ImageOutput { head: Vec::new(), facts: None, image_bytes: 0 }
    }

    fn take(&mut self, mut chunk: &[u8], sink: &mut dyn FnMut(&[u8]) -> Result<(), FsError>) -> Result<(), FsError> {
        let malformed = |what: &str| FsError::new(FsErrorKind::Io, format!("read {} facts: {what}", F::OF.0));
        while self.facts.is_none() {
            let length = match self.head.first_chunk::<4>() {
                None => None,
                Some(length) => Some(u32::from_be_bytes(*length) as usize),
            };
            if length.is_some_and(|length| length > FACTS_BYTES) {
                return Err(malformed("they are longer than any the adapter writes"));
            }
            let missing = length.map_or(4, |length| 4 + length) - self.head.len();
            if missing == 0 {
                self.facts = Some(F::parse(&self.head[4..]).ok_or_else(|| malformed(F::OF.1))?);
                break;
            }
            if chunk.is_empty() {
                return Ok(());
            }
            let (taken, rest) = chunk.split_at(missing.min(chunk.len()));
            self.head.extend_from_slice(taken);
            chunk = rest;
        }
        if chunk.is_empty() {
            return Ok(());
        }
        self.image_bytes += chunk.len() as u64;
        if self.facts.as_ref().is_some_and(|facts| self.image_bytes > facts.image_bytes()) {
            return Err(FsError::new(FsErrorKind::LimitExceeded, format!("read the image of a {}: more bytes than its facts say", F::OF.0)));
        }
        sink(chunk)
    }
}

/// Why supervision kills a child, in increasing precedence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kill {
    Stop,
    Deadline,
    Output,
}

struct Supervised {
    pid: u32,
    status: ExitStatus,
    /// Why supervision set out to kill the child, decided only while the
    /// child was observed running and final once a kill request succeeded.
    killed: Option<Kill>,
    /// A kill request succeeded. It shows that the signal was sent, not that
    /// it ended the child.
    signalled: bool,
    /// Why the first failed kill request failed.
    kill_error: Option<String>,
    peak_rss_kib: Option<u64>,
    diagnostics: Vec<u8>,
}

impl Codec {
    /// Qualification deadline for one codec run, sized well above the
    /// representative 512 MiB workload; not a production setting.
    pub const QUALIFICATION_DEADLINE: Duration = Duration::from_secs(600);

    /// The Node.js executable `node` running the adapter script `adapter`.
    /// Both must be absolute paths of existing regular files.
    pub fn node(node: &Path, adapter: &Path, deadline: Option<Duration>) -> io::Result<Codec> {
        for path in [node, adapter] {
            if !path.is_absolute() || !std::fs::metadata(path)?.is_file() {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    format!(
                        "{} is not an absolute path of a regular file",
                        path.display()
                    ),
                ));
            }
        }
        Ok(Codec {
            program: node.to_owned(),
            args: vec![adapter.as_os_str().to_owned()],
            deadline,
            #[cfg(test)]
            failing_kills: Default::default(),
        })
    }

    /// Any program with fixed leading arguments, for tests that stand in for
    /// the adapter.
    #[cfg(test)]
    pub fn with_program(program: &str, args: &[&str], deadline: Duration) -> Codec {
        Codec {
            program: program.into(),
            args: args.iter().map(OsString::from).collect(),
            deadline: Some(deadline),
            failing_kills: Default::default(),
        }
    }

    /// Sends SIGKILL to the unreaped child.
    fn kill(&self, child: &mut Child) -> io::Result<()> {
        #[cfg(test)]
        if self
            .failing_kills
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(io::Error::other("injected kill failure"));
        }
        child.kill()
    }

    /// Runs `operation` with `input` as the child's standard input and passes
    /// its standard output to `sink` in chunks of at most `CHUNK_BYTES`. More
    /// than `output_limit` output bytes, or a sink error, fails the run and
    /// kills the child. `stop` is polled by the supervision thread. Returns
    /// only after the child has been reaped. A failure message names the
    /// operation and quotes the end of the child's standard error.
    pub fn run(
        &self,
        operation: Operation,
        input: File,
        output_limit: u64,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), FsError>,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<Ran, String> {
        self.run_with(operation, None, input, output_limit, sink, stop)
    }

    /// As [`Codec::run`], with `expected` passed after the operation name:
    /// what the caller knows of the input it hands over as the child's
    /// standard input. That is the length of the manifest of a container's
    /// prepared input or of the header of a prepared Watermark, Convert or
    /// Workflow Prompt image, the entry count of a listed archive, or the size of a document
    /// the child reads from its own descriptor (Krita). The adapter refuses an
    /// input that disagrees with it before allocating for what the input
    /// claims of itself.
    pub fn run_expecting(
        &self,
        operation: Operation,
        expected: u64,
        input: File,
        output_limit: u64,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), FsError>,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<Ran, String> {
        self.run_with(operation, Some(expected), input, output_limit, sink, stop)
    }

    /// Converts the prepared source image `input`, whose header has
    /// `header_bytes` bytes ([`Operation::ConvertRender`]), and passes the
    /// converted image to `sink`, as [`Codec::run`] passes an output. Returns
    /// what the codec told of the image, all of which has then arrived, or
    /// `None` once a stop ended the run.
    pub fn convert(
        &self,
        header_bytes: u64,
        input: File,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), FsError>,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<Conversion>, String> {
        self.run_told(Operation::ConvertRender, header_bytes, input, sink, stop)
    }

    /// Edits the prompt of the prepared source PNG `input`
    /// ([`Operation::PromptEdit`]) as [`Codec::convert`] converts an image. One
    /// whose prompt the rules do not change passes nothing to `sink`.
    pub fn edit_prompts(
        &self,
        header_bytes: u64,
        input: File,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), FsError>,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<Edit>, String> {
        self.run_told(Operation::PromptEdit, header_bytes, input, sink, stop)
    }

    fn run_told<F: Facts>(
        &self,
        operation: Operation,
        header_bytes: u64,
        input: File,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), FsError>,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<F>, String> {
        let mut output = ImageOutput::<F>::new();
        // The facts bound the image, and nothing but the storage bounds them.
        let ran = self.run_expecting(operation, header_bytes, input, u64::MAX, &mut |chunk| output.take(chunk, sink), stop)?;
        let Ran::Completed(_) = ran else {
            return Ok(None);
        };
        match output.facts {
            Some(facts) if facts.image_bytes() == output.image_bytes => Ok(Some(facts)),
            Some(facts) => Err(format!(
                "codec {}: wrote {} of the {} bytes its facts say",
                operation.name(),
                output.image_bytes,
                facts.image_bytes()
            )),
            None => Err(format!("codec {}: told nothing of an image", operation.name())),
        }
    }

    fn run_with(
        &self,
        operation: Operation,
        expected: Option<u64>,
        input: File,
        output_limit: u64,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), FsError>,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<Ran, String> {
        let what = format!("codec {}", operation.name());
        let abandon = AtomicBool::new(false);
        let (started_tx, started) = mpsc::channel();
        let (read, supervised) = thread::scope(|scope| {
            let abandon = &abandon;
            let supervisor = thread::Builder::new()
                .name("creatorcrate-codec".into())
                .spawn_scoped(scope, move || {
                    self.supervise(operation, expected, input, started_tx, abandon, stop)
                })
                .map_err(|e| {
                    format!(
                        "{what}: cannot start its supervision: {}",
                        workspace::describe(&e)
                    )
                })?;
            // Without a child there is no output to read; the supervision
            // thread returns why.
            let read = match started.recv() {
                Ok(stdout) => Some(read_output(stdout, output_limit, sink, abandon)),
                Err(_) => None,
            };
            let supervised = supervisor
                .join()
                .unwrap_or_else(|payload| panic::resume_unwind(payload));
            Ok::<_, String>((read, supervised))
        })?;
        let supervised = supervised.map_err(|e| format!("{what}: {e}"))?;
        let outcome = settle(&what, read, &supervised, self.deadline);
        let _ = writeln!(
            io::stderr(),
            "creatorcrate-native-worker: {what} pid {}: {}, reaped; peak rss {}; {}",
            supervised.pid,
            describe_status(supervised.status),
            supervised
                .peak_rss_kib
                .map_or("unavailable".to_owned(), |kib| format!("{kib} kB")),
            match &outcome {
                Ok(Ran::Completed(report)) =>
                    format!("completed, {} output bytes", report.output_bytes),
                Ok(Ran::Stopped(_)) => "stopped".to_owned(),
                Err(e) => format!("failed: {e}"),
            }
        );
        outcome
    }

    /// Spawns the child, hands its standard output to the reading thread and
    /// supervises it until it is reaped.
    fn supervise(
        &self,
        operation: Operation,
        expected: Option<u64>,
        input: File,
        started: Sender<ChildStdout>,
        abandon: &AtomicBool,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<Supervised, String> {
        let parent = getpid();
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .arg(operation.name())
            .args(expected.map(|value| value.to_string()))
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::from(input))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: runs in the forked child before exec. It makes only the
        // prctl and getppid system calls and allocates nothing.
        unsafe {
            command.pre_exec(move || {
                set_parent_process_death_signal(Some(Signal::KILL))?;
                // If the worker died between fork and prctl, no signal will
                // come, so the child must not start.
                if getppid() != Some(parent) {
                    return Err(io::Error::from(ErrorKind::Other));
                }
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|e| {
            format!(
                "could not start {}: {}",
                self.program.display(),
                workspace::describe(&e)
            )
        })?;
        let pid = child.id();
        let (Some(stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
            unreachable!("both output streams were requested as pipes");
        };
        // Read without blocking from this loop, so a child filling its
        // standard error can never stall supervision or itself. Without that,
        // standard error is not read at all and the child is killed.
        let diagnosable = rustix::fs::fcntl_getfl(&stderr)
            .and_then(|flags| rustix::fs::fcntl_setfl(&stderr, flags | OFlags::NONBLOCK))
            .is_ok();
        let _ = started.send(stdout);
        let deadline = self.deadline.map(|budget| Instant::now() + budget);
        let mut tail = Vec::new();
        let mut killed = None;
        let mut signalled = false;
        let mut kill_error = None;
        let mut peak_rss_kib = None;
        let status = loop {
            if diagnosable {
                drain(&mut stderr, &mut tail);
            }
            // Until a kill request has been sent, the reason stays open: a
            // failure observed while the child still runs outranks an earlier
            // stop whose kill was never delivered, so an expired deadline is
            // never reported as a cancellation. Once sent, the reason is final.
            let reason = if signalled {
                None
            } else if !diagnosable || abandon.load(Ordering::Acquire) {
                Some(Kill::Output)
            } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                Some(Kill::Deadline)
            } else if killed.is_none() && stop() {
                Some(Kill::Stop)
            } else {
                None
            };
            // Checked after deciding and right before killing, so an end the
            // child reached on its own is the one reported.
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(e) => {
                    let killing = match self.kill(&mut child) {
                        Ok(()) => "it was killed".to_owned(),
                        Err(k) => format!("killing it failed ({})", workspace::describe(&k)),
                    };
                    return match child.wait() {
                        Ok(status) => Err(format!(
                            "could not supervise pid {pid} ({}); {killing} and {}",
                            workspace::describe(&e),
                            describe_status(status)
                        )),
                        Err(e) => Err(format!(
                            "could not confirm that pid {pid} exited: {}",
                            workspace::describe(&e)
                        )),
                    };
                }
            }
            // Only reached while the child is running, so a reason adopted
            // here was observed before its end.
            killed = killed.max(reason);
            // A failed request is retried every poll until one succeeds; the
            // child is reaped either way before supervision returns.
            if killed.is_some() && !signalled {
                match self.kill(&mut child) {
                    Ok(()) => signalled = true,
                    Err(e) => {
                        kill_error.get_or_insert_with(|| workspace::describe(&e));
                    }
                }
            }
            peak_rss_kib = peak_rss_kib.max(peak_rss(pid));
            thread::sleep(POLL);
        };
        if diagnosable {
            drain(&mut stderr, &mut tail);
        }
        Ok(Supervised {
            pid,
            status,
            killed,
            signalled,
            kill_error,
            peak_rss_kib,
            diagnostics: tail,
        })
    }
}

/// Sets `abandon` unless disarmed, so an early return or a panic while
/// reading kills the child.
struct AbandonUnlessRead<'a>(&'a AtomicBool, bool);

impl Drop for AbandonUnlessRead<'_> {
    fn drop(&mut self) {
        if self.1 {
            self.0.store(true, Ordering::Release);
        }
    }
}

fn read_output(
    mut stdout: ChildStdout,
    limit: u64,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), FsError>,
    abandon: &AtomicBool,
) -> Result<u64, FsError> {
    let mut guard = AbandonUnlessRead(abandon, true);
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let streamed = workspace::stream(&mut stdout, "codec output", limit, &mut buffer, |chunk| {
        sink(chunk)?;
        Ok(Flow::Continue)
    })?;
    guard.1 = false;
    Ok(streamed.bytes)
}

/// Combines what the reading and supervision threads observed. An output
/// failure or a deadline is always a failure. A stop is an expected end only
/// when the child was killed for it, or finished successfully before the kill
/// took effect; any other end of a stopped child is its own failure and is
/// reported. A child that ended before supervision decided to kill it is
/// judged by its status alone.
fn settle(
    what: &str,
    read: Option<Result<u64, FsError>>,
    supervised: &Supervised,
    deadline: Option<Duration>,
) -> Result<Ran, String> {
    let status = supervised.status;
    let diagnostics = quoted(&supervised.diagnostics);
    let output_bytes = match read {
        Some(Ok(bytes)) => bytes,
        Some(Err(e)) => {
            return Err(format!(
                "{what}: output failed: {e}; {}{diagnostics}",
                ended(supervised, "the codec was stopped")
            ));
        }
        None => 0,
    };
    let report = Report {
        pid: supervised.pid,
        status,
        peak_rss_kib: supervised.peak_rss_kib,
        output_bytes,
    };
    let killed_by_stop = supervised.signalled && status.signal() == Some(Signal::KILL.as_raw());
    match supervised.killed {
        Some(Kill::Deadline) => Err(format!(
            "{what}: exceeded its {} s deadline; {}{diagnostics}",
            deadline.unwrap_or_default().as_secs_f64(),
            ended(supervised, "it was killed")
        )),
        Some(Kill::Output) => Err(format!(
            "{what}: output could not be received; {}{diagnostics}",
            ended(supervised, "it was killed")
        )),
        Some(Kill::Stop) if status.success() || killed_by_stop => Ok(Ran::Stopped(report)),
        // Its own end, which a kill sent after it cannot have caused, or a
        // SIGKILL this supervision did not send.
        Some(Kill::Stop) => Err(format!(
            "{what}: {}{}{diagnostics}",
            describe_status(status),
            supervised
                .kill_error
                .as_ref()
                .map_or(String::new(), |e| format!(
                    "; killing it for a stop failed ({e})"
                ))
        )),
        None if status.success() => Ok(Ran::Completed(report)),
        None => Err(format!("{what}: {}{diagnostics}", describe_status(status))),
    }
}

/// How a child ended relative to supervision's attempt to kill it; `killed`
/// describes a kill request that succeeded.
fn ended(supervised: &Supervised, killed: &str) -> String {
    let status = describe_status(supervised.status);
    match (
        supervised.killed,
        supervised.signalled,
        &supervised.kill_error,
    ) {
        (None, _, _) => format!("it {status}"),
        (Some(_), true, None) => format!("{killed} and {status}"),
        (Some(_), true, Some(e)) => format!("{killed} after a failed kill ({e}) and {status}"),
        (Some(_), false, Some(e)) => format!("it could not be killed ({e}) and {status}"),
        (Some(_), false, None) => unreachable!("a kill was decided but never requested"),
    }
}

fn describe_status(status: ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("exited with status {code}"),
        (None, Some(signal)) => format!("was terminated by signal {signal}"),
        _ => format!("ended ({status})"),
    }
}

fn quoted(diagnostics: &[u8]) -> String {
    let text = String::from_utf8_lossy(diagnostics);
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let mut start = text.len().saturating_sub(QUOTED_DIAGNOSTIC_BYTES);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("; stderr: {}", &text[start..])
}

/// Appends what `stderr` holds now to `tail`, keeping its last
/// `DIAGNOSTIC_BYTES`. Makes at most `DRAIN_READS` read attempts, counting
/// interrupted ones, so one call is bounded however fast the child writes.
fn drain(stderr: &mut impl Read, tail: &mut Vec<u8>) {
    let mut buffer = [0u8; 4096];
    for _ in 0..DRAIN_READS {
        match stderr.read(&mut buffer) {
            Ok(0) => return,
            Ok(n) => {
                tail.extend_from_slice(&buffer[..n]);
                if tail.len() > DIAGNOSTIC_BYTES {
                    tail.drain(..tail.len() - DIAGNOSTIC_BYTES);
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// The peak resident set of `pid` in KiB, from `/proc`.
fn peak_rss(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse()
        .ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const LONG: Duration = Duration::from_secs(30);

    /// A shell script standing in for the adapter: `$1` is the operation.
    pub(crate) fn script(body: &str, deadline: Duration) -> Codec {
        Codec::with_program("/bin/sh", &["-c", body, "codec"], deadline)
    }

    fn input(bytes: &[u8]) -> File {
        let scratch = crate::filesystem::workspace::tests::Scratch::new();
        let path = scratch.path.join("input");
        std::fs::write(&path, bytes).unwrap();
        let file = File::open(&path).unwrap();
        drop(scratch);
        file
    }

    fn never() -> bool {
        false
    }

    fn collect(
        codec: &Codec,
        limit: u64,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> (Result<Ran, String>, Vec<u8>) {
        let mut out = Vec::new();
        let result = codec.run(
            Operation::ZipEncode,
            input(b"prepared input"),
            limit,
            &mut |chunk| {
                out.extend_from_slice(chunk);
                Ok(())
            },
            stop,
        );
        (result, out)
    }

    #[test]
    fn a_fixed_operation_reads_its_input_and_streams_its_output() {
        let codec = script(
            r#"[ "$1" = zip_encode ] || exit 9; cat; printf '|%s' "$1""#,
            LONG,
        );
        let (result, out) = collect(&codec, 1024, &never);
        let Ok(Ran::Completed(report)) = result else {
            panic!("{result:?}");
        };
        assert_eq!(out, b"prepared input|zip_encode");
        assert_eq!(report.output_bytes, out.len() as u64);
        assert!(report.status.success());
        assert!(reaped(report.pid));
    }

    /// Each Archive operation is the adapter's only argument; its failure
    /// names it, and a stop ends a codec that has written nothing yet, as the
    /// 7z encoder writes nothing until its container is complete.
    #[test]
    fn archive_operations_run_under_the_same_supervision() {
        for (operation, name) in [
            (Operation::ArchiveRender, "archive_render"),
            (Operation::SevenZipEncode, "sevenzip_encode"),
        ] {
            let mut out = Vec::new();
            let result = script(r#"cat; printf '|%s|%s' "$#" "$1""#, LONG).run(
                operation,
                input(b"prepared input"),
                1024,
                &mut |chunk| {
                    out.extend_from_slice(chunk);
                    Ok(())
                },
                &never,
            );
            assert!(matches!(result, Ok(Ran::Completed(_))), "{result:?}");
            assert_eq!(out, format!("prepared input|1|{name}").as_bytes());

            let error = script("echo 'encoder exploded' >&2; exit 1", LONG)
                .run(operation, input(b""), 1024, &mut |_| Ok(()), &never)
                .unwrap_err();
            assert_eq!(
                error,
                format!("codec {name}: exited with status 1; stderr: encoder exploded")
            );

            let started = Instant::now();
            let result = script("exec sleep 30", LONG).run(
                operation,
                input(b""),
                1024,
                &mut |_| Ok(()),
                &|| true,
            );
            let Ok(Ran::Stopped(report)) = result else {
                panic!("{result:?}");
            };
            assert_eq!(report.status.signal(), Some(9));
            assert!(reaped(report.pid));
            assert!(started.elapsed() < Duration::from_secs(5));
        }
    }

    /// The output `convert_render` writes for `image` and `facts`.
    pub(crate) fn conversion_output(facts: &str, image: &[u8]) -> Vec<u8> {
        [&(facts.len() as u32).to_be_bytes()[..], facts.as_bytes(), image].concat()
    }

    fn facts(bytes: usize, animated: &str) -> String {
        format!(r#"{{"width":3,"height":2,"byte_size":{bytes},"mime_type":"image/webp","source_animated":{animated}}}"#)
    }

    /// Runs `convert_render` with a codec that writes `output`.
    fn converted(output: &[u8]) -> (Result<Option<Conversion>, String>, Vec<u8>) {
        let codec = script(r#"[ "$1 $2 $#" = "convert_render 41 2" ] || exit 9; cat"#, LONG);
        let mut image = Vec::new();
        let result = codec.convert(
            41,
            input(output),
            &mut |chunk| {
                image.extend_from_slice(chunk);
                Ok(())
            },
            &never,
        );
        (result, image)
    }

    #[test]
    fn a_conversion_is_its_image_and_what_the_codec_told_of_it() {
        let image = vec![7u8; 3 * CHUNK_BYTES + 5];
        for (animated, expected) in [("false", Some(false)), ("true", Some(true)), ("null", None)] {
            let (result, written) = converted(&conversion_output(&facts(image.len(), animated), &image));
            assert_eq!(
                result,
                Ok(Some(Conversion {
                    width: 3,
                    height: 2,
                    byte_size: image.len() as u64,
                    mime_type: "image/webp".to_owned(),
                    source_animated: expected,
                }))
            );
            assert_eq!(written, image, "the image alone, not the facts before it");
        }
    }

    /// However the output is cut into chunks, the facts are read whole first.
    #[test]
    fn the_facts_of_a_conversion_may_arrive_in_any_pieces() {
        let whole = conversion_output(&facts(5, "false"), b"image");
        for size in 1..=whole.len() {
            let (mut output, mut image) = (ImageOutput::<Conversion>::new(), Vec::new());
            for chunk in whole.chunks(size) {
                output
                    .take(chunk, &mut |bytes| {
                        image.extend_from_slice(bytes);
                        Ok(())
                    })
                    .unwrap();
            }
            assert_eq!((image.as_slice(), output.image_bytes), (&b"image"[..], 5), "in chunks of {size}");
            assert_eq!(output.facts.unwrap().source_animated, Some(false));
        }
    }

    #[test]
    fn a_conversion_that_contradicts_its_facts_is_a_failure() {
        for (output, expected, written) in [
            (Vec::new(), "told nothing of an image", 0),
            (vec![0, 0], "told nothing of an image", 0),
            (conversion_output(&facts(5, "false"), b"imag"), "wrote 4 of the 5 bytes its facts say", 4),
            (conversion_output(&facts(5, "false"), b"images"), "more bytes than its facts say", 0),
            (conversion_output(&facts(0, "false"), b""), "not the five of an image", 0),
            (conversion_output(&facts(5, "0"), b"image"), "not the five of an image", 0),
            (conversion_output(&facts(5, "null").replace("\"width\":3", "\"width\":0"), b"image"), "not the five of an image", 0),
            (conversion_output(r#"{"width":3}"#, b"image"), "not the five of an image", 0),
            (conversion_output("no JSON", b"image"), "not the five of an image", 0),
            (u32::MAX.to_be_bytes().to_vec(), "longer than any the adapter writes", 0),
        ] {
            let (result, image) = converted(&output);
            let error = result.unwrap_err();
            assert!(error.starts_with("codec convert_render: ") && error.contains(expected), "{error}");
            assert_eq!(image.len(), written, "{error}");
        }
    }

    fn edit_facts(changed: bool, key: &str, sides: (bool, bool), bytes: usize) -> String {
        let (positive, negative) = sides;
        format!(
            r#"{{"changed":{changed},"metadata_key":{key},"positive_changed":{positive},"negative_changed":{negative},"width":3,"height":0,"byte_size":{bytes}}}"#
        )
    }

    /// An edit is its image and what the codec told of it, and one that changes
    /// nothing has no image; what contradicts itself is neither.
    #[test]
    fn a_prompt_edit_is_an_image_or_says_why_there_is_none() {
        let edited = |output: &[u8]| {
            let mut image = Vec::new();
            let codec = script(r#"[ "$1 $2 $#" = "prompt_edit 41 2" ] || exit 9; cat"#, LONG);
            let result = codec.edit_prompts(41, input(output), &mut |chunk| { image.extend_from_slice(chunk); Ok(()) }, &never);
            (result, image)
        };
        let png = vec![9u8; 2 * CHUNK_BYTES + 3];
        for sides in [(true, false), (false, true), (true, true)] {
            let (result, image) = edited(&conversion_output(&edit_facts(true, r#""prompt""#, sides, png.len()), &png));
            let told = EditedImage { byte_size: png.len() as u64, width: 3, height: 0, changed: sides };
            assert_eq!(result, Ok(Some(Edit { metadata_key: Some("prompt".to_owned()), image: Some(told) })));
            assert_eq!(image, png);
        }
        for (key, expected) in [("null", None), (r#""workflow""#, Some("workflow".to_owned()))] {
            let (result, image) = edited(&conversion_output(&edit_facts(false, key, (false, false), 0), b""));
            assert_eq!((result, image.len()), (Ok(Some(Edit { metadata_key: expected, image: None })), 0));
        }
        let longest = format!("\"{}\"", "\\u0001".repeat(79));
        assert!(edited(&conversion_output(&edit_facts(false, &longest, (false, false), 0), b"")).0.is_ok(), "the longest keyword, escaped");
        for (facts, image, expected) in [
            (edit_facts(true, r#""prompt""#, (true, false), 5), &b"imag"[..], "wrote 4 of the 5 bytes its facts say"),
            (edit_facts(true, r#""prompt""#, (true, false), 5), b"images", "read the image of a prompt edit: more bytes than its facts say"),
            (edit_facts(false, "null", (false, false), 0), b"image", "more bytes than its facts say"),
            (edit_facts(false, "null", (false, false), 5), b"image", "not those of an edit"),
            (edit_facts(false, r#""prompt""#, (true, false), 0), b"", "not those of an edit"),
            (edit_facts(true, r#""prompt""#, (false, false), 5), b"image", "not those of an edit"),
            (edit_facts(true, "null", (true, false), 5), b"image", "not those of an edit"),
            (edit_facts(true, r#""prompt""#, (true, false), 0), b"", "not those of an edit"),
            (edit_facts(true, "7", (true, false), 5), b"image", "not those of an edit"),
            ("{}".to_owned(), b"", "not those of an edit"),
        ] {
            let error = edited(&conversion_output(&facts, image)).0.unwrap_err();
            assert!(error.starts_with("codec prompt_edit: ") && error.contains(expected), "{error}");
        }
        let stopped = script("exec sleep 30", LONG).edit_prompts(1, input(b""), &mut |_| Ok(()), &|| true);
        assert_eq!(stopped, Ok(None));
        let failed = script("echo 'INVALID_PNG_CRC: no' >&2; exit 1", LONG).edit_prompts(1, input(b""), &mut |_| Ok(()), &never);
        assert_eq!(failed, Err("codec prompt_edit: exited with status 1; stderr: INVALID_PNG_CRC: no".to_owned()));
    }

    #[test]
    fn a_stop_kills_a_conversion_and_an_error_of_it_is_reported() {
        let started = Instant::now();
        let stopped = script("exec sleep 30", LONG).convert(1, input(b""), &mut |_| Ok(()), &|| true);
        assert_eq!(stopped, Ok(None));
        assert!(started.elapsed() < Duration::from_secs(5));
        let failed = script("echo 'not an image' >&2; exit 1", LONG).convert(1, input(b""), &mut |_| Ok(()), &never);
        assert_eq!(failed, Err("codec convert_render: exited with status 1; stderr: not an image".to_owned()));
    }

    #[test]
    fn the_child_inherits_no_environment_and_runs_in_the_root() {
        // A variable of this process that the shell does not define itself;
        // cargo always sets some.
        let shell_defined = [
            "PATH", "PWD", "HOME", "IFS", "PS1", "PS2", "PS4", "OPTIND", "PPID",
        ];
        let (name, _) = std::env::vars()
            .find(|(name, _)| {
                !name.is_empty()
                    && !shell_defined.contains(&name.as_str())
                    && name.chars().all(|c| c.is_ascii_uppercase() || c == '_')
            })
            .expect("the test process has an environment variable");
        let codec = script(
            &format!(r#"printf '%s|%s' "${{{name}:-none}}" "$(pwd)""#),
            LONG,
        );
        let (result, out) = collect(&codec, 1024, &never);
        assert!(matches!(result, Ok(Ran::Completed(_))), "{result:?}");
        assert_eq!(out, b"none|/", "{name}");
    }

    #[test]
    fn a_missing_program_is_a_spawn_failure_without_a_child() {
        let codec = Codec::with_program("/nonexistent/creatorcrate-codec", &[], LONG);
        let (result, out) = collect(&codec, 1024, &never);
        let error = result.unwrap_err();
        assert!(
            error.starts_with(
                "codec zip_encode: could not start /nonexistent/creatorcrate-codec: NotFound"
            ),
            "{error}"
        );
        assert!(out.is_empty());
    }

    #[test]
    fn composition_paths_must_be_absolute_regular_files() {
        let scratch = crate::filesystem::workspace::tests::Scratch::new();
        let file = scratch.path.join("adapter.js");
        std::fs::write(&file, b"").unwrap();
        assert!(Codec::node(&file, &file, Some(LONG)).is_ok());
        assert!(Codec::node(&file, &file, None).is_ok());
        for (node, adapter) in [
            (Path::new("node"), file.as_path()),
            (file.as_path(), Path::new("adapter.js")),
            (file.as_path(), scratch.path.as_path()),
            (file.as_path(), &scratch.path.join("missing")),
        ] {
            assert!(
                Codec::node(node, adapter, Some(LONG)).is_err(),
                "{node:?} {adapter:?}"
            );
        }
    }

    #[test]
    fn a_nonzero_exit_fails_with_its_status_and_a_bounded_stderr_tail() {
        // More standard error than any pipe holds: supervision drains it.
        let codec = script(
            "head -c 300000 /dev/zero | tr '\\0' x >&2; echo 'final diagnostic line' >&2; exit 3",
            LONG,
        );
        let (result, _) = collect(&codec, 1024, &never);
        let error = result.unwrap_err();
        assert!(
            error.starts_with("codec zip_encode: exited with status 3; stderr: "),
            "{error}"
        );
        assert!(error.ends_with("final diagnostic line"), "{error}");
        assert!(error.len() < 400, "{}", error.len());
    }

    #[test]
    fn abnormal_termination_is_a_failure() {
        let codec = script("cat >/dev/null; kill -SEGV $$", LONG);
        let error = collect(&codec, 1024, &never).0.unwrap_err();
        assert_eq!(error, "codec zip_encode: was terminated by signal 11");
    }

    #[test]
    fn exit_zero_with_output_is_completed_only_after_the_end_of_output() {
        // The child exits while a background process still holds its output
        // open; completion waits for the end of output, not just the exit.
        let codec = script("(sleep 0.3; printf late) & printf early", LONG);
        let (result, out) = collect(&codec, 1024, &never);
        assert!(matches!(result, Ok(Ran::Completed(_))), "{result:?}");
        assert_eq!(out, b"earlylate");
    }

    #[test]
    fn output_beyond_the_limit_kills_the_codec_and_fails() {
        let codec = script("head -c 10000000 /dev/zero; sleep 30", LONG);
        let started = Instant::now();
        let (result, out) = collect(&codec, 1_000_000, &never);
        let error = result.unwrap_err();
        assert!(
            error.starts_with("codec zip_encode: output failed: read codec output: more than 1000000 bytes; the codec was stopped and was terminated by signal 9"),
            "{error}"
        );
        assert!(out.len() <= 1_000_000);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_sink_failure_is_sticky_kills_the_codec_and_fails() {
        let codec = script("head -c 5000000 /dev/zero; sleep 30", LONG);
        let calls = AtomicUsize::new(0);
        let result = codec.run(
            Operation::ZipEncode,
            input(b""),
            u64::MAX,
            &mut |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(FsError::new(
                    crate::filesystem::workspace::FsErrorKind::Io,
                    "write stage archive.zip: injected",
                ))
            },
            &never,
        );
        let error = result.unwrap_err();
        assert!(
            error.contains("output failed: write stage archive.zip: injected; the codec was stopped and was terminated by signal 9"),
            "{error}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_deadline_kills_and_reaps_a_codec_that_does_not_finish() {
        let codec = script(
            "echo started >&2; exec sleep 30",
            Duration::from_millis(200),
        );
        let started = Instant::now();
        let error = collect(&codec, 1024, &never).0.unwrap_err();
        assert!(
            error.starts_with("codec zip_encode: exceeded its 0.2 s deadline; it was killed and was terminated by signal 9; stderr: started"),
            "{error}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_stop_kills_the_codec_and_is_an_expected_end() {
        let codec = script("printf partial; exec sleep 30", LONG);
        let stop = AtomicBool::new(false);
        let mut out = Vec::new();
        let started = Instant::now();
        let result = codec.run(
            Operation::ZipEncode,
            input(b""),
            1024,
            &mut |chunk| {
                out.extend_from_slice(chunk);
                stop.store(true, Ordering::SeqCst);
                Ok(())
            },
            &|| stop.load(Ordering::SeqCst),
        );
        let Ok(Ran::Stopped(report)) = result else {
            panic!("{result:?}");
        };
        assert_eq!(report.status.signal(), Some(9));
        assert!(reaped(report.pid));
        assert_eq!(out, b"partial");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_failure_of_a_stopped_codec_is_still_a_failure() {
        // The codec fails on its own; the stop arrives too late to matter.
        let codec = script("printf x; exit 4", LONG);
        let stop = AtomicBool::new(false);
        let result = codec.run(
            Operation::ZipEncode,
            input(b""),
            1024,
            &mut |_| {
                stop.store(true, Ordering::SeqCst);
                Ok(())
            },
            &|| stop.load(Ordering::SeqCst),
        );
        assert_eq!(
            result.unwrap_err(),
            "codec zip_encode: exited with status 4"
        );
    }

    /// The PID a script codec printed as its first output line.
    fn first_line_pid(chunk: &[u8]) -> u32 {
        let text = String::from_utf8_lossy(chunk);
        text.lines().next().unwrap().trim().parse().unwrap()
    }

    /// While the sink is blocked, as a write to stalled storage would be, the
    /// deadline still kills and reaps the codec; `run` returns only once the
    /// sink returns.
    #[test]
    fn supervision_continues_while_the_output_sink_is_blocked() {
        let codec = script(
            "printf '%s\\n' $$; head -c 4000000 /dev/zero; exec sleep 30",
            Duration::from_millis(300),
        );
        let (release_tx, release) = mpsc::channel::<()>();
        let (pid_tx, pid_rx) = mpsc::channel();
        let mut blocked_for = Duration::ZERO;
        let started = Instant::now();
        let result = thread::scope(|scope| {
            scope.spawn(move || {
                // Confirm the codec is reaped while the sink is still
                // blocked, then release the sink.
                let pid: u32 = pid_rx.recv().unwrap();
                let deadline = Instant::now() + Duration::from_secs(10);
                while !reaped(pid) {
                    assert!(
                        Instant::now() < deadline,
                        "codec was not reaped while the sink was blocked"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                release_tx.send(()).unwrap();
            });
            let mut first = true;
            codec.run(
                Operation::ZipEncode,
                input(b""),
                u64::MAX,
                &mut |chunk| {
                    if first {
                        first = false;
                        pid_tx.send(first_line_pid(chunk)).unwrap();
                        let t = Instant::now();
                        release.recv_timeout(Duration::from_secs(20)).unwrap();
                        blocked_for = t.elapsed();
                    }
                    Ok(())
                },
                &never,
            )
        });
        let error = result.unwrap_err();
        assert!(error.contains("exceeded its 0.3 s deadline"), "{error}");
        assert!(blocked_for >= Duration::from_millis(250), "{blocked_for:?}");
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    /// Longest a test lets a codec run before killing it itself, so a
    /// supervision that never acts fails the test instead of hanging it.
    const WATCHDOG: Duration = Duration::from_secs(10);

    /// SIGKILLs `pid` unless it is reaped within `WATCHDOG`; returns whether
    /// it had to.
    fn watchdog(pid: u32) -> bool {
        let deadline = Instant::now() + WATCHDOG;
        while !reaped(pid) {
            if Instant::now() >= deadline {
                let pid = rustix::process::Pid::from_raw(pid as i32).unwrap();
                let _ = rustix::process::kill_process(pid, Signal::KILL);
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    struct Watched {
        result: Result<Ran, String>,
        pid: u32,
        elapsed: Duration,
        /// The watchdog, not supervision, ended the codec.
        rescued: bool,
    }

    /// Runs a codec whose first output line is its PID under the watchdog.
    /// `stop_when` decides, once the PID is known, when the sink sets the
    /// stop flag: `Some(false)` at once, `Some(true)` once the codec is no
    /// longer running, `None` never.
    fn watched(codec: &Codec, stop_when: Option<bool>) -> Watched {
        let stop = AtomicBool::new(false);
        let (pid_tx, pid_rx) = mpsc::channel();
        let started = Instant::now();
        let mut pid = None;
        let (result, rescued) = thread::scope(|scope| {
            let guard = scope.spawn(move || {
                pid_rx
                    .recv_timeout(WATCHDOG)
                    .is_ok_and(|pid: u32| watchdog(pid))
            });
            let result = codec.run(
                Operation::ZipEncode,
                input(b""),
                1024,
                &mut |chunk| {
                    if pid.is_none() {
                        let first = first_line_pid(chunk);
                        pid = Some(first);
                        pid_tx.send(first).unwrap();
                        match stop_when {
                            Some(false) => stop.store(true, Ordering::SeqCst),
                            Some(true) => {
                                let deadline = Instant::now() + WATCHDOG;
                                while alive(first) && Instant::now() < deadline {
                                    thread::sleep(Duration::from_millis(1));
                                }
                                stop.store(true, Ordering::SeqCst);
                            }
                            None => {}
                        }
                    }
                    Ok(())
                },
                &|| stop.load(Ordering::SeqCst),
            );
            (result, guard.join().unwrap())
        });
        let pid = pid.expect("the codec printed its pid");
        Watched {
            result,
            pid,
            elapsed: started.elapsed(),
            rescued,
        }
    }

    /// The production composition sets no deadline: a run outlasting what a
    /// qualification deadline allows still completes, and a stop still kills
    /// and reaps the child before `run` returns.
    #[test]
    fn without_a_deadline_only_exit_stop_or_output_failure_ends_a_run() {
        let scratch = crate::filesystem::workspace::tests::Scratch::new();
        let adapter = scratch.path.join("adapter.sh");
        let production = |body: &str| {
            std::fs::write(&adapter, body).unwrap();
            Codec::node(Path::new("/bin/sh"), &adapter, None).unwrap()
        };
        let slow = "printf '%s\\n' $$; sleep 0.4; printf done";
        let bounded = watched(&script(slow, Duration::from_millis(100)), None);
        assert!(bounded.result.unwrap_err().contains("exceeded its 0.1 s deadline"));

        let run = watched(&production(slow), None);
        assert!(!run.rescued);
        assert!(run.elapsed >= Duration::from_millis(400), "{:?}", run.elapsed);
        let Ok(Ran::Completed(report)) = run.result else {
            panic!("{:?}", run.result);
        };
        assert!(report.status.success());
        assert!(reaped(run.pid));

        let run = watched(&production("printf '%s\\n' $$; exec sleep 30"), Some(false));
        assert!(!run.rescued);
        let Ok(Ran::Stopped(report)) = run.result else {
            panic!("{:?}", run.result);
        };
        assert_eq!(report.status.signal(), Some(9));
        assert!(reaped(run.pid));
    }

    /// A child that floods its standard error for as long as it runs.
    const FLOODING: &str = "printf '%s\\n' $$; exec yes 'diagnostic line' >&2";

    #[test]
    fn continuous_diagnostics_do_not_delay_the_deadline() {
        let run = watched(&script(FLOODING, Duration::from_millis(200)), None);
        assert!(!run.rescued, "supervision never enforced the deadline");
        let error = run.result.unwrap_err();
        assert!(
            error.starts_with("codec zip_encode: exceeded its 0.2 s deadline; it was killed and was terminated by signal 9; stderr: "),
            "{error}"
        );
        assert!(error.contains("diagnostic line"), "{error}");
        assert!(error.len() < 400, "{}", error.len());
        assert!(run.elapsed < Duration::from_secs(5), "{:?}", run.elapsed);
        assert!(reaped(run.pid));
    }

    #[test]
    fn continuous_diagnostics_do_not_delay_a_stop() {
        let run = watched(&script(FLOODING, LONG), Some(false));
        assert!(!run.rescued, "supervision never enforced the stop");
        let Ok(Ran::Stopped(report)) = run.result else {
            panic!("{:?}", run.result);
        };
        assert_eq!(report.status.signal(), Some(9));
        assert!(run.elapsed < Duration::from_secs(5), "{:?}", run.elapsed);
        assert!(reaped(run.pid));
    }

    /// The flooding child of the two tests above, with the sink held at a gate
    /// until the codec has been reaped: supervision does not depend on output
    /// handling.
    #[test]
    fn continuous_diagnostics_do_not_delay_supervision_of_a_blocked_sink() {
        let codec = script(FLOODING, Duration::from_millis(200));
        let (release_tx, release) = mpsc::channel::<()>();
        let (pid_tx, pid_rx) = mpsc::channel();
        let (result, rescued) = thread::scope(|scope| {
            let gate = scope.spawn(move || {
                let rescued = watchdog(pid_rx.recv().unwrap());
                release_tx.send(()).unwrap();
                rescued
            });
            let result = codec.run(
                Operation::ZipEncode,
                input(b""),
                1024,
                &mut |chunk| {
                    pid_tx.send(first_line_pid(chunk)).unwrap();
                    release.recv_timeout(2 * WATCHDOG).unwrap();
                    Ok(())
                },
                &never,
            );
            (result, gate.join().unwrap())
        });
        assert!(
            !rescued,
            "the codec was not reaped while the sink was blocked"
        );
        let error = result.unwrap_err();
        assert!(error.contains("exceeded its 0.2 s deadline"), "{error}");
    }

    /// Both are first observed on the same poll: the deadline is a failure
    /// and is not concealed as an expected stop.
    #[test]
    fn an_expired_deadline_observed_with_a_stop_is_a_failure() {
        let codec = script("exec sleep 30", Duration::ZERO);
        let error = collect(&codec, 1024, &|| true).0.unwrap_err();
        assert!(
            error.starts_with("codec zip_encode: exceeded its 0 s deadline; it was killed and was terminated by signal 9"),
            "{error}"
        );
    }

    /// The codec ended on its own before the stop was observed; that end is
    /// reported, never attributed to the stop.
    #[test]
    fn an_end_observable_before_a_stop_is_reported_as_it_happened() {
        for (body, expected) in [
            ("kill -KILL $$", "was terminated by signal 9"),
            ("kill -SEGV $$", "was terminated by signal 11"),
            ("exit 4", "exited with status 4"),
        ] {
            let codec = script(&format!("printf '%s\\n' $$; {body}"), LONG);
            let run = watched(&codec, Some(true));
            assert!(!run.rescued);
            assert_eq!(
                run.result.unwrap_err(),
                format!("codec zip_encode: {expected}"),
                "{body}"
            );
            assert!(reaped(run.pid));
        }
    }

    #[test]
    fn an_output_failure_followed_by_a_stop_is_still_an_output_failure() {
        let codec = script("head -c 1000000 /dev/zero; exec sleep 30", LONG);
        let stop = AtomicBool::new(false);
        let result = codec.run(
            Operation::ZipEncode,
            input(b""),
            u64::MAX,
            &mut |_| {
                stop.store(true, Ordering::SeqCst);
                Err(FsError::new(
                    crate::filesystem::workspace::FsErrorKind::Io,
                    "write stage archive.zip: injected",
                ))
            },
            &|| stop.load(Ordering::SeqCst),
        );
        let error = result.unwrap_err();
        assert!(
            error.starts_with("codec zip_encode: output failed: write stage archive.zip: injected; the codec was stopped and was terminated by signal 9"),
            "{error}"
        );
    }

    pub(crate) fn failing_kills(codec: Codec, count: usize) -> Codec {
        codec.failing_kills.store(count, Ordering::SeqCst);
        codec
    }

    #[test]
    fn a_failed_kill_request_is_retried_and_the_codec_reaped() {
        let codec = failing_kills(script("printf '%s\\n' $$; exec sleep 30", LONG), 2);
        let run = watched(&codec, Some(false));
        assert!(!run.rescued);
        let Ok(Ran::Stopped(report)) = run.result else {
            panic!("{:?}", run.result);
        };
        assert_eq!(report.status.signal(), Some(9));
        assert_eq!(codec.failing_kills.load(Ordering::SeqCst), 0);
        assert!(reaped(run.pid));

        let codec = failing_kills(
            script(
                "printf '%s\\n' $$; exec sleep 30",
                Duration::from_millis(100),
            ),
            1,
        );
        let error = watched(&codec, None).result.unwrap_err();
        assert!(
            error.starts_with("codec zip_encode: exceeded its 0.1 s deadline; it was killed after a failed kill (Other: injected kill failure) and was terminated by signal 9"),
            "{error}"
        );
    }

    /// Kill requests that never succeed: supervision still waits for the
    /// codec's own end and reports it, and a SIGKILL it did not send is not
    /// taken as the end of a stop.
    #[test]
    fn a_codec_that_cannot_be_killed_is_reported_as_it_ended() {
        let codec = failing_kills(
            script("printf '%s\\n' $$; sleep 0.3", Duration::from_millis(50)),
            usize::MAX,
        );
        let error = watched(&codec, None).result.unwrap_err();
        assert_eq!(
            error,
            "codec zip_encode: exceeded its 0.05 s deadline; it could not be killed (Other: injected kill failure) and exited with status 0"
        );

        let codec = failing_kills(
            script("printf '%s\\n' $$; sleep 0.3; kill -KILL $$", LONG),
            usize::MAX,
        );
        let run = watched(&codec, Some(false));
        assert_eq!(
            run.result.unwrap_err(),
            "codec zip_encode: was terminated by signal 9; killing it for a stop failed (Other: injected kill failure)"
        );
        assert!(reaped(run.pid));

        // A codec that finishes successfully after the stop ends as stopped.
        let codec = failing_kills(script("printf '%s\\n' $$; sleep 0.3", LONG), usize::MAX);
        let run = watched(&codec, Some(false));
        assert!(
            matches!(run.result, Ok(Ran::Stopped(_))),
            "{:?}",
            run.result
        );
    }

    /// A stop whose kill requests keep failing is not yet delivered, so the
    /// deadline expiring while the codec still runs is a failure, whether a
    /// later request then succeeds or the codec ends on its own.
    #[test]
    fn an_undelivered_stop_killed_after_its_deadline_is_a_timeout() {
        let deadline = Duration::from_millis(80);
        // Enough failed requests, one per poll, to outlast the deadline.
        let codec = failing_kills(script("printf '%s\\n' $$; exec sleep 30", deadline), 20);
        let run = watched(&codec, Some(false));
        assert!(!run.rescued);
        assert!(run.elapsed >= deadline, "{:?}", run.elapsed);
        let error = run.result.unwrap_err();
        assert_eq!(
            error,
            "codec zip_encode: exceeded its 0.08 s deadline; it was killed after a failed kill (Other: injected kill failure) and was terminated by signal 9"
        );
        assert_eq!(codec.failing_kills.load(Ordering::SeqCst), 0);
        assert!(reaped(run.pid));
    }

    #[test]
    fn an_unkillable_stopped_codec_ending_after_its_deadline_is_a_timeout() {
        let deadline = Duration::from_millis(80);
        let codec = failing_kills(script("printf '%s\\n' $$; sleep 0.4", deadline), usize::MAX);
        let run = watched(&codec, Some(false));
        assert!(!run.rescued);
        assert_eq!(
            run.result.unwrap_err(),
            "codec zip_encode: exceeded its 0.08 s deadline; it could not be killed (Other: injected kill failure) and exited with status 0"
        );
        assert!(reaped(run.pid));
    }

    /// A stop delivered before a short deadline remains an ordinary
    /// cancellation, including after one failed kill request.
    #[test]
    fn a_stop_delivered_before_a_short_deadline_stays_a_stop() {
        let deadline = Duration::from_millis(80);
        for failures in [0, 1] {
            let codec = failing_kills(
                script("printf '%s\\n' $$; exec sleep 30", deadline),
                failures,
            );
            let run = watched(&codec, Some(false));
            assert!(!run.rescued);
            let Ok(Ran::Stopped(report)) = run.result else {
                panic!("{failures}: {:?}", run.result);
            };
            assert_eq!(report.status.signal(), Some(9));
            assert!(reaped(run.pid));
        }
    }

    #[test]
    fn one_drain_is_bounded_for_a_source_that_never_runs_dry() {
        /// Always readable, or always interrupted.
        struct Endless {
            reads: usize,
            interrupted: bool,
        }
        impl Read for Endless {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                if self.interrupted {
                    return Err(ErrorKind::Interrupted.into());
                }
                buffer.fill(b'x');
                Ok(buffer.len())
            }
        }
        for interrupted in [false, true] {
            let mut source = Endless {
                reads: 0,
                interrupted,
            };
            let mut tail = Vec::new();
            drain(&mut source, &mut tail);
            assert_eq!(source.reads, DRAIN_READS);
            assert_eq!(tail.len(), if interrupted { 0 } else { DIAGNOSTIC_BYTES });
        }
    }

    /// A panic in the supervision thread (here from the stop callback) ends
    /// the thread that spawned the codec, so the kernel's parent-death signal
    /// kills it; `run` then propagates the panic.
    #[test]
    fn a_panicking_supervision_takes_the_codec_down() {
        let codec = script("printf '%s\\n' $$; exec sleep 30", LONG);
        let armed = AtomicBool::new(false);
        let mut pid = None;
        let outcome = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            codec.run(
                Operation::ZipEncode,
                input(b""),
                1024,
                &mut |chunk| {
                    pid.get_or_insert_with(|| first_line_pid(chunk));
                    armed.store(true, Ordering::SeqCst);
                    Ok(())
                },
                &|| {
                    assert!(!armed.load(Ordering::SeqCst), "deliberate test panic");
                    false
                },
            )
        }));
        assert!(outcome.is_err());
        let pid = pid.unwrap();
        let deadline = Instant::now() + WATCHDOG;
        while alive(pid) {
            assert!(Instant::now() < deadline, "codec pid {pid} survived");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Reaped by its parent: the PID no longer exists.
    fn reaped(pid: u32) -> bool {
        !Path::new(&format!("/proc/{pid}")).exists()
    }

    /// Running or sleeping, as opposed to absent or a zombie awaiting reaping
    /// by whatever adopted it.
    fn alive(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            let state = stat.rsplit_once(") ").map_or("", |(_, rest)| rest);
            !state.starts_with('Z') && !state.starts_with('X')
        })
    }

    #[test]
    fn peak_resident_memory_is_sampled() {
        let codec = script("cat >/dev/null; sleep 0.1", LONG);
        let Ok(Ran::Completed(report)) = collect(&codec, 1024, &never).0 else {
            panic!("codec failed");
        };
        assert!(report.peak_rss_kib.is_some_and(|kib| kib > 0), "{report:?}");
    }

    /// Selects the scenario run in a child copy of this test binary, never in
    /// the test runner itself: it starts a codec, reports its PID and aborts.
    const PARENT_DEATH_SCENARIO: &str = "CREATORCRATE_CODEC_PARENT_DEATH_SCENARIO";

    #[test]
    fn abort_with_a_running_codec() {
        if std::env::var(PARENT_DEATH_SCENARIO).is_err() {
            return;
        }
        let (pid_tx, pid_rx) = mpsc::channel();
        thread::spawn(move || {
            let codec = script("printf '%s\\n' $$; exec sleep 60", LONG);
            let _ = codec.run(
                Operation::ZipEncode,
                input(b""),
                1024,
                &mut |chunk| {
                    let _ = pid_tx.send(first_line_pid(chunk));
                    Ok(())
                },
                &never,
            );
        });
        let pid = pid_rx.recv_timeout(LONG).unwrap();
        println!("codec pid {pid}");
        io::stdout().flush().unwrap();
        std::process::abort();
    }

    #[test]
    fn a_codec_dies_with_its_aborted_worker() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "codec::tests::abort_with_a_running_codec",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(PARENT_DEATH_SCENARIO, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.signal(), Some(6), "{stdout}");
        let pid: u32 = stdout
            .lines()
            .find_map(|line| line.split_once("codec pid ").map(|(_, pid)| pid))
            .expect("the scenario reported its codec pid")
            .trim()
            .parse()
            .unwrap();
        // The worker is gone and nothing killed the codec but its
        // parent-death signal. Whatever adopted it may not reap it, so a
        // zombie counts as terminated.
        let deadline = Instant::now() + Duration::from_secs(10);
        while alive(pid) {
            assert!(
                Instant::now() < deadline,
                "codec pid {pid} outlived its aborted worker"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}
