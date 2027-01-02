//! What is a prompt edit's own: its specification, the images it leaves alone,
//! what it registers, and that it is whole or never was, wherever it ends.

use super::super::Work as _;
use super::super::prompts::{EditingPrompts, PROMPTS, Prompts};
use super::*;
use crate::generated::registration::Injected;
use crate::persistence::PersistenceError;

/// What the stand-in codec writes for an image that it edits.
pub(super) const EDITED: &[u8] = b"an edited png";

fn told(changed: bool, key: Value, bytes: usize) -> String {
    json!({
        "changed": changed, "metadata_key": key, "positive_changed": changed, "negative_changed": false,
        "width": 3, "height": 2, "byte_size": bytes,
    })
    .to_string()
}

impl Fixture {
    /// A codec that keeps its input as \`seen-<header bytes>-<process>\`, waits
    /// while \`hold\` is there, and answers by how the image begins: one that
    /// begins with "same" has a prompt the rules do not change, one with "none"
    /// has no prompt, "bad" is none it can read, and any other is edited.
    pub(super) fn editor(&self) -> Arc<Codec> {
        let at = |name: &str| format!("'{}'", self.roots.path.join(name).display());
        for (name, facts, image) in [
            ("edited", told(true, json!("prompt"), EDITED.len()), EDITED),
            ("same", told(false, json!("parameters"), 0), b""),
            ("none", told(false, Value::Null, 0), b""),
        ] {
            std::fs::write(self.roots.path.join(name), conversion_output(&facts, image)).unwrap();
        }
        Arc::new(script(
            &format!(
                "[ \"$1\" = prompt_edit ] || exit 64; echo $$ >> {calls}; cat > {seen}-$2-$$; while [ -e {hold} ]; do sleep 0.01; done; \
                 case \"$(head -c 4 {seen}-$2-$$)\" in same) cat {same};; none) cat {none};; bad*) echo 'INVALID_PNG_CRC: no' >&2; exit 1;; *) cat {edited};; esac",
                calls = at("calls"),
                seen = at("seen"),
                hold = at("hold"),
                same = at("same"),
                none = at("none"),
                edited = at("edited"),
            ),
            Duration::from_secs(60),
        ))
    }

    pub(super) fn edits(&self, sources: &[&str]) -> Value {
        json!({
            "scope": { "project_id": PROJECT, "directory": "000020-p", "archived": false },
            "owner": OWNER,
            "options": { "positive": [{ "type": "append", "text": ", ink" }], "negative": [] },
            "edits": sources.iter().map(|source| json!({ "asset": self.asset(source), "source": source })).collect::<Vec<_>>(),
        })
    }

    fn edit_probed(&self, specification: &Value, probe: Option<Probe>, watch: Watch) -> (u64, Receiver<Told>) {
        self.submit(EditingPrompts::new, &self.editor(), (specification, "edits"), probe, watch)
    }

    fn edit(&self, specification: &Value) -> (u64, Receiver<Told>) {
        self.edit_probed(specification, None, Watch::default())
    }

    pub(super) fn count(&self, sql: &str) -> i64 {
        self.db.conn().query_row(sql, [], |row| row.get(0)).unwrap()
    }
}

/// Two images that are edited, and between and after them two that are not.
const SOURCES: [&str; 4] = ["a.png", "pages/same.PNG", "pages/b.png", "none.png"];

fn project() -> (Fixture, Value) {
    let fx = Fixture::new();
    fx.write("a.png", b"the original a.png");
    fx.write("pages/same.PNG", b"same as before");
    fx.write("pages/b.png", b"the original b.png");
    fx.write("none.png", b"none of it");
    fx.write("beside.webp", b"no part of it");
    assert_eq!(fx.scan(), (5, 0, 0));
    let specification = fx.edits(&SOURCES);
    (fx, specification)
}

fn whole() -> Vec<(String, Vec<u8>)> {
    [("a.png", EDITED), ("beside.webp", b"no part of it"), ("none.png", b"none of it"), ("pages/b.png", EDITED), ("pages/same.PNG", b"same as before")]
        .map(|(name, bytes)| (name.to_owned(), bytes.to_vec()))
        .to_vec()
}

fn watching(at: impl FnMut(Moment) -> Action + Send + 'static) -> Watch {
    Watch { at: Some(Box::new(at)), ..Watch::default() }
}

/// Loses the job at \`point\` of its publication or \`moment\` after it, and says
/// whether it got there.
fn lose(fx: &Fixture, specification: &Value, point: Option<Point>, moment: Option<Moment>) -> bool {
    let reached = Arc::new(AtomicBool::new(false));
    let (there, here) = (Arc::clone(&reached), Arc::clone(&reached));
    let act = |lost: bool, reached: &AtomicBool| {
        reached.fetch_or(lost, Ordering::SeqCst);
        if lost { Action::Lose } else { Action::Continue }
    };
    let probe = Probe { at: Box::new(move |at, _, _| act(Some(at) == point, &there)), decide: None };
    let (id, _) = fx.edit_probed(specification, Some(probe), watching(move |at| act(Some(at) == moment, &here)));
    fx.settled(id);
    fx.idle();
    reached.load(Ordering::SeqCst)
}

// ─── The specification ──────────────────────────────────────────────────

fn specified(change: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut specification = json!({
        "scope": { "project_id": 7, "directory": "7-p", "archived": false },
        "owner": "a".repeat(64),
        "options": {
            "positive": [{ "type": "remove", "text": "blurry" }, { "type": "replace", "search": "", "replacement": "é", "enabled": false }],
            "negative": [{ "type": "prepend", "text": "" }],
        },
        "edits": [{ "asset": 11, "source": "pages/a.png" }, { "asset": 12, "source": "b.PNG" }],
    });
    change(&mut specification);
    specification.to_string().into_bytes()
}

fn decoded(bytes: &[u8]) -> Result<ConvertRequest, String> {
    Prompts::decode(bytes, 100, "7", Names::Folded, &|| false).map(Option::unwrap)
}

/// Every image is planned in its own place, and the rules go to the codec as
/// they were given. What the application's prompt edit does not offer, such as
/// doing away with an original, is refused and not passed over.
#[test]
fn a_specification_says_exactly_what_a_prompt_edit_does() {
    let request = decoded(&specified(|_| {})).unwrap();
    assert_eq!((request.kind, request.project.id, request.originals), (&PROMPTS, 7, Originals::Keep));
    assert!(request.conversions.iter().all(|edit| edit.in_place() && edit.original.is_none()));
    let given: Value = serde_json::from_slice(&specified(|_| {})).unwrap();
    assert_eq!(serde_json::from_str::<Value>(request.rules.as_deref().unwrap()).unwrap(), given["options"]);
    assert!(!request.registration.as_str().contains("blurry"), "the rules are not recorded: {}", request.registration.as_str());
    assert_eq!(request.publications[1].authorization.to_json(), json!({ "workflow_prompt": { "source": { "id": 12, "path": "b.PNG" } } }));

    type Change = fn(&mut Value);
    let cases: [(&str, Change); 24] = [
        ("no member \"original_handling\"", |s| s["original_handling"] = json!("move")),
        ("no member \"original_handling\"", |s| s["original_handling"] = json!("keep")),
        ("no member \"format\"", |s| s["format"] = json!("png")),
        ("\"options\" has no member \"originalHandling\"", |s| s["options"]["originalHandling"] = json!("delete")),
        ("\"options\" object", |s| drop(s.as_object_mut().unwrap().remove("options"))),
        ("\"options\" object", |s| s["options"] = json!([])),
        ("\"positive\" array", |s| drop(s["options"].as_object_mut().unwrap().remove("positive"))),
        ("\"negative\" array", |s| s["options"]["negative"] = json!({ "rules": [] })),
        ("\"positive\" rule 0", |s| s["options"]["positive"][0]["type"] = json!("strip")),
        ("\"positive\" rule 0", |s| s["options"]["positive"][0]["text"] = json!(1)),
        ("\"positive\" rule 1", |s| drop(s["options"]["positive"][1].as_object_mut().unwrap().remove("replacement"))),
        ("\"positive\" rule 1", |s| s["options"]["positive"][1]["enabled"] = json!("false")),
        ("\"negative\" rule 0", |s| s["options"]["negative"][0] = json!("prepend")),
        ("edits[0]: source \"pages/a.webp\" is not a PNG", |s| s["edits"][0]["source"] = json!("pages/a.webp")),
        ("not a supported source image", |s| s["edits"][1]["source"] = json!("png")),
        ("\"edits\" needs at least one source", |s| s["edits"] = json!([])),
        ("\"edits\" array", |s| drop(s.as_object_mut().unwrap().remove("edits"))),
        ("asset id", |s| s["edits"][0]["asset"] = json!("11")),
        ("selected twice", |s| s["edits"][0]["asset"] = json!(12)),
        ("same output destination", |s| s["edits"][0]["source"] = json!("B.png")),
        ("edits[0]", |s| s["edits"][0]["source"] = json!("../a.png")),
        ("\"owner\"", |s| s["owner"] = json!("a")),
        ("not the job's project", |s| s["scope"]["project_id"] = json!(8)),
        ("archived", |s| s["scope"]["archived"] = json!(true)),
    ];
    for (expected, change) in cases {
        let error = decoded(&specified(change)).unwrap_err();
        assert!(error.contains(expected), "{error} for {expected}");
    }
    let error = Prompts::decode(&specified(|_| {}), 1, "7", Names::Folded, &|| false).unwrap_err();
    assert!(error.contains("affects 2 paths, more than the 1 it declared"), "{error}");
    assert!(Prompts::decode(&specified(|_| {}), 100, "7", Names::Folded, &|| true).unwrap().is_none());
}

/// The claim is that of a conversion, and covers the rules too, however much of
/// the specification they are.
#[test]
fn the_specification_claim_covers_the_rules() {
    let fx = Fixture::new();
    let text = "x".repeat(64 << 10);
    for (count, rules, text) in [(1, 0, ""), (3_000, 1, ""), (1, 20_000, "word"), (1, 16, text.as_str()), (3_000, 2_000, "\u{1}\u{2}é")] {
        let bytes = specified(|s| {
            s["options"]["positive"] = vec![json!({ "type": "append", "text": text }); rules].into();
            s["edits"] = (1..=count).map(|n| json!({ "asset": n, "source": format!("{n}.png") })).collect();
        });
        let claim = ConvertRequest::claim(Declared { bytes: bytes.len(), paths: count });
        let (validated, held) = crate::allocations::measure_charged(|| {
            let request = Prompts::decode(&bytes, count, "7", Names::Folded, &|| false).unwrap().unwrap();
            ConvertSpecification::new(request, Arc::clone(&fx.composition), "7")
        });
        let buffer = specification::allocation(bytes.len() as u64);
        assert!(buffer + held <= claim, "{count} images, {rules} rules: {buffer} + {held} > {claim}");
        assert!(validated.retained_bytes() <= claim);
        assert!(validated.retained_bytes() >= validated.request.rules.as_ref().unwrap().len() as u64, "the rules are counted");
    }
}

// ─── What is registered ─────────────────────────────────────────────────

/// An edited image keeps its row and everything that refers to it or that it
/// says of itself, in a published release as in any other, and is a new source
/// with the facts of the settled file. One that the rules do not change is not
/// touched at all.
#[test]
fn an_edited_image_keeps_its_row_and_is_a_new_source() {
    let (fx, specification) = project();
    let conn = fx.db.conn();
    let (a, b) = (fx.asset("a.png"), fx.asset("pages/b.png"));
    conn.execute_batch(&format!(
        "INSERT INTO releases (id, project_id, title, published_date) VALUES (1, {PROJECT}, 'r', '2026-01-01');
         INSERT INTO release_assets (release_id, asset_id) VALUES (1, {a});
         INSERT INTO tags (id, display_name, normalized_name) VALUES (900, 'Ink', 'ink');
         INSERT INTO asset_tags (asset_id, tag_id) VALUES ({a}, 900);
         INSERT INTO project_primary_images (project_id, asset_id) VALUES ({PROJECT}, {a});
         INSERT INTO books (id, title, sort_order) VALUES (800, 'b', 0);
         INSERT INTO notes (id, title, book_id) VALUES (700, 'n', 800);
         INSERT INTO note_assets (note_id, asset_id) VALUES (700, {a});
         UPDATE assets SET generated_by = 'watermark', generated_output_sha256 = 'recorded', generated_output_provenance = 'v1:1:2:3', source_generation = 4 WHERE id = {b};"
    ))
    .unwrap();
    let kept = |path: &str| {
        let metadata = std::fs::metadata(fx.path(path)).unwrap();
        (metadata.ino(), metadata.mtime(), metadata.mtime_nsec())
    };
    let alone = [kept("pages/same.PNG"), kept("none.png")];
    let (before, rows) = (fx.files(), fx.rows());

    let (id, receiver) = fx.edit(&specification);
    let told = fx.succeeded(id, &receiver);
    assert_eq!(
        told.outputs,
        [
            ("a.png".to_owned(), OutputState::Replaced, None),
            ("pages/same.PNG".to_owned(), OutputState::Unchanged, None),
            ("pages/b.png".to_owned(), OutputState::Replaced, None),
            ("none.png".to_owned(), OutputState::Unchanged, None),
        ]
    );
    assert_eq!(told.details, [None, Some("NO_PROMPT_CHANGES".to_owned()), None, Some("NO_WORKFLOW_METADATA".to_owned())]);
    assert_eq!(told.codecs_in_use, Need::default());
    assert_ne!(fx.files(), before);
    assert_eq!(fx.files(), whole());
    assert_eq!([kept("pages/same.PNG"), kept("none.png")], alone, "never written");
    assert_eq!((fx.asset("a.png"), fx.asset("pages/b.png")), (a, b));
    assert_eq!(fx.rows().iter().filter(|row| rows.contains(row)).count(), 3, "every other row is as it was");
    let facts = |asset: i64| -> (i64, i64, Option<bool>, Option<String>, Option<String>, Option<String>) {
        conn.query_row(
            "SELECT size_bytes, source_generation, source_animated, generated_by, generated_output_sha256, generated_output_provenance FROM assets WHERE id = ?1",
            [asset],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .unwrap()
    };
    assert_eq!(facts(a), (EDITED.len() as i64, 1, None, None, None, None));
    let output = Some("watermark".to_owned());
    assert_eq!(facts(b), (EDITED.len() as i64, 5, None, output, Some("recorded".to_owned()), Some("v1:1:2:3".to_owned())));
    for referring in ["release_assets", "asset_tags", "project_primary_images", "note_assets"] {
        assert_eq!(fx.count(&format!("SELECT count(*) FROM {referring} WHERE asset_id = {a}")), 1, "{referring}");
    }
    // By the item that published each, the second of its two.
    let mut statement = conn.prepare("SELECT ordinal, entity_id FROM native_registration_identities ORDER BY ordinal").unwrap();
    let identities: Vec<(i64, i64)> = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(identities, [(1, a), (3, b)]);
    assert_eq!(fx.scan(), (0, 0, 0), "a scan right after finds nothing to update");
    fx.clean();
    assert!(!fx.path(".creatorcrate-workflow-prompts-staging").exists());
}

/// An edit that changes no image ends well, with every file, row and folder as
/// it was, no round, and nothing private left.
#[test]
fn an_edit_that_changes_nothing_leaves_nothing() {
    let (fx, _) = project();
    let before = fx.project();
    let (id, receiver) = fx.edit(&fx.edits(&["pages/same.PNG", "none.png"]));
    assert_eq!(fx.settled(id).state, JobState::Succeeded);
    let told = receiver.recv_timeout(WAIT).unwrap();
    assert!(!told.registered && matches!(told.end, End::Settled { .. }) && told.conditions == 0, "{told:?}");
    assert!(told.outputs.iter().all(|(_, state, _)| *state == OutputState::Unchanged), "{told:?}");
    assert_eq!(fx.project(), before);
    fx.clean();
    let recorded = "SELECT (SELECT count(*) FROM native_operation_items) + (SELECT count(*) FROM native_registration_receipts)";
    assert_eq!(fx.count(recorded), 0);
    assert_eq!(fx.scan(), (0, 0, 0));
}

/// The codec reads each image whole, with the rules as they were given after
/// it and the length of both, and no path.
#[test]
fn the_codec_reads_a_prepared_image_and_its_rules() {
    let (fx, _) = project();
    let mut specification = fx.edits(&["a.png"]);
    specification["options"]["positive"][0]["text"] = json!("x".repeat(3 * CHUNK_BYTES));
    let (id, receiver) = fx.edit(&specification);
    fx.succeeded(id, &receiver);
    let (name, bytes) = files(&fx.roots.path).into_iter().find(|(name, _)| name.starts_with("seen-")).unwrap();
    let length = u32::from_be_bytes(*bytes.last_chunk::<4>().unwrap()) as usize;
    assert_eq!(name.split('-').nth(1).unwrap(), length.to_string());
    let (body, header) = bytes[..bytes.len() - 4].split_at(bytes.len() - 4 - length);
    assert_eq!(body, b"the original a.png");
    let header: Value = serde_json::from_slice(header).unwrap();
    assert_eq!(header, json!({ "parts": [body.len()], "options": specification["options"] }));
}

/// The size and time a row had as the edit began may be corrected meanwhile, as
/// a scan does: the file is known by its bytes. A row that is no longer that of
/// the image refuses the registration, and everything is taken back.
#[test]
fn a_row_that_changed_meanwhile_decides_the_registration() {
    for (change, refused) in [
        ("UPDATE assets SET size_bytes = 1, modified_at = '2020-01-01T00:00:00.000Z' WHERE relative_path = 'pages/b.png'", false),
        ("UPDATE assets SET is_present = 0 WHERE relative_path = 'pages/b.png'", true),
        ("UPDATE assets SET relative_path = 'elsewhere.png' WHERE relative_path = 'pages/b.png'", true),
        ("DELETE FROM assets WHERE relative_path = 'pages/b.png'", true),
    ] {
        let (fx, specification) = project();
        let before = fx.files();
        let path = fx.db.path.clone();
        let watch = watching(move |moment| {
            if moment == Moment::Finished {
                let conn = rusqlite::Connection::open(&path).unwrap();
                conn.busy_timeout(WAIT).unwrap();
                conn.execute(change, []).unwrap();
            }
            Action::Continue
        });
        let (id, receiver) = fx.edit_probed(&specification, None, watch);
        if refused {
            let why = fx.why(id);
            assert!(why.contains("the registration of the prompt edits was refused: ") && why.contains("is no longer the source"), "{why}");
            assert_eq!(fx.files(), before, "{change}");
            assert_eq!(fx.count("SELECT count(*) FROM assets WHERE source_generation > 0"), 0, "none of them: {change}");
            // The round is closed with its refusal: there is nothing to ask for again.
            assert_eq!(fx.count("SELECT (SELECT count(*) FROM native_registration_refusals) + (SELECT count(*) FROM native_registration_receipts)"), 0, "{change}");
        } else {
            fx.succeeded(id, &receiver);
            assert_eq!(fx.files(), whole());
            assert_eq!(fx.scan(), (0, 0, 0));
        }
        fx.clean();
    }
}

/// A registration under the label of a prompt edit takes no other change than
/// of a file in its place: here a conversion that made a new one claims to be
/// one.
#[test]
fn a_prompt_edit_registers_no_new_file() {
    let fx = Fixture::new();
    fx.write("a.png", b"a");
    fx.scan();
    fx.answers(Format::Webp, WEBP);
    let before = fx.project();
    let path = fx.db.path.clone();
    let watch = watching(move |moment| {
        if moment == Moment::Finished {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.busy_timeout(WAIT).unwrap();
            conn.execute("UPDATE native_operations SET label = 'Workflow Prompt'", []).unwrap();
        }
        Action::Continue
    });
    let (id, _) = fx.convert_probed(&fx.codec(), &fx.specification(Format::Webp, &["a.png"]), None, watch);
    assert!(fx.why(id).contains("a prompt edit leaves every image in its place"), "{}", fx.why(id));
    assert_eq!(fx.project(), before);
    fx.clean();
}

// ─── Ended before its registration ──────────────────────────────────────

/// An image the codec refuses ends the whole edit with the codec's reason, and
/// nothing of the project was touched.
#[test]
fn an_image_that_cannot_be_read_fails_the_batch_unpublished() {
    let (fx, _) = project();
    fx.write("bad.png", b"bad bytes");
    fx.scan();
    let before = fx.project();
    let (id, told) = fx.edit(&fx.edits(&["a.png", "bad.png", "pages/b.png"]));
    let why = fx.why(id);
    assert!(why.contains("source \"bad.png\": codec prompt_edit: exited with status 1; stderr: INVALID_PNG_CRC: no"), "{why}");
    assert!(told.try_recv().is_err());
    assert_eq!(fx.project(), before);
    fx.idle();
    assert_eq!((fx.phases(), fx.check().state), (vec!["preparing".to_owned()], JobState::Succeeded));
    fx.clean();
}

/// An image saved over while it is edited, even with as many bytes, is not what
/// was edited: it is not captured, what was saved stays, and the image that was
/// replaced before it is put back.
#[test]
fn an_image_changed_since_it_was_read_is_not_replaced() {
    for saved in [&b"saved by the artist"[..], b"THE ORIGINAL b.png"] {
        let (fx, specification) = project();
        let public = fx.path("pages/b.png");
        let probe = Probe {
            at: Box::new(move |point, _, _| {
                if point == Point::Held(0) {
                    std::fs::write(&public, saved).unwrap();
                }
                Action::Continue
            }),
            decide: None,
        };
        let rows = fx.rows();
        let (id, _) = fx.edit_probed(&specification, Some(probe), Watch::default());
        assert!(fx.why(id).contains("edited image \"pages/b.png\" was not published (changed)"), "{}", fx.why(id));
        assert_eq!((fx.read("pages/b.png").unwrap(), fx.read("a.png").unwrap()), (saved.to_vec(), b"the original a.png".to_vec()));
        assert_eq!(fx.rows(), rows);
        fx.clean();
    }
}

/// An edit that is lost, as with its process, at any step from the first
/// replacement to the cleanup is taken back whole by one recovery, or, once it
/// was registered, completed whole; nothing private and nothing protected is
/// left, and a scan finds nothing to change.
#[test]
fn a_prompt_edit_lost_at_any_step_is_whole_or_never_was() {
    let points = [0, 2].into_iter().flat_map(|n| [Point::Held(n), Point::Admitted(n), Point::Issued(n), Point::Recorded(n)]).map(|at| (Some(at), None));
    let steps: Vec<_> = points.chain([Moment::Settled, Moment::Finished, Moment::Registered].map(|at| (None, Some(at)))).collect();
    assert_eq!(steps.len(), 11);
    thread::scope(|scope| {
        for (point, moment) in steps {
            scope.spawn(move || {
                let what = format!("{point:?} {moment:?}");
                let (fx, specification) = project();
                let before = fx.project();
                assert!(lose(&fx, &specification, point, moment), "{what}: never got there");
                assert_ne!(fx.phases(), ["settled"], "{what}");
                assert_eq!(fx.check().state, JobState::Succeeded, "{what}");
                if moment == Some(Moment::Registered) {
                    assert_eq!(fx.files(), whole(), "{what}");
                } else {
                    assert_eq!(fx.project(), before, "{what}");
                    let logged = "SELECT count(*) FROM application_logs WHERE event = 'prompt_edit.withdrawn' AND message LIKE 'A prompt edit that was not registered%'";
                    assert_eq!(fx.count(logged), 1, "{what}");
                }
                fx.clean();
                assert_eq!(fx.count("SELECT count(*) FROM native_operation_items WHERE pending = 1"), 0, "{what}");
                assert_eq!(fx.scan(), (0, 0, 0), "{what}");
                // And the project is free for the same edit.
                let (id, receiver) = fx.edit(&specification);
                fx.succeeded(id, &receiver);
                assert_eq!(fx.files(), whole(), "{what}");
                fx.clean();
            });
        }
    });
}

/// What a user saved over an edited image that was not registered is theirs: it
/// stays, its original is kept and protected, and goes back once the name is
/// free.
#[test]
fn an_original_whose_name_is_taken_is_kept() {
    let (fx, specification) = project();
    let before = fx.project();
    assert!(lose(&fx, &specification, None, Some(Moment::Finished)));
    fx.write("a.png", b"saved by the artist");
    for _ in 0..2 {
        fx.check();
        fx.idle();
        assert_eq!(fx.read("a.png").unwrap(), b"saved by the artist");
        assert_eq!(holding(&fx.native(), b"the original a.png").len(), 1, "{:?}", names(&fx.native()));
        assert_eq!(fx.phases(), ["attention"]);
    }
    std::fs::remove_file(fx.path("a.png")).unwrap();
    assert_eq!(fx.check().state, JobState::Succeeded);
    assert_eq!(fx.project(), before);
    fx.clean();
}

/// A registration that fails for a reason that trying again does not address
/// takes everything back and leaves no round that could be registered later.
#[test]
fn a_registration_that_fails_takes_everything_back() {
    let (fx, specification) = project();
    let before = fx.project();
    let injected: Injected = Box::new(|_| Some(PersistenceError::Conflict("injected".to_owned())));
    let (id, receiver) = fx.edit_probed(&specification, None, Watch { injected: Some(injected), ..Watch::default() });
    assert!(fx.why(id).contains("the prompt edits could not be registered: "), "{}", fx.why(id));
    let told = receiver.recv_timeout(WAIT).unwrap();
    assert!(!told.registered && matches!(told.end, End::Settled { outcome: "compensated", .. }), "{told:?}");
    use OutputState::{NotPublished, Unchanged};
    assert_eq!(told.outputs.iter().map(|(_, state, _)| *state).collect::<Vec<_>>(), [NotPublished, Unchanged, NotPublished, Unchanged]);
    assert_eq!(fx.project(), before);
    assert_eq!(fx.count("SELECT count(*) FROM native_registration_receipts"), 0);
    fx.clean();
}

/// A stop kills the codec, and after the first image was replaced puts it back;
/// one that comes as the edit is being registered interrupts nothing.
#[test]
fn a_stop_takes_everything_back_until_the_registration() {
    let (fx, specification) = project();
    let before = fx.project();
    fx.hold();
    let (id, _) = fx.edit(&specification);
    wait_until("the codec runs", || !fx.runs().is_empty());
    fx.engine.cancel(id).unwrap();
    assert_eq!(fx.settled(id).state, JobState::Cancelled);
    assert!(!Path::new(&format!("/proc/{}", fx.runs()[0])).exists(), "reaped");
    assert_eq!(fx.project(), before);
    fx.idle();
    assert_eq!(fx.check().state, JobState::Succeeded);
    fx.clean();

    for at in [Some(Point::Recorded(0)), None] {
        let (fx, specification) = project();
        let before = fx.project();
        let job = Arc::new(AtomicUsize::new(0));
        let stop = |engine: Arc<Engine>, job: Arc<AtomicUsize>| {
            move || {
                while job.load(Ordering::SeqCst) == 0 {
                    thread::sleep(Duration::from_millis(1));
                }
                engine.cancel(job.load(Ordering::SeqCst) as u64).unwrap();
            }
        };
        let (now, late) = (stop(Arc::clone(&fx.engine), Arc::clone(&job)), stop(Arc::clone(&fx.engine), Arc::clone(&job)));
        let probe = Probe {
            at: Box::new(move |point, _, _| {
                if Some(point) == at {
                    now();
                }
                Action::Continue
            }),
            decide: None,
        };
        let watch = watching(move |moment| {
            if at.is_none() && moment == Moment::Finished {
                late();
            }
            Action::Continue
        });
        let (id, _) = fx.edit_probed(&specification, Some(probe), watch);
        job.store(id as usize, Ordering::SeqCst);
        if at.is_some() {
            assert_eq!(fx.settled(id).state, JobState::Cancelled);
            assert_eq!(fx.project(), before);
        } else {
            assert_eq!(fx.settled(id).state, JobState::Succeeded);
            assert_eq!(fx.files(), whole());
            assert_eq!(fx.check().state, JobState::Succeeded);
        }
        fx.clean();
    }
}

// ─── Beside other work ──────────────────────────────────────────────────

/// An edit holds up nothing but what touches its images: while it is held in
/// its codec a scan, a conversion and another edit of the project finish, and
/// none waits for its project.
#[test]
fn other_work_of_the_project_goes_on_beside_it() {
    let (fx, _) = project();
    fx.write("c.png", b"c");
    fx.write("d.png", b"d");
    fx.scan();
    fx.hold();
    let (held, held_told) = fx.edit(&fx.edits(&["a.png"]));
    wait_until("it is held in its codec", || fx.runs().len() == 1);
    assert_eq!(fx.scan(), (0, 0, 0));
    fx.answers(Format::Webp, WEBP);
    let free = Arc::new(script(&format!("cat >/dev/null; cat '{}'", fx.roots.path.join("reply").display()), Duration::from_secs(30)));
    fx.converted(&free, &fx.specification(Format::Webp, &["c.png"]));
    let editor = Arc::new(script(&format!("cat >/dev/null; cat '{}'", fx.roots.path.join("edited").display()), Duration::from_secs(30)));
    let (id, receiver) = fx.submit(EditingPrompts::new, &editor, (&fx.edits(&["d.png"]), "edits"), None, Watch::default());
    fx.succeeded(id, &receiver);
    assert_eq!((fx.read("d.png").unwrap(), fx.read("a.png").unwrap()), (EDITED.to_vec(), b"the original a.png".to_vec()));
    assert_eq!(fx.engine.status(held).unwrap().state, JobState::Running);
    fx.release();
    fx.succeeded(held, &held_told);
    assert_eq!(fx.scan(), (0, 0, 0));
    fx.clean();
}
