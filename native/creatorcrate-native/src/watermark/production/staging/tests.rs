//! The whole durable Watermark job: its archives beside its images, the
//! deletion of its sources, and what is left of it wherever it ends. The codec
//! is a stand-in that returns what it is given, so that every output tells what
//! it was made from.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::params;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::super::removal::Moment;
use super::super::tests::{Fixture, WATERMARK_KEY, catalogue, compact, output, settled, source_id, specification, states, outcome};
use super::*;
use crate::archive::tests::{gated_engine, operations, waiting_token};
use crate::codec::tests::script;
use crate::durable::Names;
use crate::generated::hex;
use crate::generated::resumable::{Action, Point, Probe};
use crate::jobs::{Class, Engine, JobState, Released, Snapshot, Work};
use crate::persistence::tests::GENERATION;

const WAIT: Duration = Duration::from_secs(20);
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

fn sha(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// A codec that returns its input for every operation, its manifest for a
/// listing, and logs its runs. Before it renders it runs `render`, with the
/// input at `$f`.
fn codec(fx: &Fixture, render: &str) -> Arc<Codec> {
    let at = |name: &str| format!("'{}'", fx.scratch.path.join(name).display());
    Arc::new(script(
        &format!(
            "echo \"$1\" >> {calls}; f=$(mktemp {scratch}/in-XXXXXX); cat > \"$f\"; case \"$1\" in \
             watermark_render) {render}; cat \"$f\" ;; \
             zip_inspect) n=$(tail -c 4 \"$f\" | od -An -tu1 | awk '{{print $1*16777216+$2*65536+$3*256+$4}}'); tail -c $((n+4)) \"$f\" | head -c \"$n\" ;; \
             *) cat \"$f\" ;; esac; rm -f \"$f\"",
            calls = at("calls"),
            scratch = fx.scratch.path.display(),
        ),
        Duration::from_secs(30),
    ))
}

/// A planned archive of every source: `sizes` names each size's suffix and
/// longest side.
fn archive(path: &str, image: &str, quality: u8, sizes: &[(&str, Option<u64>)]) -> Value {
    let format = path.rsplit_once('.').unwrap().1;
    let mut authorization = json!({
        "kind": format!("watermark-{image}"), "artifact": null,
        "watermark": { "id": 3, "storage_key": WATERMARK_KEY, "mode": "custom" },
    });
    if matches!(format, "cbz" | "cb7") {
        authorization["comic"] = Value::Null;
    }
    json!({
        "format": format, "image_format": image, "quality": quality, "path": path,
        "members": sizes.iter().map(|(suffix, max)| json!({ "suffix": suffix, "max_dimension": max })).collect::<Vec<_>>(),
        "registration": { "relativePath": path },
        "authorization": { "archive": authorization },
    })
}

/// Two sources, a managed Watermark, and a project's file beside them.
fn project() -> Fixture {
    let fx = Fixture::new();
    fx.write("watermarks/logo.png", &[PNG, b" mark"].concat());
    fx.write("7-p/pages/a.png", b"source a");
    fx.write("7-p/b.tif", b"II*\0 source b");
    fx.write("7-p/notes.txt", b"the user's own");
    fx
}

/// Both sources as images, one in two formats.
fn images() -> Value {
    specification(
        "logo.png",
        json!([
            output("pages/a.png", "wm/a_wm.png", "png", None),
            output("pages/a.png", "wm/a_lq.jpg", "jpg", Some(1100)),
            output("b.tif", "wm/b_wm.webp", "webp", None),
        ]),
    )
}

/// [`images`] with an archive, whose sources are deleted.
fn removing() -> Value {
    let mut spec = images();
    spec["archives"] = json!([archive("wm/set.cbz", "jpeg", 85, &[("_wm", None)])]);
    spec["remove_sources"] = json!(["pages/a.png", "b.tif"]);
    spec
}

/// Every file of the project, and the rows of its catalogue.
type Seen = (BTreeMap<String, Vec<u8>>, Vec<String>);

fn rows(fx: &Fixture, sql: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(fx.database()).unwrap();
    let mut statement = conn.prepare(sql).unwrap();
    let rows = statement.query_map([], |row| row.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

fn seen(fx: &Fixture) -> Seen {
    let files = super::super::tests::tree(&fx.path("7-p")).into_iter().filter(|(name, _)| name != super::super::tests::MARKER).collect();
    let recorded = rows(
        fx,
        "SELECT json_array('asset', id, relative_path, generated_by, generated_output_sha256, generated_watermark_id, source_generation) FROM assets
         UNION ALL SELECT json_array('artifact', id, relative_path, generated_by, sha256, generated_watermark_id, generated_mode) FROM generated_artifacts
         ORDER BY 1",
    );
    (files, recorded)
}

/// Publishes a release that has `asset`, or, unpublished, drafts it.
fn release(fx: &Fixture, asset: i64, published: bool) {
    let conn = rusqlite::Connection::open(fx.database()).unwrap();
    conn.execute(
        "INSERT INTO releases (project_id, title, published_date) VALUES (7, 'r', CASE WHEN ?1 THEN '2026-01-01' END)",
        params![published],
    )
    .unwrap();
    conn.execute("INSERT INTO release_assets (release_id, asset_id) VALUES (?1, ?2)", params![conn.last_insert_rowid(), asset]).unwrap();
}

fn job(fx: &Fixture, codec: &Arc<Codec>) -> StageWatermarks {
    create(Arc::clone(&fx.composition), Arc::clone(codec), "7".to_owned())
}

/// What a test does at a point of the publication, or at a moment of the
/// removal after it; `true` loses the job there.
type At = Box<dyn FnMut(Option<Point>, Option<Moment>) -> bool + Send>;

fn watched(mut job: StageWatermarks, at: At) -> StageWatermarks {
    let at = Arc::new(std::sync::Mutex::new(at));
    let other = Arc::clone(&at);
    let action = |lose: bool| if lose { Action::Lose } else { Action::Continue };
    job.probe = Some(Probe { at: Box::new(move |point, _, _| action(at.lock().unwrap()(Some(point), None))), decide: None });
    job.watch = removal::Watch(Some(Box::new(move |moment| action(other.lock().unwrap()(None, Some(moment))))));
    job
}

/// Runs the recovery check of project 7.
fn check(fx: &Fixture, engine: &Engine, submission: u64) -> Snapshot {
    let check = json!({
        "kind": "recovery", "project": "7", "action": "check",
        "scope": { "project_id": 7, "directory": "7-p", "archived": false },
    });
    let request = crate::recovery::job::parse(check.as_object().unwrap(), "7", engine).unwrap();
    crate::recovery::generated::writing(engine, &fx.database());
    let (projects, native) = (fx.scratch.path.join("projects"), fx.scratch.path.join("native"));
    let composition = Composition::open(&fx.database(), GENERATION, &projects, &native, "projects").unwrap().with_dispositions(generated::disposition);
    let id = engine.submit(submission, "7", Work::Recovery { composition: Arc::new(composition), request }).unwrap().id;
    settled(engine, id)
}

fn failure(done: &Snapshot) -> &str {
    let JobState::Failed(why) = &done.state else { panic!("{done:?}") };
    why
}

/// Nothing of an ended job is held: no capacity of any kind, once its result is
/// released, no owner, and nothing private on storage. A report that was
/// published ([`outcome`]) keeps its own until it is evicted.
fn clean(fx: &Fixture, engine: &Engine, id: u64) {
    let unpublished = engine.result_slots_taken() > 0;
    if let Some((result, _)) = engine.result_status(id).unwrap() {
        let _ = engine.release_result(id, result, Released::Acknowledged);
    }
    assert_eq!(engine.result_slots_taken(), 0);
    for resource in Resource::ALL.into_iter().filter(|resource| unpublished || *resource != Resource::Reports) {
        wait_until(resource.name(), || engine.resources().in_use(resource) == Need::default());
    }
    assert!(engine.owned_operations(GENERATION).is_empty());
    assert_eq!(fx.pending(), 0);
    assert!(fx.native().is_empty(), "{:?}", fx.native());
}

/// The parts and the header of a codec input.
fn split(prepared: &[u8]) -> (Vec<&[u8]>, Value) {
    let (data, trailer) = prepared.split_at(prepared.len() - 4);
    let (mut parts, header) = data.split_at(data.len() - u32::from_be_bytes(trailer.try_into().unwrap()) as usize);
    let header: Value = serde_json::from_slice(header).unwrap();
    let mut split = Vec::new();
    for size in header["parts"].as_array().into_iter().flatten().chain(header["entries"].as_array().into_iter().flatten().map(|entry| &entry["size"])) {
        let (part, rest) = parts.split_at(size.as_u64().unwrap() as usize);
        split.push(part);
        parts = rest;
    }
    assert!(parts.is_empty());
    (split, header)
}

// ─── Archives ───────────────────────────────────────────────────────────

/// The images and the archives of them are one operation with one registration:
/// an archive's members are every source, in the order of the selection, in
/// each of its sizes, rendered from the source itself in the archive's format
/// and quality, and never lossless. Their rows are the Watermark's.
#[test]
fn archives_are_made_from_the_sources_and_registered_with_the_images() {
    let fx = project();
    let mut spec = images();
    spec["options"]["quality"] = json!(99);
    spec["options"]["webpLossless"] = json!(true);
    spec["archives"] = json!([
        archive("wm/set_jpg_q80.zip", "jpeg", 80, &[("_wm", None), ("_lq", Some(1100))]),
        archive("wm/set_webp_q90.7z", "webp", 90, &[("_wm", None)]),
        archive("wm/p.cbz", "jpeg", 85, &[("_lq", Some(1100))]),
    ]);
    let engine = gated_engine();
    let id = fx.submit_create(&engine, &codec(&fx, "true"), 1, &spec);
    let done = settled(&engine, id);
    assert_eq!(done.state, JobState::Succeeded, "{done:?}");
    // The Watermark, three images, and five, three and three steps of archives.
    assert_eq!((done.progress.completed, done.progress.total), (15, 15));

    let told = outcome(&engine, &done);
    assert_eq!(told["registered"], true);
    let published: Vec<(String, String)> = ["wm/a_wm.png", "wm/a_lq.jpg", "wm/b_wm.webp", "wm/set_jpg_q80.zip", "wm/set_webp_q90.7z", "wm/p.cbz"]
        .map(|path| (path.to_owned(), "published".to_owned()))
        .to_vec();
    assert_eq!(states(&told), published);

    for (path, image, quality, members) in [
        (
            "wm/set_jpg_q80.zip",
            "jpeg",
            80,
            &[("pages/a_wm.jpg", 0, None), ("pages/a_lq.jpg", 0, Some(1100)), ("b_wm.jpg", 1, None), ("b_lq.jpg", 1, Some(1100))][..],
        ),
        ("wm/set_webp_q90.7z", "webp", 90, &[("pages/a_wm.webp", 0, None), ("b_wm.webp", 1, None)]),
        ("wm/p.cbz", "jpeg", 85, &[("pages/a_lq.jpg", 0, Some(1100)), ("b_lq.jpg", 1, Some(1100))]),
    ] {
        let bytes = std::fs::read(fx.path(&format!("7-p/{path}"))).unwrap();
        let (held, manifest) = split(&bytes);
        let names: Vec<&str> = manifest["entries"].as_array().unwrap().iter().map(|entry| entry["name"].as_str().unwrap()).collect();
        assert_eq!(names, members.iter().map(|(name, ..)| *name).collect::<Vec<_>>(), "{path}");
        for (member, (name, source, max)) in held.iter().zip(members) {
            let (parts, header) = split(member);
            assert_eq!(parts[0], [&b"source a"[..], b"II*\0 source b"][*source], "{path}: {name}");
            assert_eq!((&header["format"], &header["maxDimension"]), (&json!(image), &json!(max)), "{path}: {name}");
            assert_eq!((&header["options"]["quality"], &header["options"]["webpLossless"]), (&json!(quality), &json!(false)));
            assert_eq!(header["options"]["fixedWatermarkWidthPx"], spec["options"]["fixedWatermarkWidthPx"]);
            assert_eq!(header["scaleMap"], spec["scale_map"]);
        }
        let conn = rusqlite::Connection::open(fx.database()).unwrap();
        let row: (String, String, String, i64, String, i64) = conn
            .query_row(
                "SELECT kind, generated_by, generated_mode, generated_watermark_id, sha256, size_bytes FROM generated_artifacts
                 WHERE project_id = 7 AND relative_path = ?1 AND output_provenance LIKE 'v1:%'",
                [path],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )
            .unwrap();
        assert_eq!(row, (format!("watermark-{image}"), "watermark".into(), "custom".into(), 3, sha(&bytes), bytes.len() as i64));
    }
    // The images keep the options the archives set aside.
    let image = std::fs::read(fx.path("7-p/wm/b_wm.webp")).unwrap();
    assert_eq!(split(&image).1["options"], spec["options"]);
    assert_eq!(rows(&fx, "SELECT json_array(registration_round) FROM native_registration_receipts"), ["[1]"], "one transaction");
    assert_eq!(operations(&fx.database()), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert_eq!(rows(&fx, "SELECT label FROM native_operations"), ["Watermark"]);
    assert_eq!(std::fs::read(fx.path("7-p/pages/a.png")).unwrap(), b"source a");
    clean(&fx, &engine, id);
    assert!(engine.join().settled());
}

/// An archive whose member cannot be rendered fails alone, and so does an
/// archive whose destination is taken; the images and the other archive are
/// registered. With every image skipped, the archives are the operation.
#[test]
fn an_archive_fails_alone_and_needs_no_image_beside_it() {
    let fx = project();
    fx.write("7-p/wm/taken.zip", b"not ours");
    let mut spec = images();
    spec["archives"] = json!([
        archive("wm/taken.zip", "jpeg", 80, &[("_wm", None)]),
        archive("wm/broken.zip", "jpeg", 41, &[("_wm", None)]),
        archive("wm/whole.7z", "webp", 90, &[("_wm", None)]),
    ]);
    let failing = codec(&fx, "if grep -q '\"quality\":41' \"$f\"; then echo no member >&2; exit 3; fi");
    let engine = gated_engine();
    let id = fx.submit_create(&engine, &failing, 1, &spec);
    let done = settled(&engine, id);
    assert!(failure(&done).contains("\"wm/taken.zip\" was not published"), "{done:?}");
    let told = outcome(&engine, &done);
    assert_eq!(told["registered"], true);
    let ended: Vec<String> = states(&told).into_iter().map(|(_, state)| state).collect();
    assert_eq!(ended, ["published", "published", "published", "not_published", "not_published", "published"]);
    assert_eq!(told["images"][3]["reason"], "occupied");
    assert!(told["images"][4]["detail"].as_str().unwrap().contains("no member"), "{told}");
    assert_eq!(std::fs::read(fx.path("7-p/wm/taken.zip")).unwrap(), b"not ours");
    assert!(!fx.path("7-p/wm/broken.zip").exists());
    assert_eq!(rows(&fx, "SELECT relative_path FROM generated_artifacts"), ["wm/whole.7z"]);
    clean(&fx, &engine, id);

    let mut alone = specification("logo.png", json!([]));
    alone["archives"] = json!([archive("wm/alone.zip", "jpeg", 80, &[("_wm", None)])]);
    alone["sources"] = json!(null);
    let mut alone = compact(&alone);
    alone["sources"] = json!({ "ids": [source_id("b.tif")], "paths": ["b.tif"] });
    let id = submit(&fx, &engine, job(&fx, &codec(&fx, "true")), 2, &alone, 1);
    let done = settled(&engine, id);
    assert_eq!(done.state, JobState::Succeeded, "{done:?}");
    let bytes = std::fs::read(fx.path("7-p/wm/alone.zip")).unwrap();
    assert_eq!(split(split(&bytes).0[0]).0[0], b"II*\0 source b");
    assert_eq!(states(&outcome(&engine, &done)), [("wm/alone.zip".to_owned(), "published".to_owned())]);
    clean(&fx, &engine, id);
}

/// Submits a compact specification as it is.
fn submit(fx: &Fixture, engine: &Engine, job: StageWatermarks, submission: u64, spec: &Value, paths: usize) -> u64 {
    crate::recovery::generated::writing(engine, &fx.database());
    let id = engine.submit_result_bearing(submission, "7", Work::Continuation(Box::new(job))).unwrap().id;
    let token = waiting_token(engine, id);
    let bytes = spec.to_string().into_bytes();
    engine.proceed(id, &token, Some(Declared { bytes: bytes.len(), paths }), 0, &bytes, true).unwrap();
    id
}

/// An archive the Watermark made before is replaced while it holds the bytes
/// recorded of it, and only under its own row: one of another producer, or of
/// another Watermark, is refused at its admission with nothing captured.
#[test]
fn an_archive_is_replaced_only_as_the_watermarks_own() {
    for (owned, producer, watermark) in [(true, "watermark", 3), (false, "archives", 3), (false, "watermark", 4)] {
        let fx = project();
        fx.write("7-p/wm/set.zip", b"made before");
        let conn = rusqlite::Connection::open(fx.database()).unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height) VALUES (4, 'other', 'wm-4.png', '{}', 1, 1)",
            "0".repeat(64)
        ))
        .unwrap();
        conn.execute("INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height) VALUES (3, 'test', ?1, ?2, 1, 1)", params![WATERMARK_KEY, "0".repeat(64)])
            .unwrap();
        conn.execute(
            "INSERT INTO generated_artifacts (id, project_id, relative_path, kind, generated_by, generated_mode, generated_watermark_id, sha256, size_bytes)
             VALUES (70, 7, 'wm/set.zip', 'watermark-jpeg', ?1, 'custom', ?2, ?3, 11)",
            params![producer, watermark, sha(b"made before")],
        )
        .unwrap();
        let mut planned = archive("wm/set.zip", "jpeg", 80, &[("_wm", None)]);
        planned["incumbent"] = json!({ "sha256": sha(b"made before") });
        planned["authorization"]["archive"]["artifact"] = json!({ "id": 70, "sha256": sha(b"made before"), "output_provenance": null });
        let mut spec = images();
        spec["archives"] = json!([planned]);
        let engine = gated_engine();
        let id = fx.submit_create(&engine, &codec(&fx, "true"), 1, &spec);
        let done = settled(&engine, id);
        let told = outcome(&engine, &done);
        let now = std::fs::read(fx.path("7-p/wm/set.zip")).unwrap();
        if owned {
            assert_eq!(done.state, JobState::Succeeded, "{done:?}");
            assert_eq!(told["images"][3]["state"], "replaced");
            assert_ne!(now, b"made before");
            assert_eq!(rows(&fx, "SELECT json_array(id, sha256) FROM generated_artifacts"), [json!([70, sha(&now)]).to_string()]);
        } else {
            assert_eq!(told["images"][3]["reason"], "not_admitted", "{told}");
            assert_eq!(now, b"made before");
        }
        clean(&fx, &engine, id);
    }
}

/// The managed Watermark is deleted once everything is public, before the
/// registration: what was admitted under it is registered without it, images
/// and archives alike, and nothing is attributed to another that took its
/// number (WP3-D4).
#[test]
fn outputs_of_a_watermark_deleted_since_are_registered_without_it() {
    let fx = project();
    let mut spec = images();
    spec["archives"] = json!([archive("wm/set.zip", "jpeg", 80, &[("_wm", None)])]);
    let database = fx.database();
    let engine = gated_engine();
    let deleting = watched(
        job(&fx, &codec(&fx, "true")),
        Box::new(move |point, _| {
            if point == Some(Point::Finished) {
                let conn = rusqlite::Connection::open(&database).unwrap();
                conn.execute_batch(&format!(
                    "DELETE FROM watermarks WHERE id = 3;
                     INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height) VALUES (3, 'another', 'wm-another.png', '{}', 1, 1);",
                    "1".repeat(64)
                ))
                .unwrap();
            }
            false
        }),
    );
    let id = fx.submit(&engine, deleting, 1, &spec);
    let done = settled(&engine, id);
    assert_eq!(done.state, JobState::Succeeded, "{done:?}");
    let attributed = |table: &str| rows(&fx, &format!("SELECT json_array(count(*), count(generated_watermark_id)) FROM {table} WHERE generated_by = 'watermark'"));
    assert_eq!((attributed("assets"), attributed("generated_artifacts")), (vec!["[3,0]".to_owned()], vec!["[1,0]".to_owned()]));
    clean(&fx, &engine, id);
}

// ─── The deletion of the sources ────────────────────────────────────────

/// Once everything made of them is registered, the sources are gone with their
/// rows, in the one transaction that registers the rest; a draft release does
/// not keep them, and what generated rows say of them stays as it was made.
#[test]
fn sources_are_deleted_with_their_rows_once_everything_is_registered() {
    let fx = project();
    let spec = removing();
    catalogue(&fx.database(), &spec);
    release(&fx, source_id("b.tif"), false);
    let engine = gated_engine();
    let id = fx.submit_create(&engine, &codec(&fx, "true"), 1, &spec);
    let done = settled(&engine, id);
    assert_eq!(done.state, JobState::Succeeded, "{done:?}");
    let told = outcome(&engine, &done);
    assert!(states(&told).iter().all(|(_, state)| state == "published") && told["registered"] == true, "{told}");
    let (files, recorded) = seen(&fx);
    let left: Vec<&str> = files.keys().map(String::as_str).collect();
    assert_eq!(left, ["notes.txt", "wm/a_lq.jpg", "wm/a_wm.png", "wm/b_wm.webp", "wm/set.cbz"]);
    assert_eq!(recorded.len(), 4, "{recorded:?}");
    assert_eq!(rows(&fx, "SELECT DISTINCT generated_source_relative_path FROM assets ORDER BY 1"), ["b.tif", "pages/a.png"]);
    assert_eq!(rows(&fx, "SELECT json_array(registration_round) FROM native_registration_receipts"), ["[1]"]);
    assert_eq!(rows(&fx, "SELECT label FROM native_operations"), [REMOVING.label]);
    assert_eq!(operations(&fx.database()), [("settled".to_owned(), Some("resolved".to_owned()))]);
    clean(&fx, &engine, id);
}

/// A source a published release has is never deleted, whether the release is
/// published before the job begins, once everything is public, or once the
/// source was taken out and only the registration is left: the whole run is
/// taken back, and what it replaced is where it was.
#[test]
fn a_published_release_keeps_its_source_at_every_check() {
    for when in ["before", "admission", "registration"] {
        let fx = project();
        fx.write("7-p/wm/a_wm.png", b"made before");
        let mut spec = removing();
        spec["outputs"][0]["incumbent"] = json!({ "sha256": sha(b"made before") });
        catalogue(&fx.database(), &super::super::tests::authorize(&spec));
        let before = seen(&fx);
        let engine = gated_engine();
        let codec = codec(&fx, "true");
        let protected = source_id("b.tif");
        if when == "before" {
            release(&fx, protected, true);
        }
        let reached = Arc::new(AtomicBool::new(when == "before"));
        let taken = Arc::new(AtomicBool::new(false));
        let (there, out, database) = (Arc::clone(&reached), Arc::clone(&taken), fx.database());
        let publishing = watched(
            job(&fx, &codec),
            Box::new(move |point, moment| {
                out.fetch_or(moment == Some(Moment::Issued(1)), Ordering::SeqCst);
                let now = match when {
                    "admission" => point == Some(Point::Recorded(3)),
                    "registration" => moment == Some(Moment::Finished),
                    _ => false,
                };
                if now {
                    let conn = rusqlite::Connection::open(&database).unwrap();
                    conn.execute("INSERT INTO releases (id, project_id, title, published_date) VALUES (9, 7, 'r', '2026-01-01')", []).unwrap();
                    conn.execute("INSERT INTO release_assets (release_id, asset_id) VALUES (9, ?1)", [protected]).unwrap();
                    there.store(true, Ordering::SeqCst);
                }
                false
            }),
        );
        let id = fx.submit(&engine, publishing, 1, &spec);
        let done = settled(&engine, id);
        assert!(reached.load(Ordering::SeqCst), "{when}");
        assert_eq!(taken.load(Ordering::SeqCst), when == "registration", "{when}: whether the source ever left its place");
        let refusal = format!("Assets associated with a published release cannot be deleted: {protected}.");
        assert!(failure(&done).contains(&refusal), "{when}: {done:?}");
        assert_eq!(seen(&fx), before, "{when}");
        if when == "before" {
            assert!(operations(&fx.database()).is_empty() && !fx.scratch.path.join("calls").exists(), "nothing was rendered or recorded");
        } else {
            assert_eq!(operations(&fx.database()), [("settled".to_owned(), Some("compensated".to_owned()))], "{when}");
            assert!(rows(&fx, "SELECT reason FROM native_registration_refusals").is_empty(), "{when}: a closed round is never retried");
            assert!(states(&outcome(&engine, &done)).iter().all(|(_, state)| state == "not_published"), "{when}");
        }
        clean(&fx, &engine, id);
    }
}

/// An archive is registered only as what its operation made: with a record that
/// names another mode nothing is registered, and no source is lost.
#[test]
fn an_archive_recorded_for_another_watermark_registers_nothing() {
    let fx = project();
    let engine = gated_engine();
    let database = fx.database();
    let altered = watched(
        job(&fx, &codec(&fx, "true")),
        Box::new(move |_, moment| {
            if moment == Some(Moment::Finished) {
                let conn = rusqlite::Connection::open(&database).unwrap();
                let renamed = "UPDATE native_operation_items SET registration_context = replace(registration_context, '\"mode\":\"custom\"', '\"mode\":\"social\"')
                     WHERE path = 'wm/set.cbz' AND registration_context LIKE '%\"mode\":\"custom\"%'";
                assert_eq!(conn.execute(renamed, []).unwrap(), 1);
            }
            false
        }),
    );
    let id = fx.submit(&engine, altered, 1, &removing());
    let done = settled(&engine, id);
    assert!(matches!(done.state, JobState::Failed(_)), "{done:?}");
    assert!(rows(&fx, "SELECT relative_path FROM generated_artifacts").is_empty());
    assert!(rows(&fx, "SELECT relative_path FROM assets WHERE generated_by IS NOT NULL").is_empty());
    let native = super::super::tests::tree(&fx.scratch.path.join("native"));
    for (source, contents) in [("pages/a.png", &b"source a"[..]), ("b.tif", b"II*\0 source b")] {
        assert!(fx.path(&format!("7-p/{source}")).exists() || native.iter().any(|(_, kept)| kept == contents), "{source}");
    }
}

/// A source saved over since it was rendered is not what was watermarked: it
/// stays, and the run is taken back. One that changes between two renderings of
/// it ends the run before anything is published.
#[test]
fn a_source_that_changed_is_never_deleted() {
    let fx = project();
    let spec = removing();
    let edited = fx.path("7-p/b.tif");
    let engine = gated_engine();
    let editing = watched(
        job(&fx, &codec(&fx, "true")),
        Box::new(move |_, moment| {
            if moment == Some(Moment::Admitted(1)) {
                std::fs::write(&edited, b"II*\0 source c").unwrap();
            }
            false
        }),
    );
    let id = fx.submit(&engine, editing, 1, &spec);
    let done = settled(&engine, id);
    assert!(failure(&done).contains("source \"b.tif\": it no longer holds what was converted"), "{done:?}");
    let files = seen(&fx).0;
    assert_eq!((&files["b.tif"][..], &files["pages/a.png"][..]), (&b"II*\0 source c"[..], &b"source a"[..]));
    assert_eq!(files.len(), 3, "{files:?}");
    clean(&fx, &engine, id);

    let once = format!("if [ ! -e '{0}' ]; then : > '{0}'; printf 'source A' > '{1}'; fi", fx.scratch.path.join("once").display(), fx.path("7-p/pages/a.png").display());
    let id = fx.submit_create(&engine, &codec(&fx, &once), 2, &spec);
    let done = settled(&engine, id);
    assert!(failure(&done).contains("changed while it was rendered"), "{done:?}");
    assert_eq!(seen(&fx).0.len(), 3);
    assert!(check(&fx, &engine, 3).state == JobState::Succeeded);
    clean(&fx, &engine, id);
}

/// A run that deletes its sources is whole or never was: an output that cannot
/// be rendered or whose destination is taken ends it before anything is
/// published, one refused as it is published takes back the others, and so does
/// a stop once a source was taken out.
#[test]
fn a_run_that_cannot_be_whole_leaves_everything_as_it_was() {
    for why in ["render", "taken", "occupied", "stop"] {
        let fx = project();
        if why == "taken" {
            fx.write("7-p/wm/b_wm.webp", b"not ours");
        }
        let spec = removing();
        catalogue(&fx.database(), &spec);
        let mut before = seen(&fx);
        let engine = gated_engine();
        let render = if why == "render" { "if grep -q 'source b' \"$f\"; then echo broken >&2; exit 3; fi" } else { "true" };
        let taken = fx.path("7-p/wm/b_wm.webp");
        let (stop, stopped) = mpsc::channel::<()>();
        let (go, gone) = mpsc::channel::<()>();
        let ending = watched(
            job(&fx, &codec(&fx, render)),
            Box::new(move |point, moment| {
                if why == "occupied" && point == Some(Point::Recorded(1)) {
                    std::fs::write(&taken, b"not ours").unwrap();
                }
                if why == "stop" && moment == Some(Moment::Recorded(0)) {
                    stop.send(()).unwrap();
                    gone.recv_timeout(WAIT).unwrap();
                }
                false
            }),
        );
        let id = fx.submit(&engine, ending, 1, &spec);
        if why == "stop" {
            stopped.recv_timeout(WAIT).unwrap();
            assert!(!fx.path("7-p/pages/a.png").exists(), "the first source is out");
            assert!(engine.cancel(id).unwrap().stop_requested);
            go.send(()).unwrap();
        }
        let done = settled(&engine, id);
        match why {
            "render" => assert!(failure(&done).contains("broken"), "{done:?}"),
            "taken" => assert!(failure(&done).contains("replacing it is not authorized"), "{done:?}"),
            "occupied" => {
                assert!(failure(&done).contains("\"wm/b_wm.webp\" was not published (occupied"), "{done:?}");
                before.0.insert("wm/b_wm.webp".to_owned(), b"not ours".to_vec());
            }
            _ => assert_eq!(done.state, JobState::Cancelled, "{done:?}"),
        }
        assert_eq!(seen(&fx), before, "{why}");
        // What was prepared and never begun is recovery's to clear.
        assert_eq!(check(&fx, &engine, 2).state, JobState::Succeeded);
        clean(&fx, &engine, id);
    }
}

/// A job that is lost, as with its process, at any step from the first
/// publication to the cleanup is taken back whole, files and rows, or, once its
/// registration committed, is completed whole. One recovery leaves nothing
/// private and nothing protected.
#[test]
fn a_run_lost_at_any_step_is_whole_or_never_was() {
    let points = (0..4).flat_map(|n| [Point::Held(n), Point::Admitted(n), Point::Issued(n), Point::Recorded(n)]).map(|at| (Some(at), None));
    let moments = (0..2)
        .flat_map(|n| [Moment::Admitted(n), Moment::Issued(n), Moment::Recorded(n)])
        .chain([Moment::Finished, Moment::Registered])
        .map(|at| (None, Some(at)));
    let steps: Vec<(Option<Point>, Option<Moment>)> = points.chain(moments).collect();
    thread::scope(|scope| {
        for lane in 0..4 {
            let steps = &steps;
            scope.spawn(move || {
                for (point, moment) in steps.iter().skip(lane).step_by(4).copied() {
                    let what = format!("{point:?} {moment:?}");
                    let fx = project();
                    fx.write("7-p/wm/a_wm.png", b"made before");
                    let mut spec = removing();
                    spec["outputs"][0]["incumbent"] = json!({ "sha256": sha(b"made before") });
                    catalogue(&fx.database(), &super::super::tests::authorize(&spec));
                    let before = seen(&fx);
                    let engine = gated_engine();
                    let reached = Arc::new(AtomicBool::new(false));
                    let there = Arc::clone(&reached);
                    let lost = watched(
                        job(&fx, &codec(&fx, "true")),
                        Box::new(move |at, then| {
                            let here = (point.is_some() && at == point) || (moment.is_some() && then == moment);
                            there.fetch_or(here, Ordering::SeqCst);
                            here
                        }),
                    );
                    let id = fx.submit(&engine, lost, 1, &spec);
                    settled(&engine, id);
                    assert!(reached.load(Ordering::SeqCst), "{what}: never got there");
                    let kept: Vec<PathBuf> = ["pages/a.png", "b.tif"].iter().map(|source| fx.path(&format!("7-p/{source}"))).collect();
                    assert!(
                        kept.iter().all(|source| source.exists()) || fx.native().iter().any(|name| name.ends_with(".png") || name.ends_with(".tif")),
                        "{what}: a source is in neither place"
                    );
                    assert_eq!(check(&fx, &engine, 2).state, JobState::Succeeded, "{what}");
                    let after = seen(&fx);
                    if moment == Some(Moment::Registered) {
                        assert!(!after.0.contains_key("b.tif") && !after.0.contains_key("pages/a.png"), "{what}");
                        assert_eq!((after.0.len(), after.1.len()), (5, 4), "{what}: {after:?}");
                    } else {
                        assert_eq!(after, before, "{what}");
                    }
                    clean(&fx, &engine, id);
                }
            });
        }
    });
}

/// A source another job still reads is taken out only once that read ends: the
/// run waits for it holding no worker, with everything made of it public. A job
/// that wants to read a source on its way out waits for the run instead, and
/// then finds its selection gone.
#[test]
fn a_source_is_taken_out_and_read_by_one_job_at_a_time() {
    let fx = project();
    let engine = Arc::new(
        Engine::new(crate::jobs::Limits {
            specification_bytes: 1 << 20,
            affected_paths: 100,
            result_slots: 4,
            codec_slots: 2,
            execution_threads: 3,
            ..crate::jobs::Limits::QUALIFICATION
        })
        .unwrap(),
    );
    let held = fx.scratch.path.join("held");
    let waiting = codec(&fx, &format!("while [ ! -e '{}' ]; do sleep 0.01; done", held.display()));
    let reading = |path: &str| specification("logo.png", json!([output("b.tif", path, "png", None)]));
    let reader = fx.submit_create(&engine, &waiting, 1, &reading("other/b.png"));
    wait_until("the reader renders", || engine.summary().codec == 1);

    let (out, at) = mpsc::channel::<()>();
    let (go, gone) = mpsc::channel::<()>();
    let deleting = watched(
        job(&fx, &codec(&fx, "true")),
        Box::new(move |_, moment| {
            if moment == Some(Moment::Issued(1)) {
                out.send(()).unwrap();
                gone.recv_timeout(WAIT).unwrap();
            }
            false
        }),
    );
    let deleting = fx.submit(&engine, deleting, 2, &removing());
    wait_until("the first source is out", || !fx.path("7-p/pages/a.png").exists());
    assert!(at.recv_timeout(Duration::from_millis(150)).is_err(), "a source was taken out while it was read");
    assert!(fx.path("7-p/b.tif").exists() && fx.path("7-p/wm/set.cbz").exists());
    std::fs::write(&held, b"").unwrap();
    at.recv_timeout(WAIT).unwrap();
    assert!(!fx.path("7-p/b.tif").exists());

    let late = fx.submit_create(&engine, &codec(&fx, "true"), 3, &reading("late/b.png"));
    thread::sleep(Duration::from_millis(100));
    assert_eq!(engine.status(late).unwrap().state, JobState::Running, "it waits for the run's claims");
    go.send(()).unwrap();
    for id in [reader, deleting] {
        let done = settled(&engine, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
    }
    assert!(failure(&settled(&engine, late)).contains("is no longer in the project"));
    let files = seen(&fx).0;
    assert!(files.contains_key("wm/b_wm.webp") && !files.contains_key("b.tif") && !files.contains_key("late/b.png"), "{files:?}");
    assert_eq!(split(&files["other/b.png"]).0[0], b"II*\0 source b", "it was read whole");
}

/// From the first effect of each call, the link of a free output, the capture
/// of an incumbent and the capture of a source, until the write owner accepted
/// the request that records it, the thread that issued it allocates nothing:
/// no shortage of memory can leave an effect without its record.
#[test]
fn an_issued_call_allocates_nothing_until_its_recording_is_accepted() {
    use crate::allocations::{measured, prime};
    let fx = project();
    fx.write("7-p/pages/measured-source.png", b"source m");
    fx.write("7-p/wm/measured-replaced.png", b"made before");
    let source = "pages/measured-source.png";
    let mut spec = specification(
        "logo.png",
        json!([output(source, "wm/measured-free.png", "png", None), output(source, "wm/measured-replaced.png", "png", None)]),
    );
    spec["outputs"][1]["incumbent"] = json!({ "sha256": sha(b"made before") });
    spec["remove_sources"] = json!([source]);
    let engine = gated_engine();
    // A published name is measured by itself, a source by its path.
    let calls = ["measured-free.png", "measured-replaced.png", source].map(prime);
    let id = fx.submit_create(&engine, &codec(&fx, "true"), 1, &spec);
    let done = settled(&engine, id);
    assert_eq!(done.state, JobState::Succeeded, "{done:?}");
    assert!(!fx.path("7-p/pages/measured-source.png").exists());
    assert_eq!(calls.map(measured), [Some(0); 3]);
    clean(&fx, &engine, id);
}

/// A refusal recorded beside the receipt of a round that committed: its
/// cleanup withholds everything. What was replaced and the sources stay where
/// they were put, protected, and nothing is settled. Once the records agree
/// again, recovery disposes of them.
#[test]
fn contradicting_records_withhold_every_disposal() {
    let fx = project();
    fx.write("7-p/wm/a_wm.png", b"made before");
    let mut spec = removing();
    spec["outputs"][0]["incumbent"] = json!({ "sha256": sha(b"made before") });
    let engine = gated_engine();
    let database = fx.database();
    let contradicted = watched(
        job(&fx, &codec(&fx, "true")),
        Box::new(move |_, moment| {
            if moment == Some(Moment::Registered) {
                let conn = rusqlite::Connection::open(&database).unwrap();
                conn.busy_timeout(WAIT).unwrap();
                let refused = "INSERT INTO native_registration_refusals (operation_id, registration_round, permit_token, reason, refused_at)
                     SELECT operation_id, registration_round, permit_token, 'inserted after the commit', 0 FROM native_registration_receipts";
                assert_eq!(conn.execute(refused, []).unwrap(), 1);
            }
            false
        }),
    );
    let id = fx.submit(&engine, contradicted, 1, &spec);
    settled(&engine, id);
    let held = |contents: &[u8]| {
        let native = super::super::tests::tree(&fx.scratch.path.join("native"));
        native.iter().any(|(_, kept)| kept == contents)
    };
    let kept: [&[u8]; 3] = [b"made before", b"source a", b"II*\0 source b"];
    assert!(kept.iter().all(|contents| held(contents)), "{:?}", fx.native());
    assert!(operations(&fx.database()).iter().all(|(phase, outcome)| phase != "settled" && outcome.is_none()));
    check(&fx, &engine, 2);
    assert!(kept.iter().all(|contents| held(contents)), "recovery withholds them too: {:?}", fx.native());

    rusqlite::Connection::open(fx.database()).unwrap().execute("DELETE FROM native_registration_refusals", []).unwrap();
    assert_eq!(check(&fx, &engine, 3).state, JobState::Succeeded);
    assert_eq!(operations(&fx.database()), [("settled".to_owned(), Some("resolved".to_owned()))]);
    assert!(!fx.path("7-p/b.tif").exists() && fx.path("7-p/wm/a_wm.png").exists());
    clean(&fx, &engine, id);
}

// ─── Capacity ───────────────────────────────────────────────────────────

/// However a job ends, registered, refused, stale, skipped or stopped, nothing
/// of any capacity stays held once its result is released, its result slot
/// included.
#[test]
fn a_job_leaves_nothing_reserved_however_it_ends() {
    for (ends, deletes) in [("registered", false), ("registered", true), ("refused", false), ("stale", true), ("skipped", false), ("stopped", false), ("stopped", true)] {
        let fx = project();
        let mut spec = if deletes { removing() } else { images() };
        if ends == "skipped" {
            spec["outputs"] = json!([]);
        }
        catalogue(&fx.database(), &spec);
        if ends == "stale" {
            rusqlite::Connection::open(fx.database()).unwrap().execute("UPDATE assets SET relative_path = 'moved.tif' WHERE id = ?1", [source_id("b.tif")]).unwrap();
        }
        let go = fx.scratch.path.join("go");
        let codec = codec(&fx, &format!("while [ ! -e '{}' ]; do sleep 0.01; done", go.display()));
        let engine = gated_engine();
        let id = fx.submit_create(&engine, &codec, 1, &spec);
        if !matches!(ends, "stale" | "skipped") {
            wait_until("it renders", || rows(&fx, "SELECT phase FROM native_operations") == ["preparing"] && engine.summary().codec == 1);
            match ends {
                "refused" => fx.write("7-p/wm/b_wm.webp", b"another file"),
                "stopped" => assert!(engine.cancel(id).unwrap().stop_requested),
                _ => {}
            }
        }
        std::fs::write(&go, b"").unwrap();
        let done = settled(&engine, id);
        match ends {
            "registered" | "skipped" => assert_eq!(done.state, JobState::Succeeded, "{done:?}"),
            "refused" => assert!(failure(&done).contains("wm/b_wm.webp"), "{done:?}"),
            "stale" => assert!(failure(&done).contains("stale authorization: selected asset"), "{done:?}"),
            _ => assert_eq!(done.state, JobState::Cancelled, "{done:?}"),
        }
        assert_eq!(check(&fx, &engine, 2).state, JobState::Succeeded);
        clean(&fx, &engine, id);
        assert!(engine.join().settled());
    }
}

/// The end of the session while a codec of the job runs: the codec is killed
/// and reaped, and the job ends within the one deadline with nothing published
/// and no unit held.
#[test]
fn a_retirement_kills_the_running_codec_and_drains_the_job() {
    for deletes in [false, true] {
        let fx = project();
        let pid = fx.scratch.path.join("pid");
        let codec = codec(&fx, &format!("echo $$ > '{}'; while :; do sleep 0.01; done", pid.display()));
        let engine = gated_engine();
        let spec = if deletes { removing() } else { images() };
        let id = fx.submit_create(&engine, &codec, 1, &spec);
        wait_until("the codec runs", || std::fs::read_to_string(&pid).is_ok_and(|pid| pid.ends_with('\n')));
        let before = seen(&fx);
        let started = Instant::now();
        let summary = engine.shutdown_within(Duration::from_secs(5));
        assert!(summary.retiring.is_some());
        assert_eq!(settled(&engine, id).state, JobState::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5));
        let child = std::fs::read_to_string(&pid).unwrap();
        assert!(!std::path::Path::new(&format!("/proc/{}", child.trim())).exists(), "the codec outlived the session");
        assert_eq!(seen(&fx), before);
        assert_eq!(engine.resources().in_use(Resource::Codecs), Need::default());
        // Only its marked directory is left, which recovery clears.
        assert!(fx.native().iter().all(|name| name.ends_with("/.creatorcrate-operation")), "{:?}", fx.native());
        assert!(engine.join().settled());
    }
}

/// With every execution thread's worth of Watermarks waiting for the one codec
/// unit, none holds a worker: another job runs meanwhile, and once the unit
/// returns all of them end in order.
#[test]
fn watermarks_waiting_for_the_codec_hold_no_worker() {
    let fx = project();
    let engine = gated_engine();
    let unit = engine.resources().reserve(Class::Ordinary, &[(Resource::Codecs, Need::count(1))]).unwrap();
    let codec = codec(&fx, "true");
    let jobs: Vec<u64> = (0..4)
        .map(|n| {
            let spec = specification("logo.png", json!([output("b.tif", &format!("wm/{n}.png"), "png", None)]));
            fx.submit_create(&engine, &codec, n + 1, &spec)
        })
        .collect();
    wait_until("all wait", || engine.continuations().0 == 4);
    let other = engine.submit(9, "other", Work::Test(Box::new(|_| Ok(())))).unwrap().id;
    wait_until("another job runs", || engine.status(other).unwrap().state == JobState::Succeeded);
    assert!(!fx.scratch.path.join("calls").exists());
    drop(unit);
    for id in jobs {
        let done = settled(&engine, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        outcome(&engine, &done);
    }
}

// ─── The specification ──────────────────────────────────────────────────

#[test]
fn a_specification_contradicting_itself_is_refused_before_any_work() {
    let parse = |spec: &Value| WatermarkRequest::parse(spec.to_string().as_bytes(), "7");
    let base = || {
        let mut spec = removing();
        spec["archives"] = json!([archive("wm/set.cbz", "jpeg", 85, &[("_wm", None)]), archive("wm/set.7z", "webp", 90, &[("_wm", None), ("_lq", Some(9))])]);
        compact(&spec)
    };
    let whole = parse(&base()).unwrap();
    assert_eq!((whole.affected_paths(), whole.removed.len()), (7, 2));
    assert_eq!(whole.archives[1].member(&whole.sources, 3).2, "b_lq.webp");
    let cases: [(&str, Value, &str); 22] = [
        ("/owner", json!("x"), "\"owner\""),
        ("/sources", json!(null), "\"sources\""),
        ("/sources/ids", json!([5, 5]), "selected twice"),
        ("/outputs/0/source", json!(2), "place of a selected source"),
        ("/outputs/0/source", json!("pages/a.png"), "place of a selected source"),
        ("/outputs/0/source", json!(1), "another source"),
        ("/outputs/0/path", json!("b.tif"), "is a selected source"),
        ("/outputs/0/path", json!("wm/set.cbz"), "duplicates outputs[0]"),
        ("/outputs/0/authorization/watermark/mode", json!("social"), "another Watermark or mode"),
        ("/archives/0/authorization/archive/watermark/id", json!(4), "another Watermark or mode"),
        ("/archives/0/authorization/archive/watermark", json!(null), "\"archive.watermark.id\""),
        ("/archives/0/format", json!("zip"), "does not end in .zip"),
        ("/archives/0/image_format", json!("png"), "unsupported image format"),
        ("/archives/0/quality", json!(0), "\"quality\""),
        ("/archives/0/members", json!([]), "1 to 2 sizes"),
        ("/archives/1/members/1/suffix", json!("_wm"), "collide"),
        ("/archives/1/members/1/suffix", json!("../x"), "part of a file name"),
        ("/remove_sources", json!([1, 0]), "does not follow the selection"),
        ("/remove_sources", json!([0, 0]), "does not follow the selection"),
        ("/remove_sources", json!([2]), "place of a selected source"),
        ("/registration/version", json!(1), "\"registration\""),
        ("/registration/operation", json!("archives"), "\"registration\""),
    ];
    for (pointer, value, message) in cases {
        let mut spec = base();
        *spec.pointer_mut(pointer).unwrap() = value;
        let error = parse(&spec).expect_err(pointer);
        assert!(error.contains(message), "{pointer}: {error} ({message})");
    }
    // A source nothing is made of is not deleted, whatever is asked.
    let mut spec = base();
    spec["outputs"].as_array_mut().unwrap().pop();
    assert!(parse(&spec).unwrap_err().contains("remove_sources[1] has no output"));
    let mut spec = base();
    spec["outputs"].as_array_mut().unwrap().rotate_right(1);
    assert!(parse(&spec).unwrap_err().contains("must follow the selection"));
    // Folded, as such storage compares them, two names are one.
    let mut spec = base();
    spec["outputs"][1]["path"] = json!("WM/A_WM.PNG");
    let decoded = |names| WatermarkRequest::decode(spec.to_string().as_bytes(), "7", names, &|| false);
    assert!(decoded(Names::Exact).is_ok());
    assert!(decoded(Names::Folded).unwrap_err().contains("duplicates outputs[0]"));
}

/// The claim a job is selected with covers the most its decoding and its
/// footprint hold at once, for what holds the most per byte of text.
#[test]
fn the_specification_claim_covers_what_decoding_holds() {
    let fx = Fixture::new();
    let least = |index: usize, source: usize, path: &str, id: i64| {
        json!({
            "source": source, "path": format!("{index}"), "format": "p", "max_dimension": null, "registration": {},
            "authorization": { "watermark": {
                "watermark": { "id": 3, "storage_key": "" }, "mode": "custom", "source": { "id": id, "path": path },
                "nested_path": "", "destination": null,
            }},
        })
    };
    let spec = |sources: usize, outputs: usize, archives: usize, removed: usize| {
        let (ids, paths): (Vec<i64>, Vec<String>) = (0..sources).map(|n| (n as i64 + 1, format!("{n:x}.png"))).unzip();
        let outputs: Vec<Value> = (0..outputs).map(|n| least(n, n * sources / outputs, &paths[n * sources / outputs], ids[n * sources / outputs])).collect();
        let archives: Vec<Value> = (0..archives).map(|n| archive(&format!("z/{n}.zip"), "jpeg", 1, &[("", None), ("_", Some(1))])).collect();
        json!({
            "scope": { "project_id": 7, "directory": "7-p", "archived": false }, "owner": "0".repeat(64),
            "registration": { "operation": "watermark", "version": 2, "watermarkId": 3, "mode": "custom" },
            "watermark": "w.png", "options": {}, "scale_map": null,
            "sources": { "ids": ids, "paths": paths }, "outputs": outputs, "archives": archives,
            "remove_sources": (0..removed).collect::<Vec<_>>(),
        })
    };
    let huge = "\u{1}".repeat(1 << 20);
    let mut leaf = spec(1, 1, 0, 0);
    leaf["options"] = json!({ "x": huge });
    let mut map = spec(1, 1, 0, 0);
    map["scale_map"] = (0..20_000).map(|n| (format!("{n}"), json!(1e15))).collect::<serde_json::Map<_, _>>().into();
    for (what, spec) in [
        ("one", spec(1, 1, 0, 0)),
        ("outputs", spec(1, 3_000, 0, 0)),
        ("sources", spec(20_000, 1, 0, 0)),
        ("archived sources", spec(20_000, 0, 3, 0)),
        ("removed sources", spec(3_000, 3_000, 2, 3_000)),
        ("a long option", leaf),
        ("a long scale map", map),
    ] {
        let bytes = spec.to_string().into_bytes();
        let claim = specification::archive_claim(bytes.len());
        let (retained, held) = crate::allocations::measure_charged(|| {
            WatermarkRequest::decode(&bytes, "7", Names::Folded, &|| false)
                .map(|request| WatermarkSpecification::new(request.unwrap(), Arc::clone(&fx.composition), "7"))
        });
        let buffer = specification::allocation(bytes.len() as u64);
        assert!(buffer + held <= claim, "{what}: {buffer} + {held} > {claim}");
        match retained {
            Ok(retained) => assert!(retained.retained_bytes() <= claim, "{what}"),
            Err(error) => assert!(what == "a long option" && error.contains("exceeds 65536 bytes"), "{what}: {error}"),
        }
    }
}
