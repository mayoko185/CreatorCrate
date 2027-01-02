//! Everything of production that runs a codec, on one engine with as many codec
//! units as execution slots and far more work than either.

use super::super::prompts::EditingPrompts;
use super::*;
use crate::generated::hex;
use crate::jobs::Released;

const EACH: usize = 3;
/// The codecs that may run at once: every execution slot but one.
const RUNS: usize = 3;

/// A stand-in for every operation of the adapter: it notes how many run at
/// once, waits while `hold` is there, and answers as the adapter does.
fn codec(fx: &Fixture) -> Arc<Codec> {
    fx.editor();
    fx.answers(Format::Webp, WEBP);
    let at = |name: &str| format!("'{}'", fx.roots.path.join(name).display());
    std::fs::create_dir_all(fx.roots.path.join("running")).unwrap();
    Arc::new(script(
        &format!(
            "echo $$ >> {calls}; : > {running}/$$; ls {running} | wc -l >> {most}; f={scratch}/in-$$; cat > \"$f\"; \
             while [ -e {hold} ]; do sleep 0.01; done; rm {running}/$$; case \"$1\" in \
             convert_render) cat {reply} ;; prompt_edit) cat {edited} ;; krita_merged_probe) printf '{{\"quality\":\"merged\"}}' ;; \
             *) cat \"$f\" ;; esac",
            calls = at("calls"),
            running = at("running"),
            most = at("most"),
            scratch = at(""),
            hold = at("hold"),
            reply = at("reply"),
            edited = at("edited"),
        ),
        Duration::from_secs(60),
    ))
}

/// Archive, private Archive staging, Watermark with an archive, Convert,
/// prompt edits and Krita selections, three of each, with four codec units and
/// four execution slots: while as many run as ever may and everything else waits
/// for a unit, a slot is left, so another job runs and a waiting one is stopped
/// at once. Once the units return, each ends as it would alone, never more than
/// three codecs at a time, and nothing of any capacity is left taken.
#[test]
fn every_kind_of_codec_work_shares_the_units_and_holds_up_nothing() {
    let fx = Fixture::with(4, 4);
    for n in 0..EACH {
        fx.write(&format!("read/{n}.png"), format!("read {n}").as_bytes());
        fx.write(&format!("convert/{n}.png"), format!("convert {n}").as_bytes());
        fx.write(&format!("edit/{n}.png"), format!("edit {n}").as_bytes());
        fx.write(&format!("draw/{n}.kra"), format!("draw {n}").as_bytes());
    }
    std::fs::create_dir_all(fx.roots.path.join("projects/watermarks")).unwrap();
    std::fs::write(fx.roots.path.join("projects/watermarks/logo.png"), b"\x89PNG\r\n\x1a\n mark").unwrap();
    fx.scan();
    fx.db
        .conn()
        .execute_batch(&format!(
            "INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height) VALUES (3, 'w', 'wm-3.png', '{}', 1, 1);
             INSERT INTO books (id, title, sort_order) VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3);",
            hex(&[0; 32])
        ))
        .unwrap();
    let codec = codec(&fx);
    let scope = json!({ "project_id": PROJECT, "directory": "000020-p", "archived": false });
    let sources = |n: usize| (fx.asset(&format!("read/{n}.png")), format!("read/{n}.png"));

    let submit = |grant: &str, bears: bool, work: Box<dyn Continuation>, specification: &Value, paths: usize| {
        let work = Work::Continuation(work);
        let submission = fx.submission();
        let id = if bears { fx.engine.submit_result_bearing(submission, grant, work) } else { fx.engine.submit_gated(submission, grant, work) }.unwrap().id;
        let token = waiting_token(&fx.engine, id);
        let bytes = specification.to_string().into_bytes();
        fx.engine.proceed(id, &token, Some(Declared { bytes: bytes.len(), paths }), 0, &bytes, true).unwrap();
        id
    };
    let (composition, grant) = (&fx.composition, PROJECT.to_string());
    fx.hold();
    let mut jobs: Vec<(&str, u64)> = Vec::new();
    let mut told = Vec::new();
    for n in 0..EACH {
        let (asset, path) = sources(n);
        let selection = json!({ "ids": [asset], "paths": [path] });
        let archive = json!({
            "scope": scope, "owner": OWNER, "registration": { "operation": "archives", "version": 2 }, "sources": selection,
            "archives": [{
                "format": "7z", "image_format": "png", "path": format!("made/{n}.7z"), "registration": { "relativePath": format!("made/{n}.7z") },
                "authorization": { "archive": { "kind": "archive", "artifact": null } },
            }],
        });
        let staging = json!({
            "scope": scope,
            "archives": [{ "format": "7z", "image_format": "png", "path": "private.7z", "entries": [{ "source": path, "name": "a.png" }] }],
        });
        let watermark = json!({
            "scope": scope, "owner": OWNER, "registration": { "operation": "watermark", "version": 2, "watermarkId": 3, "mode": "custom" },
            "watermark": "logo.png", "options": {}, "scale_map": null, "sources": selection, "remove_sources": [],
            "outputs": [{
                "source": 0, "path": format!("marked/{n}.png"), "format": "png", "max_dimension": null,
                "registration": { "relativePath": format!("marked/{n}.png"), "filename": format!("{n}.png"), "extension": "png" },
                "authorization": { "watermark": {
                    "watermark": { "id": 3, "storage_key": "wm-3.png" }, "mode": "custom", "variant": "unresized",
                    "source": { "id": asset, "path": path }, "category": null, "nested_path": "marked", "destination": null,
                }},
            }],
            "archives": [{
                "format": "7z", "image_format": "jpeg", "quality": 80, "path": format!("marked/{n}.7z"),
                "members": [{ "suffix": "_wm", "max_dimension": null }], "registration": { "relativePath": format!("marked/{n}.7z") },
                "authorization": { "archive": {
                    "kind": "watermark-archive-jpg", "artifact": null, "watermark": { "id": 3, "storage_key": "wm-3.png", "mode": "custom" },
                }},
            }],
        });
        use crate::archive::resumable::{StagePrivately, create as archives};
        use crate::watermark::production::create as watermarks;
        jobs.push(("archive_create", submit(&grant, true, Box::new(archives(Arc::clone(composition), Arc::clone(&codec), grant.clone())), &archive, 1)));
        jobs.push(("watermark_create", submit(&grant, true, Box::new(watermarks(Arc::clone(composition), Arc::clone(&codec), grant.clone())), &watermark, 2)));
        // Under its project's grant, one runs at a time.
        if n == 0 {
            jobs.push(("archive_staging", submit("staging", false, Box::new(StagePrivately::new(Arc::clone(composition), Arc::clone(&codec), grant.clone())), &staging, 1)));
        }
        let (id, done) = fx.convert(&codec, &fx.specification(Format::Webp, &[&format!("convert/{n}.png")]));
        jobs.push(("convert", id));
        told.push(done);
        let edit = json!({
            "scope": scope, "owner": OWNER, "options": { "positive": [{ "type": "append", "text": "x" }], "negative": [] },
            "edits": [{ "asset": fx.asset(&format!("edit/{n}.png")), "source": format!("edit/{n}.png") }],
        });
        let (id, done) = fx.submit(EditingPrompts::new, &codec, (&edit, "edits"), None, Watch::default());
        jobs.push(("workflow_prompt", id));
        told.push(done);
        let cover = json!({ "operation": "select_cover", "book": n + 1, "asset": fx.asset(&format!("draw/{n}.kra")) });
        let selecting = crate::krita::Selecting::new(Arc::clone(composition), Arc::clone(&codec));
        jobs.push(("krita", submit(crate::krita::GRANT, false, Box::new(selecting), &cover, 0)));
    }
    // A conversion that is stopped while everything is taken.
    fx.write("convert/stopped.png", b"stopped");
    fx.scan();
    let (stopped, _) = fx.convert(&codec, &fx.specification(Format::Webp, &["convert/stopped.png"]));

    let codecs = || fx.engine.resources().in_use(Resource::Codecs).count;
    wait_until("all that may run do and everything else waits", || {
        let (waiting, _, _, started) = fx.engine.continuations();
        codecs() == RUNS && fx.runs().len() == RUNS && started == jobs.len() + 1 && waiting == started - RUNS
    });
    // More wait than there are slots, and none of them has one.
    let began = Instant::now();
    fx.scan();
    fx.engine.cancel(stopped).unwrap();
    assert_eq!(fx.settled(stopped).state, JobState::Cancelled);
    for (kind, id) in &jobs {
        assert_eq!(fx.engine.status(*id).unwrap().state, JobState::Running, "{kind}");
    }
    assert!(began.elapsed() < Duration::from_secs(5), "held up for {:?}", began.elapsed());
    assert_eq!((codecs(), fx.runs().len()), (RUNS, RUNS));

    fx.release();
    for (kind, id) in &jobs {
        let done = fx.settled(*id);
        assert_eq!(done.state, JobState::Succeeded, "{kind}: {done:?}");
        if let Some((result, _)) = fx.engine.result_status(*id).unwrap() {
            fx.engine.release_result(*id, result, Released::Acknowledged).unwrap();
        }
    }
    for told in told {
        assert!(told.recv_timeout(WAIT).unwrap().registered);
    }
    let most = std::fs::read_to_string(fx.roots.path.join("most")).unwrap();
    assert_eq!(most.split_whitespace().map(|count| count.parse::<usize>().unwrap()).max(), Some(RUNS), "{most}");
    // Two runs of each Archive and staging, four of each Watermark with its
    // archive, and one of each of the others.
    assert_eq!(fx.runs().len(), EACH * (2 + 4 + 1 + 1 + 1) + 2);
    for n in 0..EACH {
        for path in [format!("made/{n}.7z"), format!("marked/{n}.png"), format!("marked/{n}.7z"), format!("convert/{n}.webp")] {
            assert!(fx.read(&path).is_some(), "{path}");
        }
    }
    // The stopped preparation is recovery's, which clears it.
    assert_eq!(fx.check().state, JobState::Succeeded);
    assert!(fx.native().is_empty(), "{:?}", fx.native());
    for resource in Resource::ALL {
        wait_until(resource.name(), || fx.engine.resources().in_use(resource).is_zero());
    }
    assert!(fx.engine.owned_operations(GENERATION).is_empty());
}
