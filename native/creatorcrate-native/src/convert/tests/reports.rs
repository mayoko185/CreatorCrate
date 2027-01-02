//! What the jobs of the application's composition bear: the complete result and
//! the report of it, whichever way they end, and nothing left reserved after.

use super::super::prompts::Prompts;
use super::*;
use crate::generated::OutputState;
use crate::jobs::{Published, Released};
use crate::reports::{Cursor, Section};

impl Fixture {
    /// Submits what the application does for `specification`, whose member
    /// `sources` names what it is of, and waits for its end.
    fn bearing<W: crate::convert::Work>(&self, codec: &Arc<Codec>, (specification, sources): (&Value, &str)) -> Snapshot {
        let job = create::<W>(Arc::clone(&self.composition), Arc::clone(codec), PROJECT.to_string());
        let work = Work::Continuation(Box::new(job));
        let id = self.engine.submit_result_bearing(self.submission(), &PROJECT.to_string(), work).unwrap().id;
        let token = waiting_token(&self.engine, id);
        let bytes = specification.to_string().into_bytes();
        let each = if matches!(specification["original_handling"].as_str(), Some("move" | "delete")) { 2 } else { 1 };
        let paths = specification[sources].as_array().map_or(0, Vec::len) * each;
        self.engine.proceed(id, &token, Some(Declared { bytes: bytes.len(), paths }), 0, &bytes, true).unwrap();
        self.settled(id)
    }

    /// The summary and the artifacts of the report of `job`, if it has one. Its
    /// result is acknowledged and its report given up, after which nothing of it
    /// is reserved.
    fn reported(&self, job: &Snapshot) -> Option<(Value, Vec<Value>)> {
        let (result, _) = self.engine.result_status(job.id).unwrap().expect("it bears a result");
        let published = match self.engine.publish_report(job.id, result) {
            Ok(Published::Published(summary)) => {
                let (_, page) = self.engine.report_page(result, Section::Artifacts, Cursor::default()).unwrap();
                let items = page.json()["items"].as_array().unwrap().clone();
                Some((summary.json(), items))
            }
            _ => None,
        };
        self.engine.release_result(job.id, result, Released::Acknowledged).unwrap();
        if published.is_some() {
            self.engine.expire_report(result).unwrap();
        }
        assert_eq!(self.engine.result_slots_taken(), 0);
        self.idle();
        published
    }
}

/// Every state an output can end in is counted in a summary: those the array of
/// counts has, and the one that is what is left of them.
#[test]
fn a_summary_counts_every_state_an_output_ends_in() {
    use OutputState::{NotAttempted, NotPublished, Published, Replaced, Stopped, Unchanged, Uncertain};
    let named = [Published, Replaced, NotPublished, Stopped, Uncertain, NotAttempted, Unchanged].map(|state| {
        // Adding a state without counting it fails to compile here.
        match state {
            Published | Replaced | NotPublished | Stopped | Uncertain | NotAttempted | Unchanged => state.name(),
        }
    });
    let summary = crate::reports::ReportSummary {
        operation: "workflow_prompt_edit",
        project: 7,
        state: "succeeded",
        outputs: 9,
        counts: [1, 2, 0, 0, 1, 0],
        sources: 9,
        members: 0,
        diagnostics: 0,
        registered: Some(true),
        registration: None,
        identities: "recorded",
        identity_count: 0,
        conditions: 0,
        bytes: 1,
    };
    let counts = summary.json()["counts"].as_object().unwrap().clone();
    assert!(named.iter().all(|name| counts.contains_key(*name)) && counts.len() == named.len(), "{counts:?}");
    assert_eq!((&counts["unchanged"], &counts["replaced"]), (&json!(5), &json!(2)));
    assert_eq!(counts.values().map(|count| count.as_u64().unwrap()).sum::<u64>(), 9);
}

/// A prompt edit tells of every image, with its asset, whether it was edited, or
/// why it was left alone.
#[test]
fn a_prompt_edit_reports_what_it_left_alone_and_why() {
    let fx = Fixture::new();
    for (name, bytes) in [("a.png", &b"edit me"[..]), ("b.png", b"same as it was"), ("c.png", b"none in this one")] {
        fx.write(name, bytes);
    }
    fx.scan();
    let editor = fx.editor();
    let assets = ["a.png", "b.png", "c.png"].map(|name| fx.asset(name));
    for (sources, counts, told) in [
        (
            &["c.png", "a.png", "b.png"][..],
            (1, 2),
            vec![(assets[2], "unchanged", json!("NO_WORKFLOW_METADATA")), (assets[0], "replaced", Value::Null), (assets[1], "unchanged", json!("NO_PROMPT_CHANGES"))],
        ),
        // One that leaves everything as it was has nothing to register.
        (&["b.png", "c.png"], (0, 2), vec![(assets[1], "unchanged", json!("NO_PROMPT_CHANGES")), (assets[2], "unchanged", json!("NO_WORKFLOW_METADATA"))]),
    ] {
        let job = fx.bearing::<Prompts>(&editor, (&fx.edits(sources), "edits"));
        assert_eq!(job.state, JobState::Succeeded, "{job:?}");
        let (summary, items) = fx.reported(&job).expect("a report");
        assert_eq!((&summary["operation"], &summary["sources"], &summary["outputs"]), (&json!("workflow_prompt_edit"), &json!(sources.len()), &json!(sources.len())));
        assert_eq!((&summary["counts"]["replaced"], &summary["counts"]["unchanged"]), (&json!(counts.0), &json!(counts.1)), "{summary}");
        assert_eq!(summary["registered"], if counts.0 == 0 { Value::Null } else { json!(true) });
        let found: Vec<_> = items.iter().map(|item| (item["asset_id"].as_i64().unwrap(), item["state"].as_str().unwrap(), item["detail"].clone())).collect();
        assert_eq!(found, told);
        // The rules are the user's words, and no report repeats them.
        assert!(!items.iter().any(|item| item.to_string().contains("ink")));
    }
    assert_eq!(fx.scan(), (0, 0, 0));
    fx.clean();
}

/// A conversion reports its images with what became of their originals and the
/// rows they are in now, and one that was refused or taken back reports that.
#[test]
fn a_conversion_reports_its_images_however_it_ends() {
    for handling in ["keep", "move", "delete"] {
        let fx = Fixture::new();
        for name in ["a.png", "b.gif"] {
            fx.write(name, format!("the original {name}").as_bytes());
        }
        fx.scan();
        fx.answers(Format::Webp, WEBP);
        let mut specification = fx.specification(Format::Webp, &["a.png", "b.gif"]);
        specification["original_handling"] = json!(handling);
        let assets = [fx.asset("a.png"), fx.asset("b.gif")];

        // Ended before it was authorized: nothing was done, and nothing is told.
        let mut stale = specification.clone();
        stale["owner"] = json!("b".repeat(64));
        let refused = fx.bearing::<Conversions>(&fx.codec(), (&stale, "conversions"));
        assert!(matches!(&refused.state, JobState::Failed(why) if why.starts_with("stale authorization: ")), "{refused:?}");
        assert!(fx.reported(&refused).is_none());
        assert_eq!(names(&fx.files()), ["a.png", "b.gif"]);

        let job = fx.bearing::<Conversions>(&fx.codec(), (&specification, "conversions"));
        assert_eq!(job.state, JobState::Succeeded, "{job:?}");
        let (summary, items) = fx.reported(&job).expect("a report");
        assert_eq!((&summary["counts"]["published"], &summary["counts"]["unchanged"], &summary["registered"]), (&json!(2), &json!(0), &json!(true)));
        assert_eq!(summary["identities"], json!({ "state": "recorded", "count": 2 }));
        for (at, (item, (source, image))) in items.iter().zip([("a.png", "a.webp"), ("b.gif", "b.webp")]).enumerate() {
            let moved = if handling == "move" { json!(format!("originals/{source}")) } else { Value::Null };
            assert_eq!((&item["path"], &item["asset_id"], &item["state"]), (&json!(image), &json!(assets[at]), &json!("published")));
            assert_eq!(item["settings"], json!({ "format": "webp", "original": moved, "original_handling": handling, "quality": 85 }));
        }
        fx.clean();
    }
}

/// An image whose place was taken while it was rendered takes the whole
/// conversion back, and its report says which and why.
#[test]
fn a_conversion_that_was_taken_back_reports_why() {
    let fx = Fixture::new();
    for name in ["a.png", "b.png"] {
        fx.write(name, format!("the original {name}").as_bytes());
    }
    fx.scan();
    fx.answers(Format::Webp, WEBP);
    let specification = fx.specification(Format::Webp, &["a.png", "b.png"]);
    let codec = fx.codec();
    fx.hold();
    let job = thread::scope(|scope| {
        scope.spawn(|| {
            let root = fx.roots.path.clone();
            wait_until("it renders", || root.join("calls").exists());
            std::fs::write(root.join("projects/000020-p/b.webp"), b"another file").unwrap();
            std::fs::remove_file(root.join("hold")).unwrap();
        });
        fx.bearing::<Conversions>(&codec, (&specification, "conversions"))
    });
    assert!(matches!(&job.state, JobState::Failed(why) if why.contains("b.webp")), "{job:?}");
    let (summary, items) = fx.reported(&job).expect("a report");
    assert_eq!((&summary["state"], &summary["counts"]["not_published"]), (&json!("failed"), &json!(2)), "{summary}");
    assert_eq!((&items[1]["path"], &items[1]["state"], &items[1]["reason"]), (&json!("b.webp"), &json!("not_published"), &json!("occupied")));
    assert!(summary["diagnostics"].as_u64().unwrap() > 0);
    assert_eq!(names(&fx.files()), ["a.png", "b.png", "b.webp"]);
    assert_eq!(fx.read("b.webp").as_deref(), Some(&b"another file"[..]));
    fx.clean();
}
