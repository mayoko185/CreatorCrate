//! Focused verification of the fixed-purpose security derivations
//! (NAA-WP5-A): byte-exact values of the outgoing implementation (embedded
//! here; every vector of the outgoing runtime's own modules in the ignored
//! `differential` test, which reads the Node.js reference of
//! `tests/native-qualification/security-reference.mjs` through
//! `CREATORCRATE_SECURITY_REFERENCE`), verification and refusal semantics,
//! purpose and key separation, the canonical text forms, confinement,
//! structural resource bounds, and preservation through the service's
//! ordinary security transitions.

use super::super::secrets;
use super::super::service::{Completion, ResolvedSession, Settings};
use super::super::service_tests::{Harness, PASSWORD, PEPPER, SECRET, T0, USERNAME, run, settle, text, token};
use super::*;
use crate::jobs::resources::Resource;

/// A generated visitor (and CSRF) secret of the reference.
pub(crate) const VISITOR: &str = "kYv3Qm0_pX-2eL9tB7wN4rC1sD6fG8hJ0kL2mN4pQ5s";
const GENERATION: &str = "0123456789abcdef0123456789abcdef";
const OPERATION: &str = "00112233445566778899aabbccddeeff";
const NOW: i64 = 1_800_000_000_000;

/// Values the outgoing modules produce for [`PEPPER`] (Node.js v24.19.0).
pub(crate) mod expected {
    pub(crate) const INSTALLATION: &str = "14fe649309949cf341b511d15d0efbe5";
    pub(crate) const CSRF: &str = "7341810b34c6b8c5ad0cf4a528a403296aa7490c7c9d3631c4d2a9ce57311878";
    pub(crate) const SESSION_ID: &str = "05c2d5eb9f547c0fbb36f8ba44b9be66791c847007ef6036d1c5609ab8c9ae26";
    pub(crate) const VISITOR_CSRF: &str = "750b37ab413a2c857baf364cc7e19657013ab1293f5c4b267542d746b60e1ac3";
    pub(crate) const UNDO_SESSION: &str = "4c402bc7063f65c822df57ab579d1fad465494ef3911c5f67db9aa8a72f65fce";
    pub(crate) const UNDO_BROWSER: &str = "745edbff564c66778c7b8fa68faceae5334acf2662d68b28b0205321632ef3ff";
    pub(crate) const UNDO_DELETION: &str = "331ab04caa328927f706627b812f4139f9ec42a6d61f17e468a70c41a48d8f67";
    pub(crate) const UNDO_TOKEN: &str = "be91c1b0fd5e27f0ea0d17982f316253a86e1b4e3c6206f5435d1552bcbdf180";
    /// The creation owner key of the operator `operator.one`.
    pub(crate) const OPERATOR: &str = "201dab28e5569e60ac109639e9604a8b2ad0a34254ff8b167980d7ea053a2cde";
    pub(crate) const ORIGINAL: &str = "cco1.WzEsIjE0ZmU2NDkzMDk5NDljZjM0MWI1MTFkMTVkMGVmYmU1IiwiMDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWYiLCIwMDExMjIzMzQ0NTU2Njc3ODg5OWFhYmJjY2RkZWVmZiIsIm5vdGVzLnBhZ2UuY3JlYXRlIiwiYm9vazoxMi9jaGFwdGVyOjMiLDE4MDAwMDAwMDAwMDFd.XfeDc-mCo3K3c2YIEt5pCQKr5eqRQCCaYZ1b_hpcF5g";
    pub(crate) const RECOVERY: &str = "ccr1.WzEsIjE0ZmU2NDkzMDk5NDljZjM0MWI1MTFkMTVkMGVmYmU1IiwiMDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWYiLCIwMDExMjIzMzQ0NTU2Njc3ODg5OWFhYmJjY2RkZWVmZiIsIm5vdGVzLnBhZ2UuY3JlYXRlIiwiYm9vazoxMi9jaGFwdGVyOjMiLDE4MDAwMDAwMDAwMDFd._WSIZn9NJNCbaFssvTDHs-yAkHc4rleQh5j6TJfQL8k";
    pub(crate) const CANONICAL: &str = "000000057469746c6500000001730000000641205061676500000004626f6479000000017300000026232048656164696e670a0a546578742077697468202271756f7465732220e29c9320f09f98800000000763686170746572000000016e00000000000000056f72646572000000016900000001330000000670696e6e656400000001620000000131";
    pub(crate) const FINGERPRINT: &str = "e3afc4086bbabe5d00aa0c925d068a403d86a705e8834b74020f05b1e16d7fe6";
}

fn keys() -> Security<'static> {
    Security::derive_uncovered(PEPPER).expect("the fixture pepper is in stored form")
}

fn identity(deadline: i64) -> TicketIdentity<'static> {
    TicketIdentity::new(GENERATION, OPERATION, "notes.page.create", "book:12/chapter:3", deadline).unwrap()
}

const BODY: &str = "# Heading\n\nText with \"quotes\" ✓ 😀";

fn page_fields() -> [(&'static str, IntentValue<'static>); 5] {
    [
        ("title", IntentValue::Text("A Page")),
        ("body", IntentValue::Text(BODY)),
        ("chapter", IntentValue::Absent),
        ("order", IntentValue::Integer(3)),
        ("pinned", IntentValue::Boolean(true)),
    ]
}

fn encoded(intent: &Intent<'_>) -> Vec<u8> {
    let mut bytes = Vec::new();
    intent.encode(&mut |part| bytes.extend_from_slice(part));
    assert_eq!(bytes.len() as u64, intent.encoded_len());
    bytes
}

fn lower(bytes: &[u8]) -> String {
    String::from(secrets::lower_hex(bytes).as_str())
}

/// Asserts the pepper-derived values of [`PEPPER`]: shared with the
/// conversion tests, which derive them from an imported authority.
pub(crate) fn assert_fixture_pepper_vectors(security: &Security<'_>) {
    let visitor = Visitor::new(VISITOR).unwrap();
    assert_eq!(security.installation_id().hex(), expected::INSTALLATION);
    assert_eq!(security.visitor_csrf_token(visitor).as_str(), expected::VISITOR_CSRF);
    assert_eq!(security.page_undo_owner(PageUndoOwner::Visitor(visitor)).unwrap().hex(), expected::UNDO_BROWSER);
    let session = ResolvedSession::fixture("operator.one", VISITOR);
    assert_eq!(security.page_undo_owner(PageUndoOwner::Session(&session)).unwrap().hex(), expected::UNDO_SESSION);
    let operator = security.creation_owner_key(CreationOwner::Operator(&session)).unwrap();
    assert_eq!(operator.as_str(), expected::OPERATOR);
    assert_eq!(security.creation_ticket(&operator, &identity(NOW + 1), Capability::Deliver).as_str(), expected::ORIGINAL);
}

#[test]
fn derivations_reproduce_the_outgoing_values() {
    let security = keys();
    assert_fixture_pepper_vectors(&security);
    // Pepper-independent: pre-login and per-session CSRF share the
    // derivation over their own secrets; session identifiers key on the
    // session secret's text.
    assert_eq!(pre_login_csrf_token(VISITOR).unwrap().as_str(), expected::CSRF);
    let session = ResolvedSession::fixture("operator.one", VISITOR);
    assert_eq!(session_csrf_token(&session).unwrap().as_str(), expected::CSRF);
    assert_eq!(secrets::session_id(VISITOR, SECRET), expected::SESSION_ID);
    let owner = security.page_undo_owner(PageUndoOwner::Session(&session)).unwrap();
    let receipt = PageUndoReceipt::new(expected::UNDO_DELETION, expected::UNDO_SESSION, 1, NOW + 600_000).unwrap();
    assert_eq!(security.page_undo_token(&owner, &receipt).unwrap().hex(), expected::UNDO_TOKEN);
    let operator = security.creation_owner_key(CreationOwner::Operator(&session)).unwrap();
    assert_eq!(security.creation_ticket(&operator, &identity(NOW + 1), Capability::Verify).as_str(), expected::RECOVERY);
    let fields = page_fields();
    let intent = Intent::new(&fields).unwrap();
    assert_eq!(lower(&encoded(&intent)), expected::CANONICAL);
    assert_eq!(security.payload_fingerprint("notes.page.create", &intent).unwrap().hex(), expected::FINGERPRINT);
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap()).collect()
}

/// NAA-WP5-C-C1: the fingerprint of the canonical bytes the outgoing encoder
/// produced is the outgoing fingerprint, for every value form; nothing that
/// is not exactly such an encoding is ever signed under the fingerprint key.
#[test]
fn canonical_bytes_fingerprint_as_the_outgoing_service_and_nothing_else_is_signed() {
    let security = keys();
    let canonical = unhex(expected::CANONICAL);
    assert!(canonical_intent(&canonical));
    assert_eq!(security.canonical_fingerprint("notes.page.create", &canonical).unwrap().hex(), expected::FINGERPRINT);
    assert_eq!(security.canonical_fingerprint_matches(1, expected::FINGERPRINT, "notes.page.create", &canonical), Ok(true));
    assert_eq!(security.canonical_fingerprint_matches(1, &"0".repeat(64), "notes.page.create", &canonical), Ok(false));
    assert_eq!(
        security.canonical_fingerprint_matches(2, expected::FINGERPRINT, "notes.page.create", &canonical),
        Err(FingerprintRefusal::UnsupportedVersion)
    );
    assert_eq!(security.canonical_fingerprint("Not A Type", &canonical), Err(FingerprintRefusal::OperationType));
    const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let fields = [
        ("n", IntentValue::Absent),
        ("s", IntentValue::Text("x ✓")),
        ("i", IntentValue::Integer(-12)),
        ("z", IntentValue::Integer(0)),
        ("b", IntentValue::Boolean(false)),
        ("l", IntentValue::List(&["b", "a"])),
        ("u", IntentValue::Set(&["b", "a", ""])),
        ("d", IntentValue::Sentinel("now")),
        ("h", IntentValue::Sha256(DIGEST)),
    ];
    let intent = Intent::new(&fields).unwrap();
    let bytes = encoded(&intent);
    assert!(canonical_intent(&bytes));
    assert_eq!(
        security.canonical_fingerprint("notes.page.create", &bytes).unwrap(),
        security.payload_fingerprint("notes.page.create", &intent).unwrap()
    );
    assert!(canonical_intent(&[]), "an empty intent");
    let field = |out: &mut Vec<u8>, bytes: &[u8]| {
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(bytes);
    };
    let one = |name: &[u8], tag: &[u8], payload: &[u8]| {
        let mut out = Vec::new();
        field(&mut out, name);
        field(&mut out, tag);
        field(&mut out, payload);
        out
    };
    let list = |members: &[&[u8]]| {
        let mut out = Vec::new();
        for member in members {
            field(&mut out, member);
        }
        out
    };
    let twice = [one(b"a", b"s", b"x"), one(b"a", b"s", b"y")].concat();
    let mut trailing = one(b"a", b"s", b"x");
    trailing.push(0);
    let mut truncated = one(b"a", b"s", b"x");
    truncated.pop();
    for (bytes, why) in [
        (one(b"a", b"i", b"-0"), "negative zero"),
        (one(b"a", b"i", b"01"), "a leading zero"),
        (one(b"a", b"i", b"9007199254740992"), "beyond the safe range"),
        (one(b"a", b"b", b"2"), "a boolean"),
        (one(b"a", b"n", b"x"), "a null with a payload"),
        (one(b"A", b"s", b"x"), "a field name"),
        (one(b"a", b"x", b"x"), "an unknown tag"),
        (one(b"a", b"s", &[0xff]), "text that is not UTF-8"),
        (one(b"a", b"d", b"Now"), "a sentinel"),
        (one(b"a", b"h", &[b'A'; 64]), "a digest"),
        (one(b"a", b"u", &list(&[&b"b"[..], &b"a"[..]])), "an unsorted set"),
        (one(b"a", b"u", &list(&[&b"a"[..], &b"a"[..]])), "a repeated member"),
        (one(b"a", b"l", &[0, 0, 0, 2, b'a']), "a short member"),
        (twice, "a repeated name"),
        (trailing, "a trailing byte"),
        (truncated, "a truncated field"),
    ] {
        assert!(!canonical_intent(&bytes), "{why}");
        assert_eq!(security.canonical_fingerprint("notes.page.create", &bytes), Err(FingerprintRefusal::Canonical), "{why}");
    }
}

#[test]
fn verification_accepts_exactly_the_derived_values() {
    let security = keys();
    // CSRF: exact token only; a submission with the token's UTF-16 length
    // but other UTF-8 length (an outgoing error) is refused.
    let token = pre_login_csrf_token(VISITOR).unwrap();
    let t = token.as_str();
    for (submitted, valid) in [
        (t.to_owned(), true),
        (t.to_uppercase(), false),
        (t[..63].to_owned(), false),
        (format!("{t}0"), false),
        (format!("{}é", &t[..63]), false),
        (String::new(), false),
    ] {
        assert_eq!(verify_pre_login_csrf(&submitted, VISITOR), valid, "{submitted}");
        let session = ResolvedSession::fixture(USERNAME, VISITOR);
        assert_eq!(verify_session_csrf(&session, &submitted), valid);
    }
    assert!(!verify_pre_login_csrf(t, ""), "no cookie secret, no token");
    assert!(pre_login_csrf_token("").is_none());
    assert!(session_csrf_token(&ResolvedSession::fixture(USERNAME, "")).is_none());
    assert!(!verify_session_csrf(&ResolvedSession::fixture(USERNAME, ""), &csrf_token("").0));
    let visitor = Visitor::new(VISITOR).unwrap();
    let disabled = security.visitor_csrf_token(visitor);
    assert!(security.verify_visitor_csrf(visitor, disabled.as_str()));
    assert!(!security.verify_visitor_csrf(Visitor::new("another").unwrap(), disabled.as_str()));
    assert!(!security.verify_visitor_csrf(visitor, t), "a pre-login token is not a visitor token");
    assert!(Visitor::new("").is_none());

    // Page deletion Undo: the owner's own receipt and token only.
    let session = ResolvedSession::fixture(USERNAME, VISITOR);
    let owner = security.page_undo_owner(PageUndoOwner::Session(&session)).unwrap();
    let stranger = security.page_undo_owner(PageUndoOwner::Visitor(visitor)).unwrap();
    let owner_hex = owner.hex();
    let receipt = PageUndoReceipt::new(expected::UNDO_DELETION, &owner_hex, 1, NOW).unwrap();
    let undo = security.page_undo_token(&owner, &receipt).unwrap().hex();
    assert_eq!(security.verify_page_undo_token(&owner, &receipt, &undo), Ok(()));
    assert_eq!(security.verify_page_undo_token(&owner, &receipt, &undo.to_uppercase()), Err(UndoRefusal::TokenInvalid));
    assert_eq!(security.verify_page_undo_token(&owner, &receipt, &undo[1..]), Err(UndoRefusal::TokenInvalid));
    assert_eq!(security.verify_page_undo_token(&stranger, &receipt, &undo), Err(UndoRefusal::NotOwned));
    assert_eq!(security.page_undo_token(&stranger, &receipt), Err(UndoRefusal::NotOwned));
    assert!(owner.is(&owner.hex()) && !stranger.is(&owner.hex()) && !owner.is(&owner.hex().to_uppercase()));
    for (id, key, note, expires) in [
        ("A".repeat(64), owner.hex(), 1, NOW),
        (expected::UNDO_DELETION.to_owned(), owner.hex(), 0, NOW),
        (expected::UNDO_DELETION.to_owned(), owner.hex(), MAX_SAFE_INTEGER + 1, NOW),
        (expected::UNDO_DELETION.to_owned(), owner.hex(), 1, MAX_SAFE_INTEGER + 1),
        (expected::UNDO_DELETION.to_owned(), owner.hex()[1..].to_owned(), 1, NOW),
    ] {
        assert!(PageUndoReceipt::new(&id, &key, note, expires).is_none());
    }

    // Tickets: refusals in the outgoing order.
    let operator = security.creation_owner_key(CreationOwner::Operator(&session)).unwrap();
    let browser = security.creation_owner_key(CreationOwner::Visitor(visitor)).unwrap();
    assert!(operator.is(expected::OPERATOR) && !browser.is(expected::OPERATOR) && !operator.is(&expected::OPERATOR.to_uppercase()));
    let original = security.creation_ticket(&operator, &identity(NOW + 1), Capability::Deliver);
    let recovery = security.creation_ticket(&operator, &identity(NOW + 1), Capability::Verify);
    let verify =|ticket: &str, owner: &CreationOwnerKey, kind: &str, scope: &str| security.verify_creation_ticket(ticket, owner, kind, scope);
    let claims = verify(original.as_str(), &operator, "notes.page.create", "book:12/chapter:3").unwrap();
    assert_eq!(
        (claims.capability(), claims.generation(), claims.operation_id(), claims.operation_type(), claims.target_scope(), claims.admission_deadline()),
        (Capability::Deliver, GENERATION, OPERATION, "notes.page.create", "book:12/chapter:3", NOW + 1)
    );
    assert_eq!(claims.admission(GENERATION, NOW), Ok(()));
    assert_eq!(claims.admission(GENERATION, NOW + 1), Err(TicketRefusal::AdmissionExpired));
    assert_eq!(claims.admission(&"f".repeat(32), NOW), Err(TicketRefusal::GenerationFenced));
    let verified = verify(recovery.as_str(), &operator, "notes.page.create", "book:12/chapter:3").unwrap();
    assert_eq!(verified.capability(), Capability::Verify);
    assert_eq!(verified.admission(GENERATION, NOW), Err(TicketRefusal::VerifyOnly));
    assert_eq!(verify(original.as_str(), &browser, "notes.page.create", "book:12/chapter:3"), Err(TicketRefusal::Invalid));
    assert_eq!(verify(original.as_str(), &operator, "other.type", "book:12/chapter:3"), Err(TicketRefusal::TypeMismatch));
    assert_eq!(verify(original.as_str(), &operator, "notes.page.create", "other"), Err(TicketRefusal::ScopeMismatch));
    let swapped = format!("ccr1{}", &original.as_str()[4..]);
    assert_eq!(verify(&swapped, &operator, "notes.page.create", "book:12/chapter:3"), Err(TicketRefusal::Invalid));
    let foreign = Security::derive_uncovered(&"ab".repeat(32)).unwrap();
    let foreign_ticket = foreign.creation_ticket(&operator, &identity(NOW + 1), Capability::Deliver);
    assert_eq!(verify(foreign_ticket.as_str(), &operator, "notes.page.create", "book:12/chapter:3"), Err(TicketRefusal::ForeignInstallation));
    for (ticket, refusal) in [
        ("cco2.e30.AA", TicketRefusal::UnsupportedVersion),
        ("ccr10.e30.AA", TicketRefusal::UnsupportedVersion),
        ("cco.e30.AA", TicketRefusal::Malformed),
        ("cco1.e30", TicketRefusal::Malformed),
        ("", TicketRefusal::Malformed),
    ] {
        assert_eq!(verify(ticket, &operator, "notes.page.create", "book:12/chapter:3"), Err(refusal), "{ticket}");
        assert!(refusal.code().starts_with("TICKET_"));
    }
    assert_eq!(verify(&"x".repeat(769), &operator, "a", "b"), Err(TicketRefusal::Malformed));
    assert!(TicketIdentity::new(GENERATION, OPERATION, "Notes", "s", 1).is_none());
    assert!(TicketIdentity::new(GENERATION, OPERATION, "notes", "s", 0).is_none());
    assert!(TicketIdentity::new(&GENERATION.to_uppercase(), OPERATION, "notes", "s", 1).is_none());

    // Fingerprints: stored version-1 digests only.
    let fields = page_fields();
    let intent = Intent::new(&fields).unwrap();
    let fingerprint = security.payload_fingerprint("notes.page.create", &intent).unwrap().hex();
    let matches = |version: i64, stored: &str| security.fingerprint_matches(version, stored, "notes.page.create", &intent);
    assert_eq!(matches(1, &fingerprint), Ok(true));
    assert_eq!(matches(1, &fingerprint.to_uppercase()), Ok(false));
    assert_eq!(matches(1, &format!("{}0", &fingerprint[..63])), Ok(false));
    assert_eq!(matches(2, &fingerprint), Err(FingerprintRefusal::UnsupportedVersion));
    assert_eq!(matches(2, "x"), Ok(false), "a malformed stored digest never matches, before the version");
    assert_eq!(security.payload_fingerprint("Bad", &intent), Err(FingerprintRefusal::OperationType));
}

#[test]
fn purposes_identities_and_key_interpretations_stay_separate() {
    let security = keys();
    let visitor = Visitor::new(VISITOR).unwrap();
    let session = ResolvedSession::fixture(VISITOR, VISITOR);
    let csrf = security.visitor_csrf_token(visitor).as_str().to_owned();
    let undo_browser = security.page_undo_owner(PageUndoOwner::Visitor(visitor)).unwrap().hex();
    let undo_session = security.page_undo_owner(PageUndoOwner::Session(&session)).unwrap().hex();
    let creation_browser = security.creation_owner_key(CreationOwner::Visitor(visitor)).unwrap();
    let creation_operator = security.creation_owner_key(CreationOwner::Operator(&session)).unwrap();
    let values = [&csrf, &undo_browser, &undo_session, &creation_browser.0, &creation_operator.0];
    for (i, a) in values.iter().enumerate() {
        for b in &values[i + 1..] {
            assert_ne!(a, b, "one identity, distinct purposes and kinds");
        }
    }
    // The pepper's text keys disabled CSRF and Page Undo; its decoded bytes
    // key HKDF. Neither interpretation reproduces the other's values.
    let decoded = pepper::decoded(PEPPER).unwrap();
    assert_eq!(lower(secrets::hmac_sha256(PEPPER.as_bytes(), VISITOR.as_bytes()).as_slice()), csrf);
    assert_ne!(lower(secrets::hmac_sha256(decoded.as_slice(), VISITOR.as_bytes()).as_slice()), csrf);
    let mut installation = [0u8; 16];
    secrets::hkdf_sha256(decoded.as_slice(), HKDF_SALT, INFO_INSTALLATION, &mut installation).unwrap();
    assert_eq!(lower(&installation), security.installation_id().hex());
    secrets::hkdf_sha256(PEPPER.as_bytes(), HKDF_SALT, INFO_INSTALLATION, &mut installation).unwrap();
    assert_ne!(lower(&installation), security.installation_id().hex());
    // The leading 0xff byte: the visitor-chosen disabled-mode derivation
    // over the owner message's own text never yields the owner key.
    let message = format!("[\"note-deletion-owner\",1,\"browser\",\"{VISITOR}\"]");
    let oracle = security.visitor_csrf_token(Visitor::new(&message).unwrap());
    assert_ne!(oracle.as_str(), undo_browser);
    let mut prefixed = vec![0xFF];
    prefixed.extend_from_slice(message.as_bytes());
    assert_eq!(lower(secrets::hmac_sha256(PEPPER.as_bytes(), &prefixed).as_slice()), undo_browser);
    // Original and recovery tickets differ only in prefix and MAC.
    let original = security.creation_ticket(&creation_operator, &identity(NOW + 1), Capability::Deliver);
    let recovery = security.creation_ticket(&creation_operator, &identity(NOW + 1), Capability::Verify);
    assert_eq!(original.as_str()[4..original.as_str().rfind('.').unwrap()], recovery.as_str()[4..recovery.as_str().rfind('.').unwrap()]);
    assert_ne!(original.as_str()[original.as_str().rfind('.').unwrap()..], recovery.as_str()[recovery.as_str().rfind('.').unwrap()..]);
    // A ticket names the application database's creation generation, never
    // the authentication generation or the native installation identity.
    let claims = security.verify_creation_ticket(original.as_str(), &creation_operator, "notes.page.create", "book:12/chapter:3").unwrap();
    assert_eq!(claims.generation(), GENERATION);
    // Operator ownership follows the username, not the session.
    let other_session = ResolvedSession::fixture(VISITOR, "another csrf secret");
    assert_eq!(security.creation_owner_key(CreationOwner::Operator(&other_session)).unwrap(), creation_operator);
    assert_ne!(security.page_undo_owner(PageUndoOwner::Session(&other_session)).unwrap().hex(), undo_session);
}

#[test]
fn canonical_text_forms_follow_javascript() {
    let stringify = |text: &str| {
        let mut out = Vec::new();
        canonical::json_string(text, &mut |b| out.extend_from_slice(b));
        String::from_utf8(out).unwrap()
    };
    assert_eq!(stringify("a\"b\\c"), r#""a\"b\\c""#);
    assert_eq!(stringify("\u{8}\u{c}\n\r\t\u{1}\u{1f}\u{7f}\u{2028}é"), "\"\\b\\f\\n\\r\\t\\u0001\\u001f\u{7f}\u{2028}é\"");
    for (value, text) in [
        (1.0, "1"),
        (100.0, "100"),
        (1e21, "1e+21"),
        (123456789012345680000.0, "123456789012345680000"),
        (0.000001, "0.000001"),
        (1e-7, "1e-7"),
        (1.5e-7, "1.5e-7"),
        (0.1, "0.1"),
        (-1.5, "-1.5"),
        (-0.0, "0"),
        (5e-324, "5e-324"),
        (1.7976931348623157e308, "1.7976931348623157e+308"),
    ] {
        assert_eq!(canonical::js_number(value), text);
    }
    fn claims(payload: &str) -> Decoded<'_> {
        canonical::ticket_claims(payload.as_bytes())
    }
    let head = format!("\"{0}\",\"{0}\",\"{0}\",\"t\",\"s\",1]", "a".repeat(32));
    assert!(matches!(claims(&format!("[1,{head}")), Decoded::Claims(_)));
    for version in ["2", "\"1\"", "{\"b\":1,\"a\":2}", "{\"0\":1,\"x\":2}", "\"\\u001f\"", "\"\\ud800\"", "\"\\b\"", "1e+21", "[]"] {
        assert_eq!(claims(&format!("[{version},{head}")), Decoded::UnsupportedVersion, "{version}");
    }
    for version in ["1.0", " 1", "-0", "1e21", "1E+21", "01", "{\"a\":1,\"a\":2}", "{\"x\":1,\"0\":2}", "\"\\u001F\"", "\"\\ud83d\\ude00\"", "\"\\/\"", "\"\\u0008\"", "1e400"] {
        assert_eq!(claims(&format!("[{version},{head}")), Decoded::Malformed, "{version}");
    }
    assert_eq!(canonical::ticket_claims(&[0x5b, 0xff, 0x5d]), Decoded::Malformed);
}

#[test]
fn diagnostics_reveal_no_secret_and_resources_are_bounded() {
    let security = keys();
    let visitor = Visitor::new(VISITOR).unwrap();
    let session = ResolvedSession::fixture(USERNAME, VISITOR);
    let owner = security.creation_owner_key(CreationOwner::Operator(&session)).unwrap();
    let undo = security.page_undo_owner(PageUndoOwner::Session(&session)).unwrap();
    let shown = format!(
        "{security:?} {:?} {visitor:?} {owner:?} {undo:?} {:?}",
        security.visitor_csrf_token(visitor),
        security.creation_ticket(&owner, &identity(1), Capability::Deliver)
    );
    for secret in [PEPPER, VISITOR, owner.as_str(), &undo.hex(), &lower(security.ticket.as_slice()), &lower(security.owner.as_slice())] {
        assert!(!shown.contains(secret), "{shown}");
    }
    assert!(shown.contains(expected::INSTALLATION), "the public installation identifier is shown");

    // Fixed-size keys; the longest ticket fits its stated bound exactly.
    assert_eq!(SECURITY_BYTES, std::mem::size_of::<Security<'static>>() as u64);
    let (kind, scope) = ("a".repeat(64), format!("0{}b", "/:._-a".repeat(33)));
    assert_eq!(scope.len(), 200);
    let longest = TicketIdentity::new(GENERATION, OPERATION, &kind, &scope, MAX_SAFE_INTEGER).unwrap();
    let ticket = security.creation_ticket(&owner, &longest, Capability::Verify);
    assert_eq!(ticket.as_str().len(), TICKET_TEXT_BYTES);
    assert_eq!(ticket.0.capacity(), TICKET_TEXT_BYTES, "no reallocation");
    assert!(security.verify_creation_ticket(ticket.as_str(), &owner, &kind, &scope).is_ok());

    // Content streams into the fingerprint: only a set's order is held.
    let large = "w".repeat(1 << 20);
    let fields = [("body", IntentValue::Text(&large))];
    let intent = Intent::new(&fields).unwrap();
    assert_eq!(intent.held_bytes(), 0);
    assert_eq!(intent.encoded_len(), (4 + 4 + 4 + 1 + 4 + large.len()) as u64);
    security.payload_fingerprint("notes.page.create", &intent).unwrap();
    let members = ["c", "a", "b"];
    let fields = [("tags", IntentValue::Set(&members)), ("ids", IntentValue::List(&members))];
    let intent = Intent::new(&fields).unwrap();
    assert_eq!(intent.held_bytes(), (3 * std::mem::size_of::<&str>()) as u64);
    let bytes = encoded(&intent);
    assert!(bytes.windows(3).any(|w| w == b"\0\0\x01") && bytes.ends_with(b"\0\0\0\x01c\0\0\0\x01a\0\0\0\x01b"), "a list keeps its order");

    // Owner identities follow the outgoing UTF-16 bound, nothing narrower.
    let owner_of = |identity: &str| security.creation_owner_key(CreationOwner::Visitor(Visitor::new(identity).unwrap())).is_some();
    assert!(owner_of(&"x".repeat(512)) && owner_of(&"é".repeat(512)) && owner_of(&"😀".repeat(256)));
    assert!(!owner_of(&"x".repeat(513)) && !owner_of(&"😀".repeat(257)));
    let long = "y".repeat(1 << 16);
    assert!(security.page_undo_owner(PageUndoOwner::Visitor(Visitor::new(&long).unwrap())).is_some(), "Page Undo identities are unbounded");
    assert!(pre_login_csrf().is_ok_and(|(secret, token)| pre_login_csrf_token(secret.expose()).unwrap() == token));
    assert!(Visitor::mint().is_ok_and(|secret| secret.expose().len() == 43));
}

/// The values of one installation's pepper that no transition may change,
/// beside the operator's continuity.
fn stable(security: &Security<'_>) -> Vec<String> {
    let visitor = Visitor::new(VISITOR).unwrap();
    let browser = security.creation_owner_key(CreationOwner::Visitor(visitor)).unwrap();
    let fields = page_fields();
    vec![
        security.installation_id().hex(),
        security.visitor_csrf_token(visitor).as_str().to_owned(),
        security.page_undo_owner(PageUndoOwner::Visitor(visitor)).unwrap().hex(),
        browser.as_str().to_owned(),
        security.creation_ticket(&browser, &identity(NOW + 1), Capability::Deliver).as_str().to_owned(),
        security.payload_fingerprint("notes.page.create", &Intent::new(&fields).unwrap()).unwrap().hex(),
    ]
}

#[test]
fn derivations_come_from_the_stored_pepper_and_survive_security_transitions() {
    let h = Harness::new(true);
    let authority = h.authority();
    let mut retaining = h.service(&authority, Settings::default());
    retaining.retain_output();
    let ledger = std::sync::Arc::clone(authority.ledger());
    let before = ledger.in_use(Resource::Authentication);
    let first = retaining.security().unwrap();
    // The keys own their reservation even while results are retained:
    // nothing of it passes to the output, where it could be released apart
    // from them (WP5-A receiver, NAA-WP5-C).
    assert!(retaining.take_output().is_none());
    let held = ledger.in_use(Resource::Authentication);
    assert_eq!(held.count, before.count + 1);
    assert!(held.bytes >= before.bytes + SECURITY_BYTES);
    let transient = retaining.security().unwrap();
    assert_eq!(ledger.in_use(Resource::Authentication).count, before.count + 2);
    drop(transient);
    assert_eq!(ledger.in_use(Resource::Authentication), held, "dropping the keys returns exactly their reservation");
    retaining.close().unwrap();
    let mut service = h.service(&authority, Settings::default());
    let baseline = stable(&first);
    assert_eq!(baseline, stable(&keys()), "the stored pepper's values");
    assert_fixture_pepper_vectors(&first);

    // Two sessions of one operator: per-session CSRF and Page Undo
    // ownership are isolated; creation ownership continues.
    let one = token(h.login(&mut service, USERNAME, PASSWORD));
    let two = token(h.login(&mut service, USERNAME, PASSWORD));
    let s1 = service.resolve_session(&one).unwrap().unwrap();
    let s2 = service.resolve_session(&two).unwrap().unwrap();
    let t1 = session_csrf_token(&s1).unwrap();
    assert!(verify_session_csrf(&s1, t1.as_str()) && !verify_session_csrf(&s2, t1.as_str()));
    let undo1 = first.page_undo_owner(PageUndoOwner::Session(&s1)).unwrap();
    assert_ne!(undo1, first.page_undo_owner(PageUndoOwner::Session(&s2)).unwrap());
    let operator = first.creation_owner_key(CreationOwner::Operator(&s1)).unwrap();
    assert_eq!(operator, first.creation_owner_key(CreationOwner::Operator(&s2)).unwrap());
    assert_eq!(operator.as_str(), expected::OPERATOR);

    // Global invalidation, password change, disablement and reenablement
    // under the same operator name: the pepper's values stay, the operator's
    // ownership continues, and revoked sessions resolve no longer.
    assert!(matches!(service.invalidate_sessions().unwrap(), Completion::Invalidated));
    assert!(service.resolve_session(&one).unwrap().is_none());
    assert_eq!(stable(&service.security().unwrap()), baseline);
    h.at(T0 + 1000);
    let current = token(h.login(&mut service, USERNAME, PASSWORD));
    let initiating = service.resolve_session(&current).unwrap().unwrap().session;
    let new = "an entirely new passphrase";
    let begun = service.begin_password_change(&initiating, text(PASSWORD), text(new), text(new));
    assert!(matches!(run(&mut service, begun), Completion::PasswordChanged));
    assert_eq!(stable(&service.security().unwrap()), baseline);
    h.at(T0 + 2000);
    let current = token(h.login(&mut service, USERNAME, new));
    let initiating = service.resolve_session(&current).unwrap().unwrap().session;
    let begun = service.begin_disable(&initiating, text(USERNAME), text(new));
    assert!(matches!(run(&mut service, begun), Completion::Disabled));
    let disabled = service.security().unwrap();
    assert_eq!(stable(&disabled), baseline, "disabled mode keeps the visitor's values");
    let begun = service.begin_enable(text(USERNAME), text(PASSWORD), text(PASSWORD));
    assert!(matches!(run(&mut service, begun), Completion::Enabled));
    h.at(T0 + 3000);
    let again = token(h.login(&mut service, USERNAME, PASSWORD));
    let resolved = service.resolve_session(&again).unwrap().unwrap();
    let enabled = service.security().unwrap();
    assert_eq!(stable(&enabled), baseline);
    assert_eq!(enabled.creation_owner_key(CreationOwner::Operator(&resolved)).unwrap(), operator, "operator continuity");
    assert!(!verify_session_csrf(&resolved, t1.as_str()), "a former session's token is not the new session's");
    drop((first, disabled, enabled));
    service.close().unwrap();
    settle(authority);
}

/// UTF-16 code units of the reference as text.
fn units(value: &serde_json::Value) -> String {
    let units: Vec<u16> = value.as_array().expect("units").iter().map(|u| u.as_u64().expect("unit") as u16).collect();
    String::from_utf16(&units).expect("well-formed reference text")
}

fn string(value: &serde_json::Value) -> &str {
    value.as_str().expect("a string")
}

/// A reference intent value in its native form; `None` where the outgoing
/// form has no native counterpart (never the case for the reference's
/// fields, each of which the outgoing encoder either accepts or refuses).
enum Owned {
    Absent,
    Text(String),
    Integer(i64),
    Boolean(bool),
    List(Vec<String>),
    Set(Vec<String>),
    Sentinel(String),
    Sha256(String),
}

fn owned(value: &serde_json::Value) -> Option<Owned> {
    use serde_json::Value;
    let strings = |v: &Value| v.as_array()?.iter().map(|s| s.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>();
    Some(match value {
        Value::Null => Owned::Absent,
        Value::String(s) => Owned::Text(s.clone()),
        Value::Bool(b) => Owned::Boolean(*b),
        Value::Number(n) => Owned::Integer(n.as_i64()?),
        Value::Object(map) if map.len() == 1 => {
            let (key, inner) = map.iter().next()?;
            match key.as_str() {
                "list" => Owned::List(strings(inner)?),
                "set" => Owned::Set(strings(inner)?),
                "sentinel" => Owned::Sentinel(inner.as_str()?.to_owned()),
                "sha256" => Owned::Sha256(inner.as_str()?.to_owned()),
                _ => return None,
            }
        }
        _ => return None,
    })
}

#[test]
#[ignore = "reads the outgoing Node.js reference through CREATORCRATE_SECURITY_REFERENCE"]
fn differential() {
    let path = std::env::var("CREATORCRATE_SECURITY_REFERENCE").expect("CREATORCRATE_SECURITY_REFERENCE names reference.json");
    let reference: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let section = |name: &str| reference[name].as_array().unwrap_or_else(|| panic!("{name}")).clone();
    let now = reference["now"].as_i64().unwrap();
    let generation = string(&reference["generation"]).to_owned();
    let mut checked = std::collections::BTreeMap::<&str, usize>::new();
    let mut count = |name: &'static str| *checked.entry(name).or_default() += 1;
    // Outgoing errors (a thrown exception) met by a native refusal.
    let mut refused_where_node_throws = 0;
    // Outgoing kinds or forms that have no native counterpart.
    let mut unrepresentable = 0;
    let peppers: Vec<String> = reference["peppers"].as_array().unwrap().iter().map(|p| string(p).to_owned()).collect();
    let keys: Vec<Security<'static>> = peppers.iter().map(|p| Security::derive_uncovered(p).unwrap()).collect();
    let of = |pepper: &serde_json::Value| &keys[peppers.iter().position(|p| p == string(pepper)).unwrap()];
    for (pepper, security) in peppers.iter().zip(&keys) {
        assert_eq!(security.installation_id().hex(), string(&reference["installation"][pepper]));
        count("installation");
    }

    for c in section("csrf") {
        let secret = units(&c["secret"]);
        assert_eq!(pre_login_csrf_token(&secret).unwrap().as_str(), string(&c["token"]));
        assert_eq!(session_csrf_token(&ResolvedSession::fixture(USERNAME, &secret)).unwrap().as_str(), string(&c["token"]));
        count("csrf");
    }
    for c in section("csrfVerify") {
        let (secret, submitted) = (units(&c["secret"]), units(&c["submitted"]));
        let native = verify_pre_login_csrf(&submitted, &secret);
        assert_eq!(native, verify_session_csrf(&ResolvedSession::fixture(USERNAME, &secret), &submitted));
        match &c["result"] {
            serde_json::Value::Bool(expected) => assert_eq!(native, *expected, "{secret:?} {submitted:?}"),
            other => {
                assert_eq!(other, "throws");
                assert!(!native);
                refused_where_node_throws += 1;
            }
        }
        count("csrfVerify");
    }
    for c in section("sessionIds") {
        assert_eq!(secrets::session_id(&units(&c["token"]), string(&c["secret"])), string(&c["id"]));
        count("sessionIds");
    }
    for c in section("disabled") {
        let visitor = units(&c["visitor"]);
        assert_eq!(of(&c["pepper"]).visitor_csrf_token(Visitor::new(&visitor).unwrap()).as_str(), string(&c["token"]));
        count("disabled");
    }
    for c in section("disabledVerify") {
        let (visitor, submitted) = (units(&c["visitor"]), units(&c["submitted"]));
        let native = of(&c["pepper"]).verify_visitor_csrf(Visitor::new(&visitor).unwrap(), &submitted);
        match string(&c["result"]) {
            "next" => assert!(native),
            "403" => assert!(!native),
            other => {
                assert_eq!(other, "throws");
                assert!(!native);
                refused_where_node_throws += 1;
            }
        }
        count("disabledVerify");
    }
    for c in section("undoOwners") {
        let security = of(&c["pepper"]);
        let identity = units(&c["identity"]);
        let session = ResolvedSession::fixture(USERNAME, &identity);
        let native = match string(&c["kind"]) {
            "session" => security.page_undo_owner(PageUndoOwner::Session(&session)),
            "browser" => Visitor::new(&identity).and_then(|v| security.page_undo_owner(PageUndoOwner::Visitor(v))),
            _ => {
                assert_eq!(c["key"], "throws");
                unrepresentable += 1;
                continue;
            }
        };
        match string(&c["key"]) {
            "throws" => {
                assert!(native.is_none());
                refused_where_node_throws += 1;
            }
            key => assert_eq!(native.unwrap().hex(), key),
        }
        count("undoOwners");
    }
    let visitor = Visitor::new(VISITOR).unwrap();
    let session = ResolvedSession::fixture(USERNAME, VISITOR);
    let undo_owner = |security: &Security<'_>, key: &str| {
        [PageUndoOwner::Session(&session), PageUndoOwner::Visitor(visitor)]
            .into_iter()
            .map(|owner| security.page_undo_owner(owner).unwrap())
            .find(|owner| owner.hex() == key)
            .expect("a reference owner the fixture derives")
    };
    for c in section("undoTokens") {
        let security = of(&c["pepper"]);
        let owner = undo_owner(security, string(&c["ownerKey"]));
        let receipt = PageUndoReceipt::new(string(&c["deletionId"]), string(&c["ownerKey"]), c["noteId"].as_i64().unwrap(), c["expiresAt"].as_i64().unwrap()).unwrap();
        assert_eq!(security.page_undo_token(&owner, &receipt).unwrap().hex(), string(&c["token"]));
        count("undoTokens");
    }
    for c in section("undoVerify") {
        let security = of(&c["pepper"]);
        let owner = undo_owner(security, string(&c["ownerKey"]));
        let receipt = PageUndoReceipt::new(string(&c["deletionId"]), string(&c["receiptOwner"]), c["noteId"].as_i64().unwrap(), c["expiresAt"].as_i64().unwrap()).unwrap();
        let native = security.verify_page_undo_token(&owner, &receipt, string(&c["submitted"]));
        match string(&c["result"]) {
            "accepted" => assert_eq!(native, Ok(())),
            refused => {
                assert_eq!(refused, "UNDO_UNAVAILABLE");
                assert!(native.is_err());
            }
        }
        count("undoVerify");
    }
    for c in section("creationOwners") {
        let security = of(&c["pepper"]);
        let identity = units(&c["identity"]);
        let session = ResolvedSession::fixture(&identity, VISITOR);
        let native = match string(&c["kind"]) {
            "operator" => security.creation_owner_key(CreationOwner::Operator(&session)),
            "browser" => Visitor::new(&identity).and_then(|v| security.creation_owner_key(CreationOwner::Visitor(v))),
            _ => {
                assert_eq!(c["key"], "throws");
                unrepresentable += 1;
                continue;
            }
        };
        match string(&c["key"]) {
            "throws" => {
                assert!(native.is_none());
                refused_where_node_throws += 1;
            }
            key => assert_eq!(native.unwrap().as_str(), key),
        }
        count("creationOwners");
    }
    let operator_session = ResolvedSession::fixture("operator.one", VISITOR);
    let creation_owner = |security: &Security<'_>, key: &str| {
        [CreationOwner::Operator(&operator_session), CreationOwner::Visitor(visitor)]
            .into_iter()
            .map(|owner| security.creation_owner_key(owner).unwrap())
            .find(|owner| owner.as_str() == key)
            .expect("a reference owner the fixture derives")
    };
    for c in section("tickets") {
        let security = of(&c["pepper"]);
        let owner = creation_owner(security, string(&c["ownerKey"]));
        let row = &c["row"];
        let identity = TicketIdentity::new(
            string(&row["generation"]),
            string(&row["operationId"]),
            string(&row["operationType"]),
            string(&row["targetScope"]),
            row["admissionDeadline"].as_i64().unwrap(),
        )
        .unwrap();
        assert_eq!(security.creation_ticket(&owner, &identity, Capability::Deliver).as_str(), string(&c["original"]));
        assert_eq!(security.creation_ticket(&owner, &identity, Capability::Verify).as_str(), string(&c["recovery"]));
        count("tickets");
    }
    for c in section("ticketVerify") {
        let security = of(&c["pepper"]);
        let owner = creation_owner(security, string(&c["ownerKey"]));
        let ticket = units(&c["ticket"]);
        let mut native = security.verify_creation_ticket(&ticket, &owner, string(&c["operationType"]), string(&c["targetScope"]));
        if string(&c["purpose"]) == "admit" {
            native = native.and_then(|claims| claims.admission(&generation, now).map(|()| claims));
        }
        let result = &c["result"];
        match native {
            Ok(claims) => {
                assert_eq!(result["ok"], true, "{ticket}: {result}");
                let node = &result["claims"];
                assert_eq!(node["version"], 1);
                assert_eq!(string(&node["installationId"]), security.installation_id().hex());
                assert_eq!(string(&node["generation"]), claims.generation());
                assert_eq!(string(&node["operationId"]), claims.operation_id());
                assert_eq!(string(&node["operationType"]), claims.operation_type());
                assert_eq!(string(&node["targetScope"]), claims.target_scope());
                assert_eq!(node["admissionDeadline"].as_i64().unwrap(), claims.admission_deadline());
                assert_eq!(string(&node["ownerKey"]), owner.as_str());
                let capability = if claims.capability() == Capability::Deliver { "deliver" } else { "verify" };
                assert_eq!(string(&node["capability"]), capability);
            }
            Err(refusal) => {
                assert_eq!(result["ok"], false, "{ticket}: {result}");
                assert_eq!(string(&result["code"]), refusal.code(), "{ticket}");
            }
        }
        count("ticketVerify");
    }
    let matches = section("fingerprintMatches");
    for c in section("fingerprints") {
        let security = of(&c["pepper"]);
        let Some(owned): Option<Vec<(String, Owned)>> =
            c["fields"].as_array().unwrap().iter().map(|f| Some((string(&f[0]).to_owned(), owned(&f[1])?))).collect()
        else {
            unrepresentable += 1;
            continue;
        };
        let members: Vec<Vec<&str>> = owned
            .iter()
            .map(|(_, value)| match value {
                Owned::List(m) | Owned::Set(m) => m.iter().map(String::as_str).collect(),
                _ => Vec::new(),
            })
            .collect();
        let fields: Vec<(&str, IntentValue<'_>)> = owned
            .iter()
            .zip(&members)
            .map(|((name, value), members)| {
                let value = match value {
                    Owned::Absent => IntentValue::Absent,
                    Owned::Text(t) => IntentValue::Text(t),
                    Owned::Integer(i) => IntentValue::Integer(*i),
                    Owned::Boolean(b) => IntentValue::Boolean(*b),
                    Owned::List(_) => IntentValue::List(members),
                    Owned::Set(_) => IntentValue::Set(members),
                    Owned::Sentinel(s) => IntentValue::Sentinel(s),
                    Owned::Sha256(s) => IntentValue::Sha256(s),
                };
                (name.as_str(), value)
            })
            .collect();
        let intent = Intent::new(&fields);
        match (&intent, string(&c["canonical"])) {
            (Err(_), "throws") => refused_where_node_throws += 1,
            (Ok(intent), canonical) => assert_eq!(lower(&encoded(intent)), canonical),
            (Err(refusal), canonical) => panic!("{refusal:?} where the outgoing encoder gives {}", &canonical[..canonical.len().min(80)]),
        }
        let operation_type = string(&c["operationType"]);
        let fingerprint = intent.as_ref().ok().map(|intent| security.payload_fingerprint(operation_type, intent));
        match (fingerprint, string(&c["fingerprint"])) {
            (None | Some(Err(_)), "throws") => {}
            (Some(Ok(native)), expected) => assert_eq!(native.hex(), expected),
            (other, expected) => panic!("{other:?} where the outgoing service gives {expected}"),
        }
        count("fingerprints");
        for m in &matches {
            if m["pepper"] != c["pepper"] || m["operationType"] != c["operationType"] || m["fields"] != c["fields"] {
                continue;
            }
            let intent = intent.as_ref().expect("matched only where computed");
            let native = security.fingerprint_matches(m["version"].as_i64().unwrap(), string(&m["stored"]), operation_type, intent);
            match &m["result"] {
                serde_json::Value::Bool(expected) => assert_eq!(native, Ok(*expected)),
                other => {
                    assert_eq!(other, "throws");
                    assert!(native.is_err());
                }
            }
            count("fingerprintMatches");
        }
    }
    for name in ["csrf", "csrfVerify", "sessionIds", "disabled", "disabledVerify", "undoOwners", "undoTokens", "undoVerify", "creationOwners", "tickets", "ticketVerify", "fingerprints", "fingerprintMatches"] {
        let expected = section(name).len();
        let seen = checked.get(name).copied().unwrap_or(0);
        assert!(seen > 0, "{name}: nothing checked");
        println!("{name}: checked {seen} of {expected}");
    }
    println!("node {}; native refusals where the outgoing module throws: {refused_where_node_throws}; outgoing-only forms: {unrepresentable}", string(&reference["node"]));
}

/// WP5-A receiver (NAA-WP5-C): the sets' sort workspace is sized, checked,
/// from the fields alone; an intent whose workspace exceeds what was
/// reserved is refused before anything is allocated, and one that fits
/// allocates exactly its workspace once.
#[test]
fn the_sort_workspace_is_reserved_before_an_intent_allocates() {
    let members = ["c", "a", "b"];
    let fields = [("tags", IntentValue::Set(&members)), ("title", IntentValue::Text("A"))];
    let workspace = Intent::sort_workspace(&fields).unwrap();
    assert_eq!(workspace, 3 * std::mem::size_of::<&str>() as u64);
    let (refused, charged) = crate::allocations::measure_charged(|| Intent::within(&fields, workspace - 1).map(|_| ()));
    assert_eq!(refused, Err(IntentRefusal::Workspace));
    assert_eq!(charged, 0, "refused before any allocation");
    let (intent, charged) = crate::allocations::measure_charged(|| Intent::within(&fields, workspace).unwrap());
    assert_eq!(intent.held_bytes(), workspace);
    assert!(charged >= workspace);
    // Unset fields need no workspace; the count is checked, never wrapped.
    assert_eq!(Intent::sort_workspace(&[("title", IntentValue::Text("A"))]), Some(0));
}
