//! The approved allocation of the three authentication dimensions
//! (NAA-WP3: the reviewed C4 formulas with the R5-NBF-01 corrections,
//! approved by the user): the [`Resource::Authentication`],
//! [`Resource::AuthenticationSettlement`] and
//! [`Resource::CredentialComputations`] capacities, the short-operation
//! headroom, and the connection and per-child process allowances, each
//! calculated with checked arithmetic from one installation's examined
//! [`InstallationFacts`]. Nothing here is a fixed installation capacity: the byte
//! capacities follow the actual authority and session representation in the
//! database's encoding, the growth its transitions are entitled to, and the
//! historical credential it verifies.
//!
//! The counts are fixed. Authentication: [`CREDENTIAL_UNITS`] credential
//! operations, [`SHORT_UNITS`] kept free beside them for short operations,
//! [`PROTECTED_UNITS`] protected and [`MAINTENANCE_UNITS`] for the standing
//! maintenance reservation. Settlement: as many, [`KEPT_SETTLEMENTS`] kept
//! free beside credential work. Computations: one, or two where the
//! deployment's effective processors and memory support them
//! ([`computations`], C4-D05).
//!
//! Ten credential units do not guarantee ten maximal credential operations
//! at once: the bytes hold one maximal indivisible operation and nine of the
//! ordinary bound beside the standing, the short-operation headroom and the
//! protected share. Larger concurrent demand is refused as in use, or as the
//! operation's own limit when it can never fit.
//!
//! The connection and per-child allowances are provisional measured
//! allowances, not universal SQLite or process ceilings: integrated
//! qualification on the deployment's real resources confirms them.

use std::sync::Arc;

use super::computation::{self, WRITER_SAMPLE};
use super::service::{
    Allowances, Credential, Headroom, MAINTENANCE, OPERATION_BYTES, ServiceError, change_growth, enable_growth, issuable,
    standing_bytes,
};
use super::store::Sizes;
use super::{AuthError, Installation};
use crate::jobs::envelope::{Envelope, credential_computations};
use crate::jobs::resources::{Capacities, Capacity, Class, Ledger, Need, Resource};

/// Credential operations: login, password change, enablement, disablement.
pub(crate) const CREDENTIAL_UNITS: usize = 10;
/// Authentication units credential work leaves free for short operations.
pub(crate) const SHORT_UNITS: usize = 4;
/// Authentication units only protected reservations (resolution) may take.
pub(crate) const PROTECTED_UNITS: usize = 2;
/// The standing maintenance reservation's unit in each dimension.
pub(crate) const MAINTENANCE_UNITS: usize = 1;
/// Authentication and settlement units in all.
pub(crate) const UNITS: usize = CREDENTIAL_UNITS + SHORT_UNITS + PROTECTED_UNITS + MAINTENANCE_UNITS;
/// Settlement units credential work leaves free.
pub(crate) const KEPT_SETTLEMENTS: usize = SHORT_UNITS;
/// The most credential computations at once.
pub(crate) const MOST_COMPUTATIONS: usize = 2;

/// T: the owner's and the authority's fixed tables for [`UNITS`]
/// operations and settlements (queue, flights, tickets, operation records,
/// pending settlements, deliveries, throttle and the authority itself).
pub(crate) const TABLE_BYTES: u64 = 131_072;
/// C_sql: the connection allowance of the authority's one SQLite
/// connection: the explicit 2,048,000-byte page cache (`cache_size -2000`)
/// and 311,296 bytes of fixed working state. Provisional and measured, not a
/// universal SQLite ceiling.
pub(crate) const CONNECTION_BYTES: u64 = 2_359_296;
/// R: the per-child process allowance reserved with every computation
/// beside its computation need. Provisional and measured (worker overhead at
/// most 3,490,710 bytes).
pub(crate) const PROCESS_BYTES: u64 = 4_194_304;

/// The most UTF-16 units one field of a 102,400-byte request body can carry
/// (the field's name and the surrounding syntax take the rest); its UTF-8
/// conversion takes at most as many bytes.
pub(crate) const BODY_UNITS: usize = 102_380;
/// What a login's parent holds per username unit: the units, the
/// normalization and the throttle key's preparation. The heaviest field per
/// unit, so a body-maximal username drives the maximal parent.
const USERNAME_UNIT_BYTES: u64 = 14;
/// A header-borne input's bound: Node's header limit.
const HEADER_BYTES: u64 = 16_384;
/// What a login's parent holds per address byte.
const ADDRESS_BYTE_COPIES: u64 = 8;
/// A maximal header-borne session reference as held.
const SESSION_REFERENCE_BYTES: u64 = 16_432;
/// The largest fixed parent bytes of a credential operation beside its record.
const PARENT_FIXED_BYTES: u64 = 300;
/// What each ordinary credential operation's inputs are bounded by beside
/// its authority and session copies.
const ORDINARY_INPUT_BYTES: u64 = 16_384;
/// What each short operation's inputs are bounded by.
const SHORT_INPUT_BYTES: u64 = 4_096;
/// The protected share's bytes: resolution reserves a unit and no bytes;
/// these keep its working state.
const PROTECTED_BYTES: u64 = 8_192;
/// Copies of a covered authority each credential operation and its
/// settlement hold, and copies of a covered session row.
const AUTHORITY_COPIES: u64 = 4;
const SESSION_COPIES: u64 = 2;
/// The standing materialized-authority copies (`service::standing_bytes`):
/// one Rust copy and four SQLite may hold.
const STANDING_COPIES: u64 = 5;

/// What one installation's allocation is calculated from, examined without
/// materializing anything beyond the authority's accounted standing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InstallationFacts {
    /// The stored sizes and the database's encoding, read from the records'
    /// headers.
    pub(crate) sizes: Sizes,
    /// The complete child need of verifying the installed credential for a
    /// body-maximal password; zero where no computation verifies one
    /// (authentication disabled, or a credential Node never derives with).
    pub(crate) installed: u64,
}

impl InstallationFacts {
    /// The facts of an installation of `sizes` whose authority holds
    /// `credential`. The computation is sized from counts: no password is
    /// materialized.
    pub(crate) fn examined(sizes: Sizes, credential: Credential<'_>) -> InstallationFacts {
        let installed = match credential {
            Credential::Stored(encoded) => installed_need(super::credentials::inspect(encoded), encoded.len()),
            Credential::Disabled | Credential::Writer => 0,
        };
        InstallationFacts { sizes, installed }
    }
}

/// The installed term of an enabled authority whose stored credential of
/// `encoded_len` UTF-8 bytes [`super::credentials::inspect`] finds
/// `inspected`: the complete child need of verifying it for a body-maximal
/// password, zero where no computation verifies it.
pub(crate) fn installed_need(inspected: super::credentials::Inspected, encoded_len: usize) -> u64 {
    match inspected {
        super::credentials::Inspected::Usable { .. } => {
            computation::verification_bound_inspected(BODY_UNITS, BODY_UNITS as u64, inspected, encoded_len)
        }
        _ => 0,
    }
}

/// The calculated terms, for verification and diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Terms {
    /// A: the materialized authority.
    pub(crate) authority: u64,
    /// G_max: the growth every credential unit's transition may add.
    pub(crate) growth: u64,
    /// A_c = A + G_max: the authority every credential operation covers.
    pub(crate) cover: u64,
    /// S_c: the largest session row stored or issuable.
    pub(crate) session: u64,
    /// O: one operation's record.
    pub(crate) operation: u64,
    /// `T + C_sql + 5A + (64 + O)`: the standing, maintenance included.
    pub(crate) standing: u64,
    /// `5·G_max`: the transitions' individually backed entitlements.
    pub(crate) entitlements: u64,
    /// P_max: the maximal indivisible credential parent.
    pub(crate) maximal: u64,
    /// `9·(16,384 + 4A_c + 2S_c)`: the other credential operations.
    pub(crate) ordinary: u64,
    /// `4·(4A_c + 2S_c + 4,096 + O)`: the short-operation headroom.
    pub(crate) short: u64,
    /// `4A_c + 2S_c`: one credential operation's settlement.
    pub(crate) settlement: u64,
    /// K_max: the largest computation need.
    pub(crate) computation: u64,
    /// K_max + R.
    pub(crate) per_computation: u64,
}

/// One installation's allocation of the authentication dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Allocation {
    pub(crate) authentication: Capacity,
    pub(crate) settlement: Capacity,
    pub(crate) computations: Capacity,
    /// What credential work leaves free in each dimension.
    pub(crate) headroom: Headroom,
    pub(crate) terms: Terms,
}

/// Checked sums and products: an allocation too large to count is the
/// installation's incompatibility with `resource`, never a wrapped value.
struct Checked(Resource);

impl Checked {
    fn sum(&self, parts: &[u64]) -> Result<u64, ServiceError> {
        parts.iter().try_fold(0u64, |sum, part| sum.checked_add(*part)).ok_or(self.refused())
    }

    fn times(&self, count: u64, bytes: u64) -> Result<u64, ServiceError> {
        count.checked_mul(bytes).ok_or(self.refused())
    }

    fn refused(&self) -> ServiceError {
        ServiceError::Unsupported { resource: self.0 }
    }
}

impl Allocation {
    /// The allocation of an installation of `facts` with `computations`
    /// credential computations (one or two). Refused as
    /// [`ServiceError::Unsupported`] when a capacity cannot be counted, or
    /// when `computations` is outside the approved configurations.
    pub(crate) fn calculate(facts: InstallationFacts, computations: usize) -> Result<Allocation, ServiceError> {
        let auth = Checked(Resource::Authentication);
        let settle = Checked(Resource::AuthenticationSettlement);
        let compute = Checked(Resource::CredentialComputations);
        if !(1..=MOST_COMPUTATIONS).contains(&computations) {
            return Err(compute.refused());
        }
        let sizes = facts.sizes;
        let authority = sizes.authority_bytes();
        let session = issuable(sizes);
        // Encoding-dependent, as the transitions themselves reserve it.
        let growth = auth.times(CREDENTIAL_UNITS as u64, change_growth(sizes).max(enable_growth(sizes)))?;
        let cover = auth.sum(&[authority, growth])?;
        let operation = OPERATION_BYTES;
        let covered = |checked: &Checked| {
            checked.sum(&[checked.times(AUTHORITY_COPIES, cover)?, checked.times(SESSION_COPIES, session)?])
        };
        let standing = auth.sum(&[
            TABLE_BYTES,
            CONNECTION_BYTES,
            auth.times(STANDING_COPIES, authority)?,
            MAINTENANCE[0].1.bytes,
        ])?;
        let entitlements = auth.times(STANDING_COPIES, growth)?;
        let maximal = auth.sum(&[
            auth.times(USERNAME_UNIT_BYTES, BODY_UNITS as u64)?,
            auth.times(ADDRESS_BYTE_COPIES, HEADER_BYTES)?,
            SESSION_REFERENCE_BYTES,
            PARENT_FIXED_BYTES,
            operation,
            covered(&auth)?,
        ])?;
        let others = (CREDENTIAL_UNITS - 1) as u64;
        let ordinary = auth.times(others, auth.sum(&[ORDINARY_INPUT_BYTES, covered(&auth)?])?)?;
        let short_one = auth.sum(&[covered(&auth)?, SHORT_INPUT_BYTES, operation])?;
        let short = auth.times(SHORT_UNITS as u64, short_one)?;
        let authentication = auth.sum(&[standing, entitlements, maximal, ordinary, short, PROTECTED_BYTES])?;

        let settlement = covered(&settle)?;
        let settled = (UNITS - MAINTENANCE_UNITS) as u64;
        let settlements = settle.sum(&[settle.times(settled, settlement)?, MAINTENANCE[1].1.bytes])?;

        // The installed credential's verification, the writer's (what every
        // transition stores) and a derivation at the writer's cost, each for
        // a body-maximal password; a password change counts its larger step,
        // which a body-maximal verification bounds.
        let writer = computation::verification_bound(BODY_UNITS, BODY_UNITS as u64, WRITER_SAMPLE);
        let derivation = computation::derivation_bound(BODY_UNITS, BODY_UNITS as u64);
        let largest = facts.installed.max(writer).max(derivation);
        let per_computation = compute.sum(&[largest, PROCESS_BYTES])?;
        let children = compute.times(computations as u64, per_computation)?;

        Ok(Allocation {
            authentication: Capacity {
                total: Need::new(UNITS, authentication),
                protected: Need::new(PROTECTED_UNITS, PROTECTED_BYTES),
            },
            settlement: Capacity { total: Need::new(UNITS, settlements), protected: Need::default() },
            computations: Capacity { total: Need::new(computations, children), protected: Need::default() },
            headroom: Headroom {
                operations: Need::new(SHORT_UNITS, short),
                settlement: Need::new(KEPT_SETTLEMENTS, settle.times(KEPT_SETTLEMENTS as u64, settlement)?),
            },
            terms: Terms {
                authority,
                growth,
                cover,
                session,
                operation,
                standing,
                entitlements,
                maximal,
                ordinary,
                short,
                settlement,
                computation: largest,
                per_computation,
            },
        })
    }

    /// The allocation of an installation of `facts` with the computation
    /// count the deployment's `envelope` supports beside `beside`: what the
    /// deployment keeps outside these three dimensions (the connected
    /// composition's aggregate, DBF-L4-WP2B). Without it, or where the
    /// effective processors or memory cannot be established, one
    /// computation: never more than the evidence supports (C4-D05).
    pub(crate) fn selected(facts: InstallationFacts, envelope: Envelope, beside: Option<u64>) -> Result<Allocation, ServiceError> {
        let one = Allocation::calculate(facts, 1)?;
        let beside = beside.and_then(|beside| {
            beside.checked_add(one.authentication.total.bytes)?.checked_add(one.settlement.total.bytes)
        });
        match computations(envelope, one.terms.per_computation, beside) {
            1 => Ok(one),
            count => Allocation::calculate(facts, count),
        }
    }

    /// The bytes all three dimensions hold.
    pub(crate) fn total_bytes(&self) -> Option<u64> {
        self.authentication.total.bytes.checked_add(self.settlement.total.bytes)?.checked_add(self.computations.total.bytes)
    }

    /// `capacities` with the three authentication dimensions replaced by
    /// this allocation.
    pub(crate) fn apply(&self, capacities: Capacities) -> Capacities {
        capacities
            .with(Resource::Authentication, self.authentication)
            .with(Resource::AuthenticationSettlement, self.settlement)
            .with(Resource::CredentialComputations, self.computations)
    }

    /// The authority's allowances over `ledger`, which must carry this
    /// allocation: the connection and per-child allowances it counts and
    /// its headroom.
    pub(crate) fn allowances(&self, ledger: Arc<Ledger>) -> Allowances {
        Allowances { ledger, process_bytes: PROCESS_BYTES, connection_bytes: CONNECTION_BYTES, headroom: self.headroom }
    }
}

/// The facts of the established installation `installation` owns, examined
/// before the deployment's ledger exists, so that ledger can be built with
/// the installation's own allocation (DBF-L4-WP2B startup allocation).
///
/// Nothing is materialized before a reservation holds it, and each
/// reservation is made in a ledger carrying the approved allocation of what
/// is already known, never a fixture or new capacity:
///
/// 1. Within the allocation of an empty authority, the connection allowance
///    alone: the store is validated with an opening limit of zero, so the
///    authority is refused unread and only its size, from its record
///    header, is learned ([`AuthError::Oversized`]).
/// 2. Within the allocation of an authority of that size, the connection and
///    the authority's standing bytes: the store is opened and validated,
///    its stored sizes read from the records' headers and its credential
///    taken from the validated authority, then closed.
///
/// The allocation grows with every size and with the installed credential's
/// computation, so each step's ledger is at most the one the caller builds
/// from the result; the steps run one after the other, before anything else
/// is composed, and release everything before returning. An installation
/// that is not established is refused as `AuthError::NotAdmitted` with its
/// standing, unchanged. A connection whose closure fails stays in the
/// installation's custody, which its owner settles.
pub(crate) fn examine(installation: &Installation) -> Result<InstallationFacts, ServiceError> {
    let examined = examine_within(installation);
    installation.limit_opening(None);
    examined
}

/// Reserves `bytes` of Authentication in a ledger carrying the approved
/// allocation of an installation of `facts` with one computation: the
/// allocation of what is already known, never a fixture or new capacity.
/// The reservation keeps its ledger; dropping it releases both.
pub(super) fn held(facts: InstallationFacts, bytes: u64) -> Result<crate::jobs::resources::Reservation, ServiceError> {
    let ledger = Arc::new(Ledger::new(Allocation::calculate(facts, 1)?.apply(Capacities::new([])), || {}));
    ledger.reserve(Class::Ordinary, &[(Resource::Authentication, Need::new(0, bytes))]).map_err(|exhausted| {
        if exhausted.never { ServiceError::Unsupported { resource: exhausted.resource } } else { ServiceError::Capacity { resource: exhausted.resource, never: false } }
    })
}

fn examine_within(installation: &Installation) -> Result<InstallationFacts, ServiceError> {
    let unknown = InstallationFacts { sizes: Sizes::default(), installed: 0 };

    let header = held(unknown, CONNECTION_BYTES)?;
    installation.limit_opening(Some(0));
    let authority = match installation.open() {
        Err(AuthError::Oversized { bytes }) => bytes,
        // An authority's text is never empty, but one that is needs nothing more.
        Ok(store) => {
            store.close().map_err(ServiceError::Storage)?;
            0
        }
        Err(error) => return Err(ServiceError::Storage(error)),
    };
    drop(header);

    let bounded = Sizes { authority, ..Sizes::default() };
    let opening = CONNECTION_BYTES.checked_add(standing_bytes(authority)).ok_or(ServiceError::Unsupported { resource: Resource::Authentication })?;
    let _opened = held(InstallationFacts { sizes: bounded, installed: 0 }, opening)?;
    installation.limit_opening(Some(authority));
    let store = installation.open().map_err(ServiceError::Storage)?;
    let facts = store.sizes().map(|sizes| {
        let opened = store.opened_authority();
        let credential = if opened.enabled { Credential::Stored(opened.password_hash.as_deref().unwrap_or_default()) } else { Credential::Disabled };
        InstallationFacts::examined(sizes, credential)
    });
    store.close().map_err(ServiceError::Storage)?;
    facts.map_err(ServiceError::Storage)
}

/// How many credential computations the deployment supports (C4-D05): two
/// only where `envelope` establishes at least two processors and memory for
/// `beside` (`None`: not established) and two computations of
/// `per_computation` bytes; one otherwise.
pub(crate) fn computations(envelope: Envelope, per_computation: u64, beside: Option<u64>) -> usize {
    match beside {
        Some(beside) => credential_computations(envelope, per_computation, beside).min(MOST_COMPUTATIONS),
        None => 1,
    }
}

#[cfg(test)]
mod tests;
