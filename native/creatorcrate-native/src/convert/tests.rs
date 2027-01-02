//! The dormant Convert on the permanent engine: actual specifications through
//! the gate, the application's schema behind the session's write owner, real
//! staging, publication and replacement in a project directory, and project
//! scans of what it published and registered. The codec is a stand-in that
//! returns a prepared answer, or the application's own adapter where the
//! environment names it.

mod codecs;
mod history;
mod originals;
mod prompts;
mod reports;

use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::params;
use serde_json::Value;

use super::originals::{Moment, Watch};
use super::*;
use crate::archive::tests::waiting_token;
use crate::codec::tests::{conversion_output, script};
use crate::filesystem::birth::tests::birth_of;
use crate::filesystem::workspace::FsErrorKind;
use crate::filesystem::workspace::tests::Scratch;
use crate::generated::OutputState;
use crate::generated::cleanup::End;
use crate::generated::registration::Settlement;
use crate::generated::resumable::{Action, Point, Probe};
use crate::jobs::{Engine, JobState, Limits, Snapshot, Work};
use crate::persistence::Store;
use crate::persistence::creation::tests::Db;
use crate::persistence::records::Phase;
use crate::persistence::tests::GENERATION;

const WAIT: Duration = Duration::from_secs(20);
const PROJECT: i64 = 20;
const OWNER: &str = "00000000000000000000000000000000000000000000000000000000000000aa";
/// One still frame of one pixel each, as a scan classifies them.
const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3b";
const WEBP: &[u8] = b"RIFF\x1a\x00\x00\x00WEBPVP8L\x0d\x00\x00\x00\x2f\x00\x00\x00\x10\x07\x10\x11\x11\x88\x88\xfe\x07\x00";

fn image(format: Format) -> Vec<u8> {
    match format {
        Format::Gif => GIF.to_vec(),
        Format::Webp => WEBP.to_vec(),
        other => format!("a converted {} image", other.extension()).into_bytes(),
    }
}

/// What the stand-in codec tells of `image`.
fn facts(format: Format, bytes: usize) -> String {
    let animated = if matches!(format, Format::Gif | Format::Webp) { json!(false) } else { Value::Null };
    json!({
        "width": 3, "height": 2, "byte_size": bytes,
        "mime_type": crate::scan::walk::media_type(format.extension()),
        "source_animated": animated,
    })
    .to_string()
}

/// What a conversion told as it ended, once it had got as far as its files.
#[derive(Debug)]
struct Told {
    outputs: Vec<(String, OutputState, Option<FsErrorKind>)>,
    /// Of every output, what was said of it beside that.
    details: Vec<Option<String>>,
    registered: bool,
    end: End,
    conditions: usize,
    codecs_in_use: Need,
    structure: Need,
}

struct Fixture {
    db: Db,
    roots: Scratch,
    composition: Arc<Composition>,
    engine: Arc<Engine>,
    submissions: Cell<u64>,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture::with(2, 4)
    }

    fn with(codec_slots: usize, execution_threads: usize) -> Fixture {
        let db = Db::new();
        let roots = Scratch::new();
        let composition = Composition::open(&db.path, GENERATION, &roots.subdir("projects"), &roots.subdir("native"), "projects").unwrap();
        let limits = Limits { execution_threads, waiting_jobs: 32, codec_slots, result_slots: 8, ..Limits::qualification_of_projects() };
        let engine = Engine::new(limits).unwrap();
        engine.start_writer_with(Store::open_expecting(&db.path, GENERATION).unwrap()).unwrap();
        db.conn()
            .execute(
                "INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (?1, 'p', '000020-p', 'tbd', 'images', '000020-p')",
                [PROJECT],
            )
            .unwrap();
        db.conn()
            .execute("INSERT INTO project_directory_ownership (project_id, token, state) VALUES (?1, ?2, 'bound')", params![PROJECT, OWNER])
            .unwrap();
        let fx = Fixture { db, roots, composition: Arc::new(composition), engine: Arc::new(engine), submissions: Cell::default() };
        fx.write(".creatorcrate-owner", format!("creatorcrate-owner/1 {OWNER}\n").as_bytes());
        fx
    }

    fn path(&self, path: &str) -> PathBuf {
        self.roots.path.join("projects/000020-p").join(path)
    }

    fn write(&self, path: &str, bytes: &[u8]) {
        let path = self.path(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn read(&self, path: &str) -> Option<Vec<u8>> {
        std::fs::read(self.path(path)).ok()
    }

    /// Every file of the project but its marker, with its bytes.
    fn files(&self) -> Vec<(String, Vec<u8>)> {
        files(&self.path(""))
    }

    /// Everything in the native area, which holds the operations' directories.
    fn native(&self) -> Vec<(String, Vec<u8>)> {
        files(&self.roots.path.join("native"))
    }

    /// Writes `reply` as what every run of the stand-in codec answers.
    fn answers(&self, format: Format, image: &[u8]) {
        std::fs::write(self.roots.path.join("reply"), conversion_output(&facts(format, image.len()), image)).unwrap();
    }

    /// A codec that keeps its input as `seen-<run>`, waits while `hold` is
    /// there, and answers.
    fn codec(&self) -> Arc<Codec> {
        let at = |name: &str| format!("'{}'", self.roots.path.join(name).display());
        Arc::new(script(
            &format!(
                "[ \"$1\" = convert_render ] || exit 64; echo $$ >> {calls}; cat > {seen}-$2-$$; while [ -e {hold} ]; do sleep 0.01; done; cat {reply}",
                calls = at("calls"),
                seen = at("seen"),
                hold = at("hold"),
                reply = at("reply"),
            ),
            Duration::from_secs(60),
        ))
    }

    fn hold(&self) {
        std::fs::write(self.roots.path.join("hold"), b"").unwrap();
    }

    fn release(&self) {
        std::fs::remove_file(self.roots.path.join("hold")).unwrap();
    }

    /// The process of every codec run so far.
    fn runs(&self) -> Vec<u32> {
        std::fs::read_to_string(self.roots.path.join("calls")).unwrap_or_default().lines().map(|pid| pid.parse().unwrap()).collect()
    }

    fn submission(&self) -> u64 {
        self.submissions.set(self.submissions.get() + 1);
        self.submissions.get()
    }

    /// Scans the project and returns `(added, updated, removed)`.
    fn scan(&self) -> (u64, u64, u64) {
        self.scan_of(PROJECT)
    }

    fn scan_of(&self, project: i64) -> (u64, u64, u64) {
        let asked = crate::scan::Asked { project, log: "activity", request: None, scheduled: None };
        let work = Work::Continuation(Box::new(crate::scan::Scanning::new(Arc::clone(&self.composition), asked)));
        let id = self.engine.submit(self.submission(), &crate::scan::grant(project), work).unwrap().id;
        let scanned = self.settled(id);
        assert_eq!(scanned.state, JobState::Succeeded, "{scanned:?}");
        let told = scanned.result.as_ref().and_then(crate::scan::summary).unwrap()[crate::scan::KIND].clone();
        let of = |name: &str| told[name].as_u64().unwrap();
        (of("added"), of("updated"), of("removed"))
    }

    fn asset(&self, path: &str) -> i64 {
        self.db.conn().query_row("SELECT id FROM assets WHERE project_id = ?1 AND relative_path = ?2", params![PROJECT, path], |row| row.get(0)).unwrap()
    }

    /// The specification converting `sources`, which a scan recorded, and
    /// keeping them.
    fn specification(&self, format: Format, sources: &[&str]) -> Value {
        json!({
            "scope": { "project_id": PROJECT, "directory": "000020-p", "archived": false },
            "owner": OWNER,
            "format": format.extension(),
            "quality": 85,
            "original_handling": "keep",
            "conversions": sources.iter().map(|source| json!({ "asset": self.asset(source), "source": source })).collect::<Vec<_>>(),
        })
    }

    fn convert(&self, codec: &Arc<Codec>, specification: &Value) -> (u64, Receiver<Told>) {
        self.convert_probed(codec, specification, None, Watch::default())
    }

    fn convert_probed(&self, codec: &Arc<Codec>, specification: &Value, probe: Option<Probe>, watch: Watch) -> (u64, Receiver<Told>) {
        self.submit(Converting::new, codec, (specification, "conversions"), probe, watch)
    }

    /// Submits the staging of `specification`, whose member `sources` names what
    /// it is of.
    fn submit<W: super::Work>(
        &self,
        staging: fn(Arc<Composition>, Arc<Codec>, String, Report) -> Staging<W>,
        codec: &Arc<Codec>,
        (specification, sources): (&Value, &str),
        probe: Option<Probe>,
        watch: Watch,
    ) -> (u64, Receiver<Told>) {
        let (sender, told): (Sender<Told>, _) = mpsc::channel();
        let ledger = Arc::clone(self.engine.resources());
        let report: Report = Box::new(move |_, cleaned| {
            let outputs = cleaned.outputs.unwrap();
            let _ = sender.send(Told {
                details: outputs.iter().map(|output| output.detail.clone()).collect(),
                outputs: outputs.into_iter().map(|output| (output.path, output.state, output.reason)).collect(),
                registered: matches!(cleaned.registration, Settlement::Committed { .. }),
                end: cleaned.end,
                conditions: cleaned.conditions.len(),
                codecs_in_use: ledger.in_use(Resource::Codecs),
                structure: cleaned.structure.as_ref().unwrap().holds(Resource::Structures),
            });
            Ok(())
        });
        let grant = specification["scope"]["project_id"].to_string();
        let mut converting = staging(Arc::clone(&self.composition), Arc::clone(codec), grant.clone(), report);
        converting.probe = probe;
        converting.watch = watch;
        let id = self
            .engine
            .submit_gated(self.submission(), &grant, Work::Continuation(Box::new(converting)))
            .unwrap()
            .id;
        let token = waiting_token(&self.engine, id);
        let bytes = specification.to_string().into_bytes();
        let each = if matches!(specification["original_handling"].as_str(), Some("move" | "delete")) { 2 } else { 1 };
        let paths = specification[sources].as_array().map_or(0, Vec::len) * each;
        self.engine.proceed(id, &token, Some(Declared { bytes: bytes.len(), paths }), 0, &bytes, true).unwrap();
        (id, told)
    }

    fn settled(&self, id: u64) -> Snapshot {
        let mut snapshot = None;
        wait_until(&format!("job {id} settles"), || {
            let status = self.engine.status(id).unwrap();
            let done = !matches!(status.state, JobState::Queued | JobState::Running);
            snapshot = Some(status);
            done
        });
        snapshot.unwrap()
    }

    /// Converts, registers and cleans up, whole.
    fn converted(&self, codec: &Arc<Codec>, specification: &Value) -> Told {
        let (id, told) = self.convert(codec, specification);
        self.succeeded(id, &told)
    }

    fn succeeded(&self, id: u64, told: &Receiver<Told>) -> Told {
        let job = self.settled(id);
        assert_eq!(job.state, JobState::Succeeded, "{job:?}");
        let told = told.recv_timeout(WAIT).unwrap();
        assert!(told.registered && matches!(told.end, End::Settled { .. }) && told.conditions == 0, "{told:?}");
        told
    }

    /// Converts a specification that fails before any file of the project is
    /// touched, and returns why.
    fn failed(&self, codec: &Arc<Codec>, specification: &Value) -> String {
        let (id, told) = self.convert(codec, specification);
        let why = self.why(id);
        assert!(told.try_recv().is_err(), "nothing was handed over");
        why
    }

    fn why(&self, id: u64) -> String {
        match self.settled(id).state {
            JobState::Failed(why) => why,
            other => panic!("{other:?}"),
        }
    }

    /// The phase of every recorded operation.
    fn phases(&self) -> Vec<String> {
        let conn = self.db.conn();
        let mut statement = conn.prepare("SELECT phase FROM native_operations ORDER BY created_at").unwrap();
        let phases = statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        phases
    }

    /// Every asset row of the project, but for when it was written and the time
    /// a scan last saw it.
    fn rows(&self) -> Vec<String> {
        let conn = self.db.conn();
        let mut statement = conn
            .prepare(
                "SELECT id || '|' || relative_path || '|' || ifnull(category_id, '-') || '|' || nested_path || '|' || filename || '|' || extension
                     || '|' || ifnull(mime_type, '-') || '|' || size_bytes || '|' || modified_at || '|' || ifnull(source_animated, '-')
                     || '|' || source_generation || '|' || is_present || '|' || ifnull(missing_since, '-')
                 FROM assets WHERE project_id = 20 ORDER BY id",
            )
            .unwrap();
        statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    }

    /// Every folder of the project.
    fn folders(&self) -> Vec<String> {
        let (root, mut found) = (self.path(""), Vec::new());
        let mut pending = vec![root.clone()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(directory).unwrap().map(Result::unwrap).filter(|entry| entry.file_type().unwrap().is_dir()) {
                found.push(entry.path().strip_prefix(&root).unwrap().display().to_string());
                pending.push(entry.path());
            }
        }
        found.sort();
        found
    }

    /// The project as a user sees it: its files, its folders and its records.
    fn project(&self) -> (Vec<(String, Vec<u8>)>, Vec<String>, Vec<String>) {
        (self.files(), self.folders(), self.rows())
    }

    /// Every operation has ended, and none left anything behind.
    fn clean(&self) {
        self.idle();
        assert!(self.phases().iter().all(|phase| phase == "settled"), "{:?}", self.phases());
        assert!(self.native().is_empty(), "{:?}", names(&self.native()));
    }

    /// Runs the project's recovery check, as a user's "Check again" does.
    fn check(&self) -> Snapshot {
        self.check_of(PROJECT, "000020-p")
    }

    fn check_of(&self, project: i64, directory: &str) -> Snapshot {
        let job = json!({
            "kind": "recovery", "project": project.to_string(), "action": "check",
            "scope": { "project_id": project, "directory": directory, "archived": false },
        });
        let request = crate::recovery::job::parse(job.as_object().unwrap(), &project.to_string(), &self.engine).unwrap();
        let composition = Composition::open(&self.db.path, GENERATION, &self.roots.path.join("projects"), &self.roots.path.join("native"), "projects")
            .unwrap()
            .with_dispositions(generated::disposition);
        let work = Work::Recovery { composition: Arc::new(composition), request };
        let id = self.engine.submit(self.submission(), &project.to_string(), work).unwrap().id;
        self.settled(id)
    }

    /// Nothing is reserved any more, and no conversion left anything in the
    /// project but its images.
    fn idle(&self) {
        wait_until("every reservation is given back", || {
            Resource::ALL.into_iter().all(|resource| self.engine.resources().in_use(resource) == Need::default())
        });
        assert!(!self.path(".creatorcrate-convert-staging").exists());
        assert!(self.engine.owned_operations(GENERATION).is_empty());
    }
}

fn files(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).unwrap().map(Result::unwrap) {
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            } else if entry.file_name() != ".creatorcrate-owner" {
                let path = entry.path();
                found.push((path.strip_prefix(root).unwrap().display().to_string(), std::fs::read(path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(2));
    }
}

fn names(files: &[(String, Vec<u8>)]) -> Vec<&str> {
    files.iter().map(|(name, _)| name.as_str()).collect()
}

/// The entry of an operation directory that holds `bytes`.
fn holding<'f>(files: &'f [(String, Vec<u8>)], bytes: &[u8]) -> Vec<&'f str> {
    files.iter().filter(|(_, held)| held == bytes).map(|(name, _)| name.as_str()).collect()
}

// ─── The specification ──────────────────────────────────────────────────

fn specified(change: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut specification = json!({
        "scope": { "project_id": 7, "directory": "7-p", "archived": false },
        "owner": "a".repeat(64),
        "format": "webp",
        "quality": 85,
        "original_handling": "keep",
        "conversions": [{ "asset": 11, "source": "pages/a.png" }, { "asset": 12, "source": "b.webp" }],
    });
    change(&mut specification);
    specification.to_string().into_bytes()
}

fn decoded(bytes: &[u8]) -> Result<ConvertRequest, String> {
    ConvertRequest::decode(bytes, 100, "7", Names::Folded, &|| false).map(Option::unwrap)
}

/// Destinations as `deriveConversionOutputPlan` names them: in place only for
/// the very extension, in any case, and beside the source otherwise.
#[test]
fn a_conversion_is_planned_where_the_application_plans_it() {
    for (source, format, path) in [
        ("pages/a.png", Format::Webp, "pages/a.webp"),
        ("a.PNG", Format::Png, "a.PNG"),
        ("a.JPEG", Format::Jpeg, "a.JPEG"),
        ("a.jpeg", Format::Jpg, "a.jpg"),
        ("a.jpg", Format::Jpeg, "a.jpeg"),
        ("x.tar.gif", Format::Bmp, "x.tar.bmp"),
        (".hidden.bmp", Format::Gif, ".hidden.gif"),
        ("dir.d/ß É.webp", Format::Png, "dir.d/ß É.png"),
    ] {
        let planned = Conversion::plan(1, source.to_owned(), format, Originals::Keep).unwrap();
        assert_eq!((planned.path.as_str(), planned.in_place(), &planned.original), (path, path == source, &None), "{source} to {format:?}");
        let moved = Conversion::plan(1, source.to_owned(), format, Originals::Move);
        let deleted = Conversion::plan(1, source.to_owned(), format, Originals::Delete);
        if path == source {
            // As the application refuses it: there is no original to do that to.
            assert!(moved.unwrap_err().contains("requires \"original_handling\" \"keep\""));
            assert!(deleted.unwrap_err().contains("requires \"original_handling\" \"keep\""));
        } else {
            let (folder, name) = source.rsplit_once('/').map_or((String::new(), source), |(folder, name)| (format!("{folder}/"), name));
            assert_eq!(moved.unwrap().original.unwrap(), format!("{folder}originals/{name}"));
            assert_eq!(deleted.unwrap().original, None);
        }
    }
    let nested = Conversion::plan(1, "originals/a.png".to_owned(), Format::Webp, Originals::Move).unwrap();
    assert_eq!((nested.path.as_str(), nested.original.as_deref()), ("originals/a.webp", Some("originals/originals/a.png")));
    for source in ["a.tiff", "a", ".png", "a.png/", "dir.png/a", "../a.png", "/a.png", "a.kra", "a.avif", ""] {
        assert!(Conversion::plan(1, source.to_owned(), Format::Png, Originals::Keep).is_err(), "{source:?}");
    }
    for format in Format::ALL {
        assert_eq!(Format::parse(format.extension()), Some(format));
    }
    assert_eq!(Format::parse("avif"), None);
}

#[test]
fn a_specification_says_exactly_what_convert_does() {
    let request = decoded(&specified(|_| {})).unwrap();
    assert_eq!((request.format, request.quality, request.project.id), (Format::Webp, 85, 7));
    assert_eq!(request.conversions[0].path, "pages/a.webp");
    assert!(request.conversions[1].in_place());
    assert_eq!(
        request.publications[1].authorization.to_json(),
        json!({ "convert": { "source": { "id": 12, "path": "b.webp" }, "in_place": true } })
    );
    assert!(request.publications.iter().all(|publication| publication.incumbent.is_none()));

    type Change = fn(&mut Value);
    let cases: [(&str, Change); 27] = [
        ("requires \"original_handling\" \"keep\"", |s| s["original_handling"] = json!("move")),
        ("requires \"original_handling\" \"keep\"", |s| s["original_handling"] = json!("delete")),
        ("one of keep, move and delete", |s| s["original_handling"] = json!("Move")),
        ("one of keep, move and delete", |s| s["original_handling"] = Value::Null),
        // Names the storage may take for one are one destination.
        ("same output destination", |s| s["conversions"][0]["source"] = json!("B.gif")),
        ("same output destination", |s| {
            s["original_handling"] = json!("delete");
            s["conversions"] = json!([{ "asset": 11, "source": "ß/É.png" }, { "asset": 12, "source": "ß/é.gif" }]);
        }),
        ("original_handling", |s| drop(s.as_object_mut().unwrap().remove("original_handling"))),
        ("\"format\"", |s| s["format"] = json!("avif")),
        ("\"format\"", |s| s["format"] = json!("WEBP")),
        ("\"quality\"", |s| s["quality"] = json!(0)),
        ("\"quality\"", |s| s["quality"] = json!(96)),
        ("\"quality\"", |s| s["quality"] = json!(85.5)),
        ("\"quality\"", |s| s["quality"] = Value::Null),
        ("\"owner\"", |s| s["owner"] = json!("A".repeat(64))),
        ("\"owner\"", |s| s["owner"] = json!("a".repeat(63))),
        ("not the job's project", |s| s["scope"]["project_id"] = json!(8)),
        ("archived", |s| s["scope"]["archived"] = json!(true)),
        ("\"scope\"", |s| drop(s.as_object_mut().unwrap().remove("scope"))),
        ("at least one source", |s| s["conversions"] = json!([])),
        ("\"conversions\" array", |s| s["conversions"] = json!({})),
        ("asset id", |s| s["conversions"][0]["asset"] = json!(0)),
        ("asset id", |s| s["conversions"][0]["asset"] = json!(9_007_199_254_740_992i64)),
        ("must be a path of at most", |s| s["conversions"][0]["source"] = json!(1)),
        ("must be a path of at most", |s| s["conversions"][0]["source"] = json!(format!("{}.png", "a".repeat(MAX_PATH_BYTES)))),
        ("not a supported source image", |s| s["conversions"][0]["source"] = json!("a.tif")),
        ("selected twice", |s| s["conversions"][0]["asset"] = json!(12)),
        ("same output destination", |s| s["conversions"][0]["source"] = json!("b.gif")),
    ];
    for (expected, change) in cases {
        let error = decoded(&specified(change)).unwrap_err();
        assert!(error.contains(expected), "{error} for {expected}");
    }
    let error = ConvertRequest::decode(&specified(|_| {}), 1, "7", Names::Folded, &|| false).unwrap_err();
    assert!(error.contains("affects 2 paths, more than the 1 it declared"), "{error}");
    assert!(ConvertRequest::decode(&specified(|_| {}), 100, "7", Names::Folded, &|| true).unwrap().is_none());
    // An original that is not kept is another path the conversion affects.
    for handling in ["move", "delete"] {
        let specification = specified(|s| {
            s["original_handling"] = json!(handling);
            s["conversions"] = json!([{ "asset": 11, "source": "pages/a.png" }, { "asset": 12, "source": "b.gif" }]);
        });
        let error = ConvertRequest::decode(&specification, 3, "7", Names::Folded, &|| false).unwrap_err();
        assert!(error.contains("affects 4 paths, more than the 3 it declared"), "{error}");
        let request = ConvertRequest::decode(&specification, 4, "7", Names::Folded, &|| false).unwrap().unwrap();
        assert_eq!(request.originals.name(), handling);
        let context: Value = serde_json::from_str(request.registration.as_str()).unwrap();
        assert_eq!(context["original_handling"], handling);
    }
    // Two originals of one name meet only in one folder, and where the storage
    // tells case apart, names that differ in it are two.
    let pair = |one: &str, other: &str| {
        specified(|s| {
            s["original_handling"] = json!("move");
            s["conversions"] = json!([{ "asset": 11, "source": one }, { "asset": 12, "source": other }]);
        })
    };
    assert!(decoded(&pair("x/a.png", "y/a.png")).is_ok());
    let error = decoded(&pair("a.png", "originals/a.webp")).unwrap_err();
    assert!(error.contains("requires"), "{error}");
    let exact = ConvertRequest::decode(&pair("a.png", "A.gif"), 100, "7", Names::Exact, &|| false).unwrap().unwrap();
    assert_eq!(exact.conversions[1].path, "A.webp");
    assert!(decoded(&pair("a.png", "A.gif")).unwrap_err().contains("assets 11 and 12 would use the same output destination"));
    assert!(decoded(b"{").unwrap_err().contains("not JSON"));
}

/// The claim a job is selected with covers the most its decoding and its
/// footprint hold at once, and what is then kept is what they were measured
/// to hold.
#[test]
fn the_specification_claim_covers_what_decoding_holds() {
    let fx = Fixture::new();
    let long = "d".repeat(200);
    let names = Names::Folded;
    let shapes: [Box<dyn Fn(usize) -> String>; 4] = [
        Box::new(|n| format!("{n}.gif")),
        Box::new(|n| format!("{n}.webp")),
        Box::new(move |n| format!("{long}/{long}/{n}.png")),
        Box::new(|n| format!("XXXXXXXX{n}.png")),
    ];
    for (shape, source) in shapes.iter().enumerate() {
        for (count, handling) in [(1, "keep"), (50, "keep"), (3_000, "keep"), (1, "move"), (50, "move"), (3_000, "move"), (3_000, "delete")] {
            if handling != "keep" && source(1).ends_with(".webp") {
                continue;
            }
            let paths = if handling == "keep" { count } else { 2 * count };
            let bytes = specified(|s| {
                s["original_handling"] = json!(handling);
                s["conversions"] = (1..=count).map(|n| json!({ "asset": n, "source": source(n) })).collect();
            });
            // Written as escapes, a path's text is six times its bytes.
            let bytes = String::from_utf8(bytes).unwrap().replace('X', "\\u0058").into_bytes();
            let claim = ConvertRequest::claim(Declared { bytes: bytes.len(), paths });
            let (validated, held) = crate::allocations::measure_charged(|| {
                let request = ConvertRequest::decode(&bytes, paths, "7", names, &|| false).unwrap().unwrap();
                ConvertSpecification::new(request, Arc::clone(&fx.composition), "7")
            });
            let buffer = specification::allocation(bytes.len() as u64);
            assert!(buffer + held <= claim, "shape {shape}, {handling}, {count}: {buffer} + {held} > {claim}");
            assert!(validated.retained_bytes() <= claim, "shape {shape}, {handling}, {count}");
        }
    }
    // Nor does one enormous leaf, wherever it stands.
    let huge = "\u{1}".repeat(1 << 20);
    let leaves: [fn(&mut Value, &str); 7] = [
        |s, huge| s["owner"] = json!(huge),
        |s, huge| s["format"] = json!(huge),
        |s, huge| s["quality"] = json!(huge),
        |s, huge| s["original_handling"] = json!(huge),
        |s, huge| s["scope"]["directory"] = json!(huge),
        |s, huge| s["conversions"][0]["source"] = json!(huge),
        |s, huge| s["conversions"][0]["asset"] = json!(huge),
    ];
    for (leaf, change) in leaves.into_iter().enumerate() {
        let bytes = specified(|s| change(s, &huge));
        let (refused, held) = crate::allocations::measure_charged(|| ConvertRequest::decode(&bytes, 2, "7", names, &|| false).is_err());
        let claim = ConvertRequest::claim(Declared { bytes: bytes.len(), paths: 2 });
        assert!(refused && specification::allocation(bytes.len() as u64) + held <= claim, "leaf {leaf}: {held} of {claim}");
    }
    // The largest specification the engine takes claims no more than it has.
    let limits = Limits::production();
    let declared = Declared { bytes: limits.specification_bytes, paths: limits.affected_paths };
    assert!(ConvertRequest::claim(declared) <= specification::archive_claim(limits.specification_bytes));
    let larger = ConvertRequest::claim(Declared { bytes: 101, paths: 7 });
    assert!(larger > ConvertRequest::claim(Declared { bytes: 100, paths: 7 }));
    assert!(larger > ConvertRequest::claim(Declared { bytes: 101, paths: 6 }));
}

// ─── Conversion and publication ─────────────────────────────────────────

/// For every format: one source of another extension, one of the format's own
/// and one below a folder. Each new file is the staged file itself under its
/// one public name and has a row of its own; the source of the format's own
/// extension is replaced and keeps its row, as a new source; and what is
/// registered is what a scan finds, so one right after it updates nothing.
#[test]
fn every_format_is_converted_published_and_registered() {
    for format in Format::ALL {
        let fx = Fixture::new();
        let other = if format == Format::Png { "bmp" } else { "png" };
        let own = format!("same.{}", format.extension());
        let sources = [format!("a.{other}"), own.clone(), format!("pages/ß {}.{other}", 1)];
        for source in &sources {
            fx.write(source, format!("the original {source}").as_bytes());
        }
        assert_eq!(fx.scan(), (3, 0, 0));
        let image = image(format);
        fx.answers(format, &image);
        let specification = fx.specification(format, &sources.each_ref().map(String::as_str));
        let before = fx.rows();
        let told = fx.converted(&fx.codec(), &specification);

        let new = [format!("a.{}", format.extension()), format!("pages/ß 1.{}", format.extension())];
        assert_eq!(
            told.outputs,
            [
                (new[0].clone(), OutputState::Published, None),
                (own.clone(), OutputState::Replaced, None),
                (new[1].clone(), OutputState::Published, None),
            ]
        );
        assert!(told.structure.bytes > 0);
        assert_eq!(told.codecs_in_use, Need::default(), "every codec unit was given back");
        assert_eq!(fx.runs().len(), 3);
        for (path, ..) in &told.outputs {
            let metadata = std::fs::metadata(fx.path(path)).unwrap();
            assert_eq!(fx.read(path).unwrap(), image);
            assert_eq!(metadata.nlink(), 1, "{path}: its private name is gone");
            let (size, animated, generation, by, provenance): (i64, Option<bool>, i64, Option<String>, Option<String>) = fx
                .db
                .conn()
                .query_row(
                    "SELECT size_bytes, source_animated, source_generation, generated_by, generated_output_provenance FROM assets WHERE project_id = 20 AND relative_path = ?1",
                    [path],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                )
                .unwrap();
            assert_eq!((size, by), (image.len() as i64, None));
            assert_eq!(animated, matches!(format, Format::Gif | Format::Webp).then_some(false));
            let new = format!("v1:{}:{}:{}", metadata.dev(), metadata.ino(), birth_of(&fx.path(path)));
            assert_eq!((generation, provenance), if *path == own { (1, None) } else { (0, Some(new)) }, "{path}");
        }
        // Every source but the replaced one is untouched, as is its row, and
        // what was replaced is disposed of.
        assert_eq!(fx.read(&sources[0]).unwrap(), format!("the original {}", sources[0]).as_bytes());
        assert_eq!((fx.files().len(), fx.rows().len()), (5, 5));
        assert_eq!(fx.rows().iter().filter(|row| before.contains(row)).count(), 2);
        assert_eq!(fx.asset(&own), specification["conversions"][1]["asset"].as_i64().unwrap());
        assert_eq!(fx.scan(), (0, 0, 0), "{format:?}: a scan right after finds nothing to update");
        fx.clean();
    }
}

/// The codec is given each source whole, once, with its own extension and the
/// settings, and told the length of what Rust wrote after it.
#[test]
fn the_codec_reads_a_prepared_source_and_no_path() {
    let fx = Fixture::new();
    fx.write("a.PNG", b"first source");
    fx.write("b.jpeg", b"second, longer source");
    fx.scan();
    fx.answers(Format::Gif, GIF);
    fx.converted(&fx.codec(), &fx.specification(Format::Gif, &["a.PNG", "b.jpeg"]));
    let mut seen: Vec<(String, Vec<u8>)> =
        files(&fx.roots.path).into_iter().filter(|(name, _)| name.starts_with("seen-")).collect();
    seen.sort_by_key(|(_, bytes)| bytes.len());
    assert_eq!(seen.len(), 2);
    for ((name, bytes), (source, extension)) in seen.iter().zip([(&b"first source"[..], "png"), (b"second, longer source", "jpeg")]) {
        let length = u32::from_be_bytes(*bytes.last_chunk::<4>().unwrap()) as usize;
        assert_eq!(name.split('-').nth(1).unwrap(), length.to_string());
        let (body, header) = bytes[..bytes.len() - 4].split_at(bytes.len() - 4 - length);
        assert_eq!(body, source);
        assert_eq!(
            serde_json::from_slice::<Value>(header).unwrap(),
            json!({ "parts": [source.len()], "sourceExtension": extension, "options": { "format": "gif", "quality": 85 } })
        );
    }
}

/// A destination that is taken before anything is staged ends the conversion
/// with nothing recorded and no codec run.
#[test]
fn a_taken_destination_refuses_the_conversion_before_anything_is_staged() {
    let fx = Fixture::new();
    fx.write("a.png", b"a");
    fx.write("b.png", b"b");
    fx.scan();
    fx.write("b.webp", b"someone else's");
    fx.answers(Format::Webp, WEBP);
    let before = fx.files();
    let why = fx.failed(&fx.codec(), &fx.specification(Format::Webp, &["a.png", "b.png"]));
    assert!(why.contains("\"b.webp\": the destination already exists"), "{why}");
    assert_eq!(fx.files(), before);
    assert_eq!((fx.runs().len(), fx.phases().len(), fx.native().len()), (0, 0, 0));
    fx.idle();
}

/// One that is taken while the images are rendered is refused by the link
/// itself, which replaces nothing, or by the catalogue where a row took the
/// path; and the images that were published beside it are taken back.
#[test]
fn a_destination_taken_while_it_is_rendered_is_never_overwritten() {
    for recorded in [false, true] {
        let fx = Fixture::new();
        for name in ["a.png", "b.webp", "c.png"] {
            fx.write(name, name.as_bytes());
        }
        fx.scan();
        fx.answers(Format::Webp, WEBP);
        fx.hold();
        let (id, told) = fx.convert(&fx.codec(), &fx.specification(Format::Webp, &["a.png", "b.webp", "c.png"]));
        wait_until("the codec runs", || !fx.runs().is_empty());
        if recorded {
            fx.db
                .conn()
                .execute(
                    "INSERT INTO assets (project_id, relative_path, filename, extension, size_bytes, modified_at, is_present) VALUES (?1, 'c.webp', 'c.webp', 'webp', 1, '2026-01-01', 0)",
                    [PROJECT],
                )
                .unwrap();
        } else {
            fx.write("c.webp", b"someone else's");
        }
        let before = fx.project();
        fx.release();
        let (why, reason) =
            if recorded { ("(not_admitted)", FsErrorKind::NotAdmitted) } else { ("(occupied)", FsErrorKind::Occupied) };
        assert!(fx.why(id).ends_with(&format!("\"c.webp\" was not published {why}")), "{}", fx.why(id));
        let told = told.recv_timeout(WAIT).unwrap();
        assert!(!told.registered && matches!(told.end, End::Settled { outcome: "compensated", .. }), "{told:?}");
        assert_eq!(
            told.outputs,
            [
                ("a.webp".to_owned(), OutputState::NotPublished, None),
                ("b.webp".to_owned(), OutputState::NotPublished, None),
                ("c.webp".to_owned(), OutputState::NotPublished, Some(reason)),
            ]
        );
        assert_eq!(fx.project(), before);
        fx.clean();
    }
}

/// A source saved over while its image is rendered is not what was converted:
/// it is not captured, and what was saved stays.
#[test]
fn a_source_changed_since_it_was_read_is_not_replaced() {
    let fx = Fixture::new();
    fx.write("a.webp", b"the original");
    fx.scan();
    fx.answers(Format::Webp, WEBP);
    fx.hold();
    let (id, told) = fx.convert(&fx.codec(), &fx.specification(Format::Webp, &["a.webp"]));
    wait_until("the codec runs", || !fx.runs().is_empty());
    fx.write("a.webp", b"saved by the artist");
    fx.release();
    assert!(fx.why(id).contains("\"a.webp\" was not published (changed)"), "{}", fx.why(id));
    assert_eq!(told.recv_timeout(WAIT).unwrap().outputs, [("a.webp".to_owned(), OutputState::NotPublished, Some(FsErrorKind::Changed))]);
    assert_eq!(fx.read("a.webp").unwrap(), b"saved by the artist");
    fx.clean();
}

/// One source of three cannot be converted: nothing is published, and the
/// images already rendered are removed.
#[test]
fn a_source_that_cannot_be_converted_fails_the_batch_unpublished() {
    for (what, expected) in [
        ("fails", "source \"b.png\": codec convert_render: exited with status 1; stderr: not an image"),
        ("contradicts", "the codec told of another image than a webp"),
        ("cut", "bytes its facts say"),
        ("empty", "told nothing of an image"),
        ("missing", "source \"b.png\": open input b.png: not found"),
        ("linked", "source \"b.png\":"),
    ] {
        let fx = Fixture::new();
        for name in ["a.png", "b.png", "c.png"] {
            fx.write(name, name.as_bytes());
        }
        fx.scan();
        fx.answers(Format::Webp, WEBP);
        let reply = fx.roots.path.join("reply");
        let wrong = match what {
            "contradicts" => conversion_output(&facts(Format::Gif, WEBP.len()), WEBP),
            "cut" => conversion_output(&facts(Format::Webp, WEBP.len() + 1), WEBP),
            _ => Vec::new(),
        };
        std::fs::write(fx.roots.path.join("wrong"), wrong).unwrap();
        let second = if what == "fails" { "echo 'not an image' >&2; exit 1".to_owned() } else { format!("cat '{}'", fx.roots.path.join("wrong").display()) };
        let codec = Arc::new(script(
            &format!("if [ \"$(head -c 1)\" = b ]; then {second}; else cat '{}'; fi", reply.display()),
            Duration::from_secs(30),
        ));
        let specification = fx.specification(Format::Webp, &["a.png", "b.png", "c.png"]);
        match what {
            "missing" => std::fs::remove_file(fx.path("b.png")).unwrap(),
            "linked" => {
                std::fs::remove_file(fx.path("b.png")).unwrap();
                std::os::unix::fs::symlink("a.png", fx.path("b.png")).unwrap();
            }
            _ => {}
        }
        let before = fx.files();
        let why = fx.failed(&codec, &specification);
        assert!(why.contains(expected), "{what}: {why}");
        assert_eq!(fx.files(), before, "{what}");
        assert_eq!(fx.native().len(), 1, "{what}: the operation's marker alone: {:?}", names(&fx.native()));
        fx.idle();
        // The preparation is recovery's, which clears it.
        assert_eq!(fx.phases(), ["preparing"]);
        assert_eq!(fx.check().state, JobState::Succeeded);
        assert_eq!((fx.phases(), fx.native().len()), (vec!["settled".to_owned()], 0), "{what}");
    }
}

/// Facts that went stale since the conversion was planned end it before
/// anything of the project is opened or recorded.
#[test]
fn a_stale_selection_or_owner_records_nothing() {
    type Spoil = fn(&Fixture, &mut Value);
    let cases: [(&str, Spoil); 7] = [
        ("is no longer in the project", |fx, _| _ = fx.db.conn().execute("DELETE FROM assets WHERE project_id = 20 AND relative_path = 'a.png'", []).unwrap()),
        ("is marked missing", |fx, _| _ = fx.db.conn().execute("UPDATE assets SET is_present = 0", []).unwrap()),
        ("is no longer at \"a.png\"", |fx, _| _ = fx.db.conn().execute("UPDATE assets SET relative_path = 'z.png'", []).unwrap()),
        ("bound to another owner", |_, s| s["owner"] = json!("b".repeat(64))),
        ("marker names another owner", |fx, _| fx.write(".creatorcrate-owner", format!("creatorcrate-owner/1 {}\n", "b".repeat(64)).as_bytes())),
        ("marker is missing", |fx, _| std::fs::remove_file(fx.path(".creatorcrate-owner")).unwrap()),
        ("the project is archived", |fx, _| {
            _ = fx.db.conn().execute("UPDATE projects SET archived_at = datetime('now') WHERE id = ?1", [PROJECT]).unwrap();
        }),
    ];
    for (expected, spoil) in cases {
        let fx = Fixture::new();
        fx.write("a.png", b"a");
        fx.scan();
        fx.answers(Format::Webp, WEBP);
        let mut specification = fx.specification(Format::Webp, &["a.png"]);
        spoil(&fx, &mut specification);
        let why = fx.failed(&fx.codec(), &specification);
        assert!(why.contains(expected), "{why}");
        assert_eq!((fx.runs().len(), fx.phases().len(), fx.native().len()), (0, 0, 0), "{expected}");
        fx.idle();
    }
}

// ─── Stops ──────────────────────────────────────────────────────────────

/// A stop while the codec runs kills and reaps it, and removes what was
/// rendered before: the project is as it was.
#[test]
fn a_stop_kills_the_codec_and_removes_everything_staged() {
    let fx = Fixture::new();
    for name in ["a.png", "b.webp"] {
        fx.write(name, name.as_bytes());
    }
    fx.scan();
    fx.answers(Format::Webp, WEBP);
    let before = fx.files();
    // The first source is converted, the second held.
    let codec = Arc::new(script(
        &format!(
            "echo $$ >> '{calls}'; if [ \"$(head -c 1)\" = b ]; then exec sleep 30; else cat '{reply}'; fi",
            calls = fx.roots.path.join("calls").display(),
            reply = fx.roots.path.join("reply").display(),
        ),
        Duration::from_secs(60),
    ));
    let (id, told) = fx.convert(&codec, &fx.specification(Format::Webp, &["a.png", "b.webp"]));
    wait_until("the second run began", || fx.runs().len() == 2);
    assert!(!holding(&fx.native(), WEBP).is_empty(), "the first image is staged, under the operation");
    fx.engine.cancel(id).unwrap();
    assert_eq!(fx.settled(id).state, JobState::Cancelled);
    assert!(told.try_recv().is_err());
    for pid in fx.runs() {
        assert!(!Path::new(&format!("/proc/{pid}")).exists(), "reaped");
    }
    assert_eq!(fx.files(), before);
    assert_eq!(fx.native().len(), 1, "{:?}", names(&fx.native()));
    fx.idle();
    assert_eq!(fx.check().state, JobState::Succeeded);
    assert_eq!((fx.phases(), fx.native().len()), (vec!["settled".to_owned()], 0));
}

/// A conversion that waits for a codec unit holds neither a unit nor a
/// worker, and a stop ends that wait.
#[test]
fn a_stop_ends_the_wait_for_a_codec_unit() {
    let fx = Fixture::with(1, 2);
    fx.write("a.png", b"a");
    fx.write("b.png", b"b");
    fx.scan();
    fx.answers(Format::Webp, WEBP);
    fx.hold();
    let codec = fx.codec();
    let (first, first_told) = fx.convert(&codec, &fx.specification(Format::Webp, &["a.png"]));
    wait_until("the first runs", || fx.runs().len() == 1);
    let (second, _) = fx.convert(&codec, &fx.specification(Format::Webp, &["b.png"]));
    wait_until("the second framed its source", || fx.native().len() >= 4);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(fx.runs().len(), 1, "one unit, one run");
    assert_eq!(fx.engine.resources().in_use(Resource::Codecs), Need::count(1));
    fx.engine.cancel(second).unwrap();
    assert_eq!(fx.settled(second).state, JobState::Cancelled);
    fx.release();
    assert_eq!(fx.succeeded(first, &first_told).outputs[0].1, OutputState::Published);
    assert_eq!((fx.runs().len(), fx.read("b.webp")), (1, None));
    fx.idle();
}

/// The session's retirement ends a conversion as a stop does, with its codec
/// killed and its staging removed.
#[test]
fn a_retirement_ends_a_conversion_unpublished() {
    let fx = Fixture::new();
    fx.write("a.png", b"a");
    fx.scan();
    fx.answers(Format::Webp, WEBP);
    fx.hold();
    let (_, told) = fx.convert(&fx.codec(), &fx.specification(Format::Webp, &["a.png"]));
    wait_until("the codec runs", || !fx.runs().is_empty());
    let started = Instant::now();
    fx.engine.retire();
    assert!(fx.engine.join().settled());
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(told.try_recv().is_err());
    assert!(!Path::new(&format!("/proc/{}", fx.runs()[0])).exists());
    assert_eq!(names(&fx.files()), ["a.png"]);
    assert_eq!(fx.native().len(), 1, "{:?}", names(&fx.native()));
}

// ─── The original of a replacement ──────────────────────────────────────

/// A replacement stopped between the capture of its original and its own
/// publication puts the original back.
#[test]
fn a_replacement_stopped_after_its_capture_gets_its_original_back() {
    let fx = Fixture::new();
    fx.write("a.webp", b"the original");
    fx.scan();
    fx.answers(Format::Webp, WEBP);
    let public = fx.path("a.webp");
    let probe = Probe {
        at: Box::new(|_, _, _| Action::Continue),
        decide: Some(Box::new(move || if public.exists() { Flow::Continue } else { Flow::Stop })),
    };
    let (id, told) = fx.convert_probed(&fx.codec(), &fx.specification(Format::Webp, &["a.webp"]), Some(probe), Watch::default());
    assert!(fx.why(id).contains("was not published (stopped)"), "{}", fx.why(id));
    assert_eq!(told.recv_timeout(WAIT).unwrap().outputs, [("a.webp".to_owned(), OutputState::Stopped, None)]);
    assert_eq!(fx.read("a.webp").unwrap(), b"the original");
    fx.clean();
    assert_eq!(fx.scan(), (0, 0, 0), "what was put back is the original itself, as it was recorded");
}

/// As long as no registration committed, nothing disposes of a captured
/// original: it is kept whole while its replacement is public, and is there for
/// a recovery to put back.
#[test]
fn an_original_is_kept_until_its_replacement_is_registered() {
    let fx = Fixture::new();
    fx.write("a.webp", b"the original");
    fx.scan();
    fx.answers(Format::Webp, WEBP);
    let before = fx.project();
    let watch = Watch { at: Some(Box::new(|moment| if moment == Moment::Finished { Action::Lose } else { Action::Continue })), ..Watch::default() };
    let (id, _) = fx.convert_probed(&fx.codec(), &fx.specification(Format::Webp, &["a.webp"]), None, watch);
    fx.settled(id);
    assert_eq!(fx.read("a.webp").unwrap(), WEBP);
    assert_eq!(holding(&fx.native(), b"the original").len(), 1, "{:?}", names(&fx.native()));
    assert_eq!(fx.phases(), [Phase::Registering.as_str()]);
    // It holds up no later work of the project.
    fx.idle();
    assert_eq!(fx.check().state, JobState::Succeeded);
    assert_eq!(fx.project(), before);
    fx.clean();
}

// ─── Settled facts ──────────────────────────────────────────────────────

/// The facts are those of the published file alone: another file at its name,
/// or another size, has none.
#[test]
fn settled_facts_are_of_the_file_that_was_published() {
    let scratch = Scratch::new();
    let root = ContainedRoot::open_ambient(&scratch.path).unwrap();
    let path = scratch.path.join("a.webp");
    std::fs::write(&path, WEBP).unwrap();
    let modified = std::time::UNIX_EPOCH + Duration::new(1_767_225_599, 999_600_000);
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
    let metadata = std::fs::metadata(&path).unwrap();
    let staged = Staged {
        rendered: Rendered { width: 1, height: 1, byte_size: WEBP.len() as u64, mime_type: "image/webp".to_owned(), source_animated: Some(false) },
        known: Known { file: (metadata.dev(), metadata.ino()), bytes: WEBP.len() as u64, sha256: Sha256::digest(WEBP).into() },
    };
    assert_eq!(
        settled(&root, "a.webp", &staged),
        Ok(Settled {
            size_bytes: WEBP.len() as u64,
            // Rounded to a millisecond as a scan and the application round.
            modified_at: "2026-01-01T00:00:00.000Z".to_owned(),
            output_provenance: Some(format!("v1:{}:{}:{}", metadata.dev(), metadata.ino(), birth_of(&path))),
            source_animated: Some(false),
            width: 1,
            height: 1,
        })
    );
    std::fs::write(&path, b"shorter").unwrap();
    assert!(settled(&root, "a.webp", &staged).unwrap_err().contains("no longer the file"));
    std::fs::remove_file(&path).unwrap();
    assert!(settled(&root, "a.webp", &staged).unwrap_err().contains("not found"));
}

/// A share without numbers of its own gives the linked name another inode than
/// the stage had. The file is then known by all of its bytes, without a
/// provenance, which that number would be part of; and one that holds any other
/// bytes, of the same size and with the same time, is not it, nor is one on
/// another device.
#[test]
fn a_file_the_storage_numbers_anew_is_known_by_its_bytes_alone() {
    let scratch = Scratch::new();
    let root = ContainedRoot::open_ambient(&scratch.path).unwrap();
    let path = scratch.path.join("a.webp");
    // Longer than the storage it is read through, and different at its end.
    let image: Vec<u8> = (0..READ_BYTES * 2 + 77).map(|n| (n % 251) as u8).collect();
    std::fs::write(&path, &image).unwrap();
    let metadata = std::fs::metadata(&path).unwrap();
    let staged = |file| Staged {
        rendered: Rendered { width: 1, height: 1, byte_size: image.len() as u64, mime_type: "image/webp".to_owned(), source_animated: Some(true) },
        known: Known { file, bytes: image.len() as u64, sha256: Sha256::digest(&image).into() },
    };
    let here = staged((metadata.dev(), metadata.ino()));
    let renumbered = staged((metadata.dev(), metadata.ino() ^ 1));
    let known = settled(&root, "a.webp", &here).unwrap();
    assert!(known.output_provenance.is_some());
    assert_eq!(settled(&root, "a.webp", &renumbered), Ok(Settled { output_provenance: None, ..known }));
    assert!(settled(&root, "a.webp", &staged((metadata.dev() ^ 1, metadata.ino()))).unwrap_err().contains("no longer the file"));

    let mut tampered = image.clone();
    *tampered.last_mut().unwrap() ^= 1;
    let modified = metadata.modified().unwrap();
    std::fs::write(&path, &tampered).unwrap();
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
    assert!(settled(&root, "a.webp", &renumbered).unwrap_err().contains("no longer the file that was published"));
}

/// An image that was saved over before its facts were read is not registered
/// from any others: the conversion is taken back, and what was saved stays.
#[test]
fn an_output_replaced_before_it_was_read_is_not_registered() {
    let fx = Fixture::new();
    fx.write("a.png", b"a");
    fx.write("b.png", b"b");
    fx.scan();
    fx.answers(Format::Webp, WEBP);
    let public = fx.path("a.webp");
    let probe = Probe {
        at: Box::new(move |point, _, _| {
            if point == Point::Recorded(1) {
                std::fs::write(&public, b"saved by the artist").unwrap();
            }
            Action::Continue
        }),
        decide: None,
    };
    let before = fx.rows();
    let (id, _) = fx.convert_probed(&fx.codec(), &fx.specification(Format::Webp, &["a.png", "b.png"]), Some(probe), Watch::default());
    assert!(fx.why(id).contains("\"a.webp\": it is no longer the file that was published"), "{}", fx.why(id));
    assert_eq!(fx.read("a.webp").unwrap(), b"saved by the artist");
    assert_eq!((fx.read("b.webp"), fx.rows()), (None, before));
    fx.clean();
}

// ─── Beside other work ──────────────────────────────────────────────────

/// Conversions of different names of one project go on beside each other: one
/// that is held in its codec does not hold the other, whose names it does not
/// touch, in either order.
#[test]
fn disjoint_conversions_of_one_project_go_on_together() {
    let fx = Fixture::new();
    for name in ["a.webp", "b.png", "c.png"] {
        fx.write(name, name.as_bytes());
    }
    fx.scan();
    fx.answers(Format::Webp, WEBP);
    fx.hold();
    let (held, held_told) = fx.convert(&fx.codec(), &fx.specification(Format::Webp, &["a.webp"]));
    wait_until("the first is held in its codec", || fx.runs().len() == 1);
    let free = Arc::new(script(&format!("cat >/dev/null; cat '{}'", fx.roots.path.join("reply").display()), Duration::from_secs(30)));
    let told = fx.converted(&free, &fx.specification(Format::Webp, &["b.png", "c.png"]));
    assert!(told.outputs.iter().all(|(_, state, _)| *state == OutputState::Published));
    assert_eq!(fx.engine.status(held).unwrap().state, JobState::Running);
    assert_eq!(fx.read("a.webp").unwrap(), b"a.webp", "still the original");
    fx.release();
    assert_eq!(fx.succeeded(held, &held_told).outputs[0].1, OutputState::Replaced);
    fx.clean();
}

/// One that would replace what another reads waits for that read alone, and
/// is published once it ends.
#[test]
fn a_replacement_waits_for_another_conversions_read_of_its_source() {
    let fx = Fixture::new();
    fx.write("a.webp", b"the original");
    fx.scan();
    // Each codec answers in its own format.
    fx.answers(Format::Png, &image(Format::Png));
    fx.hold();
    let (reader, reader_told) = fx.convert(&fx.codec(), &fx.specification(Format::Png, &["a.webp"]));
    wait_until("the reader holds its source", || fx.runs().len() == 1);
    let own = fx.roots.path.join("own");
    std::fs::write(&own, conversion_output(&facts(Format::Webp, WEBP.len()), WEBP)).unwrap();
    let writing = Arc::new(script(&format!("cat >/dev/null; cat '{}'", own.display()), Duration::from_secs(30)));
    let (writer, writer_told) = fx.convert(&writing, &fx.specification(Format::Webp, &["a.webp"]));
    wait_until("the replacement is staged", || !holding(&fx.native(), WEBP).is_empty());
    thread::sleep(Duration::from_millis(50));
    assert!(writer_told.try_recv().is_err());
    assert_eq!(fx.read("a.webp").unwrap(), b"the original", "not replaced while it is read");
    fx.release();
    assert_eq!(fx.succeeded(reader, &reader_told).outputs, [("a.png".to_owned(), OutputState::Published, None)]);
    assert_eq!(fx.succeeded(writer, &writer_told).outputs, [("a.webp".to_owned(), OutputState::Replaced, None)]);
    fx.clean();
}

// ─── The application's own renderer ─────────────────────────────────────

/// With the real adapter (`CREATORCRATE_CODEC_NODE`,
/// `CREATORCRATE_CODEC_ADAPTER`) and real images in the directory
/// `CREATORCRATE_CONVERT_SOURCES`: every source is converted to every format,
/// in place where it has the format already, and the codec's classification
/// and the registered facts are those a scan makes of the published files.
#[test]
fn the_real_renderer_converts_every_source_to_every_format() {
    let (Some(node), Some(adapter), Some(sources)) = (
        std::env::var_os("CREATORCRATE_CODEC_NODE"),
        std::env::var_os("CREATORCRATE_CODEC_ADAPTER"),
        std::env::var_os("CREATORCRATE_CONVERT_SOURCES"),
    ) else {
        eprintln!("skipped: the codec adapter and its sources are not named");
        return;
    };
    let codec = Arc::new(Codec::node(Path::new(&node), Path::new(&adapter), None).unwrap());
    let images = files(Path::new(&sources));
    let extensions: BTreeSet<&str> = images.iter().map(|(name, _)| name.rsplit_once('.').unwrap().1).collect();
    assert_eq!(extensions.len(), Format::ALL.len(), "a source of every format: {extensions:?}");
    thread::scope(|scope| {
        for format in Format::ALL {
            let (codec, images) = (&codec, &images);
            scope.spawn(move || {
                let fx = Fixture::new();
                for (name, bytes) in images {
                    fx.write(name, bytes);
                }
                assert_eq!(fx.scan(), (images.len() as u64, 0, 0));
                let specification = fx.specification(format, &images.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>());
                let told = fx.converted(codec, &specification);
                for ((source, original), (path, state, _)) in images.iter().zip(&told.outputs) {
                    let in_place = source == path;
                    assert_eq!(*state, if in_place { OutputState::Replaced } else { OutputState::Published }, "{source}");
                    let animated: Option<bool> =
                        fx.db.conn().query_row("SELECT source_animated FROM assets WHERE project_id = 20 AND relative_path = ?1", [path], |row| row.get(0)).unwrap();
                    let bytes = fx.read(path).unwrap();
                    let scanned = crate::scan::animation::inspect(
                        &mut std::io::Cursor::new(&bytes),
                        bytes.len() as u64,
                        format.extension(),
                        &|| false,
                    );
                    assert_eq!(animated, scanned.unwrap(), "{source} to {path}");
                    assert!(!matches!(format, Format::Gif | Format::Webp) || animated == Some(false));
                    assert!(in_place || &fx.read(source).unwrap() == original, "{source} is untouched");
                }
                assert_eq!(fx.scan(), (0, 0, 0), "{format:?}: a scan right after finds nothing to update");
                fx.clean();
                eprintln!("real adapter: {} sources to {}", images.len(), format.extension());
            });
        }
    });
    // A source that is no image fails the batch with the project as it was.
    let fx = Fixture::new();
    fx.write("a.png", &images.iter().find(|(name, _)| name.ends_with(".png")).unwrap().1);
    fx.write("b.png", b"no image");
    fx.scan();
    let before = fx.files();
    let why = fx.failed(&codec, &fx.specification(Format::Webp, &["a.png", "b.png"]));
    assert!(why.contains("source \"b.png\": codec convert_render: exited with status 1"), "{why}");
    assert_eq!(fx.files(), before);
    fx.idle();
}
