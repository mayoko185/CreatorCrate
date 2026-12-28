//! Files the application renames while a scan observes them, as it does: on
//! disk first, then the row in place, with nothing recorded that tells of it.

use super::reconciliation::interrupted;
use super::*;
use crate::persistence::scan::{ASSETS_STAMP, assets_stamp};

/// Renames files of the project and their rows, each row by its id and all in
/// one transaction, so that names can change hands.
struct Renaming {
    root: PathBuf,
    conn: Connection,
}

impl Renaming {
    fn new(fx: &Fixture) -> Renaming {
        let conn = fx.db.conn();
        conn.busy_timeout(LONG).unwrap();
        Renaming { root: fx.root(), conn }
    }

    fn move_file(&self, from: &str, to: &str) {
        std::fs::rename(self.root.join(from), self.root.join(to)).unwrap();
    }

    fn move_rows(&self, moves: &[(&str, &str)]) {
        let ids: Vec<i64> = moves
            .iter()
            .map(|(from, _)| {
                self.conn.query_row("SELECT id FROM assets WHERE project_id = ?1 AND relative_path = ?2", params![PROJECT, from], |row| row.get(0)).unwrap()
            })
            .collect();
        self.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        let update = "UPDATE assets SET relative_path = ?1, filename = ?1, updated_at = datetime('now') WHERE id = ?2";
        for id in &ids {
            self.conn.execute(update, params![format!("moving-{id}"), id]).unwrap();
        }
        for ((_, to), id) in moves.iter().zip(&ids) {
            self.conn.execute(update, params![to, id]).unwrap();
        }
        self.conn.execute_batch("COMMIT").unwrap();
    }

    fn rename(&self, from: &str, to: &str) {
        self.move_file(from, to);
        self.move_rows(&[(from, to)]);
    }
}

impl Fixture {
    /// Every row as `n:path:present`, counted by its id from the project's first.
    fn identities(&self) -> Vec<String> {
        let conn = self.db.conn();
        let mut statement =
            conn.prepare("SELECT (id - min(id) OVER () + 1) || ':' || relative_path || ':' || is_present FROM assets WHERE project_id = ?1 ORDER BY id").unwrap();
        let rows = statement.query_map([PROJECT], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        rows
    }
}

/// How often a scan compared its files, and how many it looked at again.
fn counted(mut during: impl FnMut(Phase, usize) + Send + 'static) -> (Before, Arc<std::sync::Mutex<Vec<usize>>>) {
    let queued = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (seen, mut rounds) = (Arc::clone(&queued), 0);
    let before: Before = Box::new(move |phase, working| {
        rounds += usize::from(phase == Phase::Examine);
        if phase == Phase::Inspect {
            seen.lock().unwrap().push(working.examined.len());
        }
        during(phase, rounds);
    });
    (before, queued)
}

/// The scan found the file under its old name, wherever it was when the row
/// moved. The old name is no asset, and a new file is still recorded.
#[test]
fn a_renamed_file_leaves_no_row_under_its_old_name() {
    for at in [Phase::Examine, Phase::Verify, Phase::Inspect] {
        let fx = Fixture::new();
        fx.file("gone.png", "x");
        fx.file("old.png", "x");
        fx.scan();
        // Something to look at again in any case, and a row written before
        // the scan comes to the old name.
        std::fs::remove_file(fx.root().join("gone.png")).unwrap();
        fx.file("brand_new.gif", animation_tests::gif(2));
        let renaming = Renaming::new(&fx);
        let told = fx.scan_during(vec![(at, Box::new(move || renaming.rename("old.png", "new.png")))]);
        assert_eq!(counts(&told), (1, 0, 1, 3), "at {at:?}: {told}");
        assert_eq!(fx.identities(), ["1:gone.png:0", "2:new.png:1", "3:brand_new.gif:1"], "at {at:?}");
        assert!(fx.rows()[0].ends_with("|1|1|0"), "its animation is known: {:?}", fx.rows());
        assert_eq!(counts(&fx.scan()), (0, 0, 0, 3), "at {at:?}: the next scan has nothing to put right");
        fx.idle();
    }
}

/// While the project was traversed: the files were moved out of the way first
/// and to their names afterwards, some of them to each other's.
#[test]
fn files_renamed_together_leave_no_row_behind() {
    let hop = |n: usize| format!("__creatorcrate_auto_rename_{n:08x}-0000-4000-8000-000000000000.tmp");
    let moves = [("a.png", "b.png"), ("b.png", "a.png"), ("p1.png", "Page 1.png"), ("p2.png", "Page 2.png"), ("p3.png", "p2.png")];
    for found_moving in [false, true] {
        let fx = Fixture::new();
        for (n, (from, _)) in moves.iter().enumerate() {
            fx.file(from, "x".repeat(n + 1));
        }
        fx.scan();
        let (first, second) = (Renaming::new(&fx), Renaming::new(&fx));
        let away = move || moves.iter().enumerate().for_each(|(n, (from, _))| first.move_file(from, &hop(n)));
        let arrive = move || {
            moves.iter().enumerate().for_each(|(n, (_, to))| second.move_file(&hop(n), to));
            second.move_rows(&moves);
        };
        let told = fx.scan_during(if found_moving {
            vec![(Phase::Walk, Box::new(away)), (Phase::Examine, Box::new(arrive))]
        } else {
            vec![(Phase::Examine, Box::new(move || {
                away();
                arrive();
            }))]
        });
        assert_eq!((&told["added"], &told["removed"], &told["total"]), (&json!(0), &json!(0), &json!(5)), "{found_moving}: {told}");
        let after = ["1:b.png:1", "2:a.png:1", "3:Page 1.png:1", "4:Page 2.png:1", "5:p2.png:1"];
        assert_eq!(fx.identities(), after, "found moving {found_moving}");
        fx.scan();
        assert_eq!(fx.identities(), after);
        fx.idle();
    }
}

/// Two assets that changed names within one second are told apart from two
/// that did not, by the index alone.
#[test]
fn an_exchange_of_names_is_another_stamp() {
    let fx = Fixture::new();
    for path in ["a.png", "b.png"] {
        fx.file(path, "x");
    }
    fx.scan();
    let conn = fx.db.conn();
    let stamp = || assets_stamp(&conn, PROJECT).unwrap();
    let before = stamp();
    assert_eq!(stamp(), before);
    Renaming::new(&fx).move_rows(&[("a.png", "b.png"), ("b.png", "a.png")]);
    let exchanged = stamp();
    assert_ne!(exchanged, before);
    fx.sql("UPDATE assets SET size_bytes = 9, updated_at = 'later'");
    assert_eq!(stamp(), exchanged, "it is of names alone");
    fx.sql("DELETE FROM assets WHERE relative_path = 'a.png'");
    assert_ne!(stamp(), exchanged);
    let plan: String = conn.query_row(&format!("EXPLAIN QUERY PLAN {ASSETS_STAMP}"), [PROJECT], |row| row.get(3)).unwrap();
    assert!(plan.contains("COVERING INDEX idx_assets_project_path"), "{plan}");
}

/// A project under steady change does not keep the scan from ending: it
/// records what it confirmed and leaves the rest.
#[test]
fn a_scan_compares_its_files_again_only_so_often() {
    let fx = Fixture::new();
    fx.file("name0.png", "x");
    fx.scan();
    fx.file("brand_new.png", "x");
    let renaming = Renaming::new(&fx);
    let (before, queued) = counted(move |phase, round| {
        if phase == Phase::Inspect {
            renaming.rename(&format!("name{}.png", round - 1), &format!("name{round}.png"));
        }
    });
    let told = fx.scan_with(Some(before));
    // Undisturbed at first; then the new file, the name found and the name
    // the row has by now.
    assert_eq!(*queued.lock().unwrap(), [0, 3, 3]);
    assert_eq!(counts(&told), (1, 0, 0, 2), "{told}");
    assert_eq!(told["unconfirmed"], 2, "{told}");
    assert_eq!(fx.identities(), ["1:name3.png:1", "2:brand_new.png:1"]);
    fx.idle();
    assert_eq!(counts(&fx.scan()), (0, 0, 0, 2));
}

/// A file is looked at a second time only for a reason: none is while nothing
/// else changes the records, not even in a project scanned for the first time.
#[test]
fn an_undisturbed_scan_looks_at_new_files_once() {
    let fx = Fixture::new();
    (0..600).for_each(|n| fx.file(&format!("f{n:03}.png"), "x"));
    let scan = |during: Box<dyn FnMut(Phase, usize) + Send>| {
        let (before, queued) = counted(during);
        let told = fx.scan_with(Some(before));
        let queued = queued.lock().unwrap().clone();
        (counts(&told), queued)
    };
    assert_eq!(scan(Box::new(|_, _| ())), ((600, 0, 0, 600), vec![0]));
    fx.file("more/a.png", "x");
    fx.file("more/b.png", "x");
    assert_eq!(scan(Box::new(|_, _| ())), ((2, 0, 0, 602), vec![0]));
    // Another project's assets are no reason; protection recorded since is,
    // whatever it protects.
    fx.project(21, "other");
    fx.file("more/c.png", "x");
    let conn = fx.db.conn();
    let other = move |phase, _| {
        if phase == Phase::Examine {
            conn.execute("INSERT INTO assets (project_id, relative_path, filename, extension) VALUES (21, 'a.png', 'a.png', 'png')", []).unwrap();
        }
    };
    assert_eq!(scan(Box::new(other)), ((1, 0, 0, 603), vec![0]));
    fx.file("more/d.png", "x");
    let conn = fx.db.conn();
    let hold = move |phase, _| {
        if phase == Phase::Examine {
            evidence(&conn, "e1", "elsewhere.png", "intent");
        }
    };
    assert_eq!(scan(Box::new(hold)), ((1, 0, 0, 604), vec![1]));
    fx.idle();
}

/// A requested path that was found and is not there any more when it is looked
/// at again is neither excluded nor missing: nothing is known of it.
#[test]
fn a_requested_file_gone_before_the_second_look_is_indeterminate() {
    for at in [Phase::Examine, Phase::Inspect] {
        let fx = Fixture::new();
        fx.file("a.png", "x");
        fx.file("other.png", "x");
        fx.scan();
        fx.sql("DELETE FROM assets WHERE relative_path = 'a.png'");
        let operation = interrupted(&fx.db.conn(), 0x100, &["a.png"]);
        fx.adopt();
        let (root, renaming) = (fx.root(), Renaming::new(&fx));
        let mut armed = true;
        let told = fx.scan_for(
            fx.asks(&operation),
            Some(Box::new(move |phase, _| {
                if phase == at && std::mem::take(&mut armed) {
                    std::fs::remove_file(root.join("a.png")).unwrap();
                    renaming.rename("other.png", "renamed.png");
                }
            })),
        );
        let reconciliation = &told["reconciliation"];
        assert_eq!((&reconciliation["coverage"], &reconciliation["project_coverage"]), (&json!("i"), &json!("incomplete")), "at {at:?}: {told}");
        assert_eq!(fx.paths(true), ["renamed.png"]);
        assert!(fx.paths(false).is_empty());
        assert_eq!(fx.pending(), ["a.png"]);
    }
}

/// What is protected by the time it is looked at again is held, not recorded.
#[test]
fn a_new_file_protected_before_the_second_look_is_held() {
    let fx = Fixture::new();
    for path in ["old.png", "new.png"] {
        fx.file(path, "x");
    }
    fx.sql("INSERT INTO assets (project_id, relative_path, filename, extension) VALUES (20, 'old.png', 'old.png', 'png')");
    let (renaming, conn) = (Renaming::new(&fx), fx.db.conn());
    let told = fx.scan_during(vec![
        (Phase::Examine, Box::new(move || renaming.rename("old.png", "renamed.png"))),
        (Phase::Verify, Box::new(move || evidence(&conn, "e1", "new.png", "intent"))),
    ]);
    assert_eq!((&told["added"], &told["held"]), (&json!(0), &json!(1)), "{told}");
    assert_eq!(fx.identities(), ["1:renamed.png:1"]);
}
