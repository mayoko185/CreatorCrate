//! Auto Renames end to end: real files, the application's own schema, a real
//! engine and its write owner. What concerns any renaming of several files is
//! tested in `batch::tests`.

use std::sync::Arc;

use super::*;
use crate::assets::tests::{Fixture, PROJECT, change, ended, rename};
use crate::projects::storage::fault;

/// The category of everything beneath `art/`; the project's slug is `x`.
const ART: i64 = 3;
const DONE: (&str, Option<&str>) = ("done", None);
const STALE: (&str, Option<&str>) = ("refused", Some(STALE_PLAN));

fn asked(operation: &str, order: &[i64], selected: Option<&[i64]>) -> Value {
    let mut asked = json!({ "operation": operation, "project": PROJECT, "category": ART, "assets": order });
    if let Some(selected) = selected {
        asked["selected"] = json!(selected);
    }
    asked
}

fn review(order: &[i64]) -> Value {
    asked(REVIEW, order, None)
}

/// The application of what `told` told of `asked`.
fn applying(asked: &Value, told: &Value) -> Value {
    let mut applying = asked.clone();
    applying["operation"] = json!(APPLY);
    applying["reviewed"] = told["numbered"]["review"].clone();
    applying
}

/// The assets `ids` of `fx`, each at its place of `paths`.
fn with(paths: &[&str]) -> Fixture {
    let fx = Fixture::new();
    for (id, path) in (1..).zip(paths) {
        fx.asset(id, path);
    }
    fx
}

/// How each file was told: its state, and its new name's number if it took one.
/// Written out as the application writes it, and proven by the witness.
fn states(fx: &Fixture, order: &[i64], told: &Value) -> Vec<String> {
    let numbered = &told["numbered"];
    let places = base64::engine::general_purpose::STANDARD.decode(numbered["places"].as_str().unwrap()).unwrap();
    let (stem, width) = (numbered["stem"].as_str().unwrap(), numbered["width"].as_u64().unwrap() as usize);
    let (mut number, mut witness) = (0, Sha256::new());
    let states: Vec<String> = order
        .iter()
        .zip(&places)
        .map(|(id, place)| {
            let from = fx.db.text(&format!("SELECT relative_path FROM assets WHERE id = {id}")).unwrap();
            number += usize::from(place >> 7);
            let state = match place & 127 {
                0 => "rename",
                1 => "unchanged",
                place => numbered["legend"][usize::from(place) - 2].as_str().unwrap(),
            };
            let to = match place {
                0x80 | 0x81 => joined(split(&from).0, &nfc(&with_extension(&format!("{stem}{number:0width$}"), name_of(&from)))),
                1 => from.clone(),
                _ => String::new(),
            };
            for text in [&id.to_string(), state, &from, &to] {
                witness.update(text);
                witness.update([0]);
            }
            format!("{state} {to}").trim_end().to_owned()
        })
        .collect();
    assert_eq!(numbered["witness"].as_str().unwrap(), lower_hex(&witness.finalize()).as_str());
    states
}

fn everything(fx: &Fixture) -> (Vec<String>, Vec<String>, usize) {
    (fx.files(), fx.rows(), fx.operations().len())
}

#[test]
fn the_files_of_a_category_are_numbered_in_the_order_that_was_reviewed() {
    let fx = with(&["art/b.PNG", "art/deep/a.tar.gz", "art/none", "art/.hidden", "root.png"]);
    fx.sql(
        "INSERT INTO releases (id, project_id, title, published_date) VALUES (6, 20, 'r', '2026-01-01');
         INSERT INTO release_assets (release_id, asset_id) VALUES (6, 1); INSERT INTO asset_tags (asset_id, tag_id) VALUES (2, 2);",
    );
    let before = everything(&fx);
    let (order, asked) = ([3, 2, 4, 1], review(&[3, 2, 4, 1]));
    let told = fx.run(&asked);
    assert_eq!((ended(&told), &told["operation"], &told["count"]), (DONE, &json!(REVIEW), &json!(4)), "{told}");
    // An extension stays as it is written.
    assert_eq!(states(&fx, &order, &told), ["rename art/x-art-01", "rename art/deep/x-art-02.gz", "rename art/x-art-03", "rename art/x-art-04.PNG"]);
    assert_eq!(everything(&fx), before);
    // The same review again is the same review.
    assert_eq!(fx.run(&asked)["numbered"], told["numbered"]);

    let applied = fx.run(&applying(&asked, &told));
    assert_eq!((ended(&applied), &applied["operation"], &applied["count"]), (DONE, &json!(APPLY), &json!(4)), "{applied}");
    assert_eq!(applied["numbered"], told["numbered"]);
    assert_eq!(
        fx.files(),
        ["art/deep/x-art-02.gz=art/deep/a.tar.gz", "art/x-art-01=art/none", "art/x-art-03=art/.hidden", "art/x-art-04.PNG=art/b.PNG", "root.png=root.png"]
    );
    assert_eq!(fx.rows(), ["1 art/x-art-04.PNG 3 1", "2 art/deep/x-art-02.gz 3 1", "3 art/x-art-01 3 1", "4 art/x-art-03 3 1", "5 root.png - 1"]);
    assert_eq!(fx.db.text("SELECT nested_path || ' ' || filename || ' ' || extension FROM assets WHERE id = 2").unwrap(), "deep x-art-02.gz gz");
    assert_eq!(fx.db.number("SELECT (SELECT count(*) FROM release_assets) * 10 + (SELECT count(*) FROM asset_tags)"), 11);
    assert_eq!(fx.operations(), ["settled completed 1"]);
    assert_eq!(fx.events(), ["info asset.bulk_renamed {\"assetCount\":4}"]);
    assert_eq!(fx.db.text("SELECT message FROM application_logs").unwrap(), "Assets renamed.");

    // It is applied once; and again there is nothing to do.
    assert_eq!(ended(&fx.run(&applying(&asked, &told))), STALE);
    let told = fx.run(&asked);
    assert!(states(&fx, &order, &told).iter().all(|state| state.starts_with("unchanged art/")));
    assert_eq!(ended(&fx.run(&applying(&asked, &told))), ("refused", Some(NOTHING)));
}

#[test]
fn numbers_have_two_digits_or_as_many_as_the_last_one() {
    let fx = Fixture::new();
    let order: Vec<i64> = (101..=200).collect();
    for id in &order {
        fx.asset(*id, &format!("art/f{:03}.png", id - 101));
    }
    let all = states(&fx, &order, &fx.run(&review(&order)));
    assert_eq!((all[0].as_str(), all[99].as_str()), ("rename art/x-art-001.png", "rename art/x-art-100.png"));
    let chosen = asked(REVIEW, &order, Some(&[200, 107]));
    let chosen = states(&fx, &order, &fx.run(&chosen));
    assert_eq!((chosen[0].as_str(), chosen[6].as_str(), chosen[99].as_str()), ("unchanged art/f000.png", "rename art/x-art-01.png", "rename art/x-art-02.png"));
}

/// Of a whole category, a file that is not there takes no number. A selected
/// one keeps its place, and what is not selected keeps its name.
#[test]
fn what_cannot_be_renamed_keeps_the_review_from_being_applied() {
    let fx = with(&["art/a.png", "art/b.png", "art/c.png", "art/d.png"]);
    fx.sql("UPDATE assets SET is_present = 0 WHERE id = 2");
    let order = [1, 2, 3, 4];
    let all = review(&order);
    let told = fx.run(&all);
    assert_eq!(states(&fx, &order, &told), ["rename art/x-art-01.png", "missing", "rename art/x-art-02.png", "rename art/x-art-03.png"]);
    assert_eq!(ended(&fx.run(&applying(&all, &told))), ("refused", Some(BLOCKED)));

    let chosen = asked(REVIEW, &order, Some(&[2, 4]));
    let told = fx.run(&chosen);
    assert_eq!(states(&fx, &order, &told), ["unchanged art/a.png", "missing", "unchanged art/c.png", "rename art/x-art-02.png"]);
    assert_eq!(ended(&fx.run(&applying(&chosen, &told))), ("refused", Some(BLOCKED)));

    // So it does where every file is selected.
    let told = fx.run(&asked(REVIEW, &order, Some(&order)));
    assert_eq!(states(&fx, &order, &told), ["rename art/x-art-01.png", "missing", "rename art/x-art-03.png", "rename art/x-art-04.png"]);

    // One that is not selected holds up nothing.
    let chosen = asked(REVIEW, &order, Some(&[4, 1]));
    let told = fx.run(&chosen);
    assert_eq!(ended(&fx.run(&applying(&chosen, &told))), DONE);
    assert_eq!(fx.files(), ["art/b.png=art/b.png", "art/c.png=art/c.png", "art/x-art-01.png=art/a.png", "art/x-art-02.png=art/d.png"]);
}

#[test]
fn files_take_each_others_names() {
    for without in [false, true] {
        let fx = with(&["art/x-art-02.png", "art/x-art-03.png", "art/x-art-01.png", "art/x-art-05.png", "art/x-art-04.png", "art/new.png"]);
        if without {
            fault::arm(&fx.root(), "without-noreplace", |_| true);
        }
        let order = [1, 2, 3, 4, 5, 6];
        let asked = review(&order);
        let told = fx.run(&asked);
        assert!(states(&fx, &order, &told).iter().all(|state| state.starts_with("rename")), "{told}");
        assert_eq!(ended(&fx.run(&applying(&asked, &told))), DONE);
        assert_eq!(
            fx.files(),
            [
                "art/x-art-01.png=art/x-art-02.png",
                "art/x-art-02.png=art/x-art-03.png",
                "art/x-art-03.png=art/x-art-01.png",
                "art/x-art-04.png=art/x-art-05.png",
                "art/x-art-05.png=art/x-art-04.png",
                "art/x-art-06.png=art/new.png"
            ]
        );
        let rows: Vec<String> = (1..=6).map(|id| format!("{id} art/x-art-0{id}.png 3 1")).collect();
        assert_eq!((fx.rows(), fx.operations()), (rows, vec!["settled completed 1".to_owned()]));
        assert_eq!(std::fs::read_dir(fx.root()).unwrap().count(), 2, "the marker and the category are all there is");
    }
}

#[test]
fn what_has_a_name_already_is_told_as_the_application_told_it() {
    // What is in the way, and how the one file at `art/a.png` is told.
    let recorded = |path: &str, category: Option<i64>| {
        format!(
            "INSERT INTO assets (id, project_id, category_id, relative_path, filename, is_present) VALUES (50, 20, {}, '{path}', 'z', 1)",
            category.map_or("NULL".to_owned(), |id| id.to_string())
        )
    };
    for (sql, path, state) in [
        (recorded("art/x-art-01.png", None), None, IN_RECORDS),
        (recorded("art/X-ART-01.png", None), None, IN_CASE),
        (recorded("ART/x-art-01.png", None), None, IN_CASE),
        (recorded("art/deep/x-art-01.png", None), None, "rename art/x-art-01.png"),
        (recorded("art/x-art-01.webp", None), None, "rename art/x-art-01.png"),
        (String::new(), Some("art/x-art-01.png"), ON_STORAGE),
        (String::new(), Some("art/x-ART-01.PNG"), IN_CASE),
        // Nothing is recorded there, yet storage may take both for one.
        (String::new(), Some("Art/x-art-01.png"), IN_CASE),
        (String::new(), Some("art/deep/x-art-01.png"), "rename art/x-art-01.png"),
    ] {
        let fx = with(&["art/a.png"]);
        fx.sql(&sql);
        if let Some(path) = path {
            let _ = std::fs::create_dir(fx.root().join("Art"));
            std::fs::write(fx.root().join(path), "there").unwrap();
        }
        let asked = review(&[1]);
        let told = fx.run(&asked);
        assert_eq!(states(&fx, &[1], &told), [state], "{sql} {path:?}");
        let before = everything(&fx);
        let applied = fx.run(&applying(&asked, &told));
        if !state.starts_with("rename") {
            assert_eq!((ended(&applied), everything(&fx)), (("refused", Some(BLOCKED)), before), "{sql} {path:?}");
        }
    }
    // One that keeps its name keeps it from the selected.
    let fx = with(&["art/x-art-01.png", "art/b.png", "art/X-art-02.png"]);
    let chosen = asked(REVIEW, &[1, 2, 3], Some(&[2]));
    assert_eq!(states(&fx, &[1, 2, 3], &fx.run(&chosen)), ["unchanged art/x-art-01.png", IN_RECORDS, "unchanged art/X-art-02.png"]);
    // Differing in case alone is no other name.
    let chosen = asked(REVIEW, &[1, 2, 3], Some(&[1, 3]));
    assert_eq!(states(&fx, &[1, 2, 3], &fx.run(&chosen)), ["unchanged art/x-art-01.png", "unchanged art/b.png", "unchanged art/x-art-02.png"]);
}

#[test]
fn a_source_that_is_no_usable_file_is_told_so() {
    let fx = with(&["art/gone.png", "art/link.png", "art/folder", "art/a:b.png", "art/del\u{7f}.png", "art/ok.png"]);
    let at = |name: &str| fx.root().join(name);
    for gone in ["art/gone.png", "art/link.png", "art/folder"] {
        std::fs::remove_file(at(gone)).unwrap();
    }
    std::os::unix::fs::symlink("ok.png", at("art/link.png")).unwrap();
    std::fs::create_dir(at("art/folder")).unwrap();
    std::os::unix::fs::symlink("art", at("linked")).unwrap();
    fx.sql("INSERT INTO assets (id, project_id, category_id, relative_path, filename, is_present) VALUES (7, 20, 3, 'linked/ok.png', 'ok.png', 1), (8, 20, 3, '/ok.png', 'ok.png', 1)");
    let order = [1, 2, 3, 4, 5, 6, 7, 8];
    let told = fx.run(&review(&order));
    assert_eq!(
        states(&fx, &order, &told),
        [MISSING, UNSUPPORTED, UNSUPPORTED, INVALID_NAME, INVALID_NAME, "rename art/x-art-01.png", UNSUPPORTED, UNSUPPORTED]
    );
    // No name can be made of such a project.
    for slug in ["a b", "-a", "a--b", "a/b", "."] {
        fx.sql(&format!("UPDATE projects SET slug = '{slug}' WHERE id = 20"));
        assert_eq!(states(&fx, &order, &fx.run(&review(&order)))[5], INVALID_NAME, "{slug}");
    }
    fx.sql(&format!("UPDATE projects SET slug = '{}' WHERE id = 20", "a".repeat(250)));
    assert_eq!(states(&fx, &order, &fx.run(&review(&order)))[5], INVALID_NAME);
    // Its letters are composed, and so is an extension.
    fx.sql("UPDATE projects SET slug = 'cafe\u{301}' WHERE id = 20");
    assert_eq!(states(&fx, &order, &fx.run(&review(&order)))[5], "rename art/caf\u{e9}-art-01.png");
    // Storage that does not answer tells nothing of a file.
    fault::arm(&fx.root(), "look", |path| path == "art/ok.png");
    assert_eq!(ended(&fx.run(&review(&order))), ("refused", Some(UNREADABLE)));
}

#[test]
fn an_order_is_the_whole_category_and_a_category_one_that_can_be_numbered() {
    let fx = with(&["art/a.png", "art/b.png", "root.png"]);
    let mut elsewhere = review(&[1, 2]);
    let refused = |fx: &Fixture, asked: &Value, code: &str| {
        let told = fx.run(asked);
        assert_eq!(ended(&told), ("refused", Some(code)), "{asked}");
        // An application of it tells only that it is not what was reviewed.
        let mut applying = asked.clone();
        (applying["operation"], applying["reviewed"]) = (json!(APPLY), json!("x"));
        assert_eq!(ended(&fx.run(&applying)), STALE, "{asked}");
    };
    for order in [&[1][..], &[1, 2, 3], &[1, 1], &[1, 9], &[1, 3]] {
        refused(&fx, &review(order), ORDER_INVALID);
    }
    for selected in [&[3][..], &[1, 1], &[1, 9]] {
        refused(&fx, &asked(REVIEW, &[1, 2], Some(selected)), ORDER_INVALID);
    }
    for (category, code) in [(77, CATEGORY_INVALID), (4, CATEGORY_DISABLED), (5, CATEGORY_EMPTY)] {
        elsewhere["category"] = json!(category);
        refused(&fx, &elsewhere, code);
    }
    fx.sql("UPDATE project_asset_categories SET directory_slug = 'Not One' WHERE id = 3");
    refused(&fx, &review(&[1, 2]), CATEGORY_INVALID);
    fx.sql("UPDATE project_asset_categories SET directory_slug = 'art' WHERE id = 3; UPDATE projects SET status = 'archived'");
    refused(&fx, &review(&[1, 2]), PROJECT_ARCHIVED);
    elsewhere["project"] = json!(21);
    refused(&fx, &elsewhere, PROJECT_NOT_FOUND);

    // Ownership is told as what it is, whichever of the two is asked for.
    let owned = with(&["art/a.png"]);
    std::fs::write(owned.root().join(".creatorcrate-owner"), format!("creatorcrate-owner/1 {}\n", "b".repeat(64))).unwrap();
    for operation in [REVIEW, APPLY] {
        let mut asked = asked(operation, &[1], None);
        asked["reviewed"] = json!("x");
        assert_eq!(ended(&owned.run(&asked)), ("refused", Some("MARKER_MISMATCH")));
    }
    owned.sql("DELETE FROM project_directory_ownership");
    assert_eq!(ended(&owned.run(&review(&[1]))), ("refused", Some("UNBOUND")));
}

/// What the application writes when it shows a file that was changed outside of
/// it, as `reconcileSource` and `setSourceAnimationIfUnknown` do.
const BROUGHT_UP_TO_DATE: &str = "UPDATE assets SET size_bytes = 4096, modified_at = '2026-12-29T10:00:00.000Z', source_animated = 1,
    source_generation = source_generation + 1, last_seen_at = '2026-12-29', updated_at = '2026-12-29 10:00:00'";

/// A file is changed outside of the application, and its category is reviewed
/// before a scan. That the application then brings the record of it up to date
/// is no change of what was reviewed.
#[test]
fn a_record_that_is_brought_up_to_date_leaves_a_review_as_it_is() {
    for selected in [None, Some(&[1, 2][..])] {
        for reconciled in [false, true] {
            let fx = with(&["art/a.webp", "art/b.png", "art/c.png"]);
            std::fs::write(fx.root().join("art/a.webp"), "changed outside of the application").unwrap();
            let asked = asked(REVIEW, &[1, 2, 3], selected);
            let told = fx.run(&asked);
            if reconciled {
                fx.sql(BROUGHT_UP_TO_DATE);
                assert_eq!(fx.run(&asked)["numbered"], told["numbered"]);
            }
            assert_eq!(ended(&fx.run(&applying(&asked, &told))), DONE, "{selected:?} {reconciled}");
            assert_eq!(fx.files()[if selected.is_some() { 1 } else { 0 }], "art/x-art-01.webp=changed outside of the application");
            // The record tells the file as it is.
            assert_eq!(fx.db.number("SELECT size_bytes FROM assets WHERE id = 1"), 34);
            assert_eq!(fx.db.number("SELECT source_generation FROM assets WHERE id = 1"), i64::from(reconciled));
        }
    }
}

/// Whatever changes after a review refuses it, and nothing is done.
#[test]
fn a_review_is_not_applied_to_anything_else() {
    type Change = fn(&Fixture);
    let changes: [(&str, Change); 22] = [
        ("a file is written again", |fx| std::fs::write(fx.root().join("art/a.png"), "changed").unwrap()),
        ("a file is replaced by one of its size and time", |fx| {
            let (path, other) = (fx.root().join("art/a.png"), fx.root().join("other"));
            std::fs::write(&other, "art/A.png").unwrap();
            let time = std::fs::metadata(&path).unwrap().modified().unwrap();
            std::fs::File::options().write(true).open(&other).unwrap().set_modified(time).unwrap();
            std::fs::rename(other, path).unwrap();
        }),
        ("a file is written with its size, a moment later", |fx| {
            let path = fx.root().join("art/a.png");
            let time = std::fs::metadata(&path).unwrap().modified().unwrap() + std::time::Duration::from_nanos(200);
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        }),
        ("a file is deleted", |fx| std::fs::remove_file(fx.root().join("art/b.png")).unwrap()),
        ("a file is renamed", |fx| std::fs::rename(fx.root().join("art/b.png"), fx.root().join("art/z.png")).unwrap()),
        ("a file becomes a directory", |fx| {
            std::fs::remove_file(fx.root().join("art/b.png")).unwrap();
            std::fs::create_dir(fx.root().join("art/b.png")).unwrap();
        }),
        ("a new name is taken on storage", |fx| std::fs::write(fx.root().join("art/x-art-02.png"), "there").unwrap()),
        ("a new name is taken on storage in other letters", |fx| std::fs::write(fx.root().join("art/X-Art-02.png"), "there").unwrap()),
        ("a new name is recorded", |fx| {
            fx.sql("INSERT INTO assets (id, project_id, relative_path, filename, is_present) VALUES (60, 20, 'art/x-art-02.png', 'x-art-02.png', 0)");
        }),
        ("an asset comes to the category", |fx| fx.asset(60, "art/d.png")),
        ("an asset leaves the category", |fx| fx.sql("UPDATE assets SET category_id = NULL WHERE id = 3")),
        ("an asset is gone", |fx| fx.sql("DELETE FROM assets WHERE id = 3")),
        ("an asset is recorded elsewhere", |fx| fx.sql("UPDATE assets SET relative_path = 'art/z.png' WHERE id = 3")),
        ("an asset is missing", |fx| fx.sql("UPDATE assets SET is_present = 0 WHERE id = 3")),
        ("the category is renamed", |fx| fx.sql("UPDATE project_asset_categories SET display_name = 'Other' WHERE id = 3")),
        ("the category's directory is another", |fx| fx.sql("UPDATE project_asset_categories SET directory_slug = 'other' WHERE id = 3")),
        ("the category is disabled", |fx| fx.sql("UPDATE project_asset_categories SET enabled = 0 WHERE id = 3")),
        ("the category is gone", |fx| fx.sql("UPDATE assets SET category_id = NULL; DELETE FROM project_asset_categories WHERE id = 3")),
        ("the project has another slug", |fx| fx.sql("UPDATE projects SET slug = 'elsewhere' WHERE id = 20")),
        ("the project is archived", |fx| fx.sql("UPDATE projects SET status = 'archived', archived_at = '2026'")),
        ("the project's directory is another's", |fx| {
            fx.sql(&format!("UPDATE project_directory_ownership SET token = '{}'", "b".repeat(64)));
            std::fs::write(fx.root().join(".creatorcrate-owner"), format!("creatorcrate-owner/1 {}\n", "b".repeat(64))).unwrap();
        }),
        ("the project is gone", |fx| fx.sql("DELETE FROM assets; DELETE FROM projects")),
    ];
    for selected in [None, Some(&[1, 2, 3][..])] {
        for (what, change) in changes {
            let fx = with(&["art/a.png", "art/b.png", "art/c.png"]);
            let asked = asked(REVIEW, &[1, 2, 3], selected);
            let told = fx.run(&asked);
            change(&fx);
            let before = everything(&fx);
            assert_eq!(ended(&fx.run(&applying(&asked, &told))), STALE, "{what}");
            assert_eq!(everything(&fx), before, "{what}");
            assert!(fx.events().is_empty(), "{what}");
        }
    }
}

/// A signature stands for one review alone.
#[test]
fn a_signature_that_is_not_of_this_review_applies_nothing() {
    let fx = with(&["art/a.png", "art/b.png", "art/c.png"]);
    let all = review(&[1, 2, 3]);
    let told = fx.run(&all);
    let signature = told["numbered"]["review"].as_str().unwrap().to_owned();
    assert_eq!(signature.len(), 43);
    let before = everything(&fx);
    let altered = signature.replace(|c: char| c == signature.chars().next().unwrap(), "~");
    for other in ["", "x", &signature[..42], &format!("{signature}="), &altered] {
        let mut applying = applying(&all, &told);
        applying["reviewed"] = json!(other);
        assert_eq!(ended(&fx.run(&applying)), STALE, "{other}");
    }
    for (order, selected) in [(&[2, 1, 3][..], None), (&[1, 2, 3], Some(&[1, 2][..])), (&[1, 2, 3], Some(&[1, 2, 3]))] {
        assert_eq!(ended(&fx.run(&applying(&asked(REVIEW, order, selected), &told))), STALE);
    }
    assert_ne!(sign("a", &[7; 32]), sign("b", &[7; 32]));
    assert_ne!(sign("a", &[7; 32]), sign("a", &[8; 32]));
    assert_eq!(everything(&fx), before);
    assert_eq!(ended(&fx.run(&applying(&all, &told))), DONE);
}

/// Work on a file, at any of its names and in any case, refuses the whole.
#[test]
fn what_recovery_still_settles_is_not_renamed() {
    for held in ["art/B.png", "ART/x-art-02.PNG", "art"] {
        let fx = with(&["art/a.png", "art/b.png"]);
        let asked = review(&[1, 2]);
        fx.sql(&format!(
            "INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, created_at, updated_at) VALUES ('g', 20, 'convert', 'r', '2026', '2026');
             INSERT INTO processing_recovery_evidence (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason, artifact_path, source_path, lifecycle,
                 created_at, updated_at) VALUES ('e', 20, 'g', 'backup', 'kept', '.private/a', '{held}', 'recovery-critical', '2026', '2026');"
        ));
        let told = fx.run(&asked);
        let before = everything(&fx);
        assert_eq!(ended(&fx.run(&applying(&asked, &told))), ("refused", Some("NATIVE_PATH_PENDING")), "{held}");
        assert_eq!(everything(&fx), before);
        fx.sql("UPDATE processing_recovery_evidence SET lifecycle = 'dispensable'");
        assert_eq!(ended(&fx.run(&applying(&asked, &told))), DONE, "{held}");
    }
    // A native operation that has not settled one of the names.
    let mut fx = with(&["art/a.png", "art/b.png"]);
    let label = fx.composition.root_label().to_owned();
    fx.db.write(|w| {
        use crate::persistence::records::{Effect, NewItem, NewOperation, OperationId, Phase};
        let id = OperationId::parse(&"b".repeat(32)).unwrap();
        w.insert_operation(&NewOperation {
            id: id.clone(),
            label: "archive_create".to_owned(),
            project_id: Some(PROJECT),
            root_label: label.clone(),
            private_dir: "op".to_owned(),
            registration_context: None,
        })?;
        w.insert_item(&id, &NewItem { ordinal: 0, effect: Effect::Publish, path: "art/X-art-01.png".to_owned(), source_path: None, registration_context: None })?;
        w.advance(&id, Phase::Preparing, Phase::Executing)?;
        w.admit_item(&id, 0)
    });
    let asked = review(&[1, 2]);
    let told = fx.run(&asked);
    assert_eq!(ended(&fx.run(&applying(&asked, &told))), ("refused", Some("NATIVE_PATH_PENDING")));
}

/// What happens once the review was found to be current: before the files are
/// looked at again, before the first of them moves, and in the middle.
#[test]
fn what_changes_at_the_last_moment_stays_and_so_does_every_file() {
    // The file is changed between the two looks at it.
    let fx = with(&["art/a.png", "art/b.png"]);
    let asked = review(&[1, 2]);
    let told = fx.run(&asked);
    let (path, mut looks) = (fx.root().join("art/a.png"), 0);
    fault::arm(&fx.root(), "look", move |name| {
        looks += usize::from(name == "art/a.png");
        if looks == 2 && name == "art/a.png" {
            std::fs::write(&path, "changed").unwrap();
        }
        false
    });
    assert_eq!(ended(&fx.run(&applying(&asked, &told))), STALE);
    assert_eq!((fx.files(), fx.operations().len()), (vec!["art/a.png=changed".to_owned(), "art/b.png=art/b.png".to_owned()], 0));

    // Something takes a name once a file has moved.
    for without in [false, true] {
        let fx = with(&["art/a.png", "art/b.png"]);
        let told = fx.run(&asked);
        if without {
            fault::arm(&fx.root(), "without-noreplace", |_| true);
        }
        let path = fx.root().join("art/x-art-02.png");
        fx.once("moved", move || std::fs::write(path, "new").unwrap());
        assert_eq!(ended(&fx.run(&applying(&asked, &told))), STALE);
        assert_eq!(fx.files(), ["art/a.png=art/a.png", "art/b.png=art/b.png", "art/x-art-02.png=new"]);
        assert_eq!((fx.rows(), fx.operations()), (vec!["1 art/a.png 3 1".to_owned(), "2 art/b.png 3 1".to_owned()], vec!["settled compensated 1".to_owned()]));
    }

    // The records cannot be changed; and then a file cannot go back either.
    for occupied in [false, true] {
        let fx = with(&["art/a.png", "art/b.png"]);
        let told = fx.run(&asked);
        fx.sql("CREATE TRIGGER refuse BEFORE UPDATE ON assets BEGIN SELECT RAISE(ABORT, 'refused'); END");
        if occupied {
            let path = fx.root().join("art/a.png");
            fx.once("moved", move || std::fs::write(path, "new here").unwrap());
        }
        let applied = fx.run(&applying(&asked, &told));
        assert_eq!(ended(&applied), (if occupied { "recovery_required" } else { "failed" }, None), "{applied}");
        assert_eq!(applied["numbered"], Value::Null);
        let expected = if occupied { vec!["art/a.png=new here", "art/b.png=art/b.png", "art/x-art-01.png=art/a.png"] } else { vec!["art/a.png=art/a.png", "art/b.png=art/b.png"] };
        assert_eq!(fx.files(), expected);
        assert_eq!(fx.rows(), ["1 art/a.png 3 1", "2 art/b.png 3 1"]);
        assert_eq!(fx.operations(), [if occupied { "attention - 0 pending" } else { "settled compensated 1" }]);
    }
}

/// A whole scan at every point of an Auto Rename takes no file of it for
/// missing or for a new one; nor does one between a review and its application
/// make the review another.
#[test]
fn a_scan_leaves_an_auto_rename_alone() {
    let scan = |engine: &crate::jobs::Engine, composition: &Arc<crate::recovery::job::Composition>, submission: u64| {
        let asked = crate::scan::Asked { project: PROJECT, log: "activity", request: None, scheduled: None };
        let work = crate::jobs::Work::Continuation(Box::new(crate::scan::Scanning::new(Arc::clone(composition), asked)));
        let job = engine.submit(submission, &crate::scan::grant(PROJECT), work).unwrap().id;
        let told = crate::scan::summary(crate::category::tests::terminal(engine, job).result.as_ref().unwrap()).unwrap()["project_scan"].clone();
        assert_eq!((&told["outcome"], &told["added"], &told["removed"]), (&json!("completed"), &json!(0), &json!(0)), "{told}");
    };
    for (count, point) in ["look", "rename", "moved", "aside"].into_iter().enumerate() {
        let fx = with(&["art/x-art-02.png", "art/x-art-01.png", "art/c.png"]);
        let asked = review(&[1, 2, 3]);
        let told = change(&fx.engine, &fx.composition, 1, &asked);
        if count % 2 == 0 {
            scan(&fx.engine, &fx.composition, 10);
        }
        let (engine, composition) = (Arc::downgrade(&fx.engine), Arc::clone(&fx.composition));
        fx.once(point, move || scan(&engine.upgrade().unwrap(), &composition, 50));
        // Submissions only grow, and one may have been the scan's.
        assert_eq!(ended(&change(&fx.engine, &fx.composition, 20, &applying(&asked, &told))), DONE, "{point}");
        scan(&fx.engine, &fx.composition, 60);
        assert_eq!(fx.rows(), ["1 art/x-art-01.png 3 1", "2 art/x-art-02.png 3 1", "3 art/x-art-03.png 3 1"], "{point}");
    }
}

/// A review holds nothing up, and nothing holds it up: it changes nothing.
#[test]
fn a_review_goes_on_beside_a_change_of_its_files() {
    let fx = with(&["art/a.png", "art/b.png"]);
    let (engine, composition) = (Arc::downgrade(&fx.engine), Arc::clone(&fx.composition));
    fx.once("rename", move || {
        let told = change(&engine.upgrade().unwrap(), &composition, 50, &review(&[1, 2]));
        assert_eq!(ended(&told), DONE);
    });
    assert_eq!(ended(&fx.run(&rename(1, "c.png"))), DONE);
}

/// What the job reserves covers what each of its steps holds at its largest.
#[test]
fn what_an_auto_rename_holds_stays_within_what_its_job_reserves() {
    use crate::allocations::measure;
    use crate::persistence::assets::batch::{AskedBatch, PlannedBatch};
    use crate::persistence::assets::numbering::AskedNumbering;
    let long = format!("art/{}{}", format!("{}/", "d".repeat(249)).repeat(15), "f".repeat(200));
    let short: Vec<String> = (0..3000).map(|n| format!("art/{n:04}.png")).collect();
    // Each in a directory of its own.
    let apart: Vec<String> = (0..500).map(|n| format!("art/directory-{n:04}/file.png")).collect();
    for paths in [vec![long], short, apart] {
        let fx = Fixture::new();
        {
            let mut conn = fx.db.conn();
            let tx = conn.transaction().unwrap();
            for (id, path) in (1001i64..).zip(&paths) {
                std::fs::create_dir_all(fx.root().join(path).parent().unwrap()).unwrap();
                std::fs::write(fx.root().join(path), "").unwrap();
                tx.execute("INSERT INTO assets (id, project_id, category_id, relative_path, nested_path, filename, is_present) VALUES (?1, 20, 3, ?2, '', ?3, 1)", rusqlite::params![id, path, name_of(path)]).unwrap();
            }
            tx.commit().unwrap();
        }
        let count = paths.len();
        let asked = AskedBatch {
            kind: Kind::Rename,
            project: PROJECT,
            assets: (1001..=1000 + count as i64).collect(),
            into: None,
            names: Vec::new(),
            reviewed: Vec::new(),
            numbering: Some(AskedNumbering { category: ART, selected: Some((1001..=1000 + count as i64).collect()), reviewed: None }),
        };
        let reserved = asked.held_bytes(fx.db.store.asset_batch_bytes(&asked).unwrap());
        let ((batch, files), peak, _) = measure(|| {
            let planned = fx.db.store.plan_asset_batch(&asked).unwrap().unwrap();
            let PlannedBatch::Numbered { directory, owner, members, codes, numbering } = planned else { panic!("{planned:?}") };
            let mut survey = Survey::new(PROJECT, (directory, owner), members, codes, numbering);
            let root = crate::filesystem::workspace::ContainedRoot::open_ambient(&fx.root()).unwrap();
            while survey.go_on(&root).unwrap() {}
            fx.db.store.asset_names(PROJECT, |asset, path| survey.recorded(asset, path)).unwrap();
            survey.end();
            assert!(!survey.told("g").places.is_empty() && survey.refusal().is_none());
            survey.batch()
        });
        assert_eq!((batch.members.len(), files.len()), (count, count));
        // The fixed part of a batch, which this is beside, covers what a
        // directory is listed through.
        assert!(peak < reserved + 256 * 1024, "{count}: {peak} of {reserved}");
    }
}

/// What is told of as many files as there may be fits one reply.
#[test]
fn a_review_of_as_many_files_as_there_may_be_is_told_at_once() {
    let told = Told {
        places: vec![255; crate::persistence::assets::batch::MEMBERS],
        legend: vec!["unsupported-source"; 10],
        stem: "\u{1}".repeat(255),
        width: 5,
        review: "r".repeat(43),
        witness: "w".repeat(64),
    };
    assert!(told.summary().to_string().len() + 4096 < crate::protocol::MAX_MESSAGE_BYTES);
}

#[test]
fn a_specification_that_is_no_auto_rename_does_nothing() {
    let order: Vec<i64> = (1..=crate::persistence::assets::batch::MEMBERS as i64 + 1).collect();
    for (asked, why) in [
        (json!({ "operation": REVIEW, "project": 1, "assets": [1] }), "\"category\" is missing"),
        (json!({ "operation": REVIEW, "project": 1, "assets": [], "category": 1 }), "\"assets\" must name"),
        (json!({ "operation": REVIEW, "project": 1, "assets": order, "category": 1 }), "\"assets\" must name"),
        (json!({ "operation": REVIEW, "project": 1, "assets": [1], "category": null }), "\"category\" must be"),
        (json!({ "operation": REVIEW, "project": 1, "assets": [1], "category": 1, "selected": [] }), "\"selected\" must name"),
        (json!({ "operation": REVIEW, "project": 1, "assets": [1], "category": 1, "selected": ["1"] }), "\"selected[]\" must be"),
        (json!({ "operation": APPLY, "project": 1, "assets": [1], "category": 1 }), "\"reviewed\" must be a string"),
        (json!({ "operation": APPLY, "project": 1, "assets": [1], "category": 1, "reviewed": 1 }), "\"reviewed\" must be a string"),
    ] {
        let refused = crate::assets::parse(asked.to_string().as_bytes(), &crate::jobs::SpecificationAuthority::Unbound).unwrap_err();
        assert!(refused.contains(why), "{why}: {refused}");
    }
}
