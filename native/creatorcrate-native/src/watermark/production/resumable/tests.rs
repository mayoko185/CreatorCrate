//! The permanent Watermark staging phases ([`super::Phases`]) and the
//! private Archive staging (`crate::archive::resumable::StagePrivately`) on
//! the permanent engine, with real filesystem staging, codec process
//! supervision with stand-in codecs (and the real codec adapter when the
//! environment names it), and the one codec capacity shared with each other
//! and with synchronous codec bodies.
//!
//! The Watermark phases are driven here by a test continuation ([`Driver`])
//! that does what their permanent composer will do around them: it opens the
//! managed Watermark and runs the inexpensive destination validation, works
//! in an area of the operation-directory kind, and disposes of the staged
//! outputs it receives. It publishes, records and registers nothing.

use std::io::Read as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::*;
use crate::archive::resumable::StagePrivately;
use crate::archive::tests::waiting_token;
use crate::codec::tests::script;
use crate::durable::Scope;
use crate::filesystem::workspace::tests::Scratch;
use crate::generated;
use crate::jobs::{
    Class, Completion, Continuation, Declared, Engine, Execution, Identity, JobState, Limits, Need, Next, Resource,
    Snapshot, Work, codec_unit,
};
use crate::persistence::tests::{GENERATION, application_database};
use crate::recovery::job::Composition;

const WAIT: Duration = Duration::from_secs(20);
const EFFECTS_SQL: &str = include_str!("../../../../schema/effects.sql");
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const WATERMARK: &str = "wm-00000000-0000-4000-8000-000000000003.png";

/// Projects 7 (`7-p`) and 8 (`8-q`) and the managed Watermark root beneath a
/// projects root, the native area, an area of the operation-directory kind
/// (`ops`), and the stand-in codecs' call log and concurrency record.
struct Fixture {
    scratch: Scratch,
    composition: Arc<Composition>,
}

impl Fixture {
    fn new() -> Fixture {
        let scratch = Scratch::new();
        let projects = scratch.subdir("projects");
        for directory in ["7-p", "8-q", "watermarks"] {
            std::fs::create_dir(projects.join(directory)).unwrap();
        }
        let native = scratch.subdir("native");
        scratch.subdir("ops");
        let database = application_database(&scratch, "app.db", Some(EFFECTS_SQL));
        let composition = Composition::open(&database, GENERATION, &projects, &native, "projects").unwrap();
        let fx = Fixture {
            scratch,
            composition: Arc::new(composition),
        };
        fx.write(&format!("watermarks/{WATERMARK}"), &[PNG, b" the managed Watermark"].concat());
        for project in ["7-p", "8-q"] {
            fx.write(&format!("{project}/s.png"), &[PNG, b" first source"].concat());
            fx.write(&format!("{project}/t.png"), &[PNG, b" second source"].concat());
        }
        fx
    }

    fn path(&self, path: &str) -> PathBuf {
        self.scratch.path.join("projects").join(path)
    }

    fn write(&self, path: &str, bytes: &[u8]) {
        let path = self.path(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn native(&self) -> Vec<String> {
        self.scratch.names("native")
    }

    fn ops(&self) -> Vec<String> {
        self.scratch.names("ops")
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.scratch.path.join(name)).unwrap_or_default()
    }

    /// Every codec run, in order: its codec's tag, operation and expected
    /// value.
    fn calls(&self) -> Vec<String> {
        self.file("calls").lines().map(str::to_owned).collect()
    }

    /// How many codec runs were active, each counted as one began.
    fn concurrency(&self) -> Vec<usize> {
        self.file("counts").lines().map(|line| line.trim().parse().unwrap()).collect()
    }

    /// An area of the operation-directory kind, as a prepared operation
    /// holds: its residue at a verified name is the operation's.
    fn area(&self) -> WorkspaceArea {
        let path = self.scratch.path.join("ops");
        let dir = Dir::open_ambient_dir(&path, ambient_authority()).unwrap();
        WorkspaceArea::new(dir, path, "op", generated::WORKSPACE_BYTES).expendable_residue()
    }

    fn quoted(&self, name: &str) -> String {
        format!("'{}'", self.scratch.path.join(name).display())
    }

    /// A stand-in codec tagged `tag`. Every run logs `<tag> <operation>
    /// <expected>` and how many runs are active as it begins, and writes its
    /// process identifier to `pid-<tag>`. While `release-<tag>` does not
    /// exist, a `held` codec's runs wait for it, having created
    /// `held-<tag>`. The renderers run `render` (`cat` returns the input),
    /// the encoders and the Watermark preparation return their input.
    /// Everything that waits runs in the codec process itself, which a stop
    /// kills: no subshell outlives it.
    fn codec(&self, tag: &str, held: bool, render: &str) -> Arc<Codec> {
        let hold = if held {
            format!(
                "if [ ! -e {release} ]; then : > {held}; while [ ! -e {release} ]; do sleep 0.01; done; fi; ",
                release = self.quoted(&format!("release-{tag}")),
                held = self.quoted(&format!("held-{tag}")),
            )
        } else {
            String::new()
        };
        Arc::new(script(
            &format!(
                "mkdir -p {active}; : > {active}/$$; ls {active} | wc -l >> {counts}; echo \"{tag} $*\" >> {calls}; \
                 echo $$ > {pid}; {hold}\
                 case \"$1\" in archive_render|watermark_render) {render} ;; sevenzip_encode|watermark_prepare) cat ;; *) (exit 64) ;; esac; \
                 rc=$?; rm -f {active}/$$; exit $rc",
                active = self.quoted("active"),
                counts = self.quoted("counts"),
                calls = self.quoted("calls"),
                pid = self.quoted(&format!("pid-{tag}")),
            ),
            Duration::from_secs(30),
        ))
    }

    fn release(&self, tag: &str) {
        std::fs::write(self.scratch.path.join(format!("release-{tag}")), b"").unwrap();
    }

    fn held(&self, tag: &str) -> bool {
        self.scratch.path.join(format!("held-{tag}")).exists()
    }

    fn pid(&self, tag: &str) -> u32 {
        self.file(&format!("pid-{tag}")).trim().parse().unwrap()
    }
}

fn engine(execution_threads: usize) -> Arc<Engine> {
    Arc::new(
        Engine::new(Limits {
            execution_threads,
            waiting_jobs: 16,
            retained_terminal: 100,
            terminal_retention: Duration::from_secs(300),
            codec_slots: 1,
            specification_bytes: 1 << 20,
            affected_paths: 100,
            result_slots: 0,
        })
        .unwrap(),
    )
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(2));
    }
}

fn settled(engine: &Engine, id: u64) -> Snapshot {
    let mut snapshot = None;
    wait_until(&format!("job {id} settles"), || {
        let status = engine.status(id).unwrap();
        let done = !matches!(status.state, JobState::Queued | JobState::Running);
        snapshot = Some(status);
        done
    });
    snapshot.unwrap()
}

fn codecs(engine: &Engine) -> usize {
    engine.resources().in_use(Resource::Codecs).count
}

/// Holds the one codec unit outside the worker pool, as a fixture.
fn hold_codec_unit(engine: &Engine) -> Reservation {
    engine
        .resources()
        .reserve(Class::Ordinary, &[(Resource::Codecs, Need::count(1))])
        .unwrap()
}

// The private Archive staging.

/// One 7z of two members of project `id`'s sources: three codec runs.
fn archive_specification(id: u64, directory: &str) -> Vec<u8> {
    json!({
        "scope": { "project_id": id, "directory": directory, "archived": false },
        "archives": [{
            "format": "7z", "image_format": "png", "path": "out/set.7z",
            "entries": [{ "source": "s.png", "name": "s.png" }, { "source": "t.png", "name": "t.png" }],
        }],
    })
    .to_string()
    .into_bytes()
}

/// Submits the private Archive staging of project `id`, as the production
/// composition submits `archive_staging`, and authorizes its specification
/// at its gate.
fn submit_archive(engine: &Engine, fx: &Fixture, codec: &Arc<Codec>, submission: u64, id: u64) -> u64 {
    let directory = if id == 7 { "7-p" } else { "8-q" };
    submit_staging(engine, submission, &id.to_string(), staging(fx, codec, id), &archive_specification(id, directory))
}

fn staging(fx: &Fixture, codec: &Arc<Codec>, id: u64) -> Box<dyn Continuation> {
    Box::new(StagePrivately::new(Arc::clone(&fx.composition), Arc::clone(codec), id.to_string()))
}

fn submit_staging(engine: &Engine, submission: u64, grant: &str, staging: Box<dyn Continuation>, specification: &[u8]) -> u64 {
    let id = engine.submit_gated(submission, grant, Work::Continuation(staging)).unwrap().id;
    let token = waiting_token(engine, id);
    let declared = Declared {
        bytes: specification.len(),
        paths: 1,
    };
    engine.proceed(id, &token, Some(declared), 0, specification, true).unwrap();
    id
}

// The Watermark phases.

fn output(source: &str, path: &str, format: &str, max: Option<u64>) -> Value {
    json!({
        "source": source, "path": path, "format": format, "max_dimension": max,
        "registration": { "relativePath": path },
        "authorization": { "watermark": {
            "watermark": { "id": 3, "storage_key": WATERMARK },
            "mode": "custom", "variant": "unresized",
            "source": { "id": 10 + source.bytes().map(u64::from).sum::<u64>(), "path": source },
            "category": null, "nested_path": "wm", "destination": null,
        }},
    })
}

/// `output` offered to replace the generated image at its destination,
/// whose bytes are `incumbent`.
fn replacing(mut output: Value, incumbent: &[u8]) -> Value {
    let sha256 = generated::hex(&Sha256::digest(incumbent));
    output["incumbent"] = json!({ "sha256": sha256 });
    output["authorization"]["watermark"]["destination"] = json!({
        "id": 500, "generated_source_asset_id": 11,
        "generated_source_relative_path": output["source"],
        "generated_mode": "custom", "generated_variant": "unresized",
        "generated_output_sha256": sha256, "generated_watermark_id": 3,
        "generated_output_provenance": null,
    });
    output
}

fn watermark_request(outputs: Value) -> WatermarkRequest {
    let specification = json!({
        "scope": { "project_id": 7, "directory": "7-p", "archived": false },
        "registration": { "operation": "watermark", "version": 2, "watermarkId": 3, "mode": "custom" },
        "watermark": WATERMARK,
        "options": { "position": "br", "opacity": 0.5 },
        "scale_map": { "default": 0.1 },
        "outputs": outputs,
    });
    let specification = crate::watermark::production::tests::compact(&specification);
    WatermarkRequest::parse(specification.to_string().as_bytes(), "7").unwrap()
}

/// One staged output as the driver read it back before disposing of it.
#[derive(Debug)]
struct Observed {
    path: String,
    workspace: String,
    expendable: bool,
    stage: String,
    bytes: Vec<u8>,
    sha256: [u8; 32],
    replaces: bool,
}

#[derive(Debug)]
enum Outcome {
    Staged(Vec<Result<Observed, String>>),
    Stopped,
    Failed(String),
}

/// What the driver reports: the phase of each codec wait the phases
/// suspended at, and how they ended.
#[derive(Debug)]
struct Report {
    boundaries: Vec<&'static str>,
    outcome: Outcome,
}

/// Drives the Watermark phases of project 7 as their permanent composer
/// will (see the module documentation).
struct Driver {
    composition: Arc<Composition>,
    codec: Arc<Codec>,
    request: WatermarkRequest,
    area: WorkspaceArea,
    scope: Option<Scope>,
    phases: Option<Phases>,
    waiting: bool,
    boundaries: Vec<&'static str>,
    report: Sender<Report>,
}

fn driver(fx: &Fixture, codec: &Arc<Codec>, request: WatermarkRequest, report: Sender<Report>) -> Box<dyn Continuation> {
    Box::new(Driver {
        composition: Arc::clone(&fx.composition),
        codec: Arc::clone(codec),
        request,
        area: fx.area(),
        scope: None,
        phases: None,
        waiting: false,
        boundaries: Vec::new(),
        report,
    })
}

fn submit_watermark(engine: &Engine, fx: &Fixture, codec: &Arc<Codec>, submission: u64, grant: &str, request: WatermarkRequest) -> (u64, Receiver<Report>) {
    let (report, reported) = mpsc::channel();
    let id = engine.submit(submission, grant, Work::Continuation(driver(fx, codec, request, report))).unwrap().id;
    (id, reported)
}

impl Driver {
    fn step(mut self: Box<Self>, step: impl FnOnce(Phases, &Context<'_>) -> Phase) -> Next {
        let phase = match (self.phases.take(), self.scope.as_ref()) {
            (Some(phases), Some(scope)) => {
                let cx = Context {
                    area: &self.area,
                    sources: scope.root(),
                    codec: &self.codec,
                    request: &self.request,
                };
                step(phases, &cx)
            }
            _ => Phase::Failed("the driver holds no phases".to_owned()),
        };
        self.handle(phase)
    }

    fn handle(mut self: Box<Self>, phase: Phase) -> Next {
        let outcome = match phase {
            Phase::Codec(phases) => {
                self.boundaries.push(phases.phase());
                self.phases = Some(phases);
                self.waiting = true;
                return Next::Await(self, codec_unit());
            }
            Phase::Staged(outputs) => Outcome::Staged(outputs.into_iter().map(|output| self.observe(output)).collect()),
            Phase::Stopped => Outcome::Stopped,
            Phase::Failed(error) => Outcome::Failed(error),
        };
        let done = match &outcome {
            Outcome::Failed(error) => Err(error.clone()),
            _ => Ok(()),
        };
        let boundaries = std::mem::take(&mut self.boundaries);
        self.report.send(Report { boundaries, outcome }).unwrap();
        Next::Done(done)
    }

    /// Reads a staged output back through its own held workspace, then
    /// removes that workspace, as its publication's disposal would.
    fn observe(&self, output: Result<Candidate, Unstaged>) -> Result<Observed, String> {
        let output = output.map_err(|unstaged| format!("{}: {}", unstaged.path, unstaged.detail))?;
        let name = output.workspace.name().to_owned();
        let expendable = output.workspace.expendable();
        let workspace = output.workspace.attach(&self.area).expect("the output's workspace is of the area");
        let mut bytes = Vec::new();
        workspace.open_stage(&output.stage).unwrap().into_std().read_to_end(&mut bytes).unwrap();
        let observed = Observed {
            path: output.path,
            workspace: name,
            expendable,
            stage: output.stage.name().to_owned(),
            bytes,
            sha256: output.sha256,
            replaces: matches!(output.destination, Destination::Incumbent(_)),
        };
        workspace.remove().unwrap();
        Ok(observed)
    }

    fn start(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let scope = match self.composition.project_scope(&self.request.project, generated::WORKSPACE_BYTES) {
            Ok(scope) => scope,
            Err(error) => return Next::Done(Err(error)),
        };
        let watermark = match self.composition.open_watermark(&self.request.watermark) {
            Ok(watermark) => watermark,
            Err(error) => return Next::Done(Err(error)),
        };
        let destinations = generated::eligible(
            scope.root(),
            &CREATE,
            self.request.destinations(),
            execution,
        );
        let destinations = match destinations {
            Ok(Some(destinations)) => destinations,
            Ok(None) => return self.handle(Phase::Stopped),
            Err(error) => return Next::Done(Err(error)),
        };
        self.scope = Some(scope);
        self.phases = Some(Phases::new(watermark, destinations));
        self.step(|phases, cx| phases.start(cx, execution))
    }
}

impl Continuation for Driver {
    fn kind(&self) -> &'static str {
        "watermark_staging"
    }

    fn identity(&self) -> Identity {
        Identity {
            phase: self.phases.as_ref().map_or("staging", Phases::phase),
            item: self.phases.as_ref().and_then(Phases::item),
            ..Identity::default()
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        let waiting = std::mem::take(&mut self.waiting);
        match (waiting, completion) {
            (false, Completion::Started) => self.start(execution),
            (true, Completion::Reserved(unit)) => self.step(|phases, cx| phases.granted(cx, execution, unit)),
            (true, Completion::Stopped | Completion::Retired) => self.step(|phases, cx| phases.stopped(cx)),
            (true, Completion::Unreservable(exhausted)) => {
                self.step(|phases, cx| phases.failed(cx, format!("a codec unit can never be reserved: {exhausted}")))
            }
            (waiting, completion) => Next::Done(Err(format!("waiting {waiting}, resumed with {completion:?}"))),
        }
    }
}

/// The codec input of a rendition, as the stand-in renderer returns it:
/// its parts and its header.
fn split(input: &[u8]) -> (Vec<&[u8]>, Value) {
    let (rest, length) = input.split_at(input.len() - 4);
    let length = u32::from_be_bytes(length.try_into().unwrap()) as usize;
    let (parts, header) = rest.split_at(rest.len() - length);
    let header: Value = serde_json::from_slice(header).unwrap();
    let mut offset = 0;
    let parts = header["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|size| {
            let size = size.as_u64().unwrap() as usize;
            offset += size;
            &parts[offset - size..offset]
        })
        .collect();
    (parts, header)
}

/// The managed Watermark's preparation and each eligible
/// output's rendering run as continuation steps that suspend at each codec
/// boundary holding no worker: the outputs are staged in plan order, each in
/// its own expendable workspace with exactly the codec input the
/// synchronous staging gives it and its SHA-256, an output whose
/// destination was refused or whose source is missing fails alone with no
/// codec run, and every unit returns.
#[test]
fn the_watermark_phases_stage_every_output_across_their_codec_boundaries() {
    let fx = Fixture::new();
    let codec = fx.codec("W", false, "cat");
    fx.write("7-p/wm/t_wm.png", b"the image Watermark generated earlier");
    std::fs::create_dir_all(fx.path("7-p/wm/taken_wm.png")).unwrap();
    let request = watermark_request(json!([
        output("s.png", "wm/s_wm.png", "png", Some(100)),
        replacing(output("t.png", "wm/t_wm.png", "webp", None), b"the image Watermark generated earlier"),
        output("s.png", "wm/taken_wm.png", "png", None),
        output("missing.png", "wm/missing_wm.png", "png", None),
    ]));
    let engine = engine(2);
    let (id, reported) = submit_watermark(&engine, &fx, &codec, 1, "7", request);
    let report = reported.recv_timeout(WAIT).unwrap();
    let done = settled(&engine, id);
    assert_eq!(done.state, JobState::Succeeded, "{done:?}");
    assert_eq!(report.boundaries, ["prepare", "render", "render"]);
    let calls = fx.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[0].starts_with("W watermark_prepare "), "{calls:?}");
    assert!(calls[1..].iter().all(|call| call.starts_with("W watermark_render ")), "{calls:?}");
    let Outcome::Staged(outputs) = report.outcome else {
        panic!("{:?}", report.outcome);
    };
    assert_eq!(outputs.len(), 4);
    let staged: Vec<&Observed> = outputs[..2].iter().map(|output| output.as_ref().unwrap()).collect();
    let prepared = [PNG, b" the managed Watermark"].concat();
    for (index, (output, (path, source, format, max, replaces))) in staged
        .iter()
        .zip([
            ("wm/s_wm.png", "s.png", "png", json!(100), false),
            ("wm/t_wm.png", "t.png", "webp", Value::Null, true),
        ])
        .enumerate()
    {
        assert_eq!((output.path.as_str(), output.replaces), (path, replaces));
        assert_eq!(output.stage, format!("watermark-{index}"));
        assert!(output.expendable);
        assert_eq!(output.sha256[..], Sha256::digest(&output.bytes)[..]);
        let (parts, header) = split(&output.bytes);
        assert_eq!(parts[0], std::fs::read(fx.path(&format!("7-p/{source}"))).unwrap());
        // The prepared Watermark is the stand-in preparation's input: the
        // managed Watermark and its options header.
        let (watermark, options) = split(parts[1]);
        assert_eq!(watermark, [&prepared[..]]);
        assert_eq!(options["options"], json!({ "position": "br", "opacity": 0.5 }));
        assert_eq!(header["options"], json!({ "position": "br", "opacity": 0.5 }));
        assert_eq!(header["scaleMap"], json!({ "default": 0.1 }));
        assert_eq!((&header["format"], &header["maxDimension"]), (&json!(format), &max));
    }
    assert_ne!(staged[0].workspace, staged[1].workspace);
    assert!(outputs[2].as_ref().unwrap_err().starts_with("wm/taken_wm.png: "), "{:?}", outputs[2]);
    let missing = outputs[3].as_ref().unwrap_err();
    assert!(missing.starts_with("wm/missing_wm.png: ") && missing.contains("missing.png"), "{missing}");
    // One unit for the preparation and one per output rendered or failed.
    assert_eq!((done.progress.completed, done.progress.total), (5, 5));
    assert!(fx.concurrency().iter().all(|count| *count == 1));
    assert_eq!(codecs(&engine), 0);
    assert!(fx.ops().is_empty(), "{:?}", fx.ops());
    assert!(engine.join().settled());
}

/// A rendering whose codec fails, or that returns nothing,
/// fails only its own output and gives its unit back; the next output is
/// rendered. A failed preparation fails the batch, which leaves nothing.
#[test]
fn codec_failures_fail_their_output_or_batch_and_give_the_unit_back() {
    let fx = Fixture::new();
    let failing = fx.codec(
        "F",
        false,
        &format!(
            "if [ ! -e {once} ]; then : > {once}; cat > /dev/null; echo 'renderer exploded' >&2; (exit 3); \
             elif [ ! -e {twice} ]; then : > {twice}; cat > /dev/null; else cat; fi",
            once = fx.quoted("once"),
            twice = fx.quoted("twice"),
        ),
    );
    let request = || {
        watermark_request(json!([
            output("s.png", "wm/a_wm.png", "png", None),
            output("t.png", "wm/b_wm.png", "png", None),
            output("s.png", "wm/c_wm.png", "png", None),
        ]))
    };
    let engine = engine(2);
    let (id, reported) = submit_watermark(&engine, &fx, &failing, 1, "7", request());
    let report = reported.recv_timeout(WAIT).unwrap();
    assert_eq!(settled(&engine, id).state, JobState::Succeeded);
    let Outcome::Staged(outputs) = report.outcome else {
        panic!("{:?}", report.outcome);
    };
    let first = outputs[0].as_ref().unwrap_err();
    assert!(first.contains("codec watermark_render: exited with status 3; stderr: renderer exploded"), "{first}");
    assert_eq!(outputs[1].as_ref().unwrap_err(), "wm/b_wm.png: the Watermark renderer returned no bytes for t.png");
    assert!(outputs[2].is_ok());
    assert_eq!(codecs(&engine), 0);
    assert!(fx.ops().is_empty());

    let broken = Arc::new(script(
        "case \"$1\" in watermark_prepare) cat > /dev/null; echo 'no watermark' >&2; exit 4 ;; *) cat ;; esac",
        Duration::from_secs(30),
    ));
    let (id, reported) = submit_watermark(&engine, &fx, &broken, 2, "7", request());
    let report = reported.recv_timeout(WAIT).unwrap();
    let Outcome::Failed(error) = report.outcome else {
        panic!("{:?}", report.outcome);
    };
    assert!(error.contains("codec watermark_prepare: exited with status 4; stderr: no watermark"), "{error}");
    assert_eq!(report.boundaries, ["prepare"]);
    assert!(matches!(settled(&engine, id).state, JobState::Failed(_)));
    assert_eq!(codecs(&engine), 0);
    assert!(fx.ops().is_empty());
    assert!(engine.join().settled());
}

/// Delegates to `inner`, but cancels its own job as soon as a wait of it
/// ends with a granted reservation, before the step that would use it runs:
/// a stop accepted between a codec unit's grant and its codec run. Reports
/// the codec units in use then to `granted`.
struct CancelledWhenGranted {
    inner: Option<Box<dyn Continuation>>,
    engine: Arc<Engine>,
    id: Receiver<u64>,
    granted: Option<Sender<usize>>,
}

impl Continuation for CancelledWhenGranted {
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
        if matches!(completion, Completion::Reserved(_)) {
            let id = self.id.recv_timeout(WAIT).unwrap();
            assert!(self.engine.cancel(id).unwrap().stop_requested);
            if let Some(granted) = &self.granted {
                granted.send(codecs(&self.engine)).unwrap();
            }
        }
        let Some(inner) = self.inner.take() else {
            return Next::Done(Err("nothing to resume".to_owned()));
        };
        match inner.resume(execution, completion) {
            Next::Await(next, wait) => {
                self.inner = Some(next);
                Next::Await(self, wait)
            }
            done => done,
        }
    }
}

/// A stop at each codec boundary. While the phases wait
/// for a unit, the stop ends the wait and nothing runs. A unit granted to a
/// step whose stop was accepted before it ran is given back unused, by the
/// Watermark phases and the private Archive staging alike. A running codec
/// is killed, and the unit returns only once it has been reaped. Each ends
/// cancelled with nothing left.
#[test]
fn a_stop_at_each_codec_boundary_launches_nothing_more_and_leaves_nothing() {
    let fx = Fixture::new();
    let request = || watermark_request(json!([output("s.png", "wm/s_wm.png", "png", None)]));

    // Waiting: the unit is held by the fixture.
    let engine = engine(1);
    let codec = fx.codec("W", false, "cat");
    let fixture = hold_codec_unit(&engine);
    let (id, reported) = submit_watermark(&engine, &fx, &codec, 1, "w", request());
    wait_until("the preparation waits for a unit", || engine.continuations() == (1, 0, 1, 1));
    engine.cancel(id).unwrap();
    assert!(matches!(reported.recv_timeout(WAIT).unwrap().outcome, Outcome::Stopped));
    assert_eq!(settled(&engine, id).state, JobState::Cancelled);
    assert!(fx.calls().is_empty());
    assert_eq!(codecs(&engine), 1);

    // Granted before launch: the stop is accepted once the unit is granted,
    // before the step that would launch the codec, for both stagings.
    drop(fixture);
    let (report, reported) = mpsc::channel();
    let (id_tx, id_rx) = mpsc::channel();
    let watermark = CancelledWhenGranted {
        inner: Some(driver(&fx, &codec, request(), report)),
        engine: Arc::clone(&engine),
        id: id_rx,
        granted: None,
    };
    let id = engine.submit(2, "w", Work::Continuation(Box::new(watermark))).unwrap().id;
    id_tx.send(id).unwrap();
    assert!(matches!(reported.recv_timeout(WAIT).unwrap().outcome, Outcome::Stopped));
    assert_eq!(settled(&engine, id).state, JobState::Cancelled);
    let (id_tx, id_rx) = mpsc::channel();
    let (granted_tx, granted) = mpsc::channel();
    let archive = CancelledWhenGranted {
        inner: Some(staging(&fx, &codec, 7)),
        engine: Arc::clone(&engine),
        id: id_rx,
        granted: Some(granted_tx),
    };
    let id = engine.submit_gated(3, "7", Work::Continuation(Box::new(archive))).unwrap().id;
    id_tx.send(id).unwrap();
    let token = waiting_token(&engine, id);
    let specification = archive_specification(7, "7-p");
    let declared = Declared {
        bytes: specification.len(),
        paths: 1,
    };
    engine.proceed(id, &token, Some(declared), 0, &specification, true).unwrap();
    // The unit was held by the step when the stop was accepted.
    assert_eq!(granted.recv_timeout(WAIT).unwrap(), 1);
    assert_eq!(settled(&engine, id).state, JobState::Cancelled);
    assert!(fx.calls().is_empty(), "a codec was launched after the stop");
    assert_eq!(codecs(&engine), 0);
    assert!(fx.native().is_empty());

    // Running: the rendering's codec runs until it is killed.
    let held = fx.codec(
        "H",
        false,
        &format!(": > {}; while true; do sleep 0.01; done", fx.quoted("held-H")),
    );
    let (id, reported) = submit_watermark(&engine, &fx, &held, 4, "w", request());
    wait_until("the rendering runs", || fx.held("H") && fx.calls().len() == 2);
    let pid = fx.pid("H");
    assert_eq!(codecs(&engine), 1);
    engine.cancel(id).unwrap();
    wait_until("the unit returns", || codecs(&engine) == 0);
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists(), "the unit returned before the codec was reaped");
    assert!(matches!(reported.recv_timeout(WAIT).unwrap().outcome, Outcome::Stopped));
    assert_eq!(settled(&engine, id).state, JobState::Cancelled);
    assert!(fx.ops().is_empty());
    assert!(engine.join().settled());
}

/// The session's retirement ends ordinary codec waits of
/// both stagings before their codec runs begin; control stays answered
/// meanwhile, and nothing is left.
#[test]
fn retirement_ends_codec_waits_before_any_codec_run() {
    let fx = Fixture::new();
    let engine = engine(2);
    let codec = fx.codec("R", false, "cat");
    let fixture = hold_codec_unit(&engine);
    let archive = submit_archive(&engine, &fx, &codec, 1, 7);
    wait_until("the staging waits for a unit", || engine.continuations().0 == 1);
    let (watermark, reported) =
        submit_watermark(&engine, &fx, &codec, 2, "w", watermark_request(json!([output("s.png", "wm/s_wm.png", "png", None)])));
    wait_until("both wait for a unit", || engine.continuations() == (2, 0, 2, 2));
    let summary = engine.shutdown_within(Duration::from_secs(5));
    assert!(summary.retiring.is_some());
    assert!(matches!(reported.recv_timeout(WAIT).unwrap().outcome, Outcome::Stopped));
    assert_eq!(settled(&engine, archive).state, JobState::Cancelled);
    assert_eq!(settled(&engine, watermark).state, JobState::Cancelled);
    assert_eq!(engine.status(archive).unwrap().kind, "archive_staging");
    assert!(fx.calls().is_empty());
    drop(fixture);
    assert_eq!(codecs(&engine), 0);
    assert!(engine.join().settled());
    assert!(fx.native().is_empty());
    assert!(fx.ops().is_empty());
}

/// The mixed-caller codec dependency: with two workers, one codec unit held outside
/// the worker pool and four codec consumers of distinct projects at their
/// codec boundaries, the private Archive staging enqueued first, none holds
/// a worker: an unrelated job runs meanwhile. Once the unit returns, the
/// staging granted it first runs and gives it back, and every later
/// consumer progresses, never more than one codec run at once.
#[test]
fn codec_continuations_never_wait_behind_workers_waiting_for_the_codec() {
    let fx = Fixture::new();
    let engine = engine(2);
    let fixture = hold_codec_unit(&engine);
    let request = || watermark_request(json!([output("s.png", "wm/s_wm.png", "png", None), output("t.png", "wm/t_wm.png", "png", None)]));
    let a7 = submit_archive(&engine, &fx, &fx.codec("A7", false, "cat"), 1, 7);
    wait_until("the first staging waits", || engine.continuations().0 == 1);
    let (w1, w1_report) = submit_watermark(&engine, &fx, &fx.codec("W1", false, "cat"), 2, "w1", request());
    wait_until("two wait", || engine.continuations().0 == 2);
    let a8 = submit_archive(&engine, &fx, &fx.codec("A8", false, "cat"), 3, 8);
    wait_until("three wait", || engine.continuations().0 == 3);
    let (w2, w2_report) = submit_watermark(&engine, &fx, &fx.codec("W2", false, "cat"), 4, "w2", request());
    // More codec consumers than workers wait, each in its record.
    wait_until("four wait holding no worker", || engine.continuations() == (4, 0, 4, 4));
    let unrelated = engine.submit(5, "u", Work::Test(Box::new(|_| Ok(())))).unwrap().id;
    assert_eq!(settled(&engine, unrelated).state, JobState::Succeeded);
    assert!(fx.calls().is_empty());

    drop(fixture);
    for id in [a7, w1, a8, w2] {
        assert_eq!(settled(&engine, id).state, JobState::Succeeded, "job {id}");
    }
    for reported in [w1_report, w2_report] {
        let report = reported.recv_timeout(WAIT).unwrap();
        assert_eq!(report.boundaries, ["prepare", "render", "render"]);
        assert!(matches!(&report.outcome, Outcome::Staged(outputs) if outputs.iter().all(Result::is_ok)));
    }
    let calls = fx.calls();
    assert!(calls[0].starts_with("A7 archive_render"), "{calls:?}");
    // Two renders and an encoding per staging, a preparation and two
    // renders per Watermark batch.
    assert_eq!(calls.len(), 12, "{calls:?}");
    assert!(fx.concurrency().iter().all(|count| *count == 1), "{:?}", fx.concurrency());
    assert_eq!(codecs(&engine), 0);
    assert!(engine.join().settled());
    assert!(fx.native().is_empty());
    assert!(fx.ops().is_empty());
}

/// A synchronous body that holds the unit and needs nothing
/// more to finish, with codec continuations waiting behind it: they hold no
/// worker, so an unrelated job runs on the other worker; once the body gives
/// the unit back, they progress oldest first.
#[test]
fn a_synchronous_holder_finishes_and_continuation_waiters_progress() {
    let fx = Fixture::new();
    let engine = engine(2);
    let (granted_tx, granted) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let holder = engine
        .submit(
            1,
            "s",
            Work::Test(Box::new(move |execution| {
                let unit = execution.codec_grant().ok_or("stopped")?;
                granted_tx.send(()).unwrap();
                let _ = released.recv_timeout(WAIT);
                drop(unit);
                Ok(())
            })),
        )
        .unwrap()
        .id;
    granted.recv_timeout(WAIT).unwrap();
    let a7 = submit_archive(&engine, &fx, &fx.codec("A7", false, "cat"), 2, 7);
    wait_until("the staging waits", || engine.continuations().0 == 1);
    let (w1, reported) = submit_watermark(
        &engine,
        &fx,
        &fx.codec("W1", false, "cat"),
        3,
        "w1",
        watermark_request(json!([output("s.png", "wm/s_wm.png", "png", None)])),
    );
    wait_until("both wait", || engine.continuations() == (2, 0, 2, 2));
    let unrelated = engine.submit(4, "u", Work::Test(Box::new(|_| Ok(())))).unwrap().id;
    assert_eq!(settled(&engine, unrelated).state, JobState::Succeeded);
    assert_eq!(codecs(&engine), 1);
    drop(release);
    assert_eq!(settled(&engine, holder).state, JobState::Succeeded);
    assert_eq!(settled(&engine, a7).state, JobState::Succeeded);
    assert_eq!(settled(&engine, w1).state, JobState::Succeeded);
    assert!(matches!(reported.recv_timeout(WAIT).unwrap().outcome, Outcome::Staged(_)));
    let calls = fx.calls();
    assert!(calls[0].starts_with("A7 ") && calls[1].starts_with("W1 "), "{calls:?}");
    assert!(fx.concurrency().iter().all(|count| *count == 1));
    assert_eq!(codecs(&engine), 0);
    assert!(engine.join().settled());
}

/// A continuation holding the unit through its codec run,
/// with several continuations waiting: each later codec run goes to the
/// oldest waiter, the holder's next run included, never more than one at
/// once.
#[test]
fn a_continuation_holder_serves_its_waiters_oldest_first() {
    let fx = Fixture::new();
    let engine = engine(2);
    let request = || watermark_request(json!([output("s.png", "wm/s_wm.png", "png", None)]));
    let a7 = submit_archive(&engine, &fx, &fx.codec("A7", true, "cat"), 1, 7);
    wait_until("the staging's first codec run holds the unit", || fx.held("A7"));
    let (w1, _w1) = submit_watermark(&engine, &fx, &fx.codec("W1", false, "cat"), 2, "w1", request());
    wait_until("one waits", || engine.continuations().0 == 1);
    let a8 = submit_archive(&engine, &fx, &fx.codec("A8", false, "cat"), 3, 8);
    wait_until("two wait", || engine.continuations().0 == 2);
    let (w2, _w2) = submit_watermark(&engine, &fx, &fx.codec("W2", false, "cat"), 4, "w2", request());
    wait_until("three wait", || engine.continuations().0 == 3);
    assert_eq!(codecs(&engine), 1);
    fx.release("A7");
    for id in [a7, w1, a8, w2] {
        assert_eq!(settled(&engine, id).state, JobState::Succeeded, "job {id}");
    }
    let calls = fx.calls();
    let tags: Vec<&str> = calls.iter().map(|call| call.split(' ').next().unwrap()).collect();
    assert_eq!(tags[..5], ["A7", "W1", "A8", "W2", "A7"], "{tags:?}");
    assert!(fx.concurrency().iter().all(|count| *count == 1), "{:?}", fx.concurrency());
    assert_eq!(codecs(&engine), 0);
    assert!(engine.join().settled());
}

/// Delegates to `inner` until it suspends for a codec unit, then unwinds
/// holding it.
struct UnwindAtWait(Option<Box<dyn Continuation>>);

impl Continuation for UnwindAtWait {
    fn kind(&self) -> &'static str {
        self.0.as_ref().map_or("unwound", |inner| inner.kind())
    }

    fn identity(&self) -> Identity {
        self.0.as_ref().map(|inner| inner.identity()).unwrap_or_default()
    }

    fn specification_claim(&self, declared: Declared) -> u64 {
        self.0.as_ref().map_or(0, |inner| inner.specification_claim(declared))
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        let Some(inner) = self.0.take() else {
            return Next::Done(Err("nothing to resume".to_owned()));
        };
        match inner.resume(execution, completion) {
            Next::Await(_held, _) => panic!("a step unwinds holding the staging"),
            done => done,
        }
    }
}

/// The private staging dropped by an unwinding step, holding
/// its workspaces and a framed member, removes them; the job fails and no
/// unit stays held.
#[test]
fn an_unwinding_step_leaves_no_private_staging() {
    let fx = Fixture::new();
    let engine = engine(2);
    let codec = fx.codec("U", false, "cat");
    let id = submit_staging(&engine, 1, "7", Box::new(UnwindAtWait(Some(staging(&fx, &codec, 7)))), &archive_specification(7, "7-p"));
    let done = settled(&engine, id);
    assert_eq!(done.state, JobState::Failed("execution panicked".to_owned()), "{done:?}");
    assert!(fx.native().is_empty(), "{:?}", fx.native());
    assert!(fx.calls().is_empty());
    assert_eq!(codecs(&engine), 0);
    assert!(engine.join().settled());
}

/// The real codec adapter, when `CREATORCRATE_CODEC_NODE` and
/// `CREATORCRATE_CODEC_ADAPTER` name it: the Watermark phases prepare the
/// managed Watermark and render a PNG and a WebP output across their codec
/// boundaries, and the private Archive staging renders and encodes a CBZ
/// and a 7z, removes them and publishes nothing; every codec child has been
/// reaped and every unit returned.
#[test]
fn the_real_codec_adapter_runs_both_stagings_across_their_codec_boundaries() {
    let (Some(node), Some(adapter)) = (
        std::env::var_os("CREATORCRATE_CODEC_NODE"),
        std::env::var_os("CREATORCRATE_CODEC_ADAPTER"),
    ) else {
        eprintln!("skipped: CREATORCRATE_CODEC_NODE and CREATORCRATE_CODEC_ADAPTER are not set");
        return;
    };
    let codec = Arc::new(Codec::node(std::path::Path::new(&node), std::path::Path::new(&adapter), None).unwrap());
    let fx = Fixture::new();
    fx.write(&format!("watermarks/{WATERMARK}"), &crate::archive::tests::png(40, 20));
    fx.write("7-p/s.png", &crate::archive::tests::png(200, 100));
    fx.write("7-p/t.png", &crate::archive::tests::png(30, 20));
    let before = std::fs::read(fx.path("7-p/s.png")).unwrap();
    let engine = engine(2);
    let (id, reported) = submit_watermark(
        &engine,
        &fx,
        &codec,
        1,
        "7",
        watermark_request(json!([
            output("s.png", "wm/s_wm.png", "png", Some(100)),
            output("t.png", "wm/t_wm.webp", "webp", Some(30)),
        ])),
    );
    let report = reported.recv_timeout(WAIT * 3).unwrap();
    assert_eq!(settled(&engine, id).state, JobState::Succeeded);
    assert_eq!(report.boundaries, ["prepare", "render", "render"]);
    let Outcome::Staged(outputs) = report.outcome else {
        panic!("{:?}", report.outcome);
    };
    let png = outputs[0].as_ref().unwrap();
    let webp = outputs[1].as_ref().unwrap();
    assert!(png.bytes.starts_with(PNG));
    assert!(webp.bytes.starts_with(b"RIFF") && &webp.bytes[8..12] == b"WEBP");
    for output in [png, webp] {
        assert_eq!(output.sha256[..], Sha256::digest(&output.bytes)[..]);
        eprintln!(
            "real adapter, watermark phases: {}: {} bytes staged, sha256 {}",
            output.path,
            output.bytes.len(),
            generated::hex(&output.sha256)
        );
    }

    let specification = json!({
        "scope": { "project_id": 7, "directory": "7-p", "archived": false },
        "archives": [
            {
                "format": "cbz", "image_format": "jpeg", "quality": 80, "path": "set_jpg_q80.cbz",
                "entries": [{ "source": "s.png", "name": "01.jpg" }, { "source": "t.png", "name": "02.jpg" }],
            },
            {
                "format": "7z", "image_format": "webp", "quality": 80, "lossless": false, "path": "set_webp_q80.7z",
                "entries": [{ "source": "t.png", "name": "02.webp" }, { "source": "s.png", "name": "01.webp" }],
            },
        ],
    })
    .to_string()
    .into_bytes();
    let id = engine.submit_gated(2, "7", Work::Continuation(staging(&fx, &codec, 7))).unwrap().id;
    let token = waiting_token(&engine, id);
    let declared = Declared {
        bytes: specification.len(),
        paths: 2,
    };
    engine.proceed(id, &token, Some(declared), 0, &specification, true).unwrap();
    let deadline = Instant::now() + WAIT * 3;
    while matches!(engine.status(id).unwrap().state, JobState::Queued | JobState::Running) {
        assert!(Instant::now() < deadline, "the real staging did not settle");
        thread::sleep(Duration::from_millis(5));
    }
    let done = engine.status(id).unwrap();
    assert_eq!(done.state, JobState::Succeeded, "{done:?}");
    assert_eq!((done.progress.completed, done.progress.total), (6, 6));
    assert_eq!(codecs(&engine), 0);
    assert!(fx.native().is_empty());
    assert!(fx.ops().is_empty());
    assert_eq!(std::fs::read(fx.path("7-p/s.png")).unwrap(), before);
    assert!(!fx.path("7-p/set_jpg_q80.cbz").exists() && !fx.path("7-p/set_webp_q80.7z").exists());
    assert!(engine.join().settled());
}
