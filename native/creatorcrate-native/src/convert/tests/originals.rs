//! What a conversion does with its originals, what it registers, and what is
//! left of it wherever it ends: the whole conversion, or nothing of it.

use super::*;
use crate::persistence::{Failure, PersistenceError};

const HANDLINGS: [&str; 3] = ["keep", "move", "delete"];

/// `a.png` directly in the project, `pages/b.gif` in a category, and, where
/// originals are kept, `c.webp`, which is replaced in place.
fn project(handling: &str) -> (Fixture, Value) {
    let fx = Fixture::new();
    fx.db
        .conn()
        .execute(
            "INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled) VALUES (5, ?1, 'Pages', 'pages', 1, 1)",
            [PROJECT],
        )
        .unwrap();
    for name in ["a.png", "pages/b.gif", "c.webp"] {
        fx.write(name, format!("the original {name}").as_bytes());
    }
    assert_eq!(fx.scan(), (3, 0, 0));
    fx.answers(Format::Webp, WEBP);
    let sources: &[&str] = if handling == "keep" { &["a.png", "c.webp", "pages/b.gif"] } else { &["a.png", "pages/b.gif"] };
    let mut specification = fx.specification(Format::Webp, sources);
    specification["original_handling"] = json!(handling);
    (fx, specification)
}

/// Attaches `asset` to a release, which is published or not.
fn released(fx: &Fixture, asset: i64, published: bool) {
    let conn = fx.db.conn();
    conn.execute(
        "INSERT INTO releases (project_id, title, published_date) VALUES (?1, 'r', CASE WHEN ?2 THEN '2026-01-01' END)",
        params![PROJECT, published],
    )
    .unwrap();
    conn.execute("INSERT INTO release_assets (release_id, asset_id) VALUES (?1, ?2)", params![conn.last_insert_rowid(), asset]).unwrap();
}

fn count(fx: &Fixture, sql: &str) -> i64 {
    fx.db.conn().query_row(sql, [], |row| row.get(0)).unwrap()
}

fn watching(at: impl FnMut(Moment) -> Action + Send + 'static) -> Watch {
    Watch { at: Some(Box::new(at)), ..Watch::default() }
}

/// What the project holds after the whole conversion of [`project`].
fn whole(handling: &str) -> Vec<&'static str> {
    match handling {
        "keep" => vec!["a.png", "a.webp", "c.webp", "pages/b.gif", "pages/b.webp"],
        "move" => vec!["a.webp", "c.webp", "originals/a.png", "pages/b.webp", "pages/originals/b.gif"],
        _ => vec!["a.webp", "c.webp", "pages/b.webp"],
    }
}

// ─── What is registered ─────────────────────────────────────────────────

/// A moved original goes into `originals` beside where it was and keeps its
/// row, with everything that refers to it, in the category of its new path; a
/// folder that is there already is used. The scan right after finds nothing.
#[test]
fn moved_originals_keep_their_rows_and_what_refers_to_them() {
    let (fx, specification) = project("move");
    let conn = fx.db.conn();
    conn.execute("INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled) VALUES (6, ?1, 'Originals', 'Originals', 2, 0)", [PROJECT]).unwrap();
    fx.write("originals/before.txt", b"put there earlier");
    fx.scan();
    let (a, b) = (fx.asset("a.png"), fx.asset("pages/b.gif"));
    released(&fx, a, true);
    released(&fx, b, false);
    conn.execute("INSERT INTO tags (id, display_name, normalized_name) VALUES (900, 'Ink', 'ink')", []).unwrap();
    conn.execute("INSERT INTO asset_tags (asset_id, tag_id) VALUES (?1, 900)", [a]).unwrap();
    let generation = count(&fx, "SELECT sum(source_generation) FROM assets WHERE project_id = 20");

    let told = fx.converted(&fx.codec(), &specification);
    assert!(told.outputs.iter().all(|(_, state, _)| *state == OutputState::Published));
    assert_eq!((fx.asset("originals/a.png"), fx.asset("pages/originals/b.gif")), (a, b), "the rows are the same");
    assert_eq!(fx.read("originals/a.png").unwrap(), b"the original a.png");
    assert_eq!(fx.read("pages/originals/b.gif").unwrap(), b"the original pages/b.gif");
    assert_eq!((fx.read("a.png"), fx.read("pages/b.gif")), (None, None));
    let placed = |path: &str| -> (Option<i64>, String, String) {
        conn.query_row("SELECT category_id, nested_path, filename FROM assets WHERE project_id = 20 AND relative_path = ?1", [path], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap()
    };
    // A disabled category, and one that differs in case alone, is one all the same.
    assert_eq!(placed("originals/a.png"), (Some(6), String::new(), "a.png".to_owned()));
    assert_eq!(placed("pages/originals/b.gif"), (Some(5), "originals".to_owned(), "b.gif".to_owned()));
    assert_eq!(placed("pages/b.webp"), (Some(5), String::new(), "b.webp".to_owned()));
    assert_eq!(placed("a.webp"), (None, String::new(), "a.webp".to_owned()));
    assert_eq!(count(&fx, "SELECT count(*) FROM release_assets"), 2);
    assert_eq!(count(&fx, "SELECT count(*) FROM asset_tags WHERE tag_id = 900"), 1);
    assert_eq!(count(&fx, "SELECT sum(source_generation) FROM assets WHERE project_id = 20"), generation, "a moved file is no new source");
    assert_eq!(fx.scan(), (0, 0, 0));
    assert_eq!(fx.read("originals/before.txt").unwrap(), b"put there earlier");
    fx.clean();
}

/// From the first effect of each call, the link of a new image, the capture of a
/// source that is replaced or deleted, the folder for the originals and the
/// movement of one into it, until the write owner accepted the request that
/// records it, the thread that issued it allocates nothing: no shortage of
/// memory can leave an effect without its record.
#[test]
fn an_issued_call_allocates_nothing_until_its_recording_is_accepted() {
    use crate::allocations::{measured, prime};
    for (handling, sources, markers) in [
        ("keep", &["measured-kept.png", "measured-same.webp"][..], &["measured-kept.webp", "measured-same.webp"][..]),
        ("move", &["pages/measured-moved.png"], &["measured-moved.webp", "originals", "pages/measured-moved.png"]),
        ("delete", &["pages/measured-gone.png"], &["measured-gone.webp", "pages/measured-gone.png"]),
    ] {
        let (fx, _) = project(handling);
        for source in sources {
            fx.write(source, format!("the original {source}").as_bytes());
        }
        fx.scan();
        let mut specification = fx.specification(Format::Webp, sources);
        specification["original_handling"] = json!(handling);
        let calls: Vec<_> = markers.iter().map(|marker| prime(marker)).collect();
        fx.converted(&fx.codec(), &specification);
        let counted: Vec<_> = calls.into_iter().map(measured).collect();
        assert_eq!(counted, vec![Some(0); markers.len()], "{handling}: {markers:?}");
        fx.clean();
    }
}

/// Deleted originals go with their rows, an attachment to a release that is not
/// published among what refers to them; nothing of them is left anywhere.
#[test]
fn deleted_originals_go_with_their_rows() {
    let (fx, specification) = project("delete");
    released(&fx, fx.asset("a.png"), false);
    fx.converted(&fx.codec(), &specification);
    assert_eq!(names(&fx.files()), whole("delete"));
    assert_eq!(count(&fx, "SELECT count(*) FROM assets WHERE project_id = 20"), 3);
    assert_eq!(count(&fx, "SELECT count(*) FROM assets WHERE project_id = 20 AND relative_path IN ('a.png', 'pages/b.gif')"), 0);
    assert_eq!(count(&fx, "SELECT count(*) FROM release_assets"), 0);
    assert_eq!(fx.scan(), (0, 0, 0));
    fx.clean();
}

/// A source replaced in place keeps its row and what refers to it, and is a new
/// source.
#[test]
fn a_source_replaced_in_place_keeps_its_row() {
    let (fx, specification) = project("keep");
    let c = fx.asset("c.webp");
    released(&fx, c, true);
    fx.converted(&fx.codec(), &specification);
    assert_eq!(names(&fx.files()), whole("keep"));
    assert_eq!(fx.asset("c.webp"), c);
    assert_eq!(count(&fx, "SELECT source_generation FROM assets WHERE project_id = 20 AND relative_path = 'c.webp'"), 1);
    assert_eq!(count(&fx, "SELECT count(*) FROM release_assets"), 1);
    assert_eq!(fx.scan(), (0, 0, 0));
    fx.clean();
}

/// Each image's new row is among the identities of its round, under the item
/// that published it, which for a replaced source is its second.
#[test]
fn every_image_is_identified_by_the_item_that_published_it() {
    let (fx, specification) = project("keep");
    fx.converted(&fx.codec(), &specification);
    let conn = fx.db.conn();
    let mut statement = conn
        .prepare(
            "SELECT item.ordinal, item.path = asset.relative_path FROM native_registration_identities AS identity
             JOIN native_operation_items AS item ON item.operation_id = identity.operation_id AND item.ordinal = identity.ordinal
             JOIN assets AS asset ON asset.id = identity.entity_id ORDER BY item.ordinal",
        )
        .unwrap();
    let found: Vec<(i64, bool)> = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(found, [(0, true), (2, true), (3, true)]);
}

// ─── A published release ────────────────────────────────────────────────

/// An original that a published release has is never deleted, and with it none
/// of the others: not if it was published before, which ends the conversion
/// before anything is rendered; nor while it was rendered; nor right before the
/// registration, which takes back what was done by then.
#[test]
fn an_original_of_a_published_release_is_never_deleted() {
    for published in ["before", "rendering", "taken out", "registering"] {
        let (fx, specification) = project("delete");
        let b = fx.asset("pages/b.gif");
        let expected = format!("Assets associated with a published release cannot be deleted: {b}.");
        let before = (fx.files(), fx.folders(), fx.rows());
        let why = match published {
            "before" => {
                released(&fx, b, true);
                let why = fx.failed(&fx.codec(), &specification);
                assert_eq!((fx.runs().len(), fx.phases().len()), (0, 0), "nothing was rendered or recorded");
                why
            }
            "rendering" => {
                fx.hold();
                let (id, _) = fx.convert(&fx.codec(), &specification);
                wait_until("the codec runs", || !fx.runs().is_empty());
                released(&fx, b, true);
                fx.release();
                fx.why(id)
            }
            _ => {
                let at = if published == "registering" { Moment::Finished } else { Moment::Recorded(0) };
                let path = fx.db.path.clone();
                let watch = watching(move |moment| {
                    if moment == at {
                        let conn = rusqlite::Connection::open(&path).unwrap();
                        conn.busy_timeout(WAIT).unwrap();
                        conn.execute("INSERT INTO releases (id, project_id, title, published_date) VALUES (1, ?1, 'r', '2026-01-01')", [PROJECT]).unwrap();
                        conn.execute("INSERT INTO release_assets (release_id, asset_id) VALUES (1, ?1)", [b]).unwrap();
                    }
                    Action::Continue
                });
                let (id, _) = fx.convert_probed(&fx.codec(), &specification, None, watch);
                fx.why(id)
            }
        };
        assert!(why.contains(&expected), "{published}: {why}");
        assert_eq!((fx.files(), fx.folders(), fx.rows()), before, "{published}");
        assert_eq!(count(&fx, "SELECT count(*) FROM release_assets"), 1, "{published}");
        fx.clean();
    }
}

// ─── Interrupted ────────────────────────────────────────────────────────

/// Loses a job at `point` of its publication or `moment` after it, and returns
/// whether it got there.
fn lose(fx: &Fixture, specification: &Value, point: Option<Point>, moment: Option<Moment>) -> bool {
    let reached = Arc::new(AtomicBool::new(false));
    let (there, here) = (Arc::clone(&reached), Arc::clone(&reached));
    let probe = Probe {
        at: Box::new(move |at, _, _| {
            if Some(at) == point {
                there.store(true, Ordering::SeqCst);
                return Action::Lose;
            }
            Action::Continue
        }),
        decide: None,
    };
    let watch = watching(move |at| {
        if Some(at) == moment {
            here.store(true, Ordering::SeqCst);
            return Action::Lose;
        }
        Action::Continue
    });
    let (id, _) = fx.convert_probed(&fx.codec(), specification, Some(probe), watch);
    fx.settled(id);
    fx.idle();
    reached.load(Ordering::SeqCst)
}

/// A job that is lost, as with its process, at any step from the first
/// publication to the cleanup is taken back whole, to the files, folders and
/// records of before, or, once its registration committed, is completed whole.
/// Either way one recovery leaves nothing private and nothing protected.
#[test]
fn a_conversion_lost_at_any_step_is_whole_or_never_was() {
    thread::scope(|scope| {
        for handling in HANDLINGS {
            scope.spawn(move || {
                let outputs = if handling == "keep" { 3 } else { 2 };
                let further = match handling {
                    "keep" => 0,
                    "move" => 4,
                    _ => 2,
                };
                let points = (0..outputs).flat_map(|n| [Point::Held(n), Point::Admitted(n), Point::Issued(n), Point::Recorded(n)]).map(|at| (Some(at), None));
                let moments = (0..further)
                    .flat_map(|n| [Moment::Admitted(n), Moment::Issued(n), Moment::Recorded(n)])
                    .chain([Moment::Settled, Moment::Finished, Moment::Registered])
                    .map(|at| (None, Some(at)));
                let mut ends = 0;
                for (point, moment) in points.chain(moments) {
                    let what = format!("{handling} at {point:?} {moment:?}");
                    let (fx, specification) = project(handling);
                    let before = fx.project();
                    assert!(lose(&fx, &specification, point, moment), "{what}: never got there");
                    assert_ne!(fx.phases(), ["settled"], "{what}");
                    let recovered = fx.check();
                    assert_eq!(recovered.state, JobState::Succeeded, "{what}");
                    if moment == Some(Moment::Registered) {
                        assert_eq!(names(&fx.files()), whole(handling), "{what}");
                    } else {
                        assert_eq!(fx.project(), before, "{what}");
                    }
                    fx.clean();
                    assert_eq!(count(&fx, "SELECT count(*) FROM native_operation_items WHERE pending = 1"), 0, "{what}");
                    assert_eq!(fx.scan(), (0, 0, 0), "{what}");
                    // And the project is free for the same conversion again.
                    if moment != Some(Moment::Registered) && ends % 5 == 0 {
                        fx.converted(&fx.codec(), &specification);
                        assert_eq!(names(&fx.files()), whole(handling), "{what}");
                        fx.clean();
                    }
                    ends += 1;
                }
                assert_eq!(ends, 4 * outputs + 3 * further + 3);
            });
        }
    });
}

/// A recovery that is itself interrupted goes on where it was: here it is
/// repeated after the items of every prefix were recorded as taken back.
#[test]
fn a_recovery_goes_on_from_what_was_taken_back() {
    for handling in HANDLINGS {
        let (fx, specification) = project(handling);
        let before = fx.project();
        assert!(lose(&fx, &specification, None, Some(Moment::Finished)));
        // Everything public is back, as after a recovery whose end was lost, and
        // the records still say that it was done.
        for (from, to) in [("originals/a.png", "a.png"), ("pages/originals/b.gif", "pages/b.gif")] {
            if fx.path(from).exists() {
                std::fs::rename(fx.path(from), fx.path(to)).unwrap();
            }
        }
        std::fs::remove_file(fx.path("a.webp")).unwrap();
        assert_eq!(fx.check().state, JobState::Succeeded, "{handling}");
        assert_eq!(fx.project(), before, "{handling}");
        fx.clean();
    }
}

/// What a user saved meanwhile under a name the conversion made is theirs: it is
/// not withdrawn, and everything else is.
#[test]
fn what_was_saved_over_an_image_is_kept() {
    for handling in HANDLINGS {
        let (fx, specification) = project(handling);
        let before = fx.project();
        assert!(lose(&fx, &specification, None, Some(Moment::Finished)));
        fx.write("a.webp", b"saved by the artist");
        assert_eq!(fx.check().state, JobState::Succeeded, "{handling}");
        assert_eq!(fx.read("a.webp").unwrap(), b"saved by the artist", "{handling}");
        std::fs::remove_file(fx.path("a.webp")).unwrap();
        assert_eq!(fx.project(), before, "{handling}");
        fx.clean();
    }
}

/// An original whose own name was taken meanwhile cannot go back: it is kept
/// where it is, protected, and holds up no other work; once the name is free, a
/// later check puts it back.
#[test]
fn an_original_whose_name_is_taken_is_kept_until_it_can_go_back() {
    for (handling, name, holder) in [("keep", "c.webp", "c.webp"), ("move", "a.png", "a.png"), ("delete", "pages/b.gif", "pages/b.gif")] {
        let (fx, specification) = project(handling);
        let before = fx.project();
        assert!(lose(&fx, &specification, None, Some(Moment::Finished)));
        fx.write(holder, b"saved by the artist");
        let original = format!("the original {name}").into_bytes();
        for _ in 0..2 {
            fx.check();
            fx.idle();
            assert_eq!(fx.read(holder).unwrap(), b"saved by the artist", "{handling}");
            let kept = holding(&fx.native(), &original).len() + holding(&fx.files(), &original).len();
            assert_eq!(kept, 1, "{handling}: {:?} {:?}", names(&fx.native()), names(&fx.files()));
            assert_eq!(fx.phases(), ["attention"], "{handling}");
        }
        assert!(count(&fx, "SELECT count(*) FROM native_operation_items WHERE pending = 1") > 0);
        std::fs::remove_file(fx.path(holder)).unwrap();
        assert_eq!(fx.check().state, JobState::Succeeded, "{handling}");
        assert_eq!(fx.project(), before, "{handling}");
        fx.clean();
    }
}

/// Storage that refuses to give an original back is asked again: nothing is
/// concluded meanwhile, the original stays protected where it is, and the
/// conversion is taken back once the storage lets it.
#[test]
fn storage_that_refuses_is_asked_again() {
    use std::os::unix::fs::PermissionsExt as _;
    let allow = |fx: &Fixture, path: &str, mode: u32| std::fs::set_permissions(fx.path(path), std::fs::Permissions::from_mode(mode)).unwrap();
    let (fx, specification) = project("move");
    let before = fx.project();
    assert!(lose(&fx, &specification, None, Some(Moment::Finished)));
    allow(&fx, "pages/originals", 0o555);
    if std::fs::write(fx.path("pages/originals/probe"), b"").is_ok() {
        eprintln!("skipped: this user is not refused anything");
        return;
    }
    for _ in 0..2 {
        fx.check();
        fx.idle();
        assert_eq!(fx.phases(), ["attention"]);
        assert_eq!(fx.read("pages/originals/b.gif").unwrap(), b"the original pages/b.gif");
        assert_eq!(fx.read("a.png").unwrap(), b"the original a.png", "what can go back has");
    }
    allow(&fx, "pages/originals", 0o755);
    assert_eq!(fx.check().state, JobState::Succeeded);
    assert_eq!(fx.project(), before);
    fx.clean();
}

// ─── Kept from its registration ─────────────────────────────────────────

/// Whatever keeps an original where it is ends the whole conversion, with the
/// project as it was but for what somebody else did in it.
#[test]
fn an_original_that_cannot_go_ends_the_conversion() {
    type Spoil = fn(&Fixture);
    let cases: [(&str, &str, Spoil); 6] = [
        ("move", "no longer holds what was converted", |fx| fx.write("a.png", b"saved by the artist")),
        ("delete", "no longer holds what was converted", |fx| fx.write("a.png", b"saved by the artist")),
        // Of the same size, so that only its bytes tell.
        ("delete", "no longer holds what was converted", |fx| fx.write("pages/b.gif", b"THE ORIGINAL pages/b.gif")),
        ("move", "the name is already taken", |fx| fx.write("pages/originals/b.gif", b"someone else's")),
        ("move", "originals directory \"originals\"", |fx| fx.write("originals", b"a file")),
        ("move", "an asset is already recorded at \"originals/a.png\"", |fx| {
            let insert = "INSERT INTO assets (project_id, relative_path, filename, extension, size_bytes, modified_at, is_present) VALUES (?1, 'originals/a.png', 'a.png', 'png', 1, '2026-01-01', 0)";
            fx.db.conn().execute(insert, [PROJECT]).unwrap();
        }),
    ];
    for (handling, expected, spoil) in cases {
        let (fx, specification) = project(handling);
        let roots = fx.path("");
        let (sender, spoiled) = mpsc::channel();
        let (resume, resumed) = mpsc::channel::<()>();
        let probe = Probe {
            at: Box::new(move |point, _, _| {
                if point == Point::Recorded(1) {
                    sender.send(()).unwrap();
                    resumed.recv_timeout(WAIT).unwrap();
                }
                Action::Continue
            }),
            decide: None,
        };
        let (id, _) = fx.convert_probed(&fx.codec(), &specification, Some(probe), Watch::default());
        spoiled.recv_timeout(WAIT).unwrap();
        assert!(roots.join("a.webp").exists());
        spoil(&fx);
        let mut before = fx.project();
        before.0.retain(|(name, _)| !name.ends_with(".webp") || name == "c.webp");
        resume.send(()).unwrap();
        let why = fx.why(id);
        assert!(why.contains(expected), "{handling}: {why}");
        assert_eq!(fx.project(), before, "{handling}, {expected}");
        fx.clean();
    }
}

/// What is in the way of an original before anything is rendered ends the
/// conversion there, with nothing recorded.
#[test]
fn a_taken_place_of_an_original_refuses_the_conversion_before_it_begins() {
    type Spoil = fn(&Fixture);
    let cases: [(&str, Spoil); 4] = [
        ("original \"originals/a.png\": the destination already exists", |fx| fx.write("originals/a.png", b"someone else's")),
        ("\"originals/a.png\"", |fx| fx.write("originals", b"a file")),
        ("\"originals/a.png\"", |fx| {
            std::fs::create_dir(fx.path("elsewhere")).unwrap();
            std::os::unix::fs::symlink("elsewhere", fx.path("originals")).unwrap();
        }),
        ("an asset is already recorded at \"originals/a.png\"", |fx| {
            let insert = "INSERT INTO assets (project_id, relative_path, filename, extension, size_bytes, modified_at, is_present) VALUES (?1, 'originals/a.png', 'a.png', 'png', 1, '2026-01-01', 0)";
            fx.db.conn().execute(insert, [PROJECT]).unwrap();
        }),
    ];
    for (expected, spoil) in cases {
        let (fx, specification) = project("move");
        spoil(&fx);
        let why = fx.failed(&fx.codec(), &specification);
        assert!(why.contains(expected), "{why}");
        assert_eq!((fx.runs().len(), fx.phases().len(), fx.native().len()), (0, 0, 0), "{expected}");
        fx.idle();
    }
}

/// A registration that is refused, or fails for a reason of the database that
/// trying again does not address, takes everything back; its round is closed,
/// so nothing registers it later.
#[test]
fn a_registration_that_does_not_commit_takes_everything_back() {
    for handling in HANDLINGS {
        for refused in [false, true] {
            let (fx, specification) = project(handling);
            let before = fx.project();
            let watch = if refused {
                let path = fx.db.path.clone();
                // A row takes the path of an image once its file is published.
                watching(move |moment| {
                    if moment == Moment::Finished {
                        let conn = rusqlite::Connection::open(&path).unwrap();
                        conn.busy_timeout(WAIT).unwrap();
                        conn.execute("INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, modified_at, is_present) VALUES (900, ?1, 'pages/b.webp', 'b.webp', 'webp', 1, '2026-01-01', 0)", [PROJECT]).unwrap();
                    }
                    Action::Continue
                })
            } else {
                Watch { injected: Some(Box::new(|_| Some(PersistenceError::Conflict("injected".to_owned())))), ..Watch::default() }
            };
            let (id, told) = fx.convert_probed(&fx.codec(), &specification, None, watch);
            let why = fx.why(id);
            assert!(why.contains(if refused { "was refused: the catalogue refused the registration" } else { "could not be registered: " }), "{why}");
            let told = told.recv_timeout(WAIT).unwrap();
            assert!(!told.registered && matches!(told.end, End::Settled { outcome: "compensated", .. }), "{told:?}");
            assert!(told.outputs.iter().all(|(_, state, _)| *state == OutputState::NotPublished));
            fx.db.conn().execute("DELETE FROM assets WHERE id = 900", []).unwrap();
            assert_eq!(fx.project(), before, "{handling}, refused {refused}");
            fx.clean();
            assert_eq!(count(&fx, "SELECT count(*) FROM native_registration_receipts"), 0);
            assert_eq!(count(&fx, "SELECT count(*) FROM native_registration_refusals"), 0);
        }
    }
}

/// The registration is attempted again through failures that pass, and what it
/// then commits is whole.
#[test]
fn a_registration_waits_out_what_passes() {
    let (fx, specification) = project("move");
    let attempts = std::sync::atomic::AtomicUsize::new(0);
    let injected = Box::new(move |_| {
        let busy = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), None);
        (attempts.fetch_add(1, Ordering::SeqCst) < 3).then(|| PersistenceError::Sqlite(busy))
    });
    assert!(PersistenceError::Sqlite(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), None)).class() == Failure::Contention);
    let (id, told) = fx.convert_probed(&fx.codec(), &specification, None, Watch { injected: Some(injected), ..Watch::default() });
    fx.succeeded(id, &told);
    assert_eq!(names(&fx.files()), whole("move"));
    fx.clean();
}

/// A stop after the images are public, before or between the originals, is a
/// stop: everything is taken back. One that comes as the conversion is being
/// registered interrupts nothing.
#[test]
fn a_stop_takes_everything_back_until_the_registration() {
    for handling in ["move", "delete"] {
        for at in [Moment::Admitted(0), Moment::Recorded(0), Moment::Issued(1), Moment::Finished, Moment::Registered] {
            let (fx, specification) = project(handling);
            let before = fx.project();
            let (engine, job) = (Arc::clone(&fx.engine), Arc::new(AtomicUsize::new(0)));
            let asked = Arc::clone(&job);
            let watch = watching(move |moment| {
                if moment == at {
                    while asked.load(Ordering::SeqCst) == 0 {
                        thread::sleep(Duration::from_millis(1));
                    }
                    engine.cancel(asked.load(Ordering::SeqCst) as u64).unwrap();
                }
                Action::Continue
            });
            let (id, _) = fx.convert_probed(&fx.codec(), &specification, None, watch);
            job.store(id as usize, Ordering::SeqCst);
            let state = fx.settled(id).state;
            if matches!(at, Moment::Finished | Moment::Registered) {
                assert_eq!(state, JobState::Succeeded, "{handling} at {at:?}");
                assert_eq!(names(&fx.files()), whole(handling), "{handling} at {at:?}");
                // A stopped cleanup is recovery's to go on with.
                assert_eq!(fx.check().state, JobState::Succeeded);
            } else {
                assert_eq!(state, JobState::Cancelled, "{handling} at {at:?}");
                assert_eq!(fx.project(), before, "{handling} at {at:?}");
            }
            fx.clean();
        }
    }
}

// ─── Beside other work ──────────────────────────────────────────────────

/// A conversion that is to move or delete its originals holds up nothing but
/// what touches them: while it is held in its codec, a scan, another conversion
/// and a change of another asset go on, and one of its own source is told that
/// it is busy, or waits for it.
#[test]
fn other_work_of_the_project_goes_on_beside_it() {
    for handling in ["move", "delete"] {
        let (fx, specification) = project(handling);
        fx.write("d.png", b"d");
        fx.write("e.png", b"e");
        assert_eq!(fx.scan(), (2, 0, 0));
        fx.hold();
        let (held, held_told) = fx.convert(&fx.codec(), &specification);
        wait_until("it is held in its codec", || fx.runs().len() == 1);
        assert_eq!(fx.scan(), (0, 0, 0), "{handling}");
        let free = Arc::new(script(&format!("cat >/dev/null; cat '{}'", fx.roots.path.join("reply").display()), Duration::from_secs(30)));
        let mut other = fx.specification(Format::Webp, &["d.png"]);
        other["original_handling"] = json!(handling);
        fx.converted(&free, &other);
        assert_eq!(fx.read("d.png"), None, "{handling}");
        let change = |asset: i64, name: &str| {
            let mut asked = crate::assets::tests::rename(asset, name);
            asked["project"] = json!(PROJECT);
            let told = crate::assets::tests::change(&fx.engine, &fx.composition, fx.submission(), &asked);
            crate::assets::tests::ended(&told).0.to_owned()
        };
        assert_eq!(change(fx.asset("e.png"), "renamed.png"), "done", "{handling}");
        assert_ne!(change(fx.asset("a.png"), "renamed.png"), "done", "{handling}: its source is read");
        assert_eq!(fx.engine.status(held).unwrap().state, JobState::Running);
        assert_eq!(fx.read("a.png").unwrap(), b"the original a.png");
        fx.release();
        fx.succeeded(held, &held_told);
        assert!(fx.read("a.webp").is_some() && fx.read("a.png").is_none() && fx.read("renamed.png").is_some());
        assert_eq!(fx.scan(), (0, 0, 0), "{handling}");
        fx.clean();
    }
}

/// Two conversions that move into one folder that is not there yet: one makes
/// it, and the other uses it or ends with the project as it was.
#[test]
fn two_conversions_share_the_folder_of_their_originals() {
    for _ in 0..4 {
        let (fx, mut specification) = project("move");
        fx.write("d.png", b"d");
        fx.scan();
        specification["conversions"].as_array_mut().unwrap().truncate(1);
        let mut other = fx.specification(Format::Webp, &["d.png"]);
        other["original_handling"] = json!("move");
        let codec = fx.codec();
        let (first, second) = (fx.convert(&codec, &specification).0, fx.convert(&codec, &other).0);
        for (id, source, image) in [(first, "a.png", "a.webp"), (second, "d.png", "d.webp")] {
            let moved = format!("originals/{source}");
            match fx.settled(id).state {
                JobState::Succeeded => assert!(fx.read(source).is_none() && fx.read(&moved).is_some() && fx.read(image).is_some()),
                JobState::Failed(why) => assert!(fx.read(source).is_some() && fx.read(&moved).is_none() && fx.read(image).is_none(), "{why}"),
                other => panic!("{other:?}"),
            }
        }
        assert!(fx.engine.status(first).unwrap().state == JobState::Succeeded || fx.engine.status(second).unwrap().state == JobState::Succeeded);
        assert_eq!(fx.scan(), (0, 0, 0));
        fx.clean();
    }
}
