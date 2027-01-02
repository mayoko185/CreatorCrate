//! The native Convert and prompt edit against disposable storage, driven from
//! outside: not an operator interface, and nothing of the application starts
//! it. It lets a qualification convert, edit, scan and recover on storage no
//! unit test has, such as a network share, with this worker's own engine, write
//! owner and codec, while the application's sessions have no way to ask for a
//! native conversion or prompt edit.
//!
//! Each input line is a JSON object, and each is answered with one line before
//! the next is read:
//!
//! - `{ "scan": <project id> }`: scans the project.
//! - `{ "convert": <the specification of a Convert job> }`.
//! - `{ "edit": <the specification of a prompt edit> }`.
//! - `{ "check": <project id>, "directory": <its directory> }`: recovers what
//!   was interrupted in it.
//!
//! The answer says how the job ended, and of an operation what became of it. At
//! the end of the input the session retires, and the exit status says whether
//! everything was settled.

use std::io::{self, BufRead as _, BufReader, Read, Write as Output};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::generated::OutputResult;
use crate::generated::cleanup::Cleaned;
use crate::generated::registration::Settlement;
use crate::jobs::{Engine, GateView, JobState, Limits, Snapshot, SpecificationAuthority, Work};
use crate::persistence::Store;

use super::*;

const POLL: Duration = Duration::from_millis(1);
const RETIREMENT: Duration = Duration::from_secs(10);

/// What a conversion told as it ended.
struct Told(Value);

fn told(cleaned: &Cleaned) -> Value {
    let output = |output: &OutputResult| json!({ "path": output.path, "state": output.state.name(), "detail": output.detail });
    json!({
        "operation": cleaned.operation.as_str(),
        "registered": matches!(cleaned.registration, Settlement::Committed { .. }),
        "end": cleaned.end.name(),
        "detail": cleaned.end.detail(),
        "conditions": cleaned.conditions.iter().map(|condition| format!("{condition:?}")).collect::<Vec<_>>(),
        "outputs": cleaned.outputs.as_deref().unwrap_or_default().iter().map(output).collect::<Vec<_>>(),
    })
}

struct Session {
    engine: Engine,
    composition: Arc<Composition>,
    codec: Arc<Codec>,
    submissions: u64,
}

impl Session {
    fn submitted(&mut self) -> u64 {
        self.submissions += 1;
        self.submissions
    }

    /// The job as it is once `done` says so of it.
    fn wait(&self, id: u64, done: impl Fn(&Snapshot) -> bool) -> Result<Snapshot, String> {
        loop {
            let snapshot = self.engine.status(id).map_err(|error| format!("{error:?}"))?;
            if done(&snapshot) {
                return Ok(snapshot);
            }
            thread::sleep(POLL);
        }
    }

    fn end(&self, id: u64) -> Result<Snapshot, String> {
        self.wait(id, |snapshot| !matches!(snapshot.state, JobState::Queued | JobState::Running))
    }

    fn scan(&mut self, project: i64) -> Result<Value, String> {
        let asked = crate::scan::Asked { project, log: "activity", request: None, scheduled: None };
        let work = Work::Continuation(Box::new(crate::scan::Scanning::new(Arc::clone(&self.composition), asked)));
        let submission = self.submitted();
        let id = self.engine.submit(submission, &crate::scan::grant(project), work).map_err(|error| format!("{error:?}"))?.id;
        let ended = self.end(id)?;
        let summary = ended.result.as_ref().and_then(crate::scan::summary);
        Ok(json!({ "state": state(&ended.state), "told": summary }))
    }

    /// Runs the staging of `specification`, whose member `sources` names what it
    /// is of.
    fn run<W: super::Work>(
        &mut self,
        (specification, sources): (&Value, &str),
        staging: fn(Arc<Composition>, Arc<Codec>, String, Report) -> Staging<W>,
    ) -> Result<Value, String> {
        let grant = specification["scope"]["project_id"].to_string();
        let report: Report = Box::new(|execution, cleaned| {
            execution.retain(Arc::new(Told(told(&cleaned))));
            Ok(())
        });
        let staging = staging(Arc::clone(&self.composition), Arc::clone(&self.codec), grant.clone(), report);
        let submission = self.submitted();
        let work = Work::Continuation(Box::new(staging));
        let id = self.engine.submit_gated(submission, &grant, work).map_err(|error| format!("{error:?}"))?.id;
        let gated = self.wait(id, |snapshot| {
            matches!(snapshot.gate, Some(GateView::Waiting { .. })) || !matches!(snapshot.state, JobState::Queued | JobState::Running)
        })?;
        if let Some(GateView::Waiting { token, .. }) = gated.gate {
            let bytes = specification.to_string().into_bytes();
            let each = if matches!(specification["original_handling"].as_str(), Some("move" | "delete")) { 2 } else { 1 };
            let declared = Declared { bytes: bytes.len(), paths: specification[sources].as_array().map_or(0, Vec::len) * each };
            self.engine
                .proceed_admitted(id, &token, Some(declared), 0, &bytes, true, SpecificationAuthority::Unbound)
                .map_err(|error| format!("{error:?}"))?;
        }
        let ended = self.end(id)?;
        let told = ended.result.as_ref().and_then(|retained| retained.0.downcast_ref::<Told>()).map(|told| told.0.clone());
        Ok(json!({ "state": state(&ended.state), "told": told }))
    }

    fn check(&mut self, project: i64, directory: &str) -> Result<Value, String> {
        let job = json!({
            "kind": "recovery", "project": project.to_string(), "action": "check",
            "scope": { "project_id": project, "directory": directory, "archived": false },
        });
        let Value::Object(job) = job else { return Err("unreachable: an object".to_owned()) };
        let request = crate::recovery::job::parse(&job, &project.to_string(), &self.engine).map_err(|error| format!("{error:?}"))?;
        let work = Work::Recovery { composition: Arc::clone(&self.composition), request };
        let submission = self.submitted();
        let id = self.engine.submit(submission, &project.to_string(), work).map_err(|error| format!("{error:?}"))?.id;
        Ok(json!({ "state": state(&self.end(id)?.state) }))
    }

    fn answer(&mut self, line: &str) -> Result<Value, String> {
        let command: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
        if let Some(project) = command["scan"].as_i64() {
            return self.scan(project);
        }
        if let (Some(project), Some(directory)) = (command["check"].as_i64(), command["directory"].as_str()) {
            return self.check(project, directory);
        }
        if command["convert"].is_object() {
            return self.run((&command["convert"], "conversions"), Converting::new);
        }
        if command["edit"].is_object() {
            return self.run((&command["edit"], "edits"), prompts::EditingPrompts::new);
        }
        Err("one of scan, convert, edit and check is asked for".to_owned())
    }
}

fn state(state: &JobState) -> Value {
    match state {
        JobState::Failed(why) => json!({ "failed": why }),
        other => json!(format!("{other:?}").to_lowercase()),
    }
}

/// Answers the commands of `input` for the database at `database`, whose
/// generation is `generation`, with projects beneath `projects` and private
/// directories beneath `native`, and the codec adapter `adapter` run by `node`.
pub(crate) fn qualify(
    (database, generation): (&Path, &str),
    (projects, native): (&Path, &Path),
    (node, adapter): (&Path, &Path),
    input: impl Read,
    out: &mut impl Output,
) -> io::Result<u8> {
    let store = Store::open_expecting(database, generation).map_err(|error| io::Error::other(error.to_string()))?;
    let composition = Composition::open(database, generation, projects, native, "projects")?.with_dispositions(generated::disposition);
    let engine = Engine::new(Limits::qualification_of_projects())?;
    engine.start_writer_returning(store).map_err(|(error, _)| error)?;
    let codec = Arc::new(Codec::node(node, adapter, Some(Codec::QUALIFICATION_DEADLINE))?);
    let mut session = Session { engine, composition: Arc::new(composition), codec, submissions: 0 };
    for line in BufReader::new(input).lines() {
        let answer = session.answer(&line?).unwrap_or_else(|error| json!({ "refused": error }));
        writeln!(out, "{answer}")?;
        out.flush()?;
    }
    session.engine.retire();
    Ok(u8::from(!session.engine.join_by(Instant::now() + RETIREMENT).settled()))
}
