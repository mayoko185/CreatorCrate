//! The specification accounting model: the claim an Archive job is selected
//! with and the validated representation it keeps. The claim is compared
//! with actual decoding in `crate::archive::tests::decoding`, measured by
//! the test executable's counting allocator (`crate::allocations`), which
//! counts per thread, so concurrent tests do not disturb a measurement.

use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::jobs::resources::{Capacities, Capacity, Ledger, RETAINED_SPECIFICATIONS};
use crate::jobs::{Class, Limits};

/// An Archive specification of `plans` plans of `entries` members each, in
/// the shape Node.js plans it, names of `name` bytes.
pub(crate) fn archive_specification(plans: usize, entries: usize, name: usize) -> Vec<u8> {
    let archives: Vec<Value> = (0..plans)
        .map(|plan| {
            let members: Vec<Value> = (0..entries)
                .map(|entry| {
                    let stem = format!("{plan:04}-{entry:06}-{}", "n".repeat(name));
                    json!({ "source": format!("pages/{stem}.png"), "name": format!("{stem}.jpg") })
                })
                .collect();
            json!({
                "format": "cbz", "image_format": "jpeg", "quality": 80,
                "path": format!("out/archive-{plan}.cbz"),
                "entries": members,
                "registration": { "relativePath": format!("out/archive-{plan}.cbz") },
                "authorization": { "archive": { "kind": "cbz", "artifact": null, "comic": null } },
            })
        })
        .collect();
    json!({
        "scope": { "project_id": 7, "directory": "7-p", "archived": false },
        "archives": archives,
        "registration": { "operation": "archives", "version": 2 },
    })
    .to_string()
    .into_bytes()
}

/// The claim grows with the declared size, so a declaration only reduces
/// the claim a job was selected with, and the production limit's claim fits
/// the ordinary share, so a maximal Archive specification can always be
/// selected once enough is released.
#[test]
fn the_archive_claim_grows_with_the_size_and_fits_the_ordinary_share() {
    let mut last = 0;
    for bytes in [0, 1, 2, 64, 4096, 1 << 20, 32 << 20, usize::MAX] {
        let claim = archive_claim(bytes);
        assert!(claim >= last, "{bytes}: {claim} < {last}");
        last = claim;
    }
    let maximal = Limits::production().specification_bytes;
    let claim = archive_claim(maximal);
    let ordinary = RETAINED_SPECIFICATIONS * maximal as u64;
    assert_eq!(claim, allocation(maximal as u64) + 5 * maximal as u64 + (128 << 10));
    assert!(claim <= ordinary, "the maximal claim {claim} exceeds the ordinary share {ordinary}");
    eprintln!(
        "archive claim: {maximal} bytes declared: {claim} bytes claimed ({:.3}x), ordinary share {ordinary}, {} bytes left beside it",
        claim as f64 / maximal as f64,
        ordinary - claim
    );
}

/// A value of at most [`SHOWN_BYTES`] is quoted exactly as before; a longer
/// one by its longest prefix within them that ends on a character boundary,
/// with the truncation and the value's whole size stated.
#[test]
fn a_quoted_value_is_bounded_and_its_truncation_stated() {
    for whole in ["short", "", "a\"b\\c\u{1}é", "x".repeat(SHOWN_BYTES).as_str(), "é".repeat(SHOWN_BYTES / 2).as_str()] {
        assert_eq!(format!("{:?}", shown(whole)), format!("{whole:?}"));
    }
    // A boundary that falls inside a two-byte character: 511 bytes quoted.
    let long = format!("a{}", "é".repeat(SHOWN_BYTES));
    let quoted = format!("{:?}", shown(&long));
    let prefix = format!("a{}", "é".repeat((SHOWN_BYTES - 1) / 2));
    assert_eq!(prefix.len(), SHOWN_BYTES - 1);
    assert_eq!(quoted, format!("{prefix:?} (truncated: the first 511 of {} bytes)", long.len()));
    // A boundary inside a four-byte character, and a value of an exact
    // multiple of characters one byte over.
    let long = format!("a{}", "𝄞".repeat(200));
    assert_eq!(
        format!("{:?}", shown(&long)),
        format!("{:?} (truncated: the first 509 of 801 bytes)", format!("a{}", "𝄞".repeat(127)))
    );
    let over = "x".repeat(SHOWN_BYTES + 1);
    assert_eq!(
        format!("{:?}", shown(&over)),
        format!("{:?} (truncated: the first 512 of 513 bytes)", "x".repeat(SHOWN_BYTES))
    );
    // The message built for a refused value of any size stays bounded, and
    // nothing of the value beyond the quoted prefix is copied.
    let huge = "y".repeat(1 << 20);
    let (message, peak, _) = crate::allocations::measure(|| format!("entry name {:?} is invalid: it is empty", shown(&huge)));
    assert!(message.ends_with("(truncated: the first 512 of 1048576 bytes) is invalid: it is empty"), "{message}");
    assert!(message.len() < 1024 && peak < 4096, "{} bytes, peak {peak}", message.len());
}

fn ledger() -> Arc<Ledger> {
    Arc::new(Ledger::new(
        Capacities::new([
            (Resource::Continuations, Capacity::counted(0, 0)),
            (Resource::DatabaseRequests, Capacity::counted(0, 0)),
            (Resource::Outcomes, Capacity::counted(0, 0)),
            (Resource::Reads, Capacity::counted(0, 0)),
            (
                Resource::Specifications,
                Capacity {
                    total: Need::new(4, 10_000),
                    protected: Need::new(0, 6_000),
                },
            ),
            (Resource::Codecs, Capacity::counted(0, 0)),
        ]),
        || {},
    ))
}

/// The validated representation keeps exactly its measured bytes of the
/// claim, which is otherwise released at once, and everything once it is
/// dropped; more than the claim is refused with nothing left reserved.
#[test]
fn a_validated_specification_keeps_exactly_its_measured_bytes() {
    let ledger = ledger();
    let reserve = |need| ledger.reserve(Class::Ordinary, &[(Resource::Specifications, need)]).unwrap();
    let in_use = || ledger.in_use(Resource::Specifications);

    let kept = Validated::keep("kept", 700, reserve(Need::new(1, 3_000))).unwrap();
    assert_eq!((kept.holds(), kept.bytes(), *kept.get()), (Need::new(1, 700), 700, "kept"));
    assert_eq!(in_use(), Need::new(1, 700));
    // Moving it moves what it holds.
    let moved = vec![kept];
    assert_eq!(in_use(), Need::new(1, 700));
    drop(moved);
    assert_eq!(in_use(), Need::default());

    let whole = Validated::keep("whole", 3_000, reserve(Need::new(1, 3_000))).unwrap();
    assert_eq!(in_use(), Need::new(1, 3_000));
    drop(whole);

    let refused = Validated::keep("too large", 3_001, reserve(Need::new(1, 3_000)));
    assert!(refused.is_err());
    assert_eq!(in_use(), Need::default());
}

/// A value that records what the ledger held reserved when it was freed.
struct Probe {
    ledger: Arc<Ledger>,
    seen: Arc<std::sync::Mutex<Vec<Need>>>,
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.seen.lock().unwrap().push(self.ledger.in_use(Resource::Specifications));
    }
}

/// The value's storage is freed before its capacity is given back: when a
/// validated specification is dropped, and when its claim is refused.
#[test]
fn a_validated_value_is_freed_before_its_capacity_is_released() {
    let ledger = ledger();
    let reserve = |need| ledger.reserve(Class::Ordinary, &[(Resource::Specifications, need)]).unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let probe = || Probe { ledger: ledger.clone(), seen: seen.clone() };

    let kept = Validated::keep(probe(), 700, reserve(Need::new(1, 3_000))).unwrap();
    let moved = Some(kept);
    assert!(seen.lock().unwrap().is_empty());
    drop(moved);
    assert_eq!(ledger.in_use(Resource::Specifications), Need::default());

    let refused = Validated::keep(probe(), 3_001, reserve(Need::new(1, 3_000)));
    assert!(refused.is_err());
    assert_eq!(ledger.in_use(Resource::Specifications), Need::default());
    assert_eq!(*seen.lock().unwrap(), vec![Need::new(1, 700), Need::new(1, 3_000)]);
}
