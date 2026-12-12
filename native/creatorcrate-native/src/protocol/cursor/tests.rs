//! Focused verification of the cursor's encoding primitives; complete
//! results are verified through the protocol (`protocol::results_tests`).

use std::cell::Cell;

use super::*;

thread_local! {
    /// The children every page encoded on this thread visited.
    static VISITS: Cell<u64> = const { Cell::new(0) };
}

pub(in crate::protocol) fn visited(visits: u64) {
    VISITS.with(|total| total.set(total.get() + visits));
}

/// The children visited since the last call, on this thread.
pub(in crate::protocol) fn take_visits() -> u64 {
    VISITS.with(|total| total.replace(0))
}

#[test]
fn positions_are_written_and_read_exactly() {
    let mut position = Position::BEGIN;
    assert_eq!(position.text(), "0.0.0.0.0.0.0.0:0");
    assert_eq!(Position::parse(&position.text()), Some(position));
    position.path = [u32::MAX, 1, 2, 3, 4, 5, 6, 7];
    position.offset = u64::MAX;
    assert_eq!(Position::parse(&position.text()), Some(position));
    position.path = [u32::MAX; DEPTH];
    let text = position.text();
    assert_eq!(text.len(), POSITION_BYTES, "the longest position");
    assert_eq!(Position::parse(&text), Some(position));
    for refused in [
        "",
        "0.0.0.0.0.0.0.0",
        "0.0.0.0.0.0.0:0",
        "0.0.0.0.0.0.0.0.0:0",
        "0.0.0.0.0.0.0.00:0",
        "0.0.0.0.0.0.0.0:01",
        "0.0.0.0.0.0.0.+1:0",
        "0.0.0.0.0.0.0.4294967296:0",
        "0.0.0.0.0.0.0.0:18446744073709551616",
        " 0.0.0.0.0.0.0.0:0",
        "0.0.0.0.0.0.0.0:0 ",
        "0.0.0.0.0.0.0.1.5:0",
        "0.0.0.0.0.0.0.0:-1",
    ] {
        assert_eq!(Position::parse(refused), None, "{refused:?}");
    }
}

/// Escaping is counted exactly as it is written, and what is written reads
/// back as the original text, for every class of scalar.
#[test]
fn escaping_is_counted_exactly_as_written_and_reads_back_whole() {
    let mut texts = vec![
        String::new(),
        "plain".to_owned(),
        "\"quoted\" \\back\\slash\\".to_owned(),
        "\u{0}\u{1}\u{7}\u{8}\u{9}\u{a}\u{b}\u{c}\u{d}\u{1f}\u{7f}".to_owned(),
        "é 中 \u{2028}\u{2029} 𝄞 😀 \u{10FFFF}".to_owned(),
    ];
    texts.push((0..=0x7f_u8).map(char::from).collect());
    for text in &texts {
        let mut count = Count(0);
        put_escaped(&mut count, text).unwrap();
        let mut written = Vec::new();
        put_escaped(&mut written, text).unwrap();
        assert_eq!(count.0, written.len());
        assert_eq!(count.0, text.chars().map(escaped_len).sum::<usize>());
        let mut quoted = b"\"".to_vec();
        quoted.extend_from_slice(&written);
        quoted.push(b'"');
        let read: String = serde_json::from_slice(&quoted).unwrap();
        assert_eq!(&read, text);
    }
    assert_eq!(escaped_len('\u{1}'), 6);
    assert_eq!(escaped_len('"'), 2);
    assert_eq!(escaped_len('😀'), 4);
}

/// A part never splits a scalar and never exceeds its room; a room smaller
/// than the next scalar takes nothing.
#[test]
fn a_part_ends_at_a_scalar_boundary_within_its_room() {
    let text = "a😀\u{1}é\"";
    let lens: Vec<usize> = text.chars().map(escaped_len).collect();
    assert_eq!(lens, [1, 4, 6, 2, 2]);
    assert_eq!(fitting(text, 0, 0), (0, 0));
    assert_eq!(fitting(text, 0, 4), (1, 1));
    assert_eq!(fitting(text, 0, 5), (5, 5));
    assert_eq!(fitting(text, 1, 9), (5, 4));
    assert_eq!(fitting(text, 1, 10), (6, 10));
    assert_eq!(fitting(text, 0, 100), (text.len(), 15));
    for room in 0..20 {
        let (end, used) = fitting(text, 0, room);
        assert!(text.is_char_boundary(end) && used <= room);
    }
}

/// A walk over one page that already holds `written` segments, with `room`
/// bytes of content left.
fn tail(out: &mut Backing, room: usize, written: usize) -> Walk<'_> {
    Walk {
        out,
        room,
        written,
        start: Position::BEGIN,
        resuming: false,
        path: [0; DEPTH],
        depth: 0,
        indices: [0; DEPTH],
        nested: 0,
        stop: None,
        visits: 0,
    }
}

/// The fixed part of `member`'s text part at `from` of `total`, after an
/// earlier segment (with its comma).
fn fixed_part(member: &str, from: usize, total: usize) -> usize {
    let mut fixed = Count(0);
    put_part(&mut fixed, true, member, &[], (from, total), "").unwrap();
    fixed.0
}

/// N1: an unfinished text part shorter than [`MIN_PART_BYTES`] is never
/// started at the tail of a page that already holds segments, whatever
/// little room is left: the page ends before the text, at its exact offset,
/// writing nothing. A part of at least that length is started; a text's
/// final part of any length completes it; an empty page always progresses.
#[test]
fn a_short_unfinished_part_is_deferred_from_an_occupied_page() {
    let text = "a".repeat(2_000);
    let member = "detail";
    for from in [0, 1_000] {
        let fixed = fixed_part(member, from, text.len());
        // Room for a part of 1 to MIN_PART_BYTES - 1 bytes, at any offset.
        for part in [1, 10, 100, MIN_PART_BYTES - 1] {
            let mut out = Backing::default();
            let mut walk = tail(&mut out, fixed + part, 3);
            walk.resuming = from > 0;
            walk.start.offset = from as u64;
            assert!(matches!(walk.text(member, &text), Err(Stop::Full)), "{from}+{part}");
            assert_eq!((walk.written, walk.room), (3, fixed + part), "nothing is written");
            assert_eq!(walk.stop.map(|stop| stop.offset), Some(from as u64), "the next page starts at the text");
            drop(walk);
            assert!(out.bytes().is_empty());
        }
        // A part of exactly MIN_PART_BYTES is started, ending the page.
        let mut out = Backing::default();
        let mut walk = tail(&mut out, fixed + MIN_PART_BYTES, 3);
        walk.resuming = from > 0;
        walk.start.offset = from as u64;
        assert!(matches!(walk.text(member, &text), Err(Stop::Full)));
        assert_eq!(walk.written, 4);
        assert_eq!(walk.stop.map(|stop| stop.offset), Some((from + MIN_PART_BYTES) as u64));
    }
    // The final part of a text, however short, completes it on an occupied
    // page.
    let from = text.len() - 10;
    let fixed = fixed_part(member, from, text.len());
    let mut out = Backing::default();
    let mut walk = tail(&mut out, fixed + 10, 3);
    walk.resuming = true;
    walk.start.offset = from as u64;
    assert!(walk.text(member, &text).is_ok());
    assert_eq!(walk.written, 4);
    // An otherwise empty page with room for one scalar progresses by it.
    let fixed = {
        let mut fixed = Count(0);
        put_part(&mut fixed, false, member, &[], (0, text.len()), "").unwrap();
        fixed.0
    };
    let mut out = Backing::default();
    let mut walk = tail(&mut out, fixed + 1, 0);
    assert!(matches!(walk.text(member, &text), Err(Stop::Full)));
    assert_eq!(walk.written, 1);
    assert_eq!(walk.stop.map(|stop| stop.offset), Some(1));
}

/// The largest envelope, with every identifier at its limit, is within the
/// envelope allowance, and every segment's fixed part leaves the smallest
/// content budget room for a scalar.
#[test]
fn the_envelope_and_the_largest_fixed_segment_fit_their_allowances() {
    let mut largest = Position::BEGIN;
    largest.path = [u32::MAX; DEPTH];
    largest.offset = u64::MAX;
    let envelope = PAGE_TYPE.len()
        + "9007199254740991".len()
        + PAGE_JOB.len()
        + "9007199254740991".len()
        + PAGE_SESSION.len()
        + 20
        + PAGE_RESULT_JOB.len()
        + 20
        + PAGE_SCHEMA.len()
        + 20
        + PAGE_START.len()
        + largest.text().len()
        + PAGE_SEGMENTS.len()
        + PAGE_NEXT.len()
        + 2
        + largest.text().len()
        + PAGE_COMPLETE.len()
        + "false}".len();
    assert_eq!(envelope, MAX_ENVELOPE_BYTES);
    assert!(MAX_ENVELOPE_BYTES <= ENVELOPE_BYTES);
    let mut fixed = Count(0);
    put_part(
        &mut fixed,
        true,
        "registration_unresolved",
        &[u32::MAX; DEPTH],
        (usize::MAX, usize::MAX),
        "",
    )
    .unwrap();
    assert!(fixed.0 + 6 + MIN_PART_BYTES <= MIN_CONTENT_BYTES, "{}", fixed.0);
    println!("largest envelope {MAX_ENVELOPE_BYTES} of {ENVELOPE_BYTES}; largest fixed part {}", fixed.0);
}
