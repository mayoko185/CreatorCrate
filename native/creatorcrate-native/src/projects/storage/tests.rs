use super::*;
use crate::filesystem::workspace::tests::Scratch;

fn token(n: u8) -> String {
    format!("{n:064x}")
}

fn root(scratch: &Scratch) -> ContainedRoot {
    ContainedRoot::from_dir(scratch.dir())
}

#[test]
fn a_name_holds_the_directory_only_with_its_token() {
    let scratch = Scratch::new();
    let projects = root(&scratch);
    make(&projects, "ours", ["a", "b"].into_iter(), &token(1)).unwrap();
    make(&projects, "theirs", std::iter::empty(), &token(2)).unwrap();
    std::fs::create_dir(scratch.path.join("bare")).unwrap();
    std::fs::create_dir(scratch.path.join("torn")).unwrap();
    std::fs::write(scratch.path.join("torn/.creatorcrate-owner"), "creator").unwrap();
    std::fs::write(scratch.path.join("file"), "x").unwrap();
    std::os::unix::fs::symlink("ours", scratch.path.join("link")).unwrap();
    std::fs::create_dir(scratch.path.join("linked")).unwrap();
    std::os::unix::fs::symlink("../ours/.creatorcrate-owner", scratch.path.join("linked/.creatorcrate-owner")).unwrap();
    for (name, found) in [
        ("ours", Found::Ours),
        ("theirs", Found::Other),
        ("bare", Found::Unmarked),
        ("torn", Found::Unmarked),
        ("file", Found::Other),
        ("link", Found::Other),
        ("linked", Found::Other),
        ("none", Found::Absent),
    ] {
        assert_eq!(look(&projects, name, &token(1)), found, "{name}");
    }
    assert!(make(&projects, "ours", std::iter::empty(), &token(3)).is_err(), "never over anything");
}

#[test]
fn a_directory_moves_only_to_a_free_name_with_and_without_the_primitive() {
    for fallback in [false, true] {
        let scratch = Scratch::new();
        let projects = root(&scratch);
        if fallback {
            fault::arm(&scratch.path, "without-noreplace", |_| true);
        }
        make(&projects, "a", ["x"].into_iter(), &token(1)).unwrap();
        std::fs::create_dir(scratch.path.join("empty")).unwrap();
        std::fs::write(scratch.path.join("file"), "x").unwrap();
        for taken in ["empty", "file"] {
            assert_eq!(relocate(&projects, "a", taken, &token(1)), Moved::Here { taken: true }, "{fallback} {taken}");
        }
        assert!(scratch.path.join("empty").is_dir() && scratch.path.join("file").is_file());
        assert_eq!(relocate(&projects, "a", "b", &token(1)), Moved::There, "{fallback}");
        assert!(scratch.path.join("b/x").is_dir());
        // Its own directory already has the name, or nothing has.
        assert_eq!(relocate(&projects, "a", "b", &token(1)), Moved::There);
        assert_eq!(relocate(&projects, "none", "other", &token(1)), Moved::Unclear);
        fault::clear(&scratch.path);
    }
}

/// What takes the directory's place is never moved, or goes back at once.
#[test]
fn another_directory_at_the_old_name_stays_there() {
    let scratch = Scratch::new();
    let projects = root(&scratch);
    make(&projects, "a", std::iter::empty(), &token(2)).unwrap();
    assert_eq!(relocate(&projects, "a", "b", &token(1)), Moved::Here { taken: false });
    assert_eq!(scratch.names(""), ["a"]);

    make(&projects, "c", std::iter::empty(), &token(1)).unwrap();
    let path = scratch.path.clone();
    fault::arm(&scratch.path, "renamed", move |name| {
        // As if it had been exchanged right before it moved.
        std::fs::remove_file(path.join(name).join(".creatorcrate-owner")).unwrap();
        std::fs::write(path.join(name).join("theirs"), "x").unwrap();
        false
    });
    assert_eq!(relocate(&projects, "c", "d", &token(1)), Moved::Here { taken: false });
    assert_eq!(scratch.names(""), ["a", "c"]);
    assert_eq!(scratch.names("c"), ["theirs"]);
    fault::clear(&scratch.path);
}

#[test]
fn a_directory_is_taken_away_only_with_what_was_made() {
    let scratch = Scratch::new();
    let projects = root(&scratch);
    make(&projects, ".s", ["x", "y"].into_iter(), &token(1)).unwrap();
    assert_eq!(unmake(&projects, ".s", "n", &token(1)), Cleared::Gone);
    make(&projects, "n", ["x", "y"].into_iter(), &token(1)).unwrap();
    assert_eq!(unmake(&projects, ".s", "n", &token(1)), Cleared::Gone);
    assert!(scratch.names("").is_empty());
    assert_eq!(unmake(&projects, ".s", "n", &token(1)), Cleared::Gone, "there was nothing");

    make(&projects, "n", ["x"].into_iter(), &token(1)).unwrap();
    std::os::unix::fs::symlink("elsewhere", scratch.path.join("n/link")).unwrap();
    assert_eq!(unmake(&projects, ".s", "n", &token(1)), Cleared::Kept);
    assert!(scratch.path.join("n/x").is_dir() && scratch.path.join("n/.creatorcrate-owner").is_file(), "whole, and where it was");
    make(&projects, ".s", std::iter::empty(), &token(2)).unwrap();
    std::fs::remove_file(scratch.path.join("n/link")).unwrap();
    assert_eq!(unmake(&projects, ".s", "n", &token(1)), Cleared::Kept, "another's directory has the private name");
    assert_eq!(unmake(&projects, ".s", "none", &token(1)), Cleared::Kept);
}

#[test]
fn what_was_moved_aside_is_removed_whole_or_in_slices() {
    let scratch = Scratch::new();
    let projects = root(&scratch);
    make(&projects, ".q", ["x"].into_iter(), &token(1)).unwrap();
    for n in 0..20 {
        std::fs::write(scratch.path.join(format!(".q/x/{n}")), "x").unwrap();
    }
    assert_eq!(remove(&projects, ".q", &token(2), true, || Flow::Continue), Removed::Incomplete, "another's");
    let (mut slices, mut whole) = (0, true);
    loop {
        let mut left = 3;
        let removed = remove(&projects, ".q", &token(1), whole, || {
            left -= 1;
            if left < 0 { Flow::Stop } else { Flow::Continue }
        });
        slices += 1;
        whole = false;
        match removed {
            Removed::Stopped => {}
            removed => break assert_eq!(removed, Removed::Whole),
        }
    }
    assert!(slices > 5, "{slices}");
    assert!(scratch.names("").is_empty());
    std::fs::create_dir(scratch.path.join(".q")).unwrap();
    assert_eq!(remove(&projects, ".q", &token(1), true, || Flow::Continue), Removed::Incomplete, "it lost its marker");
    assert_eq!(remove(&projects, ".q", &token(1), false, || Flow::Continue), Removed::Whole);
}
