//! Scans of real directories with the application's own schema, a real engine
//! and its write owner, and the check of a PNG by itself.

use std::cell::Cell;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::PathBuf;

use super::png::{Check, Invalid};
use super::*;
use crate::category::tests::terminal;
use crate::filesystem::workspace::tests::Scratch;
use crate::jobs::{Engine, JobState, Limits, Work};
use crate::ownership::background::tests::scan_on;
use crate::persistence::Store;
use crate::persistence::creation::tests::Db;
use crate::persistence::tests::GENERATION;

/// A chunk as it is written, its checksum right.
fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut crc = crate::archive::Crc32::new();
    crc.update(name);
    crc.update(data);
    [&(data.len() as u32).to_be_bytes()[..], name, data, &crc.finish().to_be_bytes()].concat()
}

fn header(width: u32, height: u32, rest: [u8; 5]) -> Vec<u8> {
    chunk(b"IHDR", &[&width.to_be_bytes()[..], &height.to_be_bytes(), &rest].concat())
}

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const RGB: [u8; 5] = [8, 2, 0, 0, 0];

/// A PNG of these chunks, of which a scan reads nothing after the first `IDAT`.
fn image(chunks: &[Vec<u8>]) -> Vec<u8> {
    [&[SIGNATURE.to_vec()], chunks].concat().concat()
}

/// A Watermark of that size, told apart from others by `content`.
fn png(width: u32, height: u32, content: &[u8]) -> Vec<u8> {
    image(&[header(width, height, RGB), chunk(b"IDAT", content), chunk(b"IEND", b"")])
}

// ─── A PNG by itself ───────────────────────────────────────────────

fn checked(bytes: &[u8], part: usize) -> Result<(u32, u32), Invalid> {
    let mut check = Check::new();
    bytes.chunks(part).try_for_each(|part| check.feed(part))?;
    check.finish()
}

#[test]
fn a_png_is_taken_where_its_image_data_can_be_reached() {
    let data = || chunk(b"IDAT", b"xyz");
    let sized = |width, height| header(width, height, RGB);
    let palette = |colours: usize| chunk(b"PLTE", &vec![7; 3 * colours]);
    // Its checksum another's.
    let damaged = |mut chunk: Vec<u8>| {
        let last = chunk.len() - 1;
        chunk[last] ^= 1;
        chunk
    };
    let accepted = [
        png(3, 2, b"x"),
        // What follows the beginning of the image data is the renderer's.
        image(&[sized(3, 2), 9u32.to_be_bytes().to_vec(), b"IDAT".to_vec()]),
        image(&[damaged(sized(3, 2)), damaged(chunk(b"tEXt", b"a\0b")), chunk(b"tIME", b""), data()]),
        // A palette no pixel refers to may be nearly anything.
        image(&[sized(3, 2), chunk(b"PLTE", b"four"), palette(300), palette(1), palette(0), data()]),
        image(&[header(3, 2, [8, 4, 0, 0, 0]), palette(0), data()]),
        // So may a chunk nobody knows, wherever it is.
        image(&[chunk(b"acTL", b"xy"), chunk(b"prVt", b""), sized(3, 2), data()]),
        image(&[header(3, 2, [2, 3, 0, 0, 1]), damaged(palette(4)), data()]),
        // More colours than its pixels can name.
        image(&[header(3, 2, [2, 3, 0, 0, 0]), palette(256), data()]),
        image(&[header(3, 2, [16, 6, 0, 0, 0]), data()]),
        image(&[header(3, 2, [1, 0, 0, 0, 0]), data()]),
    ];
    for (at, bytes) in accepted.iter().enumerate() {
        for part in [1, 3, 8, 13, bytes.len()] {
            assert_eq!(checked(bytes, part), Ok((3, 2)), "accepted {at}, {part} at once");
        }
    }
    for (width, height) in [(0x3FFF, 0x3FFF), (100_000_000, 1), (2, 100_000_000)] {
        assert_eq!(checked(&image(&[sized(width, height), data()]), 64), Ok((width, height)));
    }
    let indexed = |rest: Vec<u8>| image(&[header(3, 2, [8, 3, 0, 0, 0]), rest, data()]);
    let refused = [
        Vec::new(),
        SIGNATURE.to_vec(),
        [b"\x88PNG\r\n\x1a\n".to_vec(), sized(3, 2), data()].concat(),
        b"\xff\xd8\xff\xe0 no PNG at all".to_vec(),
        image(&[sized(3, 2)]),
        image(&[sized(3, 2), chunk(b"IEND", b"")]),
        image(&[data()]),
        image(&[chunk(b"tEXt", b""), sized(3, 2), data()]),
        image(&[chunk(b"prVt", b""), chunk(b"cLLI", b""), sized(3, 2), data()]),
        image(&[chunk(b"PLTE", b"abc"), sized(3, 2), data()]),
        image(&[sized(3, 2), palette(0), data()]),
        image(&[sized(3, 2), palette(257), palette(0), data()]),
        image(&[sized(3, 2), sized(3, 2), data()]),
        image(&[sized(0, 2), data()]),
        image(&[sized(3, 0), data()]),
        image(&[sized(0x3FFF, 0x4000), data()]),
        image(&[sized(100_000_001, 1), data()]),
        image(&[sized(1, 100_000_001), data()]),
        image(&[header(3, 2, [4, 2, 0, 0, 0]), data()]),
        image(&[header(3, 2, [8, 1, 0, 0, 0]), data()]),
        image(&[header(3, 2, [8, 2, 1, 0, 0]), data()]),
        image(&[header(3, 2, [8, 2, 0, 1, 0]), data()]),
        image(&[header(3, 2, [8, 2, 0, 0, 2]), data()]),
        // One whose pixels refer to a palette needs one, and a sound one.
        indexed(Vec::new()),
        indexed(palette(0)),
        indexed(palette(257)),
        indexed(chunk(b"PLTE", b"four")),
        indexed([palette(1), palette(1)].concat()),
        image(&[sized(3, 2), chunk(b"NEED", b""), data()]),
        image(&[sized(3, 2), chunk(b"t3Xt", b""), data()]),
        image(&[sized(3, 2), chunk(b"text", b""), data()]),
        image(&[sized(3, 2), (1u32 << 31).to_be_bytes().to_vec(), b"tEXt".to_vec(), data()]),
        // A chunk that claims what the file does not have.
        image(&[sized(3, 2), 100u32.to_be_bytes().to_vec(), b"tEXt".to_vec(), data()]),
    ];
    for (at, bytes) in refused.iter().enumerate() {
        for part in [1, 13, bytes.len().max(1)] {
            assert_eq!(checked(bytes, part), Err(Invalid), "refused {at}, {part} at once");
        }
    }
}

// ─── Scans ─────────────────────────────────────────────────────────

struct Fixture {
    db: Db,
    roots: Scratch,
    composition: Arc<Composition>,
    engine: Arc<Engine>,
    submissions: Cell<u64>,
}

impl Fixture {
    fn new() -> Fixture {
        let db = Db::new();
        let roots = Scratch::new();
        let composition = Composition::open(&db.path, GENERATION, &roots.subdir("projects"), &roots.subdir("native"), "projects").unwrap();
        let engine = Arc::new(Engine::new(Limits { execution_threads: 4, waiting_jobs: 32, ..Limits::qualification_of_projects() }).unwrap());
        engine.start_writer_with(Store::open_expecting(&db.path, GENERATION).unwrap()).unwrap();
        Fixture { db, roots, composition: Arc::new(composition), engine, submissions: Cell::default() }
    }

    fn at(&self, name: impl AsRef<OsStr>) -> PathBuf {
        self.roots.path.join("projects/watermarks").join(name.as_ref())
    }

    fn file(&self, name: impl AsRef<OsStr>, bytes: &[u8]) -> PathBuf {
        let path = self.at(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn scanning(&self) -> Scanning {
        Scanning::new(Arc::clone(&self.composition), GENERATION.into(), Origin::Operator)
    }

    fn submit(&self, scanning: Scanning) -> u64 {
        self.submissions.set(self.submissions.get() + 1);
        self.engine.submit(self.submissions.get(), GRANT, Work::Continuation(Box::new(scanning))).unwrap().id
    }

    fn told(&self, id: u64) -> Value {
        let snapshot = terminal(&self.engine, id);
        assert_eq!(snapshot.state, JobState::Succeeded);
        let told = summary(&snapshot.result.unwrap()).unwrap()[KIND].clone();
        self.engine.release(id).unwrap();
        told
    }

    /// What an operator's scan tells.
    fn scan(&self) -> Value {
        let before = self.engine.resources().in_use(Resource::Structures).bytes;
        let told = self.told(self.submit(self.scanning()));
        for resource in [Resource::DatabaseRequests, Resource::Continuations] {
            assert_eq!(self.engine.resources().in_use(resource), Need::default(), "{resource:?}");
        }
        // Only the failures a result tells one by one are held beyond its job.
        let kept = self.engine.resources().in_use(Resource::Structures).bytes - before;
        let listed = told["scan"]["errors"].as_array().is_some_and(|errors| !errors.is_empty());
        assert!(if listed { (1..=2 * TOLD_BYTES as u64).contains(&kept) } else { kept == 0 }, "{kept}: {told}");
        told
    }

    /// Added, updated, restored, removed, total and failed.
    fn counts(&self) -> [i64; 6] {
        counts(&self.scan())
    }

    /// The path, size and presence of every Watermark in the order they were
    /// recorded.
    fn records(&self) -> Vec<String> {
        let sql = "SELECT coalesce(group_concat(source_relative_path || ' ' || width || 'x' || height || iif(source_present, '', ' missing'), '|'), '')
                   FROM (SELECT * FROM watermarks ORDER BY id)";
        self.db.text(sql).unwrap().split('|').filter(|record| !record.is_empty()).map(str::to_owned).collect()
    }

    fn logged(&self) -> Vec<String> {
        let conn = self.db.conn();
        let mut statement = conn.prepare("SELECT level || ' ' || kind || ' ' || subsystem || ' ' || event || ' ' || context_json FROM application_logs ORDER BY id").unwrap();
        let logged = statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        logged
    }
}

fn counts(told: &Value) -> [i64; 6] {
    ["added", "updated", "restored", "removed", "total", "failed"].map(|name| told["scan"][name].as_i64().unwrap_or_else(|| panic!("{told}")))
}

fn errors(told: &Value) -> Vec<(&str, &str)> {
    let errors = told["scan"]["errors"].as_array().unwrap();
    errors.iter().map(|error| (error["relativePath"].as_str().unwrap(), error["code"].as_str().unwrap())).collect()
}

#[test]
fn every_png_beneath_the_directory_is_found_once_and_no_link_is_followed() {
    let fx = Fixture::new();
    assert_eq!(fx.counts(), [0; 6]);
    let made = std::fs::metadata(fx.at("")).unwrap();
    assert_eq!(made.permissions().mode() & 0o777, DIRECTORY_MODE, "it is made for its owner alone");

    fx.file("b.png", &png(1, 1, b"b"));
    fx.file("a/z.PNG", &png(2, 1, b"z"));
    fx.file("a/deep/er/x.Png", &png(3, 1, b"x"));
    fx.file(".hidden/.png", &png(4, 1, b"h"));
    fx.file("B.png", &png(5, 1, b"B"));
    // U+FF5A comes before U+1F4A7 as bytes and after it as UTF-16.
    fx.file("\u{ff5a}.png", &png(6, 1, b"1"));
    fx.file("\u{1f4a7}.png", &png(7, 1, b"2"));
    fx.file("notes.txt", b"no image");
    fx.file("b.png.bak", &png(9, 9, b"no"));
    std::fs::create_dir(fx.at("folder.png")).unwrap();
    let outside = fx.roots.subdir("outside");
    std::fs::write(outside.join("o.png"), png(9, 9, b"o")).unwrap();
    symlink(&outside, fx.at("linked")).unwrap();
    symlink(outside.join("o.png"), fx.at("linked.png")).unwrap();
    symlink(fx.at("b.png"), fx.at("inside.png")).unwrap();
    rustix::fs::mkfifoat(rustix::fs::CWD, fx.at("pipe.png"), Mode::from_raw_mode(0o600)).unwrap();

    let told = fx.scan();
    assert_eq!((counts(&told), errors(&told)), ([7, 0, 0, 0, 7, 0], vec![]));
    let found = [".hidden/.png 4x1", "B.png 5x1", "a/deep/er/x.Png 3x1", "a/z.PNG 2x1", "b.png 1x1", "\u{1f4a7}.png 7x1", "\u{ff5a}.png 6x1"];
    assert_eq!(fx.records(), found);
    let digest = Sha256::digest(png(1, 1, b"b"));
    assert_eq!(fx.db.text("SELECT sha256 FROM watermarks WHERE source_relative_path = 'b.png'").unwrap(), *crate::authentication::lower_hex(&digest));

    // Another content, one gone, one moved, and the rest as it was.
    fx.file("b.png", &png(1, 1, b"other"));
    std::fs::remove_file(fx.at("B.png")).unwrap();
    std::fs::rename(fx.at("a/z.PNG"), fx.at("z.png")).unwrap();
    assert_eq!(fx.counts(), [1, 1, 0, 2, 6, 0]);
    fx.file("B.png", &png(5, 1, b"B"));
    assert_eq!(fx.counts(), [0, 0, 1, 0, 7, 0]);
    assert_eq!(fx.db.number("SELECT id FROM watermarks WHERE source_relative_path = 'B.png'"), 2, "it is the one it was");
}

#[test]
fn what_cannot_be_used_fails_alone_and_only_what_cannot_be_read_keeps_its_record() {
    let fx = Fixture::new();
    for name in ["broken.png", "closed.png", "sub/kept.png", "whole.png"] {
        fx.file(name, &png(2, 2, name.as_bytes()));
    }
    assert_eq!(fx.counts(), [4, 0, 0, 0, 4, 0]);
    fx.file("broken.png", b"no longer an image");
    std::fs::set_permissions(fx.at("closed.png"), std::fs::Permissions::from_mode(0)).unwrap();
    fx.file("empty.png", b"");
    // The path it would be recorded by is another file's.
    fx.file("odd\\name.png", &png(1, 1, b""));
    fx.file("sub\\kept.png", &png(1, 1, b""));
    let told = fx.scan();
    assert_eq!(counts(&told), [0, 0, 0, 1, 2, 5]);
    assert_eq!(
        errors(&told),
        [("broken.png", INVALID_PNG), ("closed.png", UNSAFE), ("empty.png", INVALID_PNG), ("odd/name.png", UNSAFE), ("sub/kept.png", UNSAFE)]
    );
    assert_eq!(fx.records(), ["broken.png 2x2 missing", "closed.png 2x2", "sub/kept.png 2x2", "whole.png 2x2"]);
    std::fs::set_permissions(fx.at("closed.png"), std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_directory_that_cannot_be_observed_whole_changes_nothing() {
    let fx = Fixture::new();
    fx.file("a.png", &png(1, 1, b"a"));
    fx.file("sub/b.png", &png(1, 1, b"b"));
    assert_eq!(fx.counts(), [2, 0, 0, 0, 2, 0]);
    let before = fx.records();
    std::fs::remove_file(fx.at("a.png")).unwrap();
    let refused = |code: &str| {
        let told = fx.scan();
        assert_eq!((&told["scan"], told["code"].as_str()), (&Value::Null, Some(code)), "{told}");
        assert!(told["message"].as_str().is_some_and(|message| !message.contains('/')), "{told}");
        assert_eq!(fx.records(), before);
    };
    let closed = |mode| std::fs::set_permissions(fx.at("sub"), std::fs::Permissions::from_mode(mode)).unwrap();
    closed(0);
    refused("WATERMARK_STORAGE_UNAVAILABLE");
    closed(0o700);
    for (name, code) in [
        (&b"line\nbreak.png"[..], UNSAFE),
        (b"sub/del\x7f.png", UNSAFE),
        (b"C:x.png", UNSAFE),
        (b"two\\\\.png", UNSAFE),
        (b"\\first.png", UNSAFE),
        (b"up\\..\\x.png", UNSAFE),
        (b"\xff.txt", "WATERMARK_SCAN_RACE"),
    ] {
        let path = fx.file(OsStr::from_bytes(name), &png(1, 1, b""));
        refused(code);
        std::fs::remove_file(path).unwrap();
    }
    // A name no record could hold matters only where it is a Watermark's.
    fx.file("line\nbreak.txt", b"");
    assert_eq!(fx.counts(), [0, 0, 0, 1, 1, 0]);
}

#[test]
fn the_watermark_directory_itself_is_never_a_link_or_a_file() {
    for linked in [true, false] {
        let fx = Fixture::new();
        let outside = fx.roots.subdir("outside");
        std::fs::write(outside.join("o.png"), png(9, 9, b"o")).unwrap();
        let place = fx.roots.path.join("projects/watermarks");
        if linked { symlink(&outside, &place).unwrap() } else { std::fs::write(&place, b"").unwrap() }
        let told = fx.scan();
        assert_eq!((told["code"].as_str(), fx.records().len()), (Some("WATERMARK_STORAGE_UNAVAILABLE"), 0), "{told}");
        assert_eq!(scan_on(&fx.engine, &fx.composition, true, false), "failed");
        assert_eq!(fx.logged(), [r#"error diagnostic runtime runtime.watermark.initial_scan.failed {"code":"WATERMARK_STORAGE_UNAVAILABLE"}"#]);
        // Once: tried again, it says no more of it.
        assert_eq!(scan_on(&fx.engine, &fx.composition, true, true), "failed");
        assert_eq!(fx.logged().len(), 1);
    }
}

#[test]
fn only_the_first_scan_of_a_session_is_logged() {
    let fx = Fixture::new();
    fx.file("a.png", &png(1, 1, b"a"));
    fx.file("b.png", b"none");
    assert_eq!(scan_on(&fx.engine, &fx.composition, true, true), "whole");
    let first = r#"warn diagnostic runtime runtime.watermark.initial_scan.completed {"added":1,"failed":1,"removed":0,"restored":0,"total":1,"updated":0}"#;
    assert_eq!(fx.logged(), [first]);
    assert_eq!(scan_on(&fx.engine, &fx.composition, false, false), "whole");
    assert_eq!(fx.counts(), [0, 0, 0, 0, 1, 1]);
    assert_eq!(fx.logged().len(), 1);
}

// ─── Files that change ─────────────────────────────────────────────

/// Any amount, of a ledger of its own.
struct Ample(Arc<Engine>);

impl Capacity for Ample {
    fn chunks(&self, chunks: usize) -> Result<Reservation, crate::jobs::resources::Exhausted> {
        self.0.resources().chunks(chunks)
    }
}

#[test]
fn a_file_is_digested_whole_part_by_part_and_one_that_changes_meanwhile_is_not_taken() {
    let fx = Fixture::new();
    let ample = Ample(Arc::clone(&fx.engine));
    let large = |fill: u8| image(&[header(8, 9, RGB), chunk(b"tEXt", &vec![fill; 2 * PART_BYTES]), chunk(b"IDAT", b"x")]);
    /// What is done to the file named, between two of its parts.
    type Change<'a> = &'a dyn Fn(&std::path::Path);
    let ways: [(Change<'_>, Option<(&str, bool)>); 6] = [
        (&|_| {}, None),
        (&|path| std::fs::remove_file(path).unwrap(), Some((UNSAFE, false))),
        (&|path| std::fs::File::options().write(true).open(path).unwrap().set_len(PART_BYTES as u64).unwrap(), Some((UNSAFE, true))),
        (&|path| std::io::Write::write_all(&mut std::fs::File::options().append(true).open(path).unwrap(), b"more").unwrap(), Some((UNSAFE, true))),
        (
            &|path| {
                std::fs::write(path.with_extension("new"), large(2)).unwrap();
                std::fs::rename(path.with_extension("new"), path).unwrap();
            },
            Some((UNSAFE, true)),
        ),
        (
            &|path| {
                std::fs::remove_file(path).unwrap();
                symlink(path.with_extension("old"), path).unwrap();
            },
            Some((UNSAFE, true)),
        ),
    ];
    for (at, (change, expected)) in ways.iter().enumerate() {
        let path = fx.file("large.png", &large(1));
        let mut seen = Seen::begin(fx.composition.projects()).unwrap();
        seen.list("", &ample, &|| false).unwrap();
        seen.left.retain(|left| left.path == "large.png");
        let left = seen.left.pop().unwrap();
        seen.open(left.path, &ample).unwrap();
        seen.read(&ample).unwrap();
        assert_eq!(seen.reading.as_ref().unwrap().offset, PART_BYTES as u64, "one part at a time");
        change(&path);
        while seen.reading.is_some() {
            seen.read(&ample).unwrap();
        }
        match expected {
            None => {
                let digest: [u8; 32] = Sha256::digest(large(1)).into();
                assert_eq!((seen.found.len(), seen.found[0].sha256, seen.found[0].width, seen.found[0].height), (1, digest, 8, 9));
            }
            Some((code, retained)) => {
                assert_eq!((seen.found.len(), seen.failures.as_slice(), seen.failed), (0, &[("large.png".to_owned(), *code)][..], 1), "{at}");
                assert_eq!(seen.retained.len(), usize::from(*retained), "{at}");
            }
        }
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn what_a_reply_cannot_hold_is_counted_still() {
    let fx = Fixture::new();
    let name = |n: usize| format!("{}{n:04}.png", "é\"".repeat(80));
    for n in 0..300 {
        fx.file(name(n), b"none");
    }
    let told = fx.scan();
    assert_eq!(counts(&told), [0, 0, 0, 0, 0, 300]);
    let listed = errors(&told);
    assert!((40..300).contains(&listed.len()), "{}", listed.len());
    assert_eq!(listed[0], (name(0).as_str(), INVALID_PNG));
    assert!(told.to_string().len() < TOLD_BYTES + 1024, "{}", told.to_string().len());
}

#[test]
fn a_scan_ends_at_the_most_it_may_hold_or_is_given() {
    /// More than there is is asked for whatever is.
    struct Spent(Arc<Engine>);
    impl Capacity for Spent {
        fn chunks(&self, _: usize) -> Result<Reservation, crate::jobs::resources::Exhausted> {
            self.0.resources().chunks(1 << 30)
        }
    }
    let fx = Fixture::new();
    fx.file("a.png", b"");
    let mut seen = Seen::begin(fx.composition.projects()).unwrap();
    assert_eq!(seen.advance(&Spent(Arc::clone(&fx.engine)), &|| false), Err(BUSY));
    let ample = Ample(Arc::clone(&fx.engine));
    let mut seen = Seen::begin(fx.composition.projects()).unwrap();
    assert_eq!(seen.hold(crate::scan::set::MAX_CHUNKS * CHUNK_BYTES, &ample), Ok(()));
    assert_eq!(seen.hold(1, &ample), Err(TOO_MANY));
}

// ─── Scans beside each other ───────────────────────────────────────

/// A scan that saw less than one recorded meanwhile looks again, whoever asked
/// for either: nothing that was recorded is taken back.
#[test]
fn a_scan_never_records_what_it_saw_before_another_was_recorded() {
    for by_itself in [true, false] {
        let fx = Fixture::new();
        fx.file("gone.png", &png(1, 1, b"g"));
        fx.file("old.png", &png(1, 1, b"o"));
        let (engine, composition, place) = (Arc::clone(&fx.engine), Arc::clone(&fx.composition), fx.at(""));
        let mut looks = 0;
        let mut scanning = fx.scanning();
        let (report, looked) = std::sync::mpsc::channel();
        // It has looked at everything, and what it saw is no longer so.
        scanning.before = Some(Box::new(move || {
            looks += 1;
            report.send(looks).unwrap();
            if looks > 1 {
                return;
            }
            std::fs::remove_file(place.join("gone.png")).unwrap();
            std::fs::write(place.join("new.png"), png(2, 2, b"n")).unwrap();
            if by_itself {
                assert_eq!(scan_on_beside(&engine, &composition), "whole");
            } else {
                // An operator's own take turns, so this one takes another lane.
                let work = Work::Continuation(Box::new(Scanning::new(Arc::clone(&composition), GENERATION.into(), Origin::Operator)));
                let other = engine.submit(99, "another lane", work).unwrap().id;
                terminal(&engine, other);
            }
        }));
        let told = fx.told(fx.submit(scanning));
        assert_eq!(looked.try_iter().collect::<Vec<_>>(), [1, 2], "it looked again, once");
        assert_eq!(counts(&told), [0, 0, 0, 0, 2, 0], "the other scan had recorded everything");
        assert_eq!(fx.records(), ["new.png 2x2", "old.png 1x1"]);
        assert_eq!(fx.composition.watermark_scans().0.load(Ordering::Relaxed), 2);
    }
}

fn scan_on_beside(engine: &Arc<Engine>, composition: &Arc<Composition>) -> String {
    scan_on(engine, composition, false, false)
}

#[test]
fn many_scans_at_once_all_end_and_agree() {
    let fx = Fixture::new();
    for n in 0..20 {
        fx.file(format!("{n}.png"), &png(1, 1, &[n]));
    }
    let own: Vec<_> = (0..3)
        .map(|_| {
            let (engine, composition) = (Arc::clone(&fx.engine), Arc::clone(&fx.composition));
            std::thread::spawn(move || scan_on_beside(&engine, &composition))
        })
        .collect();
    let asked: Vec<u64> = (0..6).map(|_| fx.submit(fx.scanning())).collect();
    let mut added = 0;
    for id in asked {
        let [new, updated, restored, removed, total, failed] = counts(&fx.told(id));
        assert_eq!([updated, restored, removed, total, failed], [0, 0, 0, 20, 0]);
        added += new;
    }
    for own in own {
        assert_eq!(own.join().unwrap(), "whole");
    }
    assert!(added == 0 || added == 20, "{added}: each is added by one scan");
    assert_eq!(fx.records().len(), 20);
}

/// A scan that is stopped, also within a file, records nothing and keeps
/// nothing.
#[test]
fn a_scan_stops_within_a_file_and_leaves_nothing() {
    let fx = Fixture::new();
    fx.file("a.png", &png(1, 1, b"a"));
    let sparse = std::fs::File::create(fx.at("huge.png")).unwrap();
    sparse.set_len(FILE_BYTES).unwrap();
    let id = fx.submit(fx.scanning());
    while fx.engine.status(id).unwrap().state != JobState::Running {
        std::thread::yield_now();
    }
    std::thread::sleep(Duration::from_millis(100));
    let asked = Instant::now();
    fx.engine.cancel(id).unwrap();
    let told = fx.told(id);
    assert!(asked.elapsed() < Duration::from_secs(2), "{:?}", asked.elapsed());
    assert_eq!((&told["scan"], told["code"].as_str()), (&Value::Null, Some("WATERMARK_SCAN_INTERRUPTED")));
    assert!(fx.records().is_empty());
    // One byte more than the application itself could read is not read at all.
    sparse.set_len(FILE_BYTES + 1).unwrap();
    let told = fx.scan();
    assert_eq!((counts(&told), errors(&told)), ([1, 0, 0, 0, 1, 1], vec![("huge.png", UNSAFE)]));
}

/// What a scan saw of one database is never recorded in another.
#[test]
fn a_scan_belongs_to_one_generation() {
    let fx = Fixture::new();
    fx.file("a.png", &png(1, 1, b"a"));
    let scanning = Scanning::new(Arc::clone(&fx.composition), "f".repeat(32).into(), Origin::Operator);
    let told = fx.told(fx.submit(scanning));
    assert_eq!(told["code"], json!("WATERMARK_SCAN_FAILED"));
    assert!(fx.records().is_empty() && fx.logged().is_empty());
}

/// A session submits a scan only under the scans' own grant, and tells its
/// result with the job; a session without the projects knows no such job.
#[test]
fn a_session_submits_a_scan_and_tells_its_result() {
    use crate::protocol::{self, Jobs, Recovery};
    let fx = Fixture::new();
    fx.file("a.png", &png(1, 1, b"a"));
    let reads = crate::reads::Reads::start(&fx.db.path, GENERATION, Arc::clone(fx.engine.resources())).unwrap();
    let identity = protocol::Identity { name: "creatorcrate-native-worker", version: "0.1.0", target: "test-target", profile: "debug" };
    let session = |granted: bool, request: Value| -> Value {
        let jobs = Jobs {
            engine: &fx.engine,
            staging: None,
            codec: None,
            recovery: granted.then_some(Recovery { reads: &reads, composition: &fx.composition }),
            gated: false,
            retires: false,
        };
        let mut input = Vec::new();
        for message in [json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs"] }), request] {
            let bytes = message.to_string().into_bytes();
            input.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            input.extend_from_slice(&bytes);
        }
        let mut output = Vec::new();
        assert_eq!(protocol::serve(&mut input.as_slice(), &mut output, &mut std::io::sink(), &identity, Some(&jobs)), 0);
        let first = 4 + u32::from_be_bytes(output[..4].try_into().unwrap()) as usize;
        serde_json::from_slice(&output[first + 4..]).unwrap()
    };
    let submit = |project: &str| json!({ "type": "job_submit", "id": 2, "submission": 7, "job": { "kind": KIND, "project": project } });
    assert_eq!(session(false, submit(GRANT))["code"], "unsupported_job");
    assert_eq!(session(true, submit("1"))["code"], "malformed_message");
    let id = session(true, submit(GRANT))["job_id"].as_u64().unwrap();
    terminal(&fx.engine, id);
    let told = session(true, json!({ "type": "job_query", "id": 2, "job_id": id }));
    assert_eq!(counts(&told["result"][KIND]), [1, 0, 0, 0, 1, 0], "{told}");
    session(true, json!({ "type": "job_release", "id": 2, "job_id": id }));
    reads.join();
}
