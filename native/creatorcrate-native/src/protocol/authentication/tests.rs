//! Focused verification of correlated authentication communication:
//! exact multi-page assembly of every JavaScript string,
//! refusal of malformed, duplicate, inconsistent and incomplete input, the
//! approved allowance and sizes, and, over a real authentication owner on
//! the fixture installation, connected sessions with ownership, protected
//! capacity, disconnect, retirement and disposal of retained results.

mod connected;

use base64::Engine as _;

use super::*;

/// Base64 of `units` as UTF-16LE.
fn encoded(units: &[u16]) -> String {
    let bytes: Vec<u8> = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn text(declared: usize) -> Received {
    let mut units = Zeroizing::new(Vec::new());
    units.try_reserve_exact(declared).unwrap();
    Received::Text { units, declared, chars: 0, carry: None }
}

/// Feeds `encoding` in pages of `page` characters.
fn assemble(units: &[u16], page: usize) -> Result<Received, PageRefused> {
    let encoding = encoded(units);
    let mut received = text(units.len());
    let mut offset = 0;
    let mut complete = units.is_empty();
    while offset < encoding.len() {
        let end = encoding.len().min(offset + page);
        complete = apply(&mut received, offset as u64, &encoding[offset..end])?;
        offset = end;
    }
    assert!(complete && received.complete());
    Ok(received)
}

fn units_of(received: &Received) -> Vec<u16> {
    let Received::Text { units, .. } = received else { panic!("text") };
    units.to_vec()
}

#[test]
fn every_javascript_string_is_assembled_exactly_across_pages() {
    let cases: Vec<Vec<u16>> = vec![
        vec![],
        "a".encode_utf16().collect(),
        "ab".encode_utf16().collect(),
        "correct horse battery staple".encode_utf16().collect(),
        "pässwörd 🔑 日本".encode_utf16().collect(),
        // Unpaired surrogates, alone and around a pair.
        vec![0xD800],
        vec![0xDC00, 0x0041],
        vec![0x0041, 0xD83D, 0xDD11, 0xDBFF],
        (0..=u16::MAX).step_by(7).collect(),
    ];
    for units in &cases {
        for page in [4, 8, 12, 4096, 49_152] {
            let received = assemble(units, page).unwrap();
            assert_eq!(units_of(&received), *units, "page {page}");
            let Received::Text { units: buffer, .. } = &received else { unreachable!() };
            assert_eq!(buffer.capacity(), units.len(), "allocated once, at the declared size");
        }
    }
}

#[test]
fn the_largest_supported_input_is_assembled_without_a_length_limit() {
    // The Express body's largest field (`allocation::BODY_UNITS`), and far
    // beyond it: no length follows from the frame or the ordinary share.
    for length in [allocation::BODY_UNITS, 3 * allocation::BODY_UNITS + 1] {
        let units: Vec<u16> = (0..length).map(|at| (at % 0xFFFF) as u16).collect();
        let received = assemble(&units, 49_152).unwrap();
        assert_eq!(units_of(&received), units);
    }
    assert_eq!(encoded_chars(allocation::BODY_UNITS as u64), Some(273_016));
    assert_eq!(encoded_chars(u64::MAX), None);
}

#[test]
fn the_token_is_nodes_utf8_conversion() {
    let mut received = text(3);
    apply(&mut received, 0, &encoded(&[0x0061, 0xD800, 0x0062])).unwrap();
    let token = received.token();
    assert_eq!(token.as_str(), "a\u{FFFD}b");
    assert_eq!(token.capacity(), token.len(), "exactly its length");
}

#[test]
fn malformed_duplicate_inconsistent_and_incomplete_pages_are_refused() {
    let units: Vec<u16> = "secret!".encode_utf16().collect();
    let encoding = encoded(&units);
    assert_eq!(encoding.len(), 20);
    let fresh = || text(units.len());
    let mut received = fresh();
    assert_eq!(apply(&mut received, 4, &encoding[4..8]), Err(PageRefused::Offset), "out of order");
    let mut received = fresh();
    apply(&mut received, 0, &encoding[..8]).unwrap();
    assert_eq!(apply(&mut received, 0, &encoding[..8]), Err(PageRefused::Offset), "a duplicate");
    assert_eq!(apply(&mut received, 8, &encoding[8..11]), Err(PageRefused::Length), "a partial group");
    assert_eq!(apply(&mut received, 8, ""), Err(PageRefused::Length), "an empty page");
    assert_eq!(apply(&mut received, 8, &format!("{}AAAA", &encoding[8..])), Err(PageRefused::Overflow));
    assert!(!received.complete(), "incomplete input is never complete");
    // Padding before the end, a foreign alphabet, non-canonical bits.
    let mut received = fresh();
    assert_eq!(apply(&mut received, 0, "AA=="), Err(PageRefused::Encoding));
    let mut received = fresh();
    assert_eq!(apply(&mut received, 0, "AA-_"), Err(PageRefused::Encoding));
    let mut short = text(1);
    assert_eq!(apply(&mut short, 0, "QR=="), Err(PageRefused::Encoding), "trailing bits set");
    // A complete-length encoding of an odd number of bytes: more than the
    // declared code units, or a half code unit.
    let odd = base64::engine::general_purpose::STANDARD.encode([0x41, 0, 0x42, 0, 0x43]);
    assert_eq!(odd.len(), 8);
    let mut received = text(2);
    assert_eq!(apply(&mut received, 0, &odd), Err(PageRefused::Inconsistent));
    assert_eq!(apply(&mut Received::Absent, 0, "AAAA"), Err(PageRefused::NotText));
}

#[test]
fn the_approved_allowance_covers_the_measured_entries() {
    let sizes = [
        ("Slot", size_of::<Slot>()),
        ("Stage", size_of::<Stage>()),
        ("Assembly", size_of::<Assembly>()),
        ("Received", size_of::<Received>()),
        ("Answer", size_of::<Answer>()),
        ("Delivery", size_of::<Delivery>()),
        ("Table", size_of::<Table>()),
        ("Channel", size_of::<Channel>()),
    ];
    eprintln!("authentication communication sizes: {sizes:?}");
    assert_eq!(ALLOWANCE, 15_392);
    assert_eq!(owners::DESCRIPTORS, 537);
    assert!(size_of::<Slot>() <= SLOT_BYTES);
    assert!(size_of::<Delivery>() as u64 + crate::specification::ALLOCATION_OVERHEAD <= RECIPIENT_BYTES);
    // L4-WP3-D06: a slot and the table with its two reference counts after
    // the ledger's twelfth dimension, within their unchanged allowances.
    let table = size_of::<Table>() + 2 * size_of::<usize>();
    assert_eq!((size_of::<Slot>(), table, ENTRIES * SLOT_BYTES - table), (544, 8_728, 1_512));
    assert_eq!(super::super::transport::PROTECTED_MEMORY, 3_083_680);
    assert_eq!(super::super::transport::COMMUNICATION_BYTES, 38_130_288);
    // Credential operations take only the credential slots; the others
    // take the remaining slots first.
    assert!(candidates(Op::Login).all(|index| index < CREDENTIAL_SLOTS));
    assert_eq!(candidates(Op::Lookup).take(ENTRIES - CREDENTIAL_SLOTS).min(), Some(CREDENTIAL_SLOTS));
    assert_eq!(candidates(Op::Standing).count(), ENTRIES);
}

#[test]
fn requests_are_decoded_borrowed_and_escaped_data_is_never_kept() {
    let payload = br#"{"type":"auth_begin","id":4,"operation":"login","address":"192.0.2.7",
        "inputs":{"username":{"units":3,"data":"bwBwAA=="},"password":{"value":"other"}},"extra":[1,{"a":2}]}"#;
    let message = Message::decode(payload).unwrap();
    assert!(!message.invalid && !message.inputs.unknown);
    assert_eq!(message.text(&message.operation), Some("login"));
    let [username, password, ..] = message.inputs.declared(fields(Op::Login));
    assert!(matches!(username.unwrap().form(&message), Some(Form::Text(3))));
    assert!(matches!(&username.unwrap().data, Member::Text(Cow::Borrowed(_))), "borrowed from the frame");
    assert!(matches!(password.unwrap().form(&message), Some(Form::Other)));
    // "QQ" then the escape of "A" (a backslash, `u0041`), then "A".
    let escaped = format!(r#"{{"inputs":{{"password":{{"units":1,"data":"QQ{}u0041A"}}}}}}"#, char::from(0x5C));
    let message = Message::decode(escaped.as_bytes()).unwrap();
    let [_, password, ..] = message.inputs.declared(fields(Op::Login));
    assert!(password.unwrap().data_invalid(&message), "escaped data is refused");
    assert!(matches!(password.unwrap().data, Member::Other), "and not kept");
    let unknown = Message::decode(br#"{"inputs":{"pin":{"units":1}}}"#).unwrap();
    assert!(unknown.inputs.extra(fields(Op::Login)));
    let shapes = Message::decode(br#"{"inputs":{"password":{"units":1,"value":"absent"}}}"#).unwrap();
    let [_, password, ..] = shapes.inputs.declared(fields(Op::Login));
    assert!(password.unwrap().form(&shapes).is_none(), "one form only");
    assert!(Message::decode(br#"{"inputs":[]}"#).unwrap().invalid);
    assert!(Message::decode(b"[1]").is_err());
}

/// NAA-WP5-C resource coverage: the representations request-bound
/// admission adds, measured (printed with --nocapture).
#[test]
fn request_bound_admission_representations_are_measured() {
    use crate::authentication::admission::{Authorization, Gate};
    use crate::authentication::owner::{Command, Reply};
    use crate::authentication::service::{AuthenticationAuthority, CreationEvidence, Evidence};
    let sizes = [
        ("Slot", size_of::<Slot>()),
        ("Answer", size_of::<Answer>()),
        ("Assembly", size_of::<Assembly>()),
        ("Reply", size_of::<Reply>()),
        ("Command", size_of::<Command>()),
        ("Authorization", size_of::<Authorization>()),
        ("Evidence", size_of::<Evidence>()),
        ("CreationEvidence", size_of::<CreationEvidence>()),
        ("Gate", size_of::<Gate>()),
        ("AuthorityFixed", AuthenticationAuthority::fixed_bytes(allocation::UNITS, allocation::UNITS) as usize),
        ("SpecificationAuthority", size_of::<crate::jobs::SpecificationAuthority>()),
        ("Specification", size_of::<crate::jobs::Specification>()),
        ("FixedRequest", size_of::<crate::authentication::service::fixed::FixedRequest>()),
        ("FixedAnswer", size_of::<crate::authentication::service::fixed::FixedAnswer>()),
        ("FixedParts", size_of::<FixedParts>()),
        ("CreationBlock", size_of::<[Received; CREATION_FIELDS.len()]>()),
        ("AnswerBytes", crate::authentication::service::fixed::ANSWER_BYTES as usize),
        ("CreationHolders", CREATION_HOLDERS as usize),
    ];
    println!("WP5C-SIZES {sizes:?}");
    assert!(size_of::<Slot>() <= SLOT_BYTES);
    assert!(AuthenticationAuthority::fixed_bytes(allocation::UNITS, allocation::UNITS) < allocation::TABLE_BYTES);
}
