//! A-D02 limitation B: the exclusive conversion's bounded pre-examination
//! establishes the installed credential's computation term before either
//! legacy file is materialized, so a valid historical credential whose
//! conversion fits its own installation-specific allocation is examined and
//! converted, while one beyond that allocation (limitation A) is refused
//! with that allocation's capacity. Every figure here is computed by the
//! production sizing paths; nothing is a fixture capacity.

use std::ffi::OsStr;

use super::super::{authority_octets, converted_facts, legacy, reserve, scan, scan_bytes};
use super::*;
use crate::authentication::allocation::installed_need;
use crate::authentication::conversion::Disposition;
use crate::authentication::credentials::{self, Cost, Inspection, encode, inspect};
use crate::authentication::handoff::{self, Affirmation, CONFIRMATIONS, Completed, HandoffError};
use crate::jobs::envelope::Envelope;

/// A salt for which the writer's cost credential's conversion reservation
/// exceeds the initial examination allocation but fits the installation's
/// own allocation.
const LIMITATION_B_SALT: usize = 3 * 512 * 1024;
const INITIAL_COMPUTATIONS: u64 = 21_486_553;

fn offline(fx: &Fixture) -> Result<Completed, HandoffError> {
    let installation = fx.establish();
    handoff::convert(&installation, Affirmation::confirmed(CONFIRMATIONS.map(OsStr::new)).unwrap(), &fx.database, NOW)
}

/// A genuine historical credential of the writer's cost with a salt of
/// `salt_bytes` bytes, its key derived from [`PASSWORD`] with scrypt `N`.
fn salted(salt_bytes: usize, log_n: u8) -> String {
    let salt: Vec<u8> = (0..salt_bytes).map(|i| (i % 251) as u8).collect();
    let mut key = [0u8; credentials::KEY_BYTES];
    scrypt::scrypt(PASSWORD.as_bytes(), &salt, &scrypt::Params::new(log_n, 8, 1).unwrap(), &mut key).unwrap();
    String::from(encode(Cost { n: 1 << log_n, r: 8, p: 1 }, &salt, &key).as_str())
}

/// `record` with `spaces` spaces before its closing brace: the same record.
fn padded(record: &str, spaces: usize) -> String {
    let at = record.rfind('}').unwrap();
    format!("{}{}{}", &record[..at], " ".repeat(spaces), &record[at..])
}

/// The sizing figures of `fx`'s legacy files, computed independently by the
/// production formulas.
#[derive(Debug)]
struct Figures {
    e: u64,
    k: u64,
    bound: u64,
    scan: u64,
    reserved: u64,
    /// The initial examination allocation's computation capacity.
    initial: u64,
    installed: u64,
    /// The installation's own allocation's computation capacity.
    own: u64,
}

fn figures(fx: &Fixture, password_hash: &str) -> Figures {
    let e = fs::metadata(fx.root.join(ENABLEMENT)).unwrap().len();
    let k = fs::metadata(fx.root.join(CREDENTIAL)).unwrap().len();
    let bound = authority_bound(k).unwrap();
    let known = InstallationFacts { sizes: Sizes { authority: bound, ..Sizes::default() }, installed: 0 };
    Figures {
        e,
        k,
        bound,
        scan: scan_bytes(e, k).unwrap(),
        reserved: reservation_bytes(e, k, bound).unwrap(),
        initial: Allocation::calculate(known, 1).unwrap().computations.total.bytes,
        installed: InstallationFacts::examined(Sizes::default(), Credential::Stored(password_hash)).installed,
        own: approved(true, password_hash, 1).1.computations.total.bytes,
    }
}

fn computations_of(allocation: &Allocation) -> u64 {
    allocation.computations.total.bytes
}

#[test]
fn limitation_b_a_supportable_historical_credential_is_examined_and_converted() {
    let password_hash = salted(LIMITATION_B_SALT, 14);
    let fx = Fixture::enabled(&password_hash);
    let before = fx.application_rows();
    let originals = originals(&fx, &[ENABLEMENT, CREDENTIAL]);
    let f = figures(&fx, &password_hash);
    assert_eq!(f.initial, INITIAL_COMPUTATIONS, "the initial examination allocation (installed: 0)");
    assert!(f.reserved > f.initial, "its examination demand exceeds the initial examination allocation");
    assert!(f.reserved <= f.own, "its conversion demand fits its own installation-specific allocation");

    // What the previous examination did first: the same reservation in the
    // initial allocation, refused there before anything was read.
    let known = InstallationFacts { sizes: Sizes { authority: f.bound, ..Sizes::default() }, installed: 0 };
    let initial = Arc::new(Ledger::new(Allocation::calculate(known, 1).unwrap().apply(Capacities::new([])), || {}));
    match reserve(&initial, f.reserved) {
        Err(error) => assert_eq!(
            error,
            ConversionError::Unsupported { resource: Resource::CredentialComputations, required: f.reserved, available: f.initial }
        ),
        Ok(_) => panic!("the initial examination allocation held it"),
    }

    // Installation exclusion holds through the pre-examination and the full
    // examination.
    let excluded = Rc::new(RefCell::new(Vec::new()));
    let (root, seen) = (fx.root.clone(), excluded.clone());
    stop::at_step("scan", move || {
        seen.borrow_mut().push(("scan", contended(&root)));
        let (root, seen) = (root.clone(), seen.clone());
        stop::at_step("examination", move || seen.borrow_mut().push(("examination", contended(&root))));
    });
    stop::observe_examination();
    let completed = offline(&fx).unwrap();
    let observed = stop::observed();
    assert_eq!(*excluded.borrow(), [("scan", true), ("examination", true)]);

    let exclusive = &completed.exclusive;
    assert_eq!(exclusive.disposition, Disposition::Converted);
    assert_converted(&fx, &exclusive.converted, &password_hash, &before, &originals);
    assert_eq!(Verifier::new(CredentialText::from_str(PASSWORD), &password_hash).verify(), Verified::Match, "the historical credential verifies");
    let accounting = exclusive.accounting.unwrap();
    assert_eq!(exclusive.converted.sizing.reserved, f.reserved);
    assert_eq!(accounting.scan, f.scan);
    assert_eq!(accounting.installed, Some(f.installed));
    assert_eq!(computations_of(&accounting.sizing), f.initial);
    assert_eq!(computations_of(&accounting.examination), f.own);
    assert_eq!(computations_of(&accounting.conversion), f.own);
    assert_eq!(accounting.conversion, approved(true, &password_hash, 1).1);

    // Each reservation was established before what it holds was read, and
    // the receiving one before the originating one was released.
    let steps: Vec<(&str, Vec<(u64, u64)>)> = observed.iter().map(|o| (o.step, o.held.clone())).collect();
    assert_eq!(
        steps,
        [
            ("scan", vec![(f.initial, f.scan)]),
            ("examination-received", vec![(f.initial, f.scan), (f.own, f.reserved)]),
            ("examination", vec![(f.initial, 0), (f.own, f.reserved)]),
            ("conversion-received", vec![(f.own, f.reserved), (f.own, f.reserved)]),
            ("conversion", vec![(f.own, 0), (f.own, f.reserved)]),
        ]
    );
    for ledger in observed.iter().flat_map(|o| &o.ledgers) {
        assert_eq!(ledger.in_use(Resource::CredentialComputations), Need::default(), "everything released once settled");
    }
    eprintln!(
        "LIMITATION-B {f:?} sizing_allocation={:?} examination_allocation={:?} conversion_allocation={:?} established={:?}",
        accounting.sizing.total_bytes(),
        accounting.examination.total_bytes(),
        accounting.conversion.total_bytes(),
        completed.established.total_bytes(),
    );
}

#[test]
fn limitation_a_holds_exactly_at_the_installations_own_allocation() {
    let password_hash = salted(LIMITATION_B_SALT, 14);
    let fx = Fixture::enabled(&password_hash);
    let f = figures(&fx, &password_hash);
    // Whitespace adds 4 bytes of reservation per enablement byte and 9 per
    // credential byte (4 of input, 5 of the bound of A), and nothing else.
    let gap = f.own - f.reserved;
    let enablement_spaces = (0..9).find(|b| (gap - 4 * b) % 9 == 0).unwrap();
    let credential_spaces = (gap - 4 * enablement_spaces) / 9;
    let (enablement, credential) = (enablement_record(true), credential_record(&password_hash));
    write_private(&fx.root.join(CREDENTIAL), padded(&credential, credential_spaces as usize).as_bytes());
    write_private(&fx.root.join(ENABLEMENT), padded(&enablement, enablement_spaces as usize + 1).as_bytes());
    let over = figures(&fx, &password_hash);
    assert_eq!(over.reserved, f.own + 4, "one byte beyond its own allocation");

    let before = snapshot(&fx.root);
    let standing = fx.standing();
    match offline(&fx) {
        Err(HandoffError::Conversion(error)) => assert_eq!(
            error,
            ConversionError::Unsupported { resource: Resource::CredentialComputations, required: f.own + 4, available: f.own }
        ),
        other => panic!("{:?}", other.err()),
    }
    assert_eq!(snapshot(&fx.root), before);
    assert_eq!(fx.standing(), standing);

    write_private(&fx.root.join(ENABLEMENT), padded(&enablement, enablement_spaces as usize).as_bytes());
    let exact = figures(&fx, &password_hash);
    assert_eq!(exact.reserved, f.own, "exactly its own allocation");
    let completed = offline(&fx).unwrap();
    let accounting = completed.exclusive.accounting.unwrap();
    assert_eq!((computations_of(&accounting.examination), computations_of(&accounting.conversion)), (f.own, f.own));
    assert_eq!(completed.exclusive.converted.sizing.reserved, f.own);
    assert!(matches!(fx.standing(), Standing::Established { .. }));
    eprintln!("BOUNDARY own={} exact={} over={} spaces E+{} K+{}", f.own, exact.reserved, over.reserved, enablement_spaces, credential_spaces);
}

#[test]
fn unvalidated_or_unusable_credential_parameters_never_enlarge_the_examination() {
    // The salt of the supportable credential; parameters that Node refuses,
    // or a record the full examination would refuse, establish no installed
    // term: the examination stays in the initial allocation and is refused
    // there, unread, as before the refinement.
    let salt = secrets::base64url(&(0..LIMITATION_B_SALT).map(|i| (i % 251) as u8).collect::<Vec<_>>()).replace('-', "+").replace('_', "/");
    let key = "ZGVyaXZlZGtleWRlcml2ZWRrZXk=";
    let usable = format!("scrypt$32768$8$1${salt}${key}");
    let cases = [
        ("maxmem", credential_record(&format!("scrypt$1048576$8$1${salt}${key}"))),
        ("beyond u32", credential_record(&format!("scrypt$99999999999999999999999$8$1${salt}${key}"))),
        ("extra member", padded(&credential_record(&usable), 0).replacen('{', "{\"extra\": 1, ", 1)),
        ("uppercase username", credential_record(&usable).replace(USERNAME, "Operator.One")),
        // D02-R1-N01: a number out of `serde_json`'s range despite its
        // negative exponent (10^349), in an earlier duplicate member.
        ("out of range despite e-1", credential_record(&usable).replacen('{', &format!("{{\"username\": 1{}e-1, ", "0".repeat(350)), 1)),
    ];
    for (case, record) in cases {
        let fx = Fixture::enabled(&hash(PASSWORD));
        write_private(&fx.root.join(CREDENTIAL), record.as_bytes());
        let installation = fx.establish();
        let sized = legacy::open(&installation.root).unwrap();
        let established = scan::scan(&sized).unwrap();
        drop((sized, installation));
        assert!(established.is_none_or(|established| established.installed == 0), "{case}: {established:?}");
        let k = record.len() as u64;
        let e = enablement_record(true).len() as u64;
        let bound = authority_bound(k).unwrap();
        let known = InstallationFacts { sizes: Sizes { authority: bound, ..Sizes::default() }, installed: 0 };
        let before = snapshot(&fx.root);
        match offline(&fx) {
            Err(HandoffError::Conversion(error)) => assert_eq!(
                error,
                ConversionError::Unsupported {
                    resource: Resource::CredentialComputations,
                    required: reservation_bytes(e, k, bound).unwrap(),
                    available: Allocation::calculate(known, 1).unwrap().computations.total.bytes,
                },
                "{case}"
            ),
            other => panic!("{case}: {:?}", other.err()),
        }
        assert_eq!(snapshot(&fx.root), before, "{case}");
    }
    // The same usable credential in a record the full examination accepts
    // establishes its (larger) term.
    let fx = Fixture::enabled(&usable);
    let installation = fx.establish();
    let established = scan::scan(&legacy::open(&installation.root).unwrap()).unwrap().unwrap();
    assert_eq!(established.installed, InstallationFacts::examined(Sizes::default(), Credential::Stored(&usable)).installed);
    assert!(established.installed > INITIAL_COMPUTATIONS);
}

#[test]
fn malformed_and_unsupported_credentials_are_refused_as_before() {
    let refused = |record: String| {
        let fx = Fixture::enabled(&hash(PASSWORD));
        // Larger than the standing inspection reads: only the examination
        // decides.
        write_private(&fx.root.join(CREDENTIAL), padded(&record, 20_000).as_bytes());
        let before = snapshot(&fx.root);
        let standing = fx.standing();
        let error = match offline(&fx) {
            Err(HandoffError::Conversion(error)) => error,
            other => panic!("{:?}", other.err()),
        };
        assert_eq!(snapshot(&fx.root), before);
        assert_eq!(fx.standing(), standing);
        error
    };
    let malformed = ConversionError::Source(SourceDefect::Malformed(LegacyFile::Credential));
    let unsupported = ConversionError::Source(SourceDefect::UnsupportedCredential);
    assert_eq!(refused(credential_record("scrypt$16384$8$1$c2FsdA==$")), malformed, "an empty key field");
    assert_eq!(refused(credential_record("scrypt$16384$8$1$c2FsdA==$a2V5$extra")), malformed, "seven fields");
    assert_eq!(refused(credential_record("scrypt$016384$8$1$c2FsdA==$a2V5")), malformed, "a leading zero");
    assert_eq!(refused(credential_record("scrypt$16384$8$1$c2FsdA==$a2V5").replacen('}', ",}", 1)), malformed, "a trailing comma");
    assert_eq!(refused(credential_record("scrypt$16384$8$1$c2FsdA==$====")), unsupported, "a key decoding to nothing");
    assert_eq!(refused(credential_record("scrypt$3$8$1$c2FsdA==$a2V5")), unsupported, "N not a power of two");
    assert_eq!(refused(credential_record("scrypt$65536$8$1$c2FsdA==$a2V5")), unsupported, "beyond Node's maxmem");
}

#[test]
fn a_refused_reservation_at_any_step_releases_what_was_held() {
    let password_hash = salted(LIMITATION_B_SALT, 14);
    let fx = Fixture::enabled(&password_hash);
    let before = snapshot(&fx.root);
    let standing = fx.standing();
    for (step, observed_steps) in [
        ("scan", vec![]),
        ("examination", vec!["scan"]),
        ("conversion", vec!["scan", "examination-received", "examination"]),
    ] {
        stop::refuse_reservation(step);
        stop::observe_examination();
        match offline(&fx) {
            Err(HandoffError::Conversion(error)) => assert_eq!(error, ConversionError::InUse(Resource::CredentialComputations), "{step}"),
            other => panic!("{step}: {:?}", other.err()),
        }
        let observed = stop::observed();
        assert_eq!(observed.iter().map(|o| o.step).collect::<Vec<_>>(), observed_steps, "{step}");
        for ledger in observed.iter().flat_map(|o| &o.ledgers) {
            assert_eq!(ledger.in_use(Resource::CredentialComputations), Need::default(), "{step}: released on refusal");
        }
        assert_eq!(snapshot(&fx.root), before, "{step}");
        assert_eq!(fx.standing(), standing, "{step}");
    }
    assert_eq!(offline(&fx).unwrap().exclusive.disposition, Disposition::Converted);
}

#[test]
fn files_changed_after_the_pre_examination_are_refused() {
    for (name, object) in [(CREDENTIAL, SourceObject::Credential), (ENABLEMENT, SourceObject::Enablement)] {
        let password_hash = salted(LIMITATION_B_SALT, 14);
        let fx = Fixture::enabled(&password_hash);
        let path = fx.root.join(name);
        let original = fs::read(&path).unwrap();
        let mut changed = original.clone();
        // The same size and still a valid record: one character of the salt,
        // or of the session secret, changed to another of its alphabet.
        let at = match name {
            CREDENTIAL => original.iter().position(|&b| b == b'$').unwrap() + "$16384$8$1$".len() + 1,
            _ => String::from_utf8(original.clone()).unwrap().find(SECRET).unwrap(),
        };
        changed[at] = if changed[at] == b'b' { b'c' } else { b'b' };
        let target = path.clone();
        stop::at_step("examination", move || fs::write(&target, &changed).unwrap());
        let standing = fx.standing();
        match offline(&fx) {
            Err(HandoffError::Conversion(error)) => assert_eq!(error, ConversionError::Source(SourceDefect::Changed(object)), "{name}"),
            other => panic!("{name}: {:?}", other.err()),
        }
        assert_eq!(fx.standing(), standing, "{name}: nothing published");
        assert!(!fx.root.join(RETIRED).exists(), "{name}: nothing retired");
        fs::write(&path, &original).unwrap();
        assert_eq!(offline(&fx).unwrap().exclusive.disposition, Disposition::Converted, "{name}");
    }
}

#[test]
fn the_pre_examination_holds_one_bounded_buffer_within_its_reservation() {
    for (case, password_hash) in [("writer", hash(PASSWORD)), ("limitation B", salted(LIMITATION_B_SALT, 14))] {
        let fx = Fixture::enabled(&password_hash);
        let f = figures(&fx, &password_hash);
        let installation = fx.establish();
        let sized = legacy::open(&installation.root).unwrap();
        let (established, peak, _) = crate::allocations::measure(|| scan::scan(&sized));
        let established = established.unwrap().unwrap();
        drop(sized);
        let chunk = scan::CHUNK as u64;
        let (e, k) = (f.e.min(chunk), f.k.min(chunk));
        let share = 4 * (e + k) + 5 * authority_bound(k).unwrap() + FIXED_BYTES;
        assert!(peak <= share, "{case}: pre-examination peak {peak} within its Rust share {share}");
        assert_eq!(established.installed, f.installed, "{case}");
        // The full examination, measured as a whole (pre-examination, full
        // reading and parsing, the transfers), within the conversion
        // reservation's Rust share.
        let (examined, whole, _) = crate::allocations::measure(|| installation.examine_exclusively(&fx.sources(), Envelope::detect()).map(|_| ()));
        examined.unwrap();
        let rust_share = 4 * (f.e + f.k) + 5 * f.bound + FIXED_BYTES;
        assert!(whole <= rust_share, "{case}: examination peak {whole} within {rust_share}");
        eprintln!("MEASURED {case}: E={} K={} scan_reserved={} scan_peak={peak} scan_rust_share={share} examination_peak={whole} examination_rust_share={rust_share} reserved={}", f.e, f.k, f.scan, f.reserved);
    }
}

#[test]
fn the_pre_examination_formula_is_bounded_and_checked() {
    let chunk = scan::CHUNK as u64;
    let largest = reservation_bytes(chunk, chunk, authority_bound(chunk).unwrap()).unwrap();
    assert_eq!(scan_bytes(u64::MAX, u64::MAX), Some(largest), "never beyond one buffer of each file");
    assert_eq!(scan_bytes(0, 0), reservation_bytes(0, 0, authority_bound(0).unwrap()));
    for (e, k) in [(0, 0), (1, 1), (200, 300), (chunk, chunk), (chunk + 1, 3 * chunk), (u64::MAX / 16, 2_097_303)] {
        let scan = scan_bytes(e, k).unwrap();
        if let Some(full) = authority_bound(k).and_then(|bound| reservation_bytes(e, k, bound)) {
            assert!(scan <= full, "{e} {k}");
        }
        assert!(scan <= largest);
    }
    // It fits the initial allocation of every authority, however small.
    let empty = InstallationFacts { sizes: Sizes::default(), installed: 0 };
    assert!(largest <= Allocation::calculate(empty, 1).unwrap().computations.total.bytes);
}

/// Every pre-examination agrees with the full examination of the same
/// bytes: what it establishes is what the full examination finds, and it
/// establishes every accepted record of these forms; the stricter readings
/// are only extreme numbers and deep nesting.
#[test]
fn the_pre_examination_agrees_with_the_full_examination() {
    let writer = hash(PASSWORD);
    let unusual = format!("scrypt$16384$8$1$é\u{13d}ab\u{1F600}cd==ef${}", writer.rsplit('$').next().unwrap());
    let escaped_unusual = unusual.replace('é', "\\u00e9").replace('\u{1F600}', "\\ud83d\\ude00");
    let enabled = enablement_record(true);
    let disabled = enablement_record(false);
    let compact = |hash: &str| format!("{{\"username\":\"{USERNAME}\",\"passwordHash\":\"{hash}\"}}");
    // (case, enablement, credential, whether the pre-examination must
    // establish it).
    let cases: Vec<(&str, String, Option<String>, bool)> = vec![
        ("writer form", enabled.clone(), Some(credential_record(&writer)), true),
        ("compact", enabled.clone(), Some(compact(&writer)), true),
        ("escaped names", enabled.replace("\"enabled\"", "\"\\u0065nabled\""), Some(compact(&writer).replace("username", "\\u0075sername").replace("passwordHash", "password\\u0048ash")), true),
        ("escaped separators", enabled.clone(), Some(compact(&writer.replace('$', "\\u0024"))), true),
        ("unusual salt", enabled.clone(), Some(compact(&unusual)), true),
        ("escaped unusual salt", enabled.clone(), Some(compact(&escaped_unusual)), true),
        (
            "earlier duplicates",
            enabled.replacen('{', "{\"enabled\": [1, {\"a\": null, \"b\": [true, -0.5e-3]}], \"csrfPepper\": 7, ", 1),
            Some(format!("{{\"passwordHash\": 1e300, \"username\": null, \"username\": \"{USERNAME}\", \"passwordHash\": \"{writer}\", \"username\": {{\"x\": \"y\"}}, \"username\": \"{USERNAME}\"}}")),
            true,
        ),
        ("disabled with credential", disabled.clone(), Some(credential_record(&writer)), true),
        ("disabled without credential", disabled.clone(), None, true),
        ("enabled without credential", enabled.clone(), None, true),
        ("empty key", enabled.clone(), Some(compact("scrypt$16384$8$1$c2FsdA==$====")), true),
        ("refused parameters", enabled.clone(), Some(compact("scrypt$65536$8$1$c2FsdA==$a2V5")), true),
        ("extra member", enabled.clone(), Some(compact(&writer).replacen('{', "{\"x\":1,", 1)), false),
        ("missing member", enabled.clone(), Some(format!("{{\"passwordHash\":\"{writer}\"}}")), false),
        ("trailing comma", enabled.clone(), Some(compact(&writer).replacen('}', ",}", 1)), false),
        ("lone surrogate", enabled.clone(), Some(compact(&writer.replacen('$', "\\ud800$", 4))), false),
        ("unpaired low surrogate", enabled.clone(), Some(compact(&writer.replacen('$', "\\udc00$", 4))), false),
        ("control character", enabled.clone(), Some(compact(&writer.replacen('$', "\t$", 4))), false),
        ("byte order mark", enabled.clone(), Some(format!("\u{feff}{}", compact(&writer))), false),
        ("second value", enabled.clone(), Some(format!("{} {{}}", compact(&writer))), false),
        ("string enabled", enabled.replace("true", "\"true\""), Some(compact(&writer)), false),
        ("short pepper", enabled.replace(PEPPER, &PEPPER[1..]), Some(compact(&writer)), false),
        ("leading zero number", enabled.clone(), Some(compact(&writer).replacen('{', "{\"username\":01,", 1)), false),
        ("out of range number", enabled.clone(), Some(compact(&writer).replacen('{', "{\"username\":1e400,", 1)), false),
        // A negative exponent lowers a number's magnitude but never exempts it.
        ("out of range despite e-1", enabled.clone(), Some(compact(&writer).replacen('{', &format!("{{\"username\":1{}e-1,", "0".repeat(350)), 1)), false),
        ("in range after e-1", enabled.clone(), Some(compact(&writer).replacen('{', &format!("{{\"username\":1{}e-1,", "0".repeat(308)), 1)), true),
        ("underflowing", enabled.clone(), Some(compact(&writer).replacen('{', "{\"username\":-2.5e-400,", 1)), true),
    ];
    for (case, enablement, credential, establishes) in cases {
        let fx = Fixture::new();
        write_private(&fx.root.join(ENABLEMENT), enablement.as_bytes());
        if let Some(credential) = &credential {
            write_private(&fx.root.join(CREDENTIAL), credential.as_bytes());
        }
        let installation = fx.establish();
        let established = scan::scan(&legacy::open(&installation.root).unwrap()).unwrap();
        let examined = legacy::examine(legacy::open(&installation.root).unwrap());
        drop(installation);
        assert_eq!(established.is_some(), establishes, "{case}: {established:?}");
        let Some(established) = established else {
            assert!(examined.is_err(), "{case}: the full examination refuses it too");
            continue;
        };
        match examined {
            Ok(examined) => {
                let facts = converted_facts(&examined.authority, authority_octets(&examined.authority));
                assert_eq!((established.enabled, established.installed), (examined.authority.enabled, facts.installed), "{case}");
                assert_eq!(established.enablement, examined.enablement.sha256, "{case}");
                assert_eq!(established.credential, examined.credential.map(|file| file.sha256), "{case}");
            }
            Err(ConversionError::Source(SourceDefect::UnsupportedCredential | SourceDefect::MissingCredential)) => {
                assert_eq!(established.installed, 0, "{case}");
            }
            Err(other) => panic!("{case}: established, but refused as {other:?}"),
        }
    }
    // The stricter readings: a valid record the full examination accepts
    // that the pre-examination does not establish, examined as before.
    let deep = format!("{}1{}", "[".repeat(80), "]".repeat(80));
    for (case, extra) in [("1e308", "1e308".to_owned()), ("80 nested arrays", deep)] {
        let fx = Fixture::new();
        write_private(&fx.root.join(ENABLEMENT), enabled.as_bytes());
        write_private(&fx.root.join(CREDENTIAL), format!("{{\"username\":{extra},{}", &compact(&writer)[1..]).as_bytes());
        let installation = fx.establish();
        assert_eq!(scan::scan(&legacy::open(&installation.root).unwrap()).unwrap(), None, "{case}");
        assert!(legacy::examine(legacy::open(&installation.root).unwrap()).is_ok(), "{case}");
    }
}

/// The streaming inspection finds what [`inspect`] finds, and sizes the
/// installed term the same, for every form.
#[test]
fn the_streaming_inspection_is_the_inspection() {
    let writer = hash(PASSWORD);
    let key = writer.rsplit('$').next().unwrap().to_owned();
    let corpus = [
        String::new(),
        "scrypt".to_owned(),
        writer.clone(),
        format!("scrypt$16384$8$1$é\u{13d}ab\u{1F600}cd==ef${key}"),
        format!("scrypt$16384$8$1$AAAA$={key}"),
        format!("scrypt$16384$8$1$AA=A==$AB=="),
        format!("scrypt$16384$8$1$A$A"),
        format!("scrypt$16384$8$1$AB$A="),
        format!("scrypt$16384$8$1$====$===="),
        format!("scrypt$16384$8$1$\u{100}\u{13d}AAAA$AAAA\u{13d}"),
        format!("scrypt$0$8$1$AAAA${key}"),
        format!("scrypt$16384$8$1$$${key}"),
        format!("scrypt$16384$8$1$AAAA$"),
        format!("scrypt$16384$8$1$AAAA${key}$"),
        format!("Scrypt$16384$8$1$AAAA${key}"),
        format!("scrypt$16384$08$1$AAAA${key}"),
        format!("scrypt$+16384$8$1$AAAA${key}"),
        format!("scrypt$99999999999999999999999$8$1$AAAA${key}"),
        format!("scrypt$4294967296$8$1$AAAA${key}"),
        format!("scrypt$32768$8$1$AAAA${key}"),
        format!("scrypt$65536$8$1$AAAA${key}"),
        format!("scrypt$2$1$1$AAAA${key}"),
        format!("scrypt$16$1$1073741823$AAAA${key}"),
        format!("scryptx$16384$8$1$AAAA${key}"),
        format!("scrypt$16384$8$1$AAAA${key}\u{0}"),
    ];
    for encoded in &corpus {
        let mut inspection = Inspection::default();
        inspection.push_str(encoded);
        let (inspected, length) = inspection.finish();
        assert_eq!((inspected, length), (inspect(encoded), encoded.len()), "{encoded:?}");
        assert_eq!(
            installed_need(inspected, length),
            InstallationFacts::examined(Sizes::default(), Credential::Stored(encoded)).installed,
            "{encoded:?}"
        );
    }
}
