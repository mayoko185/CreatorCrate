//! Focused tests of the approved allocation (NAA-WP3-F1): exact reproduction
//! of the approved reference examples in both computation configurations,
//! the formula written out independently of the implementation, the
//! encoding-dependent terms, checked arithmetic, the count configuration,
//! protected and kept headroom, the standing maintenance reservation,
//! transition entitlements and resource-aware computation selection.

use super::*;
use crate::authentication::computation::{WRITER_SAMPLE, verification_bound};
use crate::authentication::credentials::{Cost, CredentialText, Hasher, Inspected, encode, inspect};
use crate::authentication::service::{Credential, MAINTENANCE, OPERATION_BYTES, change_growth, enable_growth};
use crate::authentication::store::Sizes;
use crate::jobs::envelope::Envelope;

const PASSWORD: &str = "correct horse battery staple";
const R: u64 = 4_194_304;

fn utf8(authority: u64, session: u64, operator: u64) -> Sizes {
    Sizes { authority, session, utf16: false, operator }
}

fn writer_credential() -> String {
    String::from(Hasher::new(CredentialText::from_str(PASSWORD)).hash().unwrap().as_str())
}

/// The approved operation record O (L4-WP3-D06, amending NAA-WP3-F1's 1,376
/// bytes: the ledger's twelfth dimension widens the record's five embedded
/// reservations by 16 bytes each).
const O: u64 = 1_456;

/// The approved formula as the governing record states it, independently of
/// the implementation's terms: Authentication, settlement and one
/// computation's bytes for A, S_c, G_max and K_max.
fn approved(a: u64, s_c: u64, g_max: u64, k_max: u64) -> (u64, u64, u64) {
    approved_with(O, a, s_c, g_max, k_max)
}

/// [`approved`] for an operation record of `o` bytes, so that a figure
/// established before L4-WP3-D06 (O = 1,376) stays checkable as it was.
fn approved_with(o: u64, a: u64, s_c: u64, g_max: u64, k_max: u64) -> (u64, u64, u64) {
    let a_c = a + g_max;
    let covered = 4 * a_c + 2 * s_c;
    let standing = 131_072 + 2_359_296 + 5 * a + (64 + o);
    let p_max = 14 * 102_380 + 8 * 16_384 + 16_432 + 300 + o + covered;
    let authentication = standing + 5 * g_max + p_max + 9 * (16_384 + covered) + 4 * (covered + 4_096 + o) + 8_192;
    (authentication, 16 * covered + 512, k_max + R)
}

#[test]
fn the_contract_constants_are_the_approved_ones() {
    assert_eq!(OPERATION_BYTES, O, "O");
    assert_eq!(MAINTENANCE[0].1, Need::new(1, 64 + O), "the standing maintenance Authentication reservation: 1,520 bytes");
    assert_eq!(MAINTENANCE[0].1.bytes, 1_520);
    assert_eq!(MAINTENANCE[1].1, Need::new(1, 512), "the standing maintenance settlement reservation");
    assert_eq!((CREDENTIAL_UNITS, SHORT_UNITS, PROTECTED_UNITS, MAINTENANCE_UNITS, UNITS, KEPT_SETTLEMENTS), (10, 4, 2, 1, 17, 4));
    assert_eq!((TABLE_BYTES, CONNECTION_BYTES, PROCESS_BYTES), (131_072, 2_359_296, R));
    // The fixed tables the authority allocates for the approved counts fit
    // T beside the owner's (verified with the owner in its tests).
    assert!(super::super::service::AuthenticationAuthority::fixed_bytes(UNITS, UNITS) < TABLE_BYTES);
    // P_max's fixed component: 14 · 102,380 + 8 · 16,384 + 16,432 + 300 + O.
    assert_eq!(14 * BODY_UNITS as u64 + 8 * 16_384 + 16_432 + 300 + OPERATION_BYTES, 1_582_580);
    // The four short-operation allowances' fixed component: 4 · (4,096 + O).
    assert_eq!(SHORT_UNITS as u64 * (4_096 + OPERATION_BYTES), 22_208);
    // Each D06 term grows with O alone: one standing maintenance record, the
    // maximal credential parent's and four short operations', 6 × 80 bytes.
    assert_eq!(approved_with(O, 342, 320, 2_580, 0).0 - approved_with(1_376, 342, 320, 2_580, 0).0, 480);
    // Transition growth: the writer's credential (a change) and the
    // canonical username, credential and session secret (an enablement),
    // three bytes a character in UTF-16.
    let wide = Sizes { utf16: true, ..utf8(0, 0, 0) };
    assert_eq!((change_growth(utf8(0, 0, 0)), enable_growth(utf8(0, 0, 0))), (130, 258));
    assert_eq!((change_growth(wide), enable_growth(wide)), (390, 774));
}

#[test]
fn the_writer_sized_reference_allocation_is_reproduced_exactly() {
    let writer = writer_credential();
    assert_eq!(writer.len(), WRITER_SAMPLE.len());
    let sizes = utf8(342, 188, 12);
    let facts = InstallationFacts::examined(sizes, Credential::Stored(&writer));
    for credential in [Credential::Disabled, Credential::Writer, Credential::Stored("not a credential")] {
        let other = Allocation::calculate(InstallationFacts::examined(sizes, credential), 1).unwrap();
        assert_eq!(other, Allocation::calculate(facts, 1).unwrap(), "the writer's computation bounds {credential:?}");
    }
    let one = Allocation::calculate(facts, 1).unwrap();
    let t = one.terms;
    assert_eq!((t.authority, t.growth, t.cover, t.session, t.operation), (342, 2_580, 2_922, 320, 1_456));
    assert_eq!((t.standing, t.entitlements, t.maximal, t.ordinary, t.short), (2_493_598, 12_900, 1_594_908, 258_408, 71_520));
    assert_eq!((t.settlement, t.computation, t.per_computation), (12_328, 17_292_249, 21_486_553));
    assert_eq!(one.authentication, Capacity { total: Need::new(17, 4_439_526), protected: Need::new(2, 8_192) });
    assert_eq!(one.settlement, Capacity { total: Need::new(17, 197_760), protected: Need::default() });
    assert_eq!(one.computations, Capacity { total: Need::new(1, 21_486_553), protected: Need::default() });
    assert_eq!(one.total_bytes(), Some(26_123_839));
    // Beside the production capacities, in the one ledger an installation of
    // this shape composes.
    let production = crate::jobs::capacities(&crate::jobs::Limits::production());
    let beside: u64 = Resource::ALL.iter().map(|resource| production.get(*resource).total.bytes).sum();
    assert_eq!(beside + 26_123_839, 3_686_071_707);
    let two = Allocation::calculate(facts, 2).unwrap();
    assert_eq!((two.authentication, two.settlement, two.headroom), (one.authentication, one.settlement, one.headroom));
    assert_eq!(two.computations.total, Need::new(2, 42_973_106));
    assert_eq!(two.total_bytes(), Some(47_610_392));
    assert_eq!(approved(342, 320, 2_580, 17_292_249), (4_439_526, 197_760, 21_486_553));
    // R5-NBF-01: C4's proposal, before that correction, was 800 bytes lower
    // than the corrected contract with O = 1,376; L4-WP3-D06 then adds 480.
    let corrected = approved_with(1_376, 342, 320, 2_580, 17_292_249).0;
    assert_eq!(corrected - 4_438_246, 800);
    assert_eq!(one.authentication.total.bytes - corrected, 480);
    assert_eq!(one.authentication.total.bytes - 4_438_246, 800 + 480);
    // A short operation's allowance holds a complete ticket signing's
    // reservation (NAA-WP5-C-C3 as amended by L4-WP3-D06) with room left.
    let short = t.short / SHORT_UNITS as u64;
    let tags = crate::authentication::owner::Sizing::ticket(super::super::service::ticket::TicketRequest::declared_bytes("tags"))
        .held_bytes()
        .unwrap();
    assert_eq!((short, tags, short - tags), (17_880, 4_148, 13_732));
}

/// The exceptional historical credential of the reference example: N =
/// 65,536, r = 7, a 100,000-byte salt and a 4,096-byte key, its encoded form
/// as long as the whole authority (E = A = 139,027, the bound the example
/// assumes), padded with characters Node's Base64 skips. The example's
/// recorded working set W = 58,722,944 = 128 · 7 · (65,536 + p + 1) is that
/// of p = 2; with p = 1 it is 896 bytes less.
fn exceptional_credential(length: usize) -> String {
    let cost = Cost::admit(65_536, 7, 2).unwrap();
    assert_eq!(cost.working_bytes(), 58_722_944);
    let encoded = String::from(encode(cost, &[9u8; 100_000], &[1u8; 4_096]).as_str());
    let at = "scrypt$65536$7$2$".len();
    let padding = "!".repeat(length - encoded.len());
    let padded = format!("{}{padding}{}", &encoded[..at], &encoded[at..]);
    assert!(matches!(inspect(&padded), Inspected::Usable { salt: 100_000, key: 4_096, .. }));
    assert_eq!(padded.len(), length);
    padded
}

#[test]
fn the_exceptional_historical_reference_allocation_is_reproduced_exactly() {
    let credential = exceptional_credential(139_027);
    let facts = InstallationFacts::examined(utf8(139_027, 188, 12), Credential::Stored(&credential));
    assert_eq!(facts.installed, 59_482_874, "K for the installed credential at the body maximum");
    let one = Allocation::calculate(facts, 1).unwrap();
    let t = one.terms;
    assert_eq!((t.cover, t.session, t.standing, t.maximal), (141_607, 320, 3_187_023, 2_149_648));
    assert_eq!((t.ordinary, t.short, t.per_computation), (5_251_068, 2_290_480, 63_677_178));
    assert_eq!(one.authentication.total, Need::new(17, 12_899_311));
    assert_eq!(one.settlement.total, Need::new(17, 9_073_600));
    assert_eq!(one.computations.total, Need::new(1, 63_677_178));
    assert_eq!(one.total_bytes(), Some(85_650_089));
    let two = Allocation::calculate(facts, 2).unwrap();
    assert_eq!(two.computations.total, Need::new(2, 127_354_356));
    assert_eq!(two.total_bytes(), Some(149_327_267));
    assert_eq!(approved(139_027, 320, 2_580, 59_482_874), (12_899_311, 9_073_600, 63_677_178));
    // The reference as approved before L4-WP3-D06 (O = 1,376), 480 bytes less.
    assert_eq!(approved_with(1_376, 139_027, 320, 2_580, 59_482_874).0, 12_898_831);
    // Installation-specific: the actual encoded length, not a fixed bound.
    let shorter = exceptional_credential(138_900);
    let actual = Allocation::calculate(InstallationFacts::examined(utf8(139_027, 188, 12), Credential::Stored(&shorter)), 1).unwrap();
    assert_eq!(t.per_computation - actual.terms.per_computation, 139_027 - 138_900);
    // And the actual cost: the same credential with p = 1.
    let cost = Cost::admit(65_536, 7, 1).unwrap();
    let single = String::from(encode(cost, &[9u8; 100_000], &[1u8; 4_096]).as_str());
    let at = "scrypt$65536$7$1$".len();
    let single = format!("{}{}{}", &single[..at], "!".repeat(139_027 - single.len()), &single[at..]);
    let lower = InstallationFacts::examined(utf8(139_027, 188, 12), Credential::Stored(&single));
    assert_eq!(facts.installed - lower.installed, 896);
}

#[test]
fn the_allocation_follows_the_database_encoding() {
    let writer = writer_credential();
    // The same stored octets, as UTF-8 and as UTF-16 (materialized half as
    // large again; growth and issuable session rows three bytes a
    // character).
    let narrow = Sizes { authority: 456, session: 400, utf16: false, operator: 24 };
    let wide = Sizes { utf16: true, ..narrow };
    let n = Allocation::calculate(InstallationFacts::examined(narrow, Credential::Stored(&writer)), 1).unwrap();
    let w = Allocation::calculate(InstallationFacts::examined(wide, Credential::Stored(&writer)), 1).unwrap();
    assert_eq!((n.terms.authority, n.terms.growth, n.terms.session), (456, 2_580, 400));
    assert_eq!((w.terms.authority, w.terms.growth, w.terms.session), (684, 7_740, 960));
    let k = 17_292_249;
    assert_eq!((n.authentication.total.bytes, n.settlement.total.bytes, n.terms.per_computation), approved(456, 400, 2_580, k));
    assert_eq!((w.authentication.total.bytes, w.settlement.total.bytes, w.terms.per_computation), approved(684, 960, 7_740, k));
    // The encoding fixtures' Authentication (L4-WP3-D06): narrow 4,448,240
    // and wide 4,792,588 bytes before it, each 480 bytes more with O = 1,456.
    assert_eq!((n.authentication.total.bytes, w.authentication.total.bytes), (4_448_720, 4_793_068));
    assert_eq!((approved_with(1_376, 456, 400, 2_580, k).0, approved_with(1_376, 684, 960, 7_740, k).0), (4_448_240, 4_792_588));
    // A stored session row larger than any issuable one governs S_c.
    let long = Allocation::calculate(InstallationFacts::examined(Sizes { session: 1_000, ..wide }, Credential::Writer), 1).unwrap();
    assert_eq!(long.terms.session, 1_500);
}

#[test]
fn arithmetic_is_checked_and_an_uncountable_allocation_is_unsupported() {
    let huge = utf8(u64::MAX / 4, 0, 0);
    assert_eq!(Allocation::calculate(InstallationFacts::examined(huge, Credential::Writer), 1), Err(ServiceError::Unsupported { resource: Resource::Authentication }));
    let wide = Sizes { utf16: true, ..utf8(u64::MAX / 2, 0, 0) };
    assert!(Allocation::calculate(InstallationFacts::examined(wide, Credential::Writer), 1).is_err());
    // Settlement (about 64 A) overflows where Authentication (about 61 A)
    // still counts.
    let settled = utf8(u64::MAX / 62, 0, 0);
    assert_eq!(
        Allocation::calculate(InstallationFacts::examined(settled, Credential::Writer), 1),
        Err(ServiceError::Unsupported { resource: Resource::AuthenticationSettlement })
    );
    let facts = InstallationFacts { sizes: utf8(342, 188, 12), installed: u64::MAX - 1 };
    let refused = Err(ServiceError::Unsupported { resource: Resource::CredentialComputations });
    assert_eq!(Allocation::calculate(facts, 1), refused);
    let facts = InstallationFacts { sizes: utf8(342, 188, 12), installed: u64::MAX / 2 };
    assert!(Allocation::calculate(facts, 1).is_ok());
    assert_eq!(Allocation::calculate(facts, 2), refused, "two computations overflow where one does not");
    for count in [0, 3] {
        assert_eq!(Allocation::calculate(InstallationFacts::examined(utf8(342, 188, 12), Credential::Writer), count), refused);
    }
}

#[test]
fn counts_headroom_and_protected_shares_hold_one_maximal_operation_beside_the_rest() {
    let one = Allocation::calculate(InstallationFacts::examined(utf8(342, 188, 12), Credential::Writer), 1).unwrap();
    let t = one.terms;
    assert_eq!(one.headroom.operations, Need::new(4, t.short));
    assert_eq!(one.headroom.settlement, Need::new(4, 4 * t.settlement));
    // The ordinary share is exactly the standing, the entitlements, one
    // maximal indivisible operation, nine ordinary ones and the kept short
    // headroom; the protected share is beside it.
    let auth = one.authentication;
    assert_eq!(auth.total.bytes - auth.protected.bytes, t.standing + t.entitlements + t.maximal + t.ordinary + t.short);
    assert_eq!(auth.total.count - auth.protected.count, MAINTENANCE_UNITS + CREDENTIAL_UNITS + SHORT_UNITS);
    // Settlement: the maintenance unit and sixteen covered settlements, four
    // of them kept from credential work.
    assert_eq!(one.settlement.total.bytes, MAINTENANCE[1].1.bytes + 16 * t.settlement);
    // The entitlements back every credential unit's growth individually:
    // the standing growth (five copies) of G_max.
    assert_eq!(t.entitlements, 5 * t.growth);
    assert_eq!(t.growth, CREDENTIAL_UNITS as u64 * 258);
    // Application replaces only the three dimensions.
    let base = Capacities::new([(Resource::Codecs, Capacity::counted(3, 0))]);
    let applied = one.apply(base);
    assert_eq!(applied.get(Resource::Codecs), base.get(Resource::Codecs));
    assert_eq!(
        [Resource::Authentication, Resource::AuthenticationSettlement, Resource::CredentialComputations].map(|r| applied.get(r)),
        [one.authentication, one.settlement, one.computations]
    );
    let ledger = Arc::new(Ledger::new(applied, || {}));
    let allowances = one.allowances(Arc::clone(&ledger));
    assert_eq!((allowances.process_bytes, allowances.connection_bytes, allowances.headroom), (R, 2_359_296, one.headroom));
    assert!(Arc::ptr_eq(&allowances.ledger, &ledger));
}

#[test]
fn computations_follow_the_effective_envelope_and_stay_conservative() {
    let facts = InstallationFacts::examined(utf8(342, 188, 12), Credential::Writer);
    let one = Allocation::calculate(facts, 1).unwrap();
    let two = Allocation::calculate(facts, 2).unwrap();
    let per = one.terms.per_computation;
    let envelope = |processors, memory| Envelope { processors, memory };
    let beside = 100_000_000u64;
    let enough = beside + 2 * per;
    assert_eq!(computations(envelope(Some(2), Some(enough)), per, Some(beside)), 2);
    assert_eq!(computations(envelope(Some(16), Some(u64::MAX)), per, Some(beside)), MOST_COMPUTATIONS);
    assert_eq!(computations(envelope(Some(2), Some(enough - 1)), per, Some(beside)), 1, "memory for only one beside the rest");
    assert_eq!(computations(envelope(Some(1), Some(u64::MAX)), per, Some(beside)), 1, "a single processor");
    assert_eq!(computations(envelope(None, Some(u64::MAX)), per, Some(beside)), 1, "processors not established");
    assert_eq!(computations(envelope(Some(4), None), per, Some(beside)), 1, "memory not established");
    assert_eq!(computations(envelope(Some(4), Some(u64::MAX)), per, None), 1, "aggregate not supplied");
    // The selection counts the allocation's own two dimensions beside the
    // deployment's aggregate.
    let own = one.authentication.total.bytes + one.settlement.total.bytes;
    let exact = beside + own + 2 * per;
    assert_eq!(Allocation::selected(facts, envelope(Some(2), Some(exact)), Some(beside)), Ok(two));
    assert_eq!(Allocation::selected(facts, envelope(Some(2), Some(exact - 1)), Some(beside)), Ok(one));
    assert_eq!(Allocation::selected(facts, envelope(Some(2), Some(u64::MAX)), Some(u64::MAX)), Ok(one), "an uncountable aggregate");
    assert_eq!(Allocation::selected(facts, envelope(Some(2), Some(u64::MAX)), None), Ok(one));
    assert_eq!(Allocation::selected(facts, Envelope::default(), Some(beside)), Ok(one));
    // The writer bound is never below the actual stored writer credential's.
    assert_eq!(verification_bound(BODY_UNITS, BODY_UNITS as u64, &writer_credential()), one.terms.computation);
}
