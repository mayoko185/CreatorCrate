use std::path::Path;

use super::*;
use crate::filesystem::workspace::tests::Scratch;

struct Dir(Scratch, ContainedRoot);

impl Drop for Dir {
    fn drop(&mut self) {
        fault::clear(&self.0.path);
    }
}

impl Dir {
    fn new() -> Dir {
        let scratch = Scratch::new();
        std::fs::create_dir(scratch.path.join("art")).unwrap();
        let root = ContainedRoot::from_dir(scratch.dir());
        Dir(scratch, root)
    }

    fn at(&self, name: &str) -> std::path::PathBuf {
        self.0.path.join(name)
    }

    fn file(&self, name: &str, bytes: &str) -> Facts {
        std::fs::write(self.at(name), bytes).unwrap();
        self.facts(name)
    }

    fn facts(&self, name: &str) -> Facts {
        match look(&self.1, name) {
            Found::File(facts) => facts,
            found => panic!("{name}: {found:?}"),
        }
    }

    fn text(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.at(name)).ok()
    }

    fn refuses_to_rename(&self) {
        fault::arm(&self.0.path, "without-noreplace", |_| true);
    }
}

fn link(to: impl AsRef<Path>, at: impl AsRef<Path>) {
    std::os::unix::fs::symlink(to, at).unwrap();
}

#[test]
fn a_name_is_what_it_is_without_following_a_link() {
    let dir = Dir::new();
    let facts = dir.file("art/a.png", "one");
    assert_eq!((facts.size, facts.modified_ms), (3, facts.modified_ns.div_euclid(1_000_000) as i64 + i64::from(facts.modified_ns.rem_euclid(1_000_000) >= 500_000)));
    link("a.png", dir.at("art/link.png"));
    link("art", dir.at("linked"));
    for (path, found) in [
        ("art", Found::Directory),
        ("art/link.png", Found::Link),
        ("linked/a.png", Found::Unsafe),
        ("art/a.png/b", Found::Unsafe),
        ("art/none.png", Found::Absent),
        ("none/a.png", Found::Absent),
        ("../a.png", Found::Unsafe),
    ] {
        assert_eq!(look(&dir.1, path), found, "{path}");
    }
}

/// Both kinds of storage: the one that renames without replacing, and the one
/// that gives a file a second name instead.
#[test]
fn a_file_moves_whole_and_replaces_nothing() {
    for bound in [false, true] {
        let dir = Dir::new();
        let file = dir.file("a.png", "one");
        if bound {
            dir.refuses_to_rename();
        }
        let moved = relocate(&dir.1, "a.png", "art/b\u{7f}.png", &file);
        assert_eq!(moved, Moved::There(dir.facts("art/b\u{7f}.png")), "{bound}");
        assert_eq!((dir.text("a.png"), dir.text("art/b\u{7f}.png").as_deref()), (None, Some("one")));

        let other = dir.file("other.png", "two");
        assert_eq!(relocate(&dir.1, "other.png", "art/b\u{7f}.png", &other), Moved::Here { taken: true }, "{bound}");
        link("nowhere", dir.at("dangling"));
        for taken in ["art", "dangling"] {
            assert_eq!(relocate(&dir.1, "other.png", taken, &other), Moved::Here { taken: true }, "{bound} {taken}");
        }
        assert_eq!((dir.text("other.png").as_deref(), dir.text("art/b\u{7f}.png").as_deref()), (Some("two"), Some("one")));
        assert_eq!(relocate(&dir.1, "other.png", "none/c.png", &other), Moved::Here { taken: false }, "no directory is made for it");
    }
}

#[test]
fn another_file_that_took_the_name_is_not_moved() {
    let dir = Dir::new();
    let file = dir.file("a.png", "one");
    std::fs::rename(dir.at("a.png"), dir.at("kept.png")).unwrap();
    dir.file("a.png", "another");
    assert_eq!(relocate(&dir.1, "a.png", "b.png", &file), Moved::Gone);
    link("kept.png", dir.at("c.png"));
    assert_eq!(relocate(&dir.1, "c.png", "b.png", &file), Moved::Gone);
    assert_eq!((dir.text("a.png").as_deref(), dir.text("b.png")), (Some("another"), None));
}

/// Only a file with two names loses one. Storage that finds a name in either
/// case shows one file at both of them, which has but one.
#[test]
fn a_name_is_taken_away_only_from_a_file_that_has_two() {
    let dir = Dir::new();
    let file = dir.file("a.png", "one");
    let seen = Found::File(file);
    assert_eq!(placed(seen, seen, 1, &file), Moved::Here { taken: true });
    assert_eq!(placed(seen, seen, 2, &file), Moved::Twice);
    // A file without a number is told from no other by it.
    let unnumbered = Found::File(Facts { file: 0, ..file });
    assert_eq!(placed(unnumbered, unnumbered, 2, &file), Moved::Here { taken: true });

    // Between its two names, for real: either end puts it right.
    std::fs::hard_link(dir.at("a.png"), dir.at("art/a.png")).unwrap();
    assert_eq!(settled(&dir.1, "a.png", "art/a.png", &file), Moved::Twice);
    assert_eq!(put_back(&dir.1, "a.png", "art/a.png", &file), Returned::Back);
    assert_eq!((dir.text("a.png").as_deref(), dir.text("art/a.png")), (Some("one"), None));

    // One name, asked for twice as such storage would answer for it.
    assert_eq!(settled(&dir.1, "a.png", "a.png", &file), Moved::Here { taken: true });
    assert_eq!(put_back(&dir.1, "a.png", "a.png", &file), Returned::Back);
    assert_eq!(dir.text("a.png").as_deref(), Some("one"), "its only name stays");
}

/// Of two files of one size and time, each is told by its number.
#[test]
fn a_file_is_not_taken_for_one_that_looks_like_it() {
    let dir = Dir::new();
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let alike = |name: &str, bytes: &str| {
        std::fs::write(dir.at(name), bytes).unwrap();
        std::fs::File::options().write(true).open(dir.at(name)).unwrap().set_modified(at).unwrap();
        dir.facts(name)
    };
    let (one, two) = (alike("a.png", "one"), alike("art/a.png", "two"));
    assert!(one.same_file(&two) && !one.numbered_as(&two));
    assert_eq!(settled(&dir.1, "a.png", "art/a.png", &one), Moved::Here { taken: true });
    assert_eq!(settled(&dir.1, "a.png", "art/a.png", &two), Moved::There(two));
    // Neither has the number the file had, so what else is known tells.
    let before = Facts { file: u64::MAX, ..one };
    std::fs::remove_file(dir.at("a.png")).unwrap();
    assert_eq!(settled(&dir.1, "a.png", "art/a.png", &before), Moved::There(two));
}

#[test]
fn what_a_private_directory_holds_is_told_by_its_name() {
    let dir = Dir::new();
    let file = dir.file("a.png", "one");
    set_aside(&dir.1, ".private").unwrap();
    assert!(set_aside(&dir.1, ".private").is_err());
    assert!(matches!(relocate(&dir.1, "a.png", ".private/0", &file), Moved::There(_)));
    assert_eq!(clear_aside(&dir.1, ".private", false, || Flow::Continue), Some(Cleared::Refused), "a file of the project's keeps it");
    // Another file that looks the same has its old name.
    dir.file("a.png", "two");
    std::fs::File::options().write(true).open(dir.at("a.png")).unwrap().set_modified(std::fs::metadata(dir.at(".private/0")).unwrap().modified().unwrap()).unwrap();
    assert_eq!(put_back_private(&dir.1, "a.png", ".private/0", false, &file), Returned::Astray);
    std::fs::remove_file(dir.at("a.png")).unwrap();
    assert_eq!(put_back_private(&dir.1, "a.png", ".private/0", false, &file), Returned::Back);
    assert_eq!((dir.text("a.png").as_deref(), clear_aside(&dir.1, ".private", false, || Flow::Continue)), (Some("one"), Some(Cleared::Gone)));
    assert_eq!(clear_aside(&dir.1, ".private", true, || Flow::Continue), Some(Cleared::Gone), "it is gone already");
}

#[test]
fn a_file_that_was_changed_is_not_taken_away() {
    let dir = Dir::new();
    let file = dir.file("a.png", "one");
    assert_eq!(discard(&dir.1, "none.png", &file), Discarded::Gone);
    std::fs::write(dir.at("a.png"), "edited").unwrap();
    assert_eq!(discard(&dir.1, "a.png", &file), Discarded::Other);
    assert_eq!(discard(&dir.1, "art", &file), Discarded::Other);
    assert_eq!(discard(&dir.1, "a.png", &dir.facts("a.png")), Discarded::Gone);
    assert_eq!(dir.text("a.png"), None);
}

#[test]
fn a_copy_is_begun_only_of_the_file_that_was_looked_at() {
    let dir = Dir::new();
    let file = dir.file("a.png", "one");
    link("a.png", dir.at("link.png"));
    assert!(Copying::begin(&dir.1, "link.png", "b.png", &file).is_err());
    dir.file("there.png", "there");
    assert!(Copying::begin(&dir.1, "a.png", "there.png", &file).is_err(), "nothing is replaced");
    link("nowhere", dir.at("dangling"));
    assert!(Copying::begin(&dir.1, "a.png", "dangling", &file).is_err());
    std::fs::write(dir.at("a.png"), "edited").unwrap();
    assert!(Copying::begin(&dir.1, "a.png", "b.png", &file).is_err());
    let file = dir.facts("a.png");
    let mut copying = Copying::begin(&dir.1, "a.png", "b.png", &file).unwrap();
    std::fs::write(dir.at("a.png"), "ed").unwrap();
    let mut buffer = [0; 4];
    let ended = std::iter::repeat_with(|| copying.go_on(&mut buffer)).find(|part| *part != Ok(false)).unwrap();
    assert!(ended.is_err(), "it became shorter");
    assert_eq!(dir.text("there.png").as_deref(), Some("there"));
}

/// Storage that numbers a file anew once it is mounted again is still told
/// which file it is; storage that does not answer establishes nothing.
#[test]
fn where_a_file_is_follows_from_what_it_is_recognized_by() {
    let dir = Dir::new();
    let file = dir.file("a.png", "one");
    let renumbered = Facts { device: file.device + 1, file: file.file + 7, ..file };
    assert_eq!(settled(&dir.1, "a.png", "b.png", &renumbered), Moved::Here { taken: false });
    dir.file("b.png", "something else");
    assert_eq!(settled(&dir.1, "a.png", "b.png", &file), Moved::Here { taken: true });
    std::fs::rename(dir.at("a.png"), dir.at("b.png")).unwrap();
    assert_eq!(settled(&dir.1, "a.png", "b.png", &renumbered), Moved::There(file));
    dir.file("a.png", "new at the old name");
    assert_eq!(settled(&dir.1, "a.png", "b.png", &file), Moved::There(file));
    std::fs::remove_file(dir.at("b.png")).unwrap();
    assert_eq!(settled(&dir.1, "a.png", "b.png", &file), Moved::Gone);
    fault::arm(&dir.0.path, "look", |name| name == "b.png");
    assert_eq!(settled(&dir.1, "a.png", "b.png", &file), Moved::Unclear);
    assert_eq!(put_back(&dir.1, "a.png", "b.png", &file), Returned::Astray);
}

/// Interrupted between its two names, one file has both; a copy with the same
/// size and time is a second file, which nothing takes away.
#[test]
fn a_file_with_two_names_keeps_the_old_one_and_a_copy_is_left_alone() {
    let dir = Dir::new();
    let file = dir.file("a.png", "one");
    dir.refuses_to_rename();
    fault::arm(&dir.0.path, "linked", |_| true);
    // It cannot go on, so it is as it was.
    assert_eq!(relocate(&dir.1, "a.png", "b.png", &file), Moved::Here { taken: false });
    assert_eq!((dir.text("a.png").as_deref(), dir.text("b.png")), (Some("one"), None));

    std::fs::hard_link(dir.at("a.png"), dir.at("b.png")).unwrap();
    assert_eq!(settled(&dir.1, "a.png", "b.png", &file), Moved::Twice);
    assert_eq!(put_back(&dir.1, "a.png", "b.png", &file), Returned::Back);
    assert_eq!((dir.text("a.png").as_deref(), dir.text("b.png")), (Some("one"), None));

    std::fs::copy(dir.at("a.png"), dir.at("b.png")).unwrap();
    let copy = std::fs::File::options().write(true).open(dir.at("b.png")).unwrap();
    copy.set_modified(std::fs::metadata(dir.at("a.png")).unwrap().modified().unwrap()).unwrap();
    assert!(dir.facts("b.png").same_file(&file));
    assert_eq!(settled(&dir.1, "a.png", "b.png", &file), Moved::Here { taken: true });
    assert_eq!(put_back(&dir.1, "a.png", "b.png", &file), Returned::Back);
    assert_eq!(dir.text("b.png").as_deref(), Some("one"), "the copy stays");
}

#[test]
fn a_file_goes_back_only_to_a_free_name() {
    for bound in [false, true] {
        let dir = Dir::new();
        let file = dir.file("a.png", "one");
        if bound {
            dir.refuses_to_rename();
        }
        assert!(matches!(relocate(&dir.1, "a.png", "art/b.png", &file), Moved::There(_)));
        assert_eq!(put_back(&dir.1, "a.png", "art/b.png", &file), Returned::Back);
        assert_eq!((dir.text("a.png").as_deref(), dir.text("art/b.png")), (Some("one"), None));
        assert!(matches!(relocate(&dir.1, "a.png", "art/b.png", &file), Moved::There(_)));
        dir.file("a.png", "new here");
        assert_eq!(put_back(&dir.1, "a.png", "art/b.png", &file), Returned::Astray);
        assert_eq!((dir.text("a.png").as_deref(), dir.text("art/b.png").as_deref()), (Some("new here"), Some("one")), "{bound}");
    }
}
