//! The resumable Archive staging (`crate::archive::resumable`) on the
//! permanent engine: actual specifications through the gate, the session's
//! write owner on a real SQLite database, the operation's private directory
//! and staging workspaces on the filesystem, and the codec process
//! supervision with stand-in codecs (and the real codec adapter when the
//! environment names it). Its successor here is a test continuation that
//! inspects the owned staging result it receives and disposes of it as the
//! test directs; it publishes and registers nothing.

use std::sync::mpsc::{self, Receiver, Sender};

use super::*;
use crate::archive::resumable::{StageArchives, Staged, StagedOutput, Successor};
use crate::durable::ItemSpec;
use crate::filesystem::workspace::FsErrorKind;
use crate::generated::{Destination, Incumbent};
use crate::jobs::resources::{Capacities, Capacity, Ledger};
use crate::jobs::{Class, Completion, Continuation, Execution, Identity, Need, Next, Resource};

fn staging_limits(execution_threads: usize) -> EngineLimits {
    EngineLimits {
        execution_threads,
        waiting_jobs: 16,
        retained_terminal: 100,
        terminal_retention: Duration::from_secs(300),
        codec_slots: 1,
        specification_bytes: 1 << 20,
        affected_paths: 100,
        // The live chain is admitted result-bearing here (D3-DEC06).
        result_slots: 4,
    }
}

/// An engine with its write owner on the fixture's database.
fn staging_engine(fx: &Staging7, execution_threads: usize) -> Arc<Engine> {
    started(fx, Engine::new(staging_limits(execution_threads)).unwrap())
}

fn started(fx: &Staging7, engine: Engine) -> Arc<Engine> {
    engine.start_writer(&fx.scratch.path.join("app.db"), GENERATION).unwrap();
    Arc::new(engine)
}

/// What the successor observed of one staged archive, read through its own
/// held workspace.
#[derive(Debug)]
struct Observed {
    path: String,
    container: Container,
    entries: usize,
    workspace: String,
    stage: String,
    len: u64,
    sha256: [u8; 32],
    bytes: Vec<u8>,
    destination: Destination,
}

/// What the successor received.
#[derive(Debug)]
struct Received {
    kind: &'static str,
    operation: String,
    generation: String,
    /// Whether the operation is owned through the job's authority, and
    /// whether that authority also covers another operation.
    owned: (bool, bool),
    /// Whether an empty intent is refused, and for the staged archives
    /// their intent is accepted once and refused when given again.
    intent: (bool, Option<(bool, bool)>),
    outputs: Vec<Result<Observed, (String, Option<FsErrorKind>, String)>>,
    items: usize,
    request: Need,
    outcomes: Need,
    specification: Need,
    specification_bytes: u64,
    codecs: Need,
    specifications: Need,
    /// What the execution structure handed on held, and what the shared
    /// formula sizes for the outputs received.
    structure: Need,
    expected_structure: u64,
    structures: Need,
}

/// The execution structure the shared formula sizes for `staged`: what the
/// adapter reserves, where every planned output's staging went as its
/// destination's validation found it.
fn structure_of(staged: &Staged) -> u64 {
    let request = &staged.specification.get().request;
    let planned = request
        .staging
        .plans
        .iter()
        .zip(&request.publications)
        .zip(&staged.outputs)
        .map(|((plan, publication), output)| crate::generated::resumable::Planned {
            path: plan.path.len(),
            context: publication.context_bytes(),
            items: match output {
                Ok(output) if matches!(output.destination, Destination::Incumbent(_)) => 2,
                Ok(_) => 1,
                Err(_) => 0,
            },
        });
    crate::generated::resumable::structure_bytes::<crate::archive::CreateRequest>(
        planned,
        request.registration.as_str().len(),
    )
}

/// How the successor disposes of what it received.
#[derive(Clone, Copy, Debug)]
enum Disposal {
    /// Removes every staging workspace, as the operation's own disposal
    /// would; the record stays `preparing`.
    Remove,
    /// Leaves every staged file where it is, as a worker that is lost after
    /// staging does, and releases everything held in memory.
    Lose,
}

struct Consumer {
    staged: Option<Staged>,
    ledger: Arc<Ledger>,
    received: Sender<Received>,
    disposal: Receiver<Disposal>,
}

fn consumer(ledger: &Arc<Ledger>, received: Sender<Received>, disposal: Receiver<Disposal>) -> Successor {
    let ledger = Arc::clone(ledger);
    Box::new(move |staged| {
        Box::new(Consumer {
            staged: Some(staged),
            ledger,
            received,
            disposal,
        })
    })
}

impl Continuation for Consumer {
    fn kind(&self) -> &'static str {
        "archive_staged"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn resume(mut self: Box<Self>, _: &Execution<'_>, completion: Completion) -> Next {
        if !matches!(completion, Completion::Resumed) {
            return Next::Done(Err(format!("the successor resumed with {completion:?}")));
        }
        let Some(mut staged) = self.staged.take() else {
            return Next::Done(Err("nothing was staged".to_owned()));
        };
        let Some(area) = staged.operation.area() else {
            return Next::Done(Err("the operation holds no directory".to_owned()));
        };
        let mut observed = Vec::new();
        let mut kept = Vec::new();
        for output in staged.outputs.drain(..) {
            match output {
                Ok(StagedOutput {
                    path,
                    container,
                    entries,
                    workspace,
                    stage,
                    sha256,
                    destination,
                }) => {
                    let name = workspace.name().to_owned();
                    let attached = workspace.attach(area).expect("the staging workspace is the operation's");
                    let mut bytes = Vec::new();
                    attached
                        .open_stage(&stage)
                        .unwrap()
                        .into_std()
                        .read_to_end(&mut bytes)
                        .unwrap();
                    let workspace = attached
                        .hold_expendable()
                        .unwrap_or_else(|_| panic!("the staging workspace could not be held again"));
                    observed.push(Ok(Observed {
                        path: path.clone(),
                        container,
                        entries,
                        workspace: name,
                        stage: stage.name().to_owned(),
                        len: stage.len(),
                        sha256,
                        bytes,
                        destination,
                    }));
                    kept.push(Ok(StagedOutput {
                        path,
                        container,
                        entries,
                        workspace,
                        stage,
                        sha256,
                        destination,
                    }));
                }
                Err(unstaged) => {
                    observed.push(Err((unstaged.path.clone(), unstaged.reason, unstaged.detail.clone())));
                    kept.push(Err(unstaged));
                }
            }
        }
        staged.outputs = kept;
        let expected_structure = structure_of(&staged);
        let operation = staged.operation.id().as_str().to_owned();
        let generation = staged.operation.generation().to_owned();
        let owned = (
            staged.operation.owns(&generation, &operation),
            staged.operation.owns(&generation, "0123456789abcdef0123456789abcdef"),
        );
        // The intent the publication would give, without registration
        // contexts: the operation accepts it once before it begins.
        let item = |effect, path: &str| ItemSpec {
            effect,
            path: path.to_owned(),
            source_path: None,
            registration_context: None,
        };
        let destinations: Vec<(String, bool)> = staged
            .outputs
            .iter()
            .flatten()
            .map(|output| (output.path.clone(), matches!(output.destination, Destination::Incumbent(_))))
            .collect();
        let items = || -> Vec<ItemSpec> {
            destinations
                .iter()
                .flat_map(|(path, incumbent)| match incumbent {
                    false => vec![item(Effect::Publish, path)],
                    true => vec![item(Effect::Capture, path), item(Effect::Replace, path)],
                })
                .collect()
        };
        let empty = staged.operation.intend(Vec::new()).is_err();
        let intent = (!destinations.is_empty()).then(|| {
            let accepted = staged.operation.intend(items()).is_ok();
            (accepted, staged.operation.intend(items()).is_err())
        });
        let received = Received {
            kind: staged.kind.operation,
            operation,
            generation,
            owned,
            intent: (empty, intent),
            outputs: observed,
            items: staged.items,
            request: staged.request.holds(Resource::DatabaseRequests),
            outcomes: staged.outcomes.holds(Resource::Outcomes),
            specification: staged.specification.holds(),
            specification_bytes: staged.specification.bytes(),
            codecs: self.ledger.in_use(Resource::Codecs),
            specifications: self.ledger.in_use(Resource::Specifications),
            structure: staged.structure.holds(Resource::Structures),
            expected_structure,
            structures: self.ledger.in_use(Resource::Structures),
        };
        self.received.send(received).unwrap();
        let disposal = self.disposal.recv_timeout(WAIT).unwrap_or(Disposal::Remove);
        let area = staged.operation.area().expect("the operation holds its directory");
        for output in staged.outputs.drain(..).flatten() {
            match disposal {
                Disposal::Remove => output
                    .workspace
                    .attach(area)
                    .expect("the staging workspace is the operation's")
                    .remove()
                    .unwrap(),
                Disposal::Lose => std::mem::forget(output.workspace),
            }
        }
        drop(staged);
        Next::Done(Ok(()))
    }
}

/// Submits the resumable staging of project 7 handing its result to
/// `successor`, and authorizes `specification` at its gate.
fn submit_resumable(
    engine: &Engine,
    fx: &Staging7,
    codec: &Arc<Codec>,
    submission: u64,
    specification: &[u8],
    successor: Successor,
) -> u64 {
    submit_staging(engine, fx, codec, submission, specification, successor, false)
}

/// [`submit_resumable`], the job admitted bearing an owned result
/// (`Engine::submit_result_bearing`), as a live generated composition
/// admits it.
fn submit_owning(
    engine: &Engine,
    fx: &Staging7,
    codec: &Arc<Codec>,
    submission: u64,
    specification: &[u8],
    successor: Successor,
) -> u64 {
    submit_staging(engine, fx, codec, submission, specification, successor, true)
}

fn submit_staging(
    engine: &Engine,
    fx: &Staging7,
    codec: &Arc<Codec>,
    submission: u64,
    specification: &[u8],
    successor: Successor,
    owned: bool,
) -> u64 {
    let work = Work::Continuation(Box::new(StageArchives::new(
        Arc::clone(&fx.composition),
        Arc::clone(codec),
        "7".to_owned(),
        successor,
    )));
    let id = if owned {
        engine.submit_result_bearing(submission, "7", work).unwrap().id
    } else {
        engine.submit_gated(submission, "7", work).unwrap().id
    };
    let token = waiting_token(engine, id);
    let declared = Declared {
        bytes: specification.len(),
        paths: 2,
    };
    engine
        .proceed(id, &token, Some(declared), 0, specification, true)
        .unwrap();
    id
}

/// The one reader of job `id`'s sealed owned result.
fn owned_reader(engine: &Engine, id: u64) -> crate::jobs::ResultReader {
    let (result, view) = engine.result_status(id).unwrap().expect("the job bears an owned result");
    assert_eq!(view, crate::jobs::OwnedView::Available);
    engine.read_result(id, result).unwrap()
}

/// Acknowledges job `id`'s owned result as consumed.
fn acknowledge(engine: &Engine, id: u64) {
    let (result, _) = engine.result_status(id).unwrap().expect("the job bears an owned result");
    let released = crate::jobs::Released::Acknowledged;
    assert_eq!(engine.release_result(id, result, released), Ok(released));
}

fn wait_for(engine: &Engine, id: u64, expected: JobState) -> Snapshot {
    let deadline = Instant::now() + WAIT;
    loop {
        let snapshot = engine.status(id).unwrap();
        if snapshot.state == expected {
            return snapshot;
        }
        assert!(Instant::now() < deadline, "job {id} is {:?}, never {expected:?}", snapshot.state);
        thread::sleep(Duration::from_millis(2));
    }
}

/// The operation directory's entries, beneath the native area.
fn operation_entries(fx: &Staging7, operation: &str) -> Vec<String> {
    files(&fx.scratch.path.join("native").join(format!("op-{operation}")))
        .into_iter()
        .map(|(path, _)| path)
        .collect()
}

fn assert_nothing_reserved(engine: &Engine) {
    for resource in Resource::ALL {
        assert_eq!(engine.resources().in_use(resource), Need::default(), "{}", resource.name());
    }
}

/// The two plans of the synchronous staging tests, the 7z replacing the
/// generated archive the application recorded at its destination.
fn plans_with_incumbent(fx: &Staging7) -> (Vec<u8>, Value) {
    fx.write("set_webp_q90.7z", b"the archive CreatorCrate published");
    let incumbent = incumbent(fx, "set_webp_q90.7z");
    let mut plans = two_plans();
    plans[1]["incumbent"] = incumbent.clone();
    (create_specification(plans), incumbent)
}

/// The staging runs as continuation steps and hands its successor an owned
/// result: the operation prepared through the write owner and owned by the
/// job, its marker-bound private directory held, one held staging workspace
/// per archive with the completed stage of exactly the archive's bytes, its
/// length and the SHA-256 of those bytes, how its destination is published
/// to, the validated specification with exactly its measured capacity, and
/// the settlement capacity of exactly the items to record. Members, names,
/// order and codec runs are those of the synchronous staging; no codec unit
/// is held, and nothing is published or registered.
#[test]
fn the_resumable_staging_hands_over_an_owned_result_and_publishes_nothing() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let (specification, incumbent) = plans_with_incumbent(&fx);
    let before = files(&fx.project());
    let engine = staging_engine(&fx, 2);
    let (received_tx, received) = mpsc::channel();
    let (dispose, disposal) = mpsc::channel();
    let id = submit_resumable(
        &engine,
        &fx,
        &codec,
        1,
        &specification,
        consumer(engine.resources(), received_tx, disposal),
    );
    let received = received.recv_timeout(WAIT).unwrap();

    assert_eq!(fx.calls(), two_plan_calls(&members), "the synchronous staging's codec runs");
    assert_eq!(received.outputs.len(), 2);
    let expected = [
        ("out/set_jpg_q80.cbz", Container::Cbz, "archive-0.cbz", Destination::Free),
        (
            "set_webp_q90.7z",
            Container::SevenZip,
            "archive-1.7z",
            Destination::Incumbent(Incumbent::parse(&incumbent).unwrap()),
        ),
    ];
    let mut workspaces = Vec::new();
    for ((output, (path, kind, stage, destination)), members) in
        received.outputs.iter().zip(expected).zip(&members)
    {
        let output = output.as_ref().unwrap();
        assert_eq!(
            (output.path.as_str(), output.container, output.stage.as_str(), output.destination),
            (path, kind, stage, destination)
        );
        assert_eq!(output.entries, members.len());
        // The stand-in encoder copies its input: the staged bytes are the
        // rendered members in order, then the manifest, as synchronously.
        assert_eq!(output.bytes, container(members), "{path}");
        assert_eq!(output.len, output.bytes.len() as u64);
        assert_eq!(output.sha256[..], Sha256::digest(&output.bytes)[..]);
        assert!(output.workspace.starts_with("work-"), "{}", output.workspace);
        workspaces.push(output.workspace.clone());
    }
    assert_ne!(workspaces[0], workspaces[1]);
    // The prepared operation, owned through the job's own authority for
    // exactly this operation, accepts its intent once before it begins.
    assert_eq!(received.kind, "archive_create");
    assert_eq!(received.generation, GENERATION);
    assert_eq!(received.owned, (true, false));
    assert_eq!(received.intent, (true, Some((true, true))));
    // One publication, and the incumbent's capture and replacement.
    assert_eq!(received.items, 3);
    assert_eq!(received.outcomes, Need::new(3, 3 * crate::durable::RECORDED_ITEM_BYTES));
    assert_eq!(received.request, Need::count(1));
    assert_eq!(received.specification, Need::new(1, received.specification_bytes));
    // The specification capacity holds the validated specification alone;
    // the execution structure of the two plans, reserved with the
    // settlement capacity, is of its own resource (D2-RES01).
    assert!(received.expected_structure > 0);
    assert_eq!(received.structure, Need::new(0, received.expected_structure));
    assert_eq!(received.structures, received.structure);
    assert_eq!(received.specifications, Need::new(1, received.specification_bytes));
    assert_eq!(received.codecs, Need::default());

    // While the successor holds the result: the operation is recorded
    // `preparing` and owned by the job, its directory holds its marker and
    // the two staging workspaces with their archives, and nothing public or
    // registered changed.
    assert!(engine.owned_operations(GENERATION).contains(&received.operation));
    assert_eq!(fx.operations(), [("preparing".to_owned(), None)]);
    let mut expected_entries = vec![
        ".creatorcrate-operation".to_owned(),
        format!("{}/archive-0.cbz", workspaces[0]),
        format!("{}/archive-1.7z", workspaces[1]),
    ];
    expected_entries.sort();
    assert_eq!(operation_entries(&fx, &received.operation), expected_entries);
    assert_eq!(files(&fx.project()), before);
    let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM generated_artifacts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0);
    assert!(fx.store().items(&fx.operation()).unwrap().is_empty());

    dispose.send(Disposal::Remove).unwrap();
    let done = wait_for(&engine, id, JobState::Succeeded);
    assert_eq!((done.progress.completed, done.progress.total), (6, 6));
    assert_eq!(operation_entries(&fx, &received.operation), [".creatorcrate-operation"]);
    assert!(engine.owned_operations(GENERATION).is_empty());
    assert_nothing_reserved(&engine);
    // The preparation is left to recovery, which clears it.
    let check = recovery_check(&fx, &engine, 2);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("abandoned".to_owned()))]);
    assert!(fx.native().is_empty());
    assert_eq!(files(&fx.project()), before);
    assert!(engine.join().settled());
}

/// A second project beside project 7, with the sources of [`sources`].
fn project_8(fx: &Staging7) {
    let root = fx.scratch.path.join("projects/8-q");
    for (path, bytes) in [("pages/b.png", pattern(2 * CHUNK_BYTES + 17)), ("pages/a.BMP", b"BM small".to_vec())] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
}

/// A stand-in codec whose renderer appends `tag` to the shared order log,
/// counts the codec runs under way in the shared `active` directory, and
/// holds until `release` exists; the encoders copy and `zip_inspect` lists
/// `listing`.
fn counting_codec(fx: &Staging7, tag: &str, release: &Path, listing: &str) -> Arc<Codec> {
    let path = |name: &str| quote(&fx.scratch.path.join(name).display().to_string());
    let counted = |body: &str| {
        format!(
            "mkdir -p {active}; : > {active}/$$; ls {active} | wc -l >> {counts}; {body}; rm -f {active}/$$",
            active = path("active"),
            counts = path("counts"),
        )
    };
    let render = counted(&format!(
        "echo {tag} >> {order}; while [ ! -e {release} ]; do sleep 0.01; done; cat",
        order = path("order"),
        release = quote(&release.display().to_string()),
    ));
    Arc::new(script(
        &format!(
            "case \"$1\" in archive_render) {render} ;; zip_encode|sevenzip_encode) {} ;; zip_inspect) printf '%s' {} ;; *) exit 64 ;; esac",
            counted("cat"),
            quote(listing)
        ),
        Duration::from_secs(30),
    ))
}

/// The one codec capacity is shared by the synchronous Archive body and the
/// resumable staging: never more codec runs at once than its slots. The
/// resumable staging waits for its unit without a worker, so an unrelated
/// job runs meanwhile; once the unit returns it is served before a later
/// request of the synchronous body, and every unit returns when its codec
/// run ends.
#[test]
fn the_resumable_staging_shares_the_one_codec_capacity_without_holding_a_worker() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    project_8(&fx);
    let members = two_plan_members(&sources);
    let release = fx.scratch.path.join("release");
    let synchronous = counting_codec(&fx, "S", &release, &listing(&members[0]));
    let resumable = counting_codec(&fx, "R", &release, &listing(&members[0]));
    let engine = staging_engine(&fx, 2);

    // A synchronous Archive staging of project 8 renders first and holds the
    // one unit until released.
    let first_plan = json!([two_plans()[0].clone()]);
    let other = specification(8, "8-q", false, first_plan);
    let synchronous_id = engine
        .submit(1, "8", fx.synchronous(&synchronous, other, "8"))
        .unwrap()
        .id;
    wait_until("the synchronous body holds the codec unit", || engine.summary().codec == 1);

    let (received_tx, received) = mpsc::channel();
    let (dispose, disposal) = mpsc::channel();
    let id = submit_resumable(
        &engine,
        &fx,
        &resumable,
        2,
        &create_specification(two_plans()),
        consumer(engine.resources(), received_tx, disposal),
    );
    // Prepared and framed, it waits for the unit in its record, holding no
    // worker: an unrelated job runs on the other worker meanwhile.
    wait_until("the staging waits for a codec unit", || engine.continuations() == (1, 0, 1, 1));
    assert_eq!(fx.operations().len(), 1);
    let (started_tx, started) = mpsc::channel();
    let unrelated = engine
        .submit(
            3,
            "u",
            Work::Test(Box::new(move |_| {
                started_tx.send(()).unwrap();
                Ok(())
            })),
        )
        .unwrap()
        .id;
    started.recv_timeout(WAIT).unwrap();
    wait_for(&engine, unrelated, JobState::Succeeded);
    assert_eq!(engine.summary().codec, 1);
    assert_eq!(engine.resources().in_use(Resource::Codecs), Need::count(1));
    assert_eq!(engine.workers(), (2, 2, 2));

    std::fs::write(&release, b"").unwrap();
    let received = received.recv_timeout(WAIT).unwrap();
    assert!(received.outputs.iter().all(Result::is_ok), "{received:?}");
    assert_eq!(received.codecs, Need::default());
    wait_for(&engine, synchronous_id, JobState::Succeeded);
    dispose.send(Disposal::Remove).unwrap();
    wait_for(&engine, id, JobState::Succeeded);

    // The staging's first render was served before the synchronous body's
    // second, which asked after it.
    let order = std::fs::read_to_string(fx.scratch.path.join("order")).unwrap();
    let order: Vec<&str> = order.lines().collect();
    assert_eq!(&order[..2], ["S", "R"], "{order:?}");
    assert_eq!(order.iter().filter(|tag| **tag == "S").count(), 2);
    assert_eq!(order.iter().filter(|tag| **tag == "R").count(), 4);
    // Never more than the one slot's codec run at once.
    let counts = std::fs::read_to_string(fx.scratch.path.join("counts")).unwrap();
    let counts: Vec<u32> = counts.lines().map(|count| count.trim().parse().unwrap()).collect();
    assert!(counts.len() >= 9, "{counts:?}");
    assert_eq!(counts.iter().max(), Some(&1), "{counts:?}");
    assert_eq!(engine.summary().codec, 0);
    assert_nothing_reserved(&engine);
    assert!(engine.join().settled());
}

/// A stop ends the staging wherever it is observed: while it waits for a
/// codec unit, or while its codec run executes, which the codec supervision
/// ends, and whose unit returns only once the run has ended. Its staging
/// workspaces are removed, nothing is published, the operation's record
/// stays `preparing` for recovery, which clears it, and every reservation
/// is released.
#[test]
fn a_stop_removes_the_staging_and_leaves_the_preparation_to_recovery() {
    for running in [false, true] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let release = fx.scratch.path.join("release");
        let codec = counting_codec(&fx, "R", &release, &listing(&members[0]));
        let before = files(&fx.project());
        let engine = staging_engine(&fx, 2);
        let held = (!running).then(|| {
            engine
                .resources()
                .reserve(Class::Ordinary, &[(Resource::Codecs, Need::count(1))])
                .unwrap()
        });
        let (received_tx, received) = mpsc::channel();
        let (_dispose, disposal) = mpsc::channel();
        let id = submit_resumable(
            &engine,
            &fx,
            &codec,
            1,
            &create_specification(two_plans()),
            consumer(engine.resources(), received_tx, disposal),
        );
        if running {
            wait_until("the render runs", || engine.summary().codec == 1);
        } else {
            wait_until("the staging waits for a codec unit", || engine.continuations().0 == 1);
        }
        let operation = fx.operation();
        // The marker, and the one staging workspace with what was framed (and
        // rendered) so far.
        let entries = operation_entries(&fx, operation.as_str());
        let workspace = entries[1].split('/').next().unwrap().to_owned();
        assert!(
            entries[0] == ".creatorcrate-operation"
                && entries.len() >= 2
                && entries[1..].iter().all(|entry| entry.starts_with(&format!("{workspace}/"))),
            "{entries:?}"
        );
        engine.cancel(id).unwrap();
        let done = wait_for(&engine, id, JobState::Cancelled);
        assert!(received.try_recv().is_err(), "{done:?}");
        assert_eq!(engine.summary().codec, usize::from(!running));
        drop(held);
        assert_eq!(operation_entries(&fx, operation.as_str()), [".creatorcrate-operation"]);
        assert_eq!(fx.operations(), [("preparing".to_owned(), None)]);
        assert_eq!(files(&fx.project()), before);
        assert_nothing_reserved(&engine);
        let check = recovery_check(&fx, &engine, 2);
        assert_eq!(check.state, JobState::Succeeded, "{check:?}");
        assert_eq!(fx.operations(), [("settled".to_owned(), Some("abandoned".to_owned()))]);
        assert!(fx.native().is_empty(), "running {running}");
        assert!(engine.join().settled());
    }
}

/// A worker lost once staging completed leaves the staged archives and
/// their workspaces in the marker-bound operation directory of a
/// `preparing` record, and nothing else: no workspace outside it, nothing
/// public. Recovery's preparation pass clears all of it.
#[test]
fn an_interrupted_staging_leaves_only_what_recovery_clears() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let before = files(&fx.project());
    let engine = staging_engine(&fx, 2);
    let (received_tx, received) = mpsc::channel();
    let (dispose, disposal) = mpsc::channel();
    let id = submit_resumable(
        &engine,
        &fx,
        &codec,
        1,
        &create_specification(two_plans()),
        consumer(engine.resources(), received_tx, disposal),
    );
    let received = received.recv_timeout(WAIT).unwrap();
    dispose.send(Disposal::Lose).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    let left = operation_entries(&fx, &received.operation);
    assert_eq!(left.len(), 3, "{left:?}");
    assert_eq!(fx.native(), [format!("op-{}", received.operation)]);
    assert_eq!(fx.operations(), [("preparing".to_owned(), None)]);
    assert_eq!(files(&fx.project()), before);
    let check = recovery_check(&fx, &engine, 2);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert_eq!(fx.operations(), [("settled".to_owned(), Some("abandoned".to_owned()))]);
    assert!(fx.native().is_empty());
    assert!(engine.join().settled());
}

/// A plan whose destination is refused is not rendered, and one whose
/// rendering fails is that archive's failure alone, its staging removed:
/// both reach the successor with their reason, the outcome capacity is that
/// of the archives staged, and the codec unit returns after the failed run.
#[test]
fn refused_and_failed_plans_are_their_own_and_return_their_codec_unit() {
    let fx = Staging7::new();
    let _ = sources(&fx);
    fx.write("set_webp_q90.7z", b"not authorized");
    let codec = fx.codec("echo 'decoder exploded' >&2; exit 3", "cat", "");
    let engine = staging_engine(&fx, 2);
    let (received_tx, received) = mpsc::channel();
    let (dispose, disposal) = mpsc::channel();
    let id = submit_resumable(
        &engine,
        &fx,
        &codec,
        1,
        &create_specification(two_plans()),
        consumer(engine.resources(), received_tx, disposal),
    );
    let received = received.recv_timeout(WAIT).unwrap();
    let Err((path, reason, detail)) = &received.outputs[0] else {
        panic!("{received:?}")
    };
    assert_eq!((path.as_str(), *reason), ("out/set_jpg_q80.cbz", None));
    assert!(detail.contains("decoder exploded"), "{detail}");
    let Err((path, reason, _)) = &received.outputs[1] else {
        panic!("{received:?}")
    };
    assert_eq!((path.as_str(), *reason), ("set_webp_q90.7z", Some(FsErrorKind::Occupied)));
    // One render ran and failed; the refused plan was never rendered.
    assert_eq!(fx.calls(), ["archive_render"]);
    assert_eq!(received.items, 0);
    assert_eq!(received.intent, (true, None));
    // Nothing staged, yet one outcome stays for the cleanup's settlement.
    assert_eq!(received.outcomes, Need::new(1, crate::durable::RECORDED_ITEM_BYTES));
    assert_eq!(received.codecs, Need::default());
    assert_eq!(operation_entries(&fx, &received.operation), [".creatorcrate-operation"]);
    dispose.send(Disposal::Remove).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert_nothing_reserved(&engine);
    assert!(engine.join().settled());
}

/// Every ordinary database request unit of a staging engine of
/// `execution_threads`, reserved elsewhere: the settlement capacity a
/// staging waits for at its execution boundary is then unavailable.
fn every_request(engine: &Engine, execution_threads: usize) -> crate::jobs::Reservation {
    let capacity = crate::jobs::capacities(&staging_limits(execution_threads)).get(Resource::DatabaseRequests);
    engine
        .resources()
        .reserve(
            Class::Ordinary,
            &[(Resource::DatabaseRequests, Need::count(capacity.total.count - capacity.protected.count))],
        )
        .unwrap()
}

/// EA-02-WP2 A, B, C, F, N: the staging takes no project grant. Selected
/// and authorized while a granted synchronous staging of its project runs,
/// it decodes its specification and then waits for its settlement capacity
/// with its project's exact authority, having observed nothing: no
/// operation recorded, no private directory, no codec run, no destination
/// looked up. The granted job completes meanwhile. A destination occupied
/// while it waited is refused once it is granted, since the destinations
/// are validated only under the authority; the capacity is reduced to the
/// one staged output. The authority is held until the job settles, so a
/// granted job of the project waits for it, then runs.
#[test]
fn a_phased_staging_observes_nothing_until_its_capacity_and_authority_are_granted_together() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let release = fx.scratch.path.join("release");
    let blocking = counting_codec(&fx, "S", &release, &listing(&members[0]));
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let engine = staging_engine(&fx, 3);
    let first_plan = json!([two_plans()[0].clone()]);
    let granted = engine
        .submit(1, "7", fx.synchronous(&blocking, specification(7, "7-p", false, first_plan), "7"))
        .unwrap()
        .id;
    wait_until("the granted staging renders", || engine.summary().codec == 1);
    let held = every_request(&engine, 3);
    let (received_tx, received) = mpsc::channel();
    let (dispose, disposal) = mpsc::channel();
    let id = submit_resumable(
        &engine,
        &fx,
        &codec,
        2,
        &create_specification(two_plans()),
        consumer(engine.resources(), received_tx, disposal),
    );
    wait_until("the staging waits at its execution boundary", || engine.continuations().0 == 1);
    assert_eq!(engine.authority(id), Some((false, Some(false))));
    assert_eq!(engine.authority(granted), Some((true, None)));
    assert!(fx.operations().is_empty(), "nothing recorded");
    // The granted body's own workspaces are there; no operation directory.
    assert!(fx.native().iter().all(|name| !name.starts_with("op-")), "{:?}", fx.native());
    assert!(fx.calls().is_empty(), "no codec run of its own");
    assert_eq!(engine.resources().in_use(Resource::Codecs), Need::count(1), "the granted job's unit");
    // While it waits: its first destination, free when it was planned, is
    // occupied; and its project's granted job completes.
    fx.write("out/set_jpg_q80.cbz", b"another archive");
    std::fs::write(&release, b"").unwrap();
    wait_for(&engine, granted, JobState::Succeeded);
    thread::sleep(Duration::from_millis(40));
    assert!(received.try_recv().is_err(), "still waiting for its capacity");
    drop(held);
    let received = received.recv_timeout(WAIT).unwrap();
    let Err((path, reason, _)) = &received.outputs[0] else {
        panic!("{received:?}")
    };
    assert_eq!((path.as_str(), *reason), ("out/set_jpg_q80.cbz", Some(FsErrorKind::Occupied)));
    assert!(received.outputs[1].is_ok(), "{received:?}");
    assert_eq!(received.items, 1);
    assert_eq!(received.outcomes, Need::new(1, crate::durable::RECORDED_ITEM_BYTES));
    assert_eq!(received.structure, Need::new(0, received.expected_structure), "reduced to the staged output");
    assert_eq!(received.structures, received.structure);
    // The authority is held until the job settles.
    assert_eq!(engine.authority(id), Some((false, Some(true))));
    let (started_tx, started) = mpsc::channel();
    let later = engine
        .submit(
            3,
            "7",
            Work::Test(Box::new(move |_| {
                started_tx.send(()).unwrap();
                Ok(())
            })),
        )
        .unwrap()
        .id;
    thread::sleep(Duration::from_millis(40));
    assert_eq!(engine.status(later).unwrap().state, JobState::Queued);
    dispose.send(Disposal::Remove).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    started.recv_timeout(WAIT).unwrap();
    wait_for(&engine, later, JobState::Succeeded);
    assert_eq!(engine.authority(id), Some((false, Some(false))));
    assert_nothing_reserved(&engine);
    assert!(engine.join().settled());
}

/// EA-02-WP2 F and EA-02-WP2-R1 M1: facts that change while the staging
/// waits are found under its claims, never assumed from its specification:
/// a removed source fails only the archive that reads it; a project
/// directory gone from disk, or a project the catalogue archived, removed or
/// gave another directory while it waited, ends the job as stale
/// authorization before anything is recorded, staged or created.
#[test]
fn facts_changed_while_a_staging_waits_are_found_under_its_authority() {
    for change in ["source", "project", "archived", "status", "directory", "removed"] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let engine = staging_engine(&fx, 2);
        let held = every_request(&engine, 2);
        let (received_tx, received) = mpsc::channel();
        let (dispose, disposal) = mpsc::channel();
        let id = submit_resumable(
            &engine,
            &fx,
            &codec,
            1,
            &create_specification(two_plans()),
            consumer(engine.resources(), received_tx, disposal),
        );
        wait_until("the staging waits at its execution boundary", || engine.continuations().0 == 1);
        let catalogue = |sql: &str| {
            rusqlite::Connection::open(fx.scratch.path.join("app.db"))
                .unwrap()
                .execute_batch(sql)
                .unwrap()
        };
        match change {
            "source" => std::fs::remove_file(fx.project().join("c.gif")).unwrap(),
            "project" => std::fs::rename(fx.project(), fx.scratch.path.join("projects/7-moved")).unwrap(),
            "archived" => catalogue("UPDATE projects SET archived_at = datetime('now') WHERE id = 7"),
            "status" => catalogue("UPDATE projects SET status = 'archived' WHERE id = 7"),
            "directory" => catalogue("UPDATE projects SET project_dir = '7-renamed' WHERE id = 7"),
            _ => catalogue("DELETE FROM projects WHERE id = 7"),
        }
        drop(held);
        if change == "source" {
            let received = received.recv_timeout(WAIT).unwrap();
            assert!(received.outputs[0].is_ok(), "{received:?}");
            let Err((path, _, _)) = &received.outputs[1] else {
                panic!("{received:?}")
            };
            assert_eq!(path, "set_webp_q90.7z");
            dispose.send(Disposal::Remove).unwrap();
            wait_for(&engine, id, JobState::Succeeded);
        } else {
            let JobState::Failed(why) = terminal_state(&engine, id) else {
                panic!("the job did not fail")
            };
            let expected = match change {
                "project" => "project directory",
                "archived" | "status" => "stale authorization: the project is archived",
                "directory" => "stale authorization: the project's directory is no longer",
                _ => "stale authorization: the project no longer exists",
            };
            assert!(why.contains(expected), "{change}: {why}");
            assert!(fx.calls().is_empty(), "{change}: nothing rendered: {:?}", fx.calls());
            assert!(received.try_recv().is_err());
            assert!(fx.operations().is_empty(), "nothing recorded");
            assert!(fx.native().is_empty(), "nothing created");
        }
        assert_eq!(engine.authority(id), Some((false, Some(false))));
        assert_nothing_reserved(&engine);
        assert!(engine.join().settled());
    }
}

fn terminal_state(engine: &Engine, id: u64) -> JobState {
    let deadline = Instant::now() + WAIT;
    loop {
        let state = engine.status(id).unwrap().state;
        if !matches!(state, JobState::Queued | JobState::Running) {
            return state;
        }
        assert!(Instant::now() < deadline, "job {id} never settled");
        thread::sleep(Duration::from_millis(2));
    }
}

/// EA-02-WP2 D, E: two stagings of one project, with disjoint destinations
/// and a shared source, hold the project's exact authority at once,
/// whichever is submitted first: both operations are prepared while the
/// first codec run is still under way (under the project grant the second
/// could not even have been selected), both read the shared source, and both
/// stage their archive.
#[test]
fn two_stagings_of_one_project_progress_together_in_either_order() {
    for swapped in [false, true] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let release = fx.scratch.path.join("release");
        let codec = counting_codec(&fx, "R", &release, &listing(&members[0]));
        let engine = staging_engine(&fx, 3);
        let mut plans = [
            create_specification(json!([two_plans()[0].clone()])),
            create_specification(json!([two_plans()[1].clone()])),
        ];
        if swapped {
            plans.swap(0, 1);
        }
        let mut jobs = Vec::new();
        for (submission, plan) in plans.iter().enumerate() {
            let (received_tx, received) = mpsc::channel();
            let (dispose, disposal) = mpsc::channel();
            let id = submit_resumable(
                &engine,
                &fx,
                &codec,
                submission as u64 + 1,
                plan,
                consumer(engine.resources(), received_tx, disposal),
            );
            jobs.push((id, received, dispose));
        }
        wait_until("both operations are prepared while the first render holds the one unit", || {
            fx.operations().len() == 2 && engine.summary().codec == 1
        });
        for (id, _, _) in &jobs {
            assert_eq!(engine.authority(*id), Some((false, Some(true))));
        }
        std::fs::write(&release, b"").unwrap();
        for (id, received, dispose) in jobs {
            let received = received.recv_timeout(WAIT).unwrap();
            assert!(received.outputs.iter().all(Result::is_ok), "{received:?}");
            dispose.send(Disposal::Remove).unwrap();
            wait_for(&engine, id, JobState::Succeeded);
        }
        assert_nothing_reserved(&engine);
        assert!(engine.join().settled());
    }
}

/// An engine accepting specifications of at most `limit` bytes, whose
/// specification capacity holds `ordinary` bytes for the claims gated
/// selections reserve and `protected` bytes that no reservation uses.
fn engine_with_specifications(fx: &Staging7, limit: usize, ordinary: u64, protected: u64) -> Arc<Engine> {
    engine_with(fx, limit, ordinary, protected, 2)
}

fn engine_with(fx: &Staging7, limit: usize, ordinary: u64, protected: u64, execution_threads: usize) -> Arc<Engine> {
    let limits = EngineLimits {
        specification_bytes: limit,
        ..staging_limits(execution_threads)
    };
    // Every other resource, the execution structure among them, as the
    // engine sizes it for these limits.
    let provisional = crate::jobs::capacities(&limits);
    let capacities = Capacities::new(Resource::ALL.map(|resource| {
        let capacity = match resource {
            Resource::Specifications => Capacity {
                total: Need::new(32, ordinary + protected),
                protected: Need::new(0, protected),
            },
            other => provisional.get(other),
        };
        (resource, capacity)
    }));
    started(fx, Engine::with_capacities(limits, Arc::new(Instant::now), capacities).unwrap())
}

fn staging_work(fx: &Staging7, codec: &Arc<Codec>, project: &str, successor: Successor) -> Work {
    Work::Continuation(Box::new(StageArchives::new(
        Arc::clone(&fx.composition),
        Arc::clone(codec),
        project.to_owned(),
        successor,
    )))
}

/// An Archive job is selected with its complete claim for the largest
/// specification the limits admit, before its gate opens; its declaration
/// reduces it to the claim for the declared size, a refused page changes
/// nothing, and its authorization hands the bytes and the claim to the first
/// step, whose decoding asks for nothing more and keeps only its measured
/// validated size. Another Archive job whose claim does not fit meanwhile
/// is passed over holding nothing while unrelated work runs, and is selected
/// on its own once the first one's decoding released the rest of its claim.
///
/// The specification capacity is tight: one maximal claim and 16 KiB, so
/// once the second job is selected with its maximal claim, nothing of it is
/// free. The first job, holding its validated specification, reserves its
/// execution structure with its settlement capacity from
/// `Resource::Structures` (D2-RES01), as the engine sizes it for these
/// limits, and runs to its end while the second holds the rest of the
/// specification capacity: it never asks for more of what it holds, and the
/// two never wait on each other.
#[test]
fn an_archive_job_is_selected_with_its_complete_claim_and_decodes_without_waiting() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let specification = create_specification(two_plans());
    let limit = 4096;
    let maximal = crate::specification::archive_claim(limit);
    let engine = engine_with_specifications(&fx, limit, maximal + (16 << 10), 0);
    let in_use = || engine.resources().in_use(Resource::Specifications);
    let structures = || engine.resources().in_use(Resource::Structures);
    let (received_tx, received) = mpsc::channel();
    let (dispose, disposal) = mpsc::channel();
    let first = engine
        .submit_gated(1, "7", staging_work(&fx, &codec, "7", consumer(engine.resources(), received_tx, disposal)))
        .unwrap()
        .id;
    let token = waiting_token(&engine, first);
    assert_eq!(in_use(), Need::new(1, maximal));

    let (other_tx, _other) = mpsc::channel();
    let (_other_dispose, other_disposal) = mpsc::channel();
    let second = engine
        .submit_gated(2, "8", staging_work(&fx, &codec, "8", consumer(engine.resources(), other_tx, other_disposal)))
        .unwrap()
        .id;
    let (started_tx, started) = mpsc::channel();
    let unrelated = engine
        .submit(
            3,
            "u",
            Work::Test(Box::new(move |_| {
                started_tx.send(()).unwrap();
                Ok(())
            })),
        )
        .unwrap()
        .id;
    started.recv_timeout(WAIT).unwrap();
    wait_for(&engine, unrelated, JobState::Succeeded);
    assert_eq!(engine.status(second).unwrap().state, JobState::Queued);
    assert_eq!(in_use(), Need::new(1, maximal), "the waiting job holds nothing");

    let declared = Declared {
        bytes: specification.len(),
        paths: 2,
    };
    engine
        .proceed(first, &token, Some(declared), 0, &specification[..10], false)
        .unwrap();
    let claim = crate::specification::archive_claim(specification.len());
    assert!(claim < maximal);
    assert_eq!(in_use(), Need::new(1, claim));
    assert!(engine.proceed(first, &token, None, 5, &specification[10..], true).is_err());
    assert_eq!(in_use(), Need::new(1, claim), "a refused page changes nothing");
    assert_eq!(engine.status(second).unwrap().state, JobState::Queued);
    engine
        .proceed(first, &token, None, 10, &specification[10..], true)
        .unwrap();

    let received = received.recv_timeout(WAIT).unwrap();
    assert_eq!(received.specification, Need::new(1, received.specification_bytes));
    assert!(received.specification_bytes > 0 && received.specification_bytes < claim);
    wait_until("the second Archive job is selected", || {
        matches!(engine.status(second).unwrap().gate, Some(GateView::Waiting { .. }))
    });
    // The second job holds a maximal claim beside the first's validated
    // specification, and no execution structure is specification capacity.
    assert_eq!(received.structure, Need::new(0, received.expected_structure));
    assert_eq!(in_use(), Need::new(2, received.specification_bytes + maximal));
    assert_eq!(structures(), received.structure);
    dispose.send(Disposal::Remove).unwrap();
    wait_for(&engine, first, JobState::Succeeded);
    assert_eq!(structures(), Need::default(), "the first job's structure is released as it ends");
    assert_eq!(in_use(), Need::new(1, maximal), "while the second still holds its claim");
    engine.cancel(second).unwrap();
    assert_eq!(settled(&engine, second).state, JobState::Cancelled);
    assert_nothing_reserved(&engine);
    assert!(engine.join().settled());
}

/// A stop accepted after the authorization but before the first step runs
/// ends the job before anything is decoded or recorded, releasing the bytes
/// and then the claim.
#[test]
fn a_stop_before_the_decoding_releases_the_claim_and_records_nothing() {
    let fx = Staging7::new();
    let sources = sources(&fx);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let specification = create_specification(two_plans());
    let maximal = crate::specification::archive_claim(4096);
    let engine = engine_with(&fx, 4096, maximal, 0, 1);
    let (received_tx, received) = mpsc::channel();
    let (_dispose, disposal) = mpsc::channel();
    let id = engine
        .submit_gated(1, "7", staging_work(&fx, &codec, "7", consumer(engine.resources(), received_tx, disposal)))
        .unwrap()
        .id;
    let token = waiting_token(&engine, id);
    // The only worker is busy, so the authorized first step waits for it.
    let (started_tx, started) = mpsc::channel();
    let (release_tx, release) = mpsc::channel::<()>();
    let blocker = engine
        .submit(
            2,
            "u",
            Work::Test(Box::new(move |_| {
                started_tx.send(()).unwrap();
                release.recv_timeout(WAIT).unwrap();
                Ok(())
            })),
        )
        .unwrap()
        .id;
    started.recv_timeout(WAIT).unwrap();
    let declared = Declared {
        bytes: specification.len(),
        paths: 2,
    };
    engine
        .proceed(id, &token, Some(declared), 0, &specification, true)
        .unwrap();
    engine.cancel(id).unwrap();
    release_tx.send(()).unwrap();
    wait_for(&engine, blocker, JobState::Succeeded);
    assert_eq!(settled(&engine, id).state, JobState::Cancelled);
    assert!(received.try_recv().is_err(), "nothing was staged");
    assert!(fx.operations().is_empty());
    assert_nothing_reserved(&engine);
    assert!(engine.join().settled());
}

/// A refused specification fails its job with nothing recorded and its
/// claim released; a claim that the ordinary share could never hold is
/// refused at admission instead of waiting for ever.
#[test]
fn a_refused_specification_or_an_impossible_claim_holds_nothing() {
    let fx = Staging7::new();
    let codec = fx.codec("cat", "cat", "");
    let engine = engine_with_specifications(&fx, 4096, crate::specification::archive_claim(4096), 0);
    let (received_tx, _received) = mpsc::channel();
    let (_dispose, disposal) = mpsc::channel();
    let id = submit_resumable(
        &engine,
        &fx,
        &codec,
        1,
        br#"{"scope":{"project_id":7,"#,
        consumer(engine.resources(), received_tx, disposal),
    );
    let done = settled(&engine, id);
    assert!(
        matches!(&done.state, JobState::Failed(message) if message.contains("the specification is not JSON")),
        "{done:?}"
    );
    assert!(fx.operations().is_empty());
    assert_nothing_reserved(&engine);
    assert!(engine.join().settled());

    let fx = Staging7::new();
    let engine = engine_with_specifications(&fx, 4096, crate::specification::archive_claim(4096) - 1, 1 << 30);
    let (received_tx, _received) = mpsc::channel();
    let (_dispose, disposal) = mpsc::channel();
    let refused = engine.submit_gated(1, "7", staging_work(&fx, &codec, "7", consumer(engine.resources(), received_tx, disposal)));
    assert!(matches!(refused, Err(crate::jobs::AdmissionError::Invalid(_))), "{:?}", refused.err());
    assert_nothing_reserved(&engine);
    assert!(engine.join().settled());
}

/// The real codec adapter, when `CREATORCRATE_CODEC_NODE` and
/// `CREATORCRATE_CODEC_ADAPTER` name it: the resumable staging renders,
/// encodes and lists actual archives, and stages exactly the bytes the
/// synchronous staging stages for the same plans wherever the encoder
/// itself reproduces them.
#[test]
fn the_real_codec_adapter_stages_resumably_what_the_synchronous_staging_stages() {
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
    let before = files(&fx.project());
    // Two synchronous stagings show which containers the encoder reproduces
    // byte for byte from the same input; only those are compared exactly.
    let (done, synchronous, _) = stage_directly(&fx, &codec, specification(7, "7-p", false, plans.clone()));
    assert_eq!(done.state, JobState::Succeeded, "{done:?}");
    let (done, again, _) = stage_directly(&fx, &codec, specification(7, "7-p", false, plans.clone()));
    assert_eq!(done.state, JobState::Succeeded, "{done:?}");
    let reproducible: Vec<bool> = synchronous.iter().zip(&again).map(|(a, b)| a.bytes == b.bytes).collect();
    // The ZIP writer's entries carry fixed times: it is always reproducible.
    assert!(reproducible[0], "the synchronous CBZ staging is not reproducible");

    let engine = staging_engine(&fx, 2);
    let (received_tx, received) = mpsc::channel();
    let (dispose, disposal) = mpsc::channel();
    let id = submit_resumable(
        &engine,
        &fx,
        &codec,
        1,
        &create_specification(plans),
        consumer(engine.resources(), received_tx, disposal),
    );
    let received = received.recv_timeout(WAIT).unwrap();
    for ((output, expected), reproducible) in received.outputs.iter().zip(&synchronous).zip(&reproducible) {
        let output = output.as_ref().unwrap();
        assert_eq!((output.path.as_str(), output.container, output.entries), (expected.path.as_str(), expected.container, 2));
        assert_eq!(output.len, output.bytes.len() as u64);
        assert_eq!(output.sha256[..], Sha256::digest(&output.bytes)[..]);
        eprintln!(
            "real adapter, resumable: {} ({:?}): {} bytes, sha256 {}; synchronous {} bytes, sha256 {}; synchronous reproducible: {reproducible}",
            output.path,
            output.container,
            output.len,
            hex(&output.sha256),
            expected.len,
            hex(&expected.sha256),
        );
        if *reproducible {
            assert_eq!(output.bytes, expected.bytes, "{}", output.path);
        }
    }
    assert_eq!(received.outputs.len(), 2);
    assert!(received.outputs[0].as_ref().unwrap().bytes.starts_with(b"PK\x03\x04"));
    assert!(received.outputs[1].as_ref().unwrap().bytes.starts_with(&[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C]));
    assert_eq!(received.codecs, Need::default());
    dispose.send(Disposal::Remove).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert_eq!(files(&fx.project()), before);
    assert_nothing_reserved(&engine);
    let check = recovery_check(&fx, &engine, 2);
    assert_eq!(check.state, JobState::Succeeded, "{check:?}");
    assert!(fx.native().is_empty());
    assert!(engine.join().settled());
}

/// F5: before anything of the project is accessed, and again once a wait
/// for its authority ended, the project's directory must be bound to it in
/// the catalogue and carry the contained marker naming the bound token;
/// otherwise the staging ends as stale authorization with nothing recorded,
/// rendered or created.
#[test]
fn a_staging_refuses_a_project_directory_not_bound_to_it() {
    let marker = |fx: &Staging7| fx.project().join(".creatorcrate-owner");
    let other = "f".repeat(64);
    for change in ["unbound", "rebound", "foreign marker", "no marker", "malformed marker"] {
        let fx = Staging7::new();
        let sources = sources(&fx);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let engine = staging_engine(&fx, 2);
        let held = every_request(&engine, 2);
        let (received_tx, received) = mpsc::channel();
        let (_dispose, disposal) = mpsc::channel();
        let id = submit_resumable(
            &engine,
            &fx,
            &codec,
            1,
            &create_specification(two_plans()),
            consumer(engine.resources(), received_tx, disposal),
        );
        wait_until("the staging waits at its execution boundary", || engine.continuations().0 == 1);
        let catalogue = |sql: &str| {
            rusqlite::Connection::open(fx.scratch.path.join("app.db"))
                .unwrap()
                .execute_batch(sql)
                .unwrap()
        };
        let expected = match change {
            "unbound" => {
                catalogue("DELETE FROM project_directory_ownership");
                "has no ownership binding"
            }
            "rebound" => {
                catalogue(&format!("UPDATE project_directory_ownership SET token = '{other}'"));
                "marker names another owner"
            }
            "foreign marker" => {
                std::fs::write(marker(&fx), format!("creatorcrate-owner/1 {other}\n")).unwrap();
                "marker names another owner"
            }
            "no marker" => {
                std::fs::remove_file(marker(&fx)).unwrap();
                "marker is missing"
            }
            _ => {
                std::fs::write(marker(&fx), b"creatorcrate-owner/1 unbound\n").unwrap();
                "marker is malformed"
            }
        };
        drop(held);
        let JobState::Failed(why) = terminal_state(&engine, id) else {
            panic!("{change}: the job did not fail")
        };
        assert!(why.contains("stale authorization") && why.contains(expected), "{change}: {why}");
        assert!(fx.calls().is_empty(), "{change}: nothing rendered: {:?}", fx.calls());
        assert!(received.try_recv().is_err());
        assert!(fx.operations().is_empty(), "{change}: nothing recorded");
        assert!(fx.native().is_empty(), "{change}: nothing created");
        assert_eq!(engine.authority(id), Some((false, Some(false))));
        assert_nothing_reserved(&engine);
        assert!(engine.join().settled());
    }
}

/// EA-16R: at the execution boundary, under the granted reads and before
/// any source is read, the accepted operation's original authorization is
/// revalidated with the existing product rules: its submitted ownership
/// token must still be the bound one, and every selected asset must still be
/// in the project, at the path it was selected at, and present. Any change
/// ends the staging as stale authorization with nothing recorded, rendered
/// or created. A legitimate change of a source's content before its read
/// authority is acquired is not stale authorization: the staging goes on and
/// reads the source as it then is.
#[test]
fn a_compact_staging_revalidates_its_original_authorization_at_execution() {
    let other = "f".repeat(64);
    for change in ["owner changed", "asset removed", "asset moved", "asset missing", "content changed"] {
        let fx = Staging7::new();
        let _sources = sources(&fx);
        {
            let conn = rusqlite::Connection::open(fx.scratch.path.join("app.db")).unwrap();
            conn.pragma_update(None, "foreign_keys", false).unwrap();
            conn.execute_batch(
                "INSERT INTO assets (id, project_id, relative_path, filename, extension, is_present) VALUES
                 (21, 7, 'pages/b.png', 'b.png', 'png', 1),
                 (22, 7, 'pages\\a.BMP', 'a.BMP', 'bmp', 1),
                 (9007199254740991, 7, 'c.gif', 'c.gif', 'gif', 1);",
            )
            .unwrap();
        }
        let owner = if change == "owner changed" { other.clone() } else { OWNER_TOKEN.to_owned() };
        let plans = json!([
            { "format": "cbz", "image_format": "jpeg", "quality": 80, "path": "out/set_jpg_q80.cbz" },
            { "format": "7z", "image_format": "webp", "quality": 90, "lossless": false, "path": "set_webp_q90.7z" },
        ]);
        let mut specification: Value = serde_json::from_slice(&create_specification(plans)).unwrap();
        specification["owner"] = owner.into();
        specification["sources"] = json!({
            "ids": [21, 22, 9_007_199_254_740_991i64],
            "paths": ["pages/b.png", "pages/a.BMP", "c.gif"],
        });
        let specification = specification.to_string().into_bytes();
        let codec = fx.codec("cat", "cat", "{}");
        let engine = staging_engine(&fx, 2);
        let held = every_request(&engine, 2);
        let (received_tx, _received) = mpsc::channel();
        let (dispose, disposal) = mpsc::channel();
        dispose.send(Disposal::Remove).unwrap();
        let id = submit_owning(&engine, &fx, &codec, 1, &specification, consumer(engine.resources(), received_tx, disposal));
        wait_until("the staging waits at its execution boundary", || engine.continuations().0 == 1);
        let catalogue = |sql: &str| {
            rusqlite::Connection::open(fx.scratch.path.join("app.db"))
                .unwrap()
                .execute_batch(sql)
                .unwrap()
        };
        let expected = match change {
            "owner changed" => Some("changed since the operation was submitted"),
            "asset removed" => {
                catalogue("DELETE FROM assets WHERE id = 22");
                Some("selected asset 22 is no longer in the project")
            }
            "asset moved" => {
                catalogue("UPDATE assets SET relative_path = 'moved.gif' WHERE id = 9007199254740991");
                Some("selected asset 9007199254740991 is no longer at")
            }
            "asset missing" => {
                catalogue("UPDATE assets SET is_present = 0 WHERE id = 21");
                Some("selected asset 21 is marked missing")
            }
            _ => {
                fx.write("pages/b.png", b"\x89PNG other content of the same asset");
                None
            }
        };
        drop(held);
        let state = terminal_state(&engine, id);
        match expected {
            Some(expected) => {
                let JobState::Failed(why) = state else {
                    panic!("{change}: the job did not fail");
                };
                assert!(why.contains("stale authorization") && why.contains(expected), "{change}: {why}");
                assert!(fx.calls().is_empty(), "{change}: nothing rendered: {:?}", fx.calls());
                assert!(fx.operations().is_empty(), "{change}: nothing recorded");
                assert!(fx.native().is_empty(), "{change}: nothing created");
            }
            None => {
                if let JobState::Failed(why) = &state {
                    assert!(!why.contains("stale authorization"), "{change}: {why}");
                }
                assert!(
                    fx.calls().iter().any(|call| call.starts_with("archive_render")),
                    "{change}: the changed source was read: {:?}",
                    fx.calls()
                );
            }
        }
        assert!(engine.join().settled());
    }
}

/// EA-13: a pending obligation on an entry the staging reads is found under
/// its granted reads, before any source is read and before anything of its
/// own operation is recorded. While a job owns the obligation's operation
/// the staging waits for its settlement, holding no capacity and no claim;
/// once no job owns it and it is still pending, the staging ends with a
/// typed unresolved recovery dependency naming it.
#[test]
fn a_pending_obligation_on_a_source_is_waited_for_while_owned_and_ends_the_staging_once_unowned() {
    for owned in [false, true] {
        let fx = Staging7::new();
        let sources = Sources {
            b: pattern(2 * CHUNK_BYTES + 17),
            a: b"BM small".to_vec(),
            c: b"GIF89a tiny".to_vec(),
        };
        let obligation = fx.pending_publication("pages/b.png", &sources.b);
        let private = fx.native();
        fx.write("pages/a.BMP", &sources.a);
        fx.write("c.gif", &sources.c);
        let members = two_plan_members(&sources);
        let codec = fx.codec("cat", "cat", &listing(&members[0]));
        let engine = staging_engine(&fx, 3);
        let (end_owner, end) = mpsc::channel::<()>();
        let mut owner = None;
        if owned {
            let (owning_tx, owning) = mpsc::channel();
            let operation = obligation.as_str().to_owned();
            let work = Work::Test(Box::new(move |execution| {
                let _owned = execution.own(GENERATION, &operation).map_err(|error| format!("{error:?}"))?;
                owning_tx.send(()).unwrap();
                let _ = end.recv_timeout(WAIT);
                Ok(())
            }));
            owner = Some(engine.submit(1, "q", work).unwrap().id);
            owning.recv_timeout(WAIT).unwrap();
        }
        let (received_tx, received) = mpsc::channel();
        let (_dispose, disposal) = mpsc::channel();
        let id = submit_resumable(
            &engine,
            &fx,
            &codec,
            2,
            &create_specification(two_plans()),
            consumer(engine.resources(), received_tx, disposal),
        );
        if let Some(owner) = owner {
            wait_until("the staging waits for the settlement", || engine.authority_waiters() == (0, 1));
            assert!(matches!(engine.status(id).unwrap().state, JobState::Running));
            assert_eq!(engine.authority(id), Some((false, Some(false))), "it holds no claim while it waits");
            assert!(fx.calls().is_empty());
            drop(end_owner);
            wait_for(&engine, owner, JobState::Succeeded);
        } else {
            drop(end_owner);
        }
        let JobState::Failed(why) = terminal_state(&engine, id) else {
            panic!("owned {owned}: the job did not fail")
        };
        assert!(why.contains("unresolved recovery dependency"), "owned {owned}: {why}");
        assert!(why.contains(obligation.as_str()), "owned {owned}: {why}");
        assert!(fx.calls().is_empty(), "owned {owned}: nothing rendered");
        assert!(received.try_recv().is_err());
        assert_eq!(fx.operations().len(), 1, "owned {owned}: nothing of the staging recorded");
        assert_eq!(fx.native(), private, "owned {owned}: nothing created");
        assert_eq!(engine.authority(id), Some((false, Some(false))));
        assert_nothing_reserved(&engine);
        assert!(engine.join().settled());
    }
}

/// EA-13 / F2: a staging waiting for an owned obligation's settlement holds
/// nothing; once the owner has settled the obligation and its ownership
/// ends, the staging asks for its authority again, verifies again under its
/// new reads, finds nothing outstanding, and stages exactly as a staging
/// that never waited.
#[test]
fn a_staging_waiting_for_a_settlement_resumes_once_the_obligation_is_settled() {
    let fx = Staging7::new();
    let sources = Sources {
        b: pattern(2 * CHUNK_BYTES + 17),
        a: b"BM small".to_vec(),
        c: b"GIF89a tiny".to_vec(),
    };
    let obligation = fx.pending_publication("pages/b.png", &sources.b);
    fx.write("pages/a.BMP", &sources.a);
    fx.write("c.gif", &sources.c);
    let members = two_plan_members(&sources);
    let codec = fx.codec("cat", "cat", &listing(&members[0]));
    let engine = staging_engine(&fx, 3);
    let (end_owner, end) = mpsc::channel::<()>();
    let (owning_tx, owning) = mpsc::channel();
    let operation = obligation.as_str().to_owned();
    let database = fx.scratch.path.join("app.db");
    let work = Work::Test(Box::new(move |execution| {
        let _owned = execution.own(GENERATION, &operation).map_err(|error| format!("{error:?}"))?;
        owning_tx.send(()).unwrap();
        let _ = end.recv_timeout(WAIT);
        // The owner's settlement of the obligation, committed before its
        // ownership ends.
        rusqlite::Connection::open(&database)
            .and_then(|conn| {
                conn.execute(
                    "UPDATE native_operation_items SET pending = 0 WHERE operation_id = ?1",
                    [operation.as_str()],
                )
            })
            .map_err(|error| error.to_string())?;
        Ok(())
    }));
    let owner = engine.submit(1, "q", work).unwrap().id;
    owning.recv_timeout(WAIT).unwrap();
    let (received_tx, received) = mpsc::channel();
    let (dispose, disposal) = mpsc::channel();
    let id = submit_resumable(
        &engine,
        &fx,
        &codec,
        2,
        &create_specification(two_plans()),
        consumer(engine.resources(), received_tx, disposal),
    );
    wait_until("the staging waits for the settlement", || engine.authority_waiters() == (0, 1));
    assert_eq!(engine.authority(id), Some((false, Some(false))), "it holds no claim while it waits");
    assert!(fx.calls().is_empty(), "nothing read or rendered while it waits");
    assert_eq!(fx.operations().len(), 1, "nothing of the staging recorded while it waits");
    drop(end_owner);
    wait_for(&engine, owner, JobState::Succeeded);
    let received = received.recv_timeout(WAIT).unwrap();
    assert_eq!(engine.authority_waiters(), (0, 0));
    assert_eq!(fx.calls(), two_plan_calls(&members), "staged as a staging that never waited");
    assert_eq!(received.outputs.len(), 2);
    assert!(received.outputs.iter().all(Result::is_ok), "{:?}", received.outputs.iter().map(Result::is_ok).collect::<Vec<_>>());
    assert_eq!(fx.operations().len(), 2, "the staging's own operation recorded after the settlement");
    dispose.send(Disposal::Remove).unwrap();
    wait_for(&engine, id, JobState::Succeeded);
    assert_nothing_reserved(&engine);
    assert!(engine.join().settled());
}

/// A large compact selection is revalidated on the write owner with one
/// prepared statement, the whole selection read (a change at its last source
/// is found), and a stop of the write ends the attempt as interrupted with
/// nothing committed. Prints the service time of one revalidation.
#[test]
fn a_large_selection_is_revalidated_in_one_interruptible_pass() {
    use crate::persistence::{Attempted, Failure, Interruption, Store};
    const COUNT: i64 = 60_000;
    let fx = Staging7::new();
    let database = fx.scratch.path.join("app.db");
    let bytes = large_selection(&fx, COUNT);
    let request = CreateRequest::parse(&bytes, "7").unwrap();
    let sources = request.staging.sources().map(|sources| &**sources).unwrap();
    assert_eq!(sources.len(), COUNT as usize);

    let mut store = Store::open(&database).unwrap();
    let interruption = Interruption::new();
    let revalidate = |store: &mut Store| {
        let started = Instant::now();
        let attempted = store.attempt_interruptible(&interruption, |w| {
            crate::archive::resumable::selection_current(w, 7, sources)
        });
        (attempted, started.elapsed())
    };
    let (attempted, took) = revalidate(&mut store);
    assert!(matches!(attempted, Attempted::Committed(Ok(()))));
    eprintln!("selection revalidation: {COUNT} sources ({} specification bytes) in {took:?}", bytes.len());

    rusqlite::Connection::open(&database)
        .unwrap()
        .execute("UPDATE assets SET relative_path = 'moved.png' WHERE id = ?1", [COUNT])
        .unwrap();
    let (attempted, _) = revalidate(&mut store);
    let Attempted::Committed(Err(stale)) = attempted else { panic!("the last source's change was not found") };
    assert!(stale.contains(&format!("selected asset {COUNT} is no longer at")), "{stale}");

    interruption.request();
    let (attempted, took) = revalidate(&mut store);
    let Attempted::NotCommitted(error) = attempted else { panic!("a stopped revalidation was not interrupted") };
    assert_eq!(error.class(), Failure::Interrupted);
    eprintln!("selection revalidation: stopped in {took:?}");
}

/// A stop requested by another thread while the revalidation is
/// actively looking its sources up is observed before the next source: the
/// attempt ends as interrupted, nothing committed, after at most one more
/// lookup. The revalidation is caught mid-pass deterministically by a test
/// function on a temporary view standing in for `assets` on the attempt's own
/// connection, which blocks its thousandth lookup until the stop has been
/// requested; the write owner's own interruption checks and progress handler
/// are the production ones.
#[test]
fn a_stop_requested_during_an_active_revalidation_is_observed_before_the_next_source() {
    use crate::persistence::{Attempted, Failure, Interruption, Store};
    use rusqlite::functions::FunctionFlags;
    use std::sync::atomic::{AtomicUsize, Ordering};
    const COUNT: i64 = 60_000;
    const AT: usize = 1_000;
    let fx = Staging7::new();
    let bytes = large_selection(&fx, COUNT);
    let request = CreateRequest::parse(&bytes, "7").unwrap();
    let sources = request.staging.sources().map(|sources| &**sources).unwrap();
    let mut store = Store::open(&fx.scratch.path.join("app.db")).unwrap();
    let interruption = Interruption::new();
    let looked_up = Arc::new(AtomicUsize::new(0));
    let (active_tx, active) = mpsc::channel::<usize>();
    let (resume_tx, resume) = mpsc::channel::<()>();
    let counted = Arc::clone(&looked_up);
    let (attempted, at) = thread::scope(|scope| {
        let validating = scope.spawn(|| {
            store.attempt_interruptible(&interruption, move |w| {
                let conn = w.connection();
                conn.create_scalar_function("selection_probe", 1, FunctionFlags::SQLITE_UTF8, move |ctx| {
                    let n = counted.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == AT {
                        active_tx.send(n).unwrap();
                        resume.recv().unwrap();
                    }
                    ctx.get::<Option<i64>>(0)
                })?;
                conn.execute_batch(
                    "CREATE TEMP VIEW assets AS
                     SELECT id, project_id, relative_path, selection_probe(is_present) AS is_present FROM main.assets",
                )?;
                crate::archive::resumable::selection_current(w, 7, sources)
            })
        });
        let at = active.recv_timeout(WAIT).expect("the revalidation reached its thousandth lookup");
        assert!(!validating.is_finished(), "the revalidation is still active");
        interruption.request();
        resume_tx.send(()).unwrap();
        (validating.join().unwrap(), at)
    });
    assert_eq!(at, AT);
    let Attempted::NotCommitted(error) = attempted else { panic!("an active revalidation was not interrupted") };
    assert_eq!(error.class(), Failure::Interrupted);
    let looked = looked_up.load(Ordering::SeqCst);
    assert!((AT..=AT + 1).contains(&looked), "observed within one lookup: {looked} of {COUNT}");
    eprintln!("selection revalidation: stop requested at lookup {AT} of {COUNT}, observed after {looked}");
}

/// Inserts `count` present assets of project "7" at `pages/<id>.png` and
/// returns the compact specification selecting all of them.
fn large_selection(fx: &Staging7, count: i64) -> Vec<u8> {
    let database = fx.scratch.path.join("app.db");
    {
        let mut conn = rusqlite::Connection::open(&database).unwrap();
        let tx = conn.transaction().unwrap();
        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO assets (id, project_id, relative_path, filename, extension, is_present)
                     VALUES (?1, 7, ?2, ?3, 'png', 1)",
                )
                .unwrap();
            for id in 1..=count {
                insert.execute(rusqlite::params![id, format!("pages/{id}.png"), format!("{id}.png")]).unwrap();
            }
        }
        tx.commit().unwrap();
    }
    let plans = json!([{ "format": "cbz", "image_format": "jpeg", "quality": 80, "path": "out/all.cbz" }]);
    let mut specification: Value = serde_json::from_slice(&create_specification(plans)).unwrap();
    specification["owner"] = OWNER_TOKEN.into();
    specification["sources"] = json!({
        "ids": (1..=count).collect::<Vec<_>>(),
        "paths": (1..=count).map(|id| format!("pages/{id}.png")).collect::<Vec<_>>(),
    });
    specification.to_string().into_bytes()
}

mod physical;
pub(crate) mod registration;
