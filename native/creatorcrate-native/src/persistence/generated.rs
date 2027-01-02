//! Native business registration of generated outputs (AP-08, AR-03): the
//! Archive and Watermark catalogue rows of one registration round, written in
//! the same transaction as the round's receipt and its settlement.
//!
//! One transaction body ([`Write::register_generated`]) serves every caller,
//! live and recovery alike, and recognizes its own committed effect from the
//! records: a round with a receipt under the request's permit is committed
//! and is never registered again; a round the business registration refused
//! has its refusal recorded under the same round and permit
//! (`native_registration_refusals`, REG-02), in the transaction that moved it
//! to `attention`, with no receipt. Either decision is therefore recovered
//! from the records after a lost commit confirmation, and attempting the body
//! again never duplicates a row.
//!
//! The business rows are those the application registered for the round's
//! recorded facts before the responsibility moved here
//! (`src/services/asset-processing-service.js`, `src/data/asset-repository.js`):
//!
//! - **Version 2** rounds (the operation's registration context
//!   `{"operation":"archives"|"watermark","version":2,...}`) register each
//!   publication under the authorization its admission checked
//!   ([`Authorization`]), bound to its item's registration context: ownership,
//!   provenance, the expected recorded digest and the business references
//!   are compared, descriptive metadata a scan refreshes is not, and an
//!   updated row's source generation advances exactly once.
//! - **Version 1** rounds, recorded before admission authorization existed,
//!   keep their own historical semantics: the expectations planning recorded
//!   in the item's `plan`, including the destination row's complete source
//!   authority for a Watermark replacement and the captured source state of a
//!   comic companion.
//!
//! A captured incumbent registers nothing of its own. A refusal, a context
//! that is not a supported registration of the operation's label, a
//! destination row that no longer matches, a destination another catalogue
//! row holds (its uniqueness constraint), or a project, output category or,
//! for a historical Watermark round, managed Watermark that no longer exists
//! (checked in the transaction, before the statements), is a positive
//! business decision: nothing of the business
//! rows is kept, no receipt is written, the refusal and its reason are
//! recorded, and the round moves to `attention` for an explicit recovery
//! decision. Any other database failure, any other
//! constraint included, is an error, never a refusal (REG-01): the round
//! stays `registering`, protected, and is attempted again; whether a failed
//! commit applied is decided by the connection's transaction state
//! (`Store::attempt`) or, where that cannot tell, by the receipt a later
//! attempt reads.
//!
//! A caller that must tell an invalid or contradicted authority apart from a
//! database failure reads the request's standing first, in the same
//! transaction ([`Write::registration_standing`]): a typed answer, never an
//! interpretation of an error's text. Only the recorded refusal establishes a
//! refusal. A round waiting in `attention` with neither a receipt nor a
//! refusal is unconfirmed (REG-03): historical registration left rounds there
//! after failures it did not tell from refusal, and nothing is inferred from
//! the phase. Such a round may be requested again automatically
//! ([`Write::reattempt_registration`]); a recorded refusal needs the explicit
//! retry (`Write::retry_registration`), which removes it.
//!
//! The members of a round are read one at a time, in ordinal order, inside
//! the registration's transaction, and never held together (D2-REG01): a
//! round's whole validation is one reading of its members and its statements
//! another, so a later member's invalid context still refuses the round
//! before an earlier member's statement could, exactly as when every member
//! was held at once. A member's context is decoded only for the members the
//! registration reads (`crate::specification::json`), each exactly as a
//! parsed `serde_json` object reads it. A historical Archive round's comic
//! source updates are compared with each other in blocks of bounded size
//! ([`COMIC_BLOCK_KEYS`], [`COMIC_BLOCK_PATH_BYTES`]), each block with one
//! more reading of the round that resolves its destinations and compares it
//! with the earlier blocks ([`Write::historical_comic_conflict`]). What one
//! registration holds at once is therefore the same whatever the round's
//! members ([`WORKING_BYTES`]).

use std::borrow::Cow;
use std::ops::ControlFlow;

use rusqlite::types::{Type, Value as Sql, ValueRef};
use rusqlite::{OptionalExtension, named_params, params, params_from_iter};
use serde_json::{Map, Value, json};

use super::records::{OperationId, Phase, Write};
use super::{Attempted, PersistenceError, Store};
use super::assets::batch::IN_PUBLISHED;
use super::conversions::{REMOVING, SEPARATED, published_refusal};
use super::registration::{CLOSED_PERMIT, RegistrationRequest};
use crate::generated::Authorization;
use crate::generated::authorization::{ArchiveAuthorization, WatermarkAuthorization};
use crate::specification::ALLOCATION_OVERHEAD;
use crate::specification::json::{self, Node, Shape};

/// The durable operation labels whose rounds are registered here.
pub const ARCHIVE_LABEL: &str = "Archive";
pub const WATERMARK_LABEL: &str = "Watermark";
/// The producer the application records on the rows of standalone archives.
const ARCHIVE_PRODUCER: &str = "archives";
const HISTORICAL_VERSION: i64 = 1;
const VERSION: i64 = 2;
/// `Number.MAX_SAFE_INTEGER`, the bound the application keeps identifiers,
/// sizes and source generations within.
const MAX_SAFE: i64 = 9_007_199_254_740_991;

/// Whether rounds of operations labelled `label` are registered natively.
pub fn registers_natively(label: &str) -> bool {
    label == ARCHIVE_LABEL || label == WATERMARK_LABEL || super::conversions::rewrites(label)
}

/// The business rows of a round, made from the operation's label, its project
/// and its registration context: how many outputs they register.
pub(super) type Business<'b> = &'b dyn Fn(&str, i64, Option<String>) -> Decided<usize>;

/// The bound of a recorded refusal's reason (`schema/effects.sql`).
const REASON_BYTES: usize = 1024;

/// The authoritative decision of a registration attempt.
#[derive(Debug, PartialEq, Eq)]
pub enum Registered {
    /// The round's receipt exists under its permit: its business rows are
    /// committed. `replayed` when an earlier attempt committed it, so this one
    /// registered nothing.
    Committed { reply: String, replayed: bool },
    /// The round's refusal is recorded under its permit, with this reason:
    /// nothing of it was registered and the operation waits in `attention`.
    Refused(String),
}

/// Whose authority a request lacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Authority {
    /// The request names another database generation than the store's: its
    /// generation is retired or invalid, which no request of that generation
    /// passes, whatever its operation.
    Generation,
    /// The operation's own: it does not exist, its record belongs to another
    /// generation, is an adopted legacy record or not a generated operation,
    /// the round or permit is not its current one, or a closed or removal
    /// round is never registered again.
    Operation,
}

/// What the records establish about a registration request before it is
/// attempted ([`Write::registration_standing`]).
#[derive(Debug, PartialEq, Eq)]
pub enum Standing {
    /// The request's round is its operation's current round under its permit,
    /// has no receipt and is being registered: [`Write::register_generated`]
    /// registers it.
    Registering,
    /// The round's receipt exists under the request's permit, with its reply:
    /// [`Write::register_generated`] registers nothing and settles the round
    /// from the receipt if that is still due.
    Committed(String),
    /// The round is current under the request's permit, its operation waits
    /// in `attention`, and its refusal is recorded under that round and
    /// permit, with this reason: the business registration positively refused
    /// it. Only the explicit retry requests it again.
    Refused(String),
    /// The round is current under the request's permit and its operation
    /// waits in `attention` with neither a receipt nor a recorded refusal:
    /// historical registration left it there, after a refusal or a failure
    /// it did not tell apart. Never by itself a refusal (REG-03).
    Unconfirmed,
    /// The request is not the records' authority (see [`Authority`]).
    Unauthorized { authority: Authority, reason: String },
    /// The records contradict the request: its round's receipt or refusal
    /// under another permit, both a receipt and a refusal, a refusal of a
    /// round that is not current or is being registered again, or its
    /// current round without a receipt in a phase only a committed receipt
    /// leads to.
    Contradicted(String),
}

/// Whether the current round of an operation waiting in `attention` may be
/// requested again automatically (REG-03), as
/// [`Write::reattempt_standing`] establishes it.
#[derive(Debug, PartialEq, Eq)]
pub enum Reattempt {
    /// The round is unconfirmed ([`Standing::Unconfirmed`]), not a removal
    /// round, and its operation's authority is the records': this request,
    /// the same round under the same permit, may be registered again through
    /// the native registration without any physical processing.
    Eligible(RegistrationRequest),
    /// Not to be requested again automatically, as the standing of the
    /// current round says: committed (settle it from its receipt), refused
    /// (explicit retry only), already being registered, unauthorized or
    /// contradicted.
    Ineligible(Standing),
}

/// A positive business refusal, or a database error.
pub(super) type Decided<T> = Result<Result<T, String>, PersistenceError>;

/// The round's member as the registration reads it, one at a time.
struct Member {
    ordinal: u32,
    effect: String,
    path: String,
    context: Option<String>,
}

impl Member {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Member> {
        Ok(Member {
            ordinal: row.get(0)?,
            effect: row.get(1)?,
            path: row.get(2)?,
            context: row.get(3)?,
        })
    }
}

/// Ordinals above the first and below the second bound of a reading of the
/// members; [`ALL`] reads every member.
type Ordinals = (i64, i64);
const ALL: Ordinals = (-1, i64::MAX);

/// A reading of the members goes on, or stops with what it found.
type Visited<B> = Result<ControlFlow<B>, PersistenceError>;

fn on<B>() -> Visited<B> {
    Ok(ControlFlow::Continue(()))
}

fn stop<B>(found: B) -> Visited<B> {
    Ok(ControlFlow::Break(found))
}

/// A refusal a reading of the members stopped with.
fn refusal(visited: ControlFlow<String>) -> Result<(), String> {
    match visited {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(refusal) => Err(refusal),
    }
}

/// The version of a receipt's identity marker (REG-05): `{"identities":
/// {"version": 1, "count": k}}` beside `"registered"`. A receipt without it
/// predates the marker: its identities are unknown.
pub const IDENTITIES_VERSION: u64 = 1;

/// The reply a committed round's receipt keeps, written out so its field
/// order is fixed: `"registered"` first, then the identity marker.
pub fn committed_reply(registered: usize, identities: i64) -> String {
    format!(r#"{{"registered":{registered},"identities":{{"version":{IDENTITIES_VERSION},"count":{identities}}}}}"#)
}

/// The role of a registered artifact row (`generated_artifacts`).
pub const ARTIFACT: &str = "artifact";
/// The role of a registered asset row (`assets`).
pub const ASSET: &str = "asset";

/// One registered identity (REG-05): the member's original ordinal, its
/// entity's role and its full-width registered id, as the round's
/// registration returned it. Replies and reports carry only the receipt's
/// count; reading the identities back verifies the record.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub ordinal: u32,
    pub role: &'static str,
    pub id: i64,
}

/// What a round's receipt establishes about its identities.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Identities {
    /// The receipt predates the marker: the identities are unknown, never
    /// reconstructed from the catalogue.
    Unknown,
    /// The marker's count and the identities read with it, in ordinal and
    /// role order; complete only when their number equals the count.
    Recorded { count: u64, identities: Vec<Identity> },
}

impl Write<'_> {
    /// Records one identity the round's registration just returned (REG-05),
    /// inside its savepoint, so a refusal's rollback removes it with the
    /// business rows and a commit publishes it with its receipt.
    pub(super) fn record_identity(&self, id: &OperationId, round: u32, ordinal: u32, role: &'static str, entity: i64) -> Result<(), PersistenceError> {
        self.conn.execute(
            "INSERT INTO native_registration_identities (operation_id, registration_round, ordinal, role, entity_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id.as_str(), round, ordinal, role, entity],
        )?;
        Ok(())
    }

    /// The identities of round `round` of `id` as its receipt and the
    /// identity records establish them, read in bounded pages of `page`
    /// rows after `after` (ordinal, role), for a replay after a lost
    /// confirmation. `None` without a receipt. A receipt whose marker counts
    /// other than the identities recorded, or one that identities exist for
    /// without a marker, is a consistency failure.
    #[cfg(test)]
    pub fn registration_identities(
        &self,
        id: &OperationId,
        round: u32,
        after: Option<(u32, &str)>,
        page: usize,
    ) -> Result<Option<Identities>, PersistenceError> {
        let Some((_, reply)) = self.receipt(id, round)? else {
            return Ok(None);
        };
        let marker: Option<u64> = serde_json::from_str::<Value>(&reply)
            .ok()
            .and_then(|reply| reply.get("identities").cloned())
            .filter(|marker| marker.get("version").and_then(Value::as_u64) == Some(IDENTITIES_VERSION))
            .and_then(|marker| marker.get("count").and_then(Value::as_u64));
        let recorded: i64 = self.conn.query_row(
            "SELECT count(*) FROM native_registration_identities WHERE operation_id = ?1 AND registration_round = ?2",
            params![id.as_str(), round],
            |row| row.get(0),
        )?;
        let Some(count) = marker else {
            if recorded > 0 {
                return Err(PersistenceError::Conflict(format!(
                    "round {round} of {} has identities but its receipt carries no identity marker",
                    id.as_str()
                )));
            }
            return Ok(Some(Identities::Unknown));
        };
        if recorded as u64 != count {
            return Err(PersistenceError::Conflict(format!(
                "round {round} of {}: its receipt counts {count} identities, {recorded} are recorded",
                id.as_str()
            )));
        }
        let (after_ordinal, after_role) = after.map_or((-1i64, ""), |(ordinal, role)| (i64::from(ordinal), role));
        let mut statement = self.conn.prepare(
            "SELECT ordinal, role, entity_id FROM native_registration_identities
             WHERE operation_id = ?1 AND registration_round = ?2 AND (ordinal, role) > (?3, ?4)
             ORDER BY ordinal, role LIMIT ?5",
        )?;
        let identities = statement
            .query_map(params![id.as_str(), round, after_ordinal, after_role, page as i64], |row| {
                let role: String = row.get(1)?;
                Ok(Identity {
                    ordinal: row.get(0)?,
                    role: if role == ARTIFACT { ARTIFACT } else { ASSET },
                    id: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(Identities::Recorded { count, identities }))
    }

    /// The identities of committed round `round` of `id` for delivery
    /// (REG-05), read in the transaction that committed the round or read its
    /// committed standing: every recorded identity, in ordinal and role order,
    /// through one prepared statement, into storage of exactly their number.
    /// `limit` is the most the caller reserved for; the receipt's marker, the
    /// number of records, each record's role, ordinal and id are verified, and
    /// anything that contradicts them is [`Captured::Inconsistent`], never
    /// identities. A receipt without the marker has [`Captured::Unknown`]
    /// identities. A database failure is an error of the transaction.
    pub fn captured_identities(&self, id: &OperationId, round: u32, limit: u32) -> Result<Captured, PersistenceError> {
        let Some((_, reply)) = self.receipt(id, round)? else {
            return Ok(Captured::Inconsistent("the committed round has no receipt"));
        };
        let marker = identity_marker(&reply);
        let recorded: i64 = self.conn.query_row(
            "SELECT count(*) FROM native_registration_identities WHERE operation_id = ?1 AND registration_round = ?2",
            params![id.as_str(), round],
            |row| row.get(0),
        )?;
        let count = match marker {
            Marker::Absent if recorded == 0 => return Ok(Captured::Unknown),
            Marker::Absent => return Ok(Captured::Inconsistent("identities are recorded for a receipt without a marker")),
            Marker::Invalid => return Ok(Captured::Inconsistent("the receipt's identity marker is not version 1")),
            Marker::Count(count) if count != recorded as u64 => {
                return Ok(Captured::Inconsistent("the receipt counts other identities than are recorded"));
            }
            Marker::Count(count) if count > u64::from(limit) => {
                return Ok(Captured::Inconsistent("the receipt counts more identities than the operation has outputs for"));
            }
            Marker::Count(count) => count as usize,
        };
        let mut identities = Vec::new();
        if identities.try_reserve_exact(count).is_err() {
            return Err(PersistenceError::Conflict("the round's identities cannot be allocated".to_owned()));
        }
        let mut statement = self.conn.prepare(
            "SELECT ordinal, role, entity_id FROM native_registration_identities
             WHERE operation_id = ?1 AND registration_round = ?2 ORDER BY ordinal, role",
        )?;
        let mut rows = statement.query(params![id.as_str(), round])?;
        while let Some(row) = rows.next()? {
            let (ordinal, role, entity): (i64, String, i64) = (row.get(0)?, row.get(1)?, row.get(2)?);
            let role = match role.as_str() {
                ARTIFACT => Role::Artifact,
                ASSET => Role::Asset,
                _ => return Ok(Captured::Inconsistent("an identity has an unknown role")),
            };
            let Ok(ordinal) = u32::try_from(ordinal) else {
                return Ok(Captured::Inconsistent("an identity has an invalid ordinal"));
            };
            if !(1..=MAX_SAFE).contains(&entity) {
                return Ok(Captured::Inconsistent("an identity has an invalid id"));
            }
            if identities.len() == count {
                return Ok(Captured::Inconsistent("more identities were read than counted"));
            }
            identities.push(RegisteredIdentity { ordinal, role, id: entity });
        }
        if identities.len() != count {
            return Ok(Captured::Inconsistent("fewer identities were read than counted"));
        }
        Ok(Captured::Recorded(identities))
    }
}

/// A committed receipt's identity marker (REG-05).
enum Marker {
    Absent,
    Invalid,
    Count(u64),
}

fn identity_marker(reply: &str) -> Marker {
    let Ok(reply) = serde_json::from_str::<Value>(reply) else {
        return Marker::Absent;
    };
    match reply.get("identities") {
        None => Marker::Absent,
        Some(marker) => match (marker.get("version").and_then(Value::as_u64), marker.get("count").and_then(Value::as_u64)) {
            (Some(IDENTITIES_VERSION), Some(count)) => Marker::Count(count),
            _ => Marker::Invalid,
        },
    }
}

/// The role of a registered identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Artifact,
    Asset,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Artifact => ARTIFACT,
            Role::Asset => ASSET,
        }
    }
}

/// One original registered identity as delivered (REG-05): 16 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegisteredIdentity {
    pub ordinal: u32,
    pub role: Role,
    pub id: i64,
}

/// What a committed round's records establish about its identities
/// ([`Write::captured_identities`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Captured {
    /// The receipt predates the marker: unknown, never reconstructed.
    Unknown,
    /// Every identity, in ordinal and role order, as many as the marker counts.
    Recorded(Vec<RegisteredIdentity>),
    /// The records contradict each other: no identity is delivered.
    Inconsistent(&'static str),
}

impl Write<'_> {

    /// Registers the round `request` of a generated operation once, and
    /// settles it in the same transaction: committed, the operation moves on
    /// to `next`; refused, the refusal is recorded under the round and permit
    /// and the operation moves to `attention` with the round unconfirmed.
    /// The request must be the operation's current round of this database
    /// generation under its permit. A round already decided is reported as
    /// the records establish it, registering nothing; a round in `attention`
    /// without a recorded refusal is a conflict, never a refusal.
    pub fn register_generated(
        &self,
        request: &RegistrationRequest,
        next: Phase,
    ) -> Result<Registered, PersistenceError> {
        self.register_round(request, next, &|label, project_id, context| {
            self.business(&request.operation_id, request.round, label, project_id, context)
        })
    }

    /// [`Write::register_generated`] with the rows `business` makes. A refusal
    /// is recorded, and the round waits in `attention` for the explicit retry
    /// (REG-02); that of an operation that is registered by its own job alone
    /// (`super::conversions::rewrites`) closes the round instead: what it was to
    /// register is taken back, and it is never asked for again.
    pub(super) fn register_round(
        &self,
        request: &RegistrationRequest,
        next: Phase,
        business: Business<'_>,
    ) -> Result<Registered, PersistenceError> {
        let id = &request.operation_id;
        if request.generation != self.generation {
            return Err(PersistenceError::GenerationMismatch);
        }
        let state = self.operation_state(id)?;
        let (label, project_id, context): (String, Option<i64>, Option<String>) = self.conn.query_row(
            "SELECT label, project_id, registration_context FROM native_operations WHERE operation_id = ?1",
            [id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if !registers_natively(&label) {
            return Err(PersistenceError::Conflict(format!(
                "{}: a {label:?} operation is not registered as a generated operation",
                id.as_str()
            )));
        }
        let refusal = self.refusal(id, request.round)?;
        if let Some((permit, reply)) = self.receipt(id, request.round)? {
            if permit != request.permit_token || refusal.is_some() {
                return Err(PersistenceError::Conflict(format!(
                    "round {} of {} is committed under another permit, or also refused",
                    request.round,
                    id.as_str()
                )));
            }
            self.settle_round(id, request.round, next, false, &mut None)?;
            return Ok(Registered::Committed { reply, replayed: true });
        }
        // A receipt already committed stays authoritative (above); nothing
        // new is registered for malformed category evidence, recorded on any
        // member, whatever the operation's label (RC-02 Finding 3).
        if let Some(why) = super::category::withheld(self.conn, id)? {
            return Err(PersistenceError::Conflict(why));
        }
        if state.round != request.round || state.permit_token.as_deref() != Some(request.permit_token.as_str()) {
            return Err(PersistenceError::Conflict(format!(
                "round {} of {} is not its current round under this permit",
                request.round,
                id.as_str()
            )));
        }
        if refusal.as_ref().is_some_and(|(permit, _)| *permit != request.permit_token) {
            return Err(PersistenceError::Conflict(format!(
                "round {} of {} was refused under another permit",
                request.round,
                id.as_str()
            )));
        }
        match state.phase.as_str() {
            // The explicit retry removes the refusal it requests again.
            phase if phase == Phase::Registering.as_str() && refusal.is_none() => {}
            phase if phase == Phase::Registering.as_str() => {
                return Err(PersistenceError::Conflict(format!(
                    "round {} of {} is being registered while its refusal is still recorded",
                    request.round,
                    id.as_str()
                )));
            }
            phase if phase == Phase::Attention.as_str() => {
                return match refusal {
                    Some((_, reason)) => Ok(Registered::Refused(reason)),
                    None => Err(PersistenceError::Conflict(format!(
                        "round {} of {} waits in attention with no recorded refusal: unconfirmed, never refused \
                         by itself",
                        request.round,
                        id.as_str()
                    ))),
                };
            }
            _ => {
                return Err(PersistenceError::Conflict(format!(
                    "{} is no longer registering round {}",
                    id.as_str(),
                    request.round
                )));
            }
        }
        if self.count_members(id, request.round)? == 0 {
            return Err(PersistenceError::Conflict(format!(
                "round {} of {} has no members",
                request.round,
                id.as_str()
            )));
        }

        self.conn.execute_batch("SAVEPOINT generated_registration")?;
        let decided = match project_id {
            Some(project_id) => business(&label, project_id, context),
            None => Ok(Err("the operation names no project".to_owned())),
        };
        match decided {
            Ok(Ok(registered)) => {
                self.conn.execute_batch("RELEASE generated_registration")?;
                // REG-05: the identities captured with the business rows, in
                // the same transaction; the receipt carries their count under
                // a versioned marker, never the identities themselves.
                let identities: i64 = self.conn.query_row(
                    "SELECT count(*) FROM native_registration_identities
                     WHERE operation_id = ?1 AND registration_round = ?2",
                    params![id.as_str(), request.round],
                    |row| row.get(0),
                )?;
                let reply = committed_reply(registered, identities);
                self.conn.execute(
                    "INSERT INTO native_registration_receipts
                        (operation_id, registration_round, permit_token, reply, committed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id.as_str(), request.round, request.permit_token, reply, super::now_ms()],
                )?;
                self.settle_round(id, request.round, next, false, &mut None)?;
                Ok(Registered::Committed { reply, replayed: false })
            }
            Ok(Err(refusal)) => {
                self.conn
                    .execute_batch("ROLLBACK TO generated_registration; RELEASE generated_registration")?;
                let reason = bounded(&refusal);
                if super::conversions::rewrites(&label) {
                    self.close_round(id, &state, Phase::Registering)?;
                    return Ok(Registered::Refused(reason));
                }
                // The record and the settlement commit together or not at
                // all: a refusal is never recorded for a round that stays
                // `registering`, and no round reaches `attention` refused
                // without it.
                self.conn.execute(
                    "INSERT INTO native_registration_refusals
                        (operation_id, registration_round, permit_token, reason, refused_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id.as_str(), request.round, request.permit_token, reason, super::now_ms()],
                )?;
                self.settle_round(id, request.round, next, true, &mut None)?;
                Ok(Registered::Refused(reason))
            }
            // The whole transaction rolls back with the error.
            Err(error) => Err(error),
        }
    }

    /// The standing of `request` in the records, read without changing
    /// anything. Read in the transaction that then registers the round, it
    /// decides whether [`Write::register_generated`] is attempted at all;
    /// read alone, it reconciles an uncertain commit from the receipt.
    pub fn registration_standing(&self, request: &RegistrationRequest) -> Result<Standing, PersistenceError> {
        let id = &request.operation_id;
        let unauthorized = |why: &str| {
            Ok(Standing::Unauthorized {
                authority: Authority::Operation,
                reason: format!("{}: {why}", id.as_str()),
            })
        };
        if request.generation != self.generation {
            return Ok(Standing::Unauthorized {
                authority: Authority::Generation,
                reason: format!("{}: the request names another database generation", id.as_str()),
            });
        }
        let record: Option<(String, String, String, String, u32, Option<String>)> = self
            .conn
            .query_row(
                "SELECT generation, origin, label, phase, registration_round, permit_token
                 FROM native_operations WHERE operation_id = ?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )
            .optional()?;
        let Some((generation, origin, label, phase, round, permit)) = record else {
            return unauthorized("the operation does not exist");
        };
        if generation != self.generation {
            return unauthorized("the operation belongs to another database generation");
        }
        if origin != "native" {
            return unauthorized("an adopted legacy record is never registered");
        }
        if !registers_natively(&label) {
            return unauthorized("the operation is not a generated operation");
        }
        let contradicted = |why: &str| Ok(Standing::Contradicted(format!("{}: round {} {why}", id.as_str(), request.round)));
        let refusal = self.refusal(id, request.round)?;
        if let Some((committed, reply)) = self.receipt(id, request.round)? {
            return if committed != request.permit_token {
                contradicted("is committed under another permit")
            } else if refusal.is_some() {
                contradicted("has both a receipt and a recorded refusal")
            } else {
                Ok(Standing::Committed(reply))
            };
        }
        let current = round == request.round && permit.as_deref() == Some(request.permit_token.as_str());
        match &refusal {
            Some((refused, _)) if *refused != request.permit_token => {
                return contradicted("was refused under another permit");
            }
            Some(_) if !current => return contradicted("was refused, yet it is not the current round"),
            _ if !current => return unauthorized("the round is not its current round under this permit"),
            _ => {}
        }
        Ok(match (phase.as_str(), refusal) {
            ("registering", None) => Standing::Registering,
            ("registering", Some(_)) => {
                return contradicted("is being registered while its refusal is still recorded");
            }
            ("attention", Some((_, reason))) => Standing::Refused(reason),
            ("attention", None) => Standing::Unconfirmed,
            (other, _) => Standing::Contradicted(format!(
                "{}: round {} has no receipt, yet its operation is {other}",
                id.as_str(),
                request.round
            )),
        })
    }

    /// Whether the current round of the operation `id` may be requested
    /// again automatically (REG-03), read from the records without changing
    /// anything: the round's standing under its own current permit
    /// ([`Write::registration_standing`]), so a committed receipt is
    /// recognized first and a recorded refusal is never taken for an
    /// unconfirmed round. A removal round or a closed round is never
    /// requested again.
    pub fn reattempt_standing(&self, id: &OperationId) -> Result<Reattempt, PersistenceError> {
        let unauthorized = |why: &str| {
            Ok(Reattempt::Ineligible(Standing::Unauthorized {
                authority: Authority::Operation,
                reason: format!("{}: {why}", id.as_str()),
            }))
        };
        let current: Option<(u32, Option<String>)> = self
            .conn
            .query_row(
                "SELECT registration_round, permit_token FROM native_operations WHERE operation_id = ?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((round, permit)) = current else {
            return unauthorized("the operation does not exist");
        };
        let Some(permit) = permit.filter(|permit| round > 0 && permit != CLOSED_PERMIT) else {
            return unauthorized("the operation has no open registration round");
        };
        let request = RegistrationRequest {
            operation_id: id.clone(),
            generation: self.generation.to_owned(),
            round,
            permit_token: permit,
        };
        match self.registration_standing(&request)? {
            Standing::Unconfirmed if self.removal_round(id, round)? => {
                unauthorized("a removal round is closed and what it captured restored, never requested again")
            }
            Standing::Unconfirmed => match super::category::withheld(self.conn, id)? {
                // Already names the operation.
                Some(reason) => Ok(Reattempt::Ineligible(Standing::Unauthorized {
                    authority: Authority::Operation,
                    reason,
                })),
                None => Ok(Reattempt::Eligible(request)),
            },
            standing => Ok(Reattempt::Ineligible(standing)),
        }
    }

    /// Requests an unconfirmed round again automatically (REG-03): moves its
    /// operation from `attention` back to `registering` under the same round,
    /// members and permit, and returns that request, only when
    /// [`Write::reattempt_standing`] finds it eligible in this same
    /// transaction. Nothing physical is repeated: the request registers the
    /// recorded facts of effects already applied, and their protection is
    /// unchanged. A recorded refusal, or any other standing, is refused as a
    /// conflict, changing nothing; a refusal needs the explicit retry
    /// (`Write::retry_registration`).
    pub fn reattempt_registration(&self, id: &OperationId) -> Result<RegistrationRequest, PersistenceError> {
        match self.reattempt_standing(id)? {
            Reattempt::Eligible(request) => {
                self.advance(id, Phase::Attention, Phase::Registering)?;
                Ok(request)
            }
            Reattempt::Ineligible(standing) => Err(PersistenceError::Conflict(format!(
                "{}: the round is not requested again automatically: {standing:?}",
                id.as_str()
            ))),
        }
    }

    /// Reads the members of `round` with an ordinal within `ordinals`, in
    /// ordinal order, one at a time: each is read whole, handed to `visit`
    /// and dropped before the next is read, until `visit` stops the reading
    /// with what it found.
    fn each_member<B>(
        &self,
        id: &OperationId,
        round: u32,
        (after, before): Ordinals,
        mut visit: impl FnMut(Member) -> Visited<B>,
    ) -> Visited<B> {
        let mut statement = self.conn.prepare(
            "SELECT ordinal, effect, path, registration_context FROM native_operation_items
             WHERE operation_id = ?1 AND registered_round = ?2 AND ordinal > ?3 AND ordinal < ?4
             ORDER BY ordinal",
        )?;
        let mut rows = statement.query(params![id.as_str(), round, after, before])?;
        let mut visited = on();
        while let Some(row) = rows.next()? {
            #[cfg(test)]
            observed::row(false);
            if let ControlFlow::Break(found) = visit(Member::read(row)?)? {
                visited = stop(found);
                break;
            }
        }
        drop(rows);
        #[cfg(test)]
        observed::statement(false, &statement);
        visited
    }

    /// [`Write::each_member`] of the published members only: a captured
    /// incumbent registers nothing of its own.
    fn each_publication<B>(
        &self,
        id: &OperationId,
        round: u32,
        ordinals: Ordinals,
        mut visit: impl FnMut(Member) -> Visited<B>,
    ) -> Visited<B> {
        self.each_member(id, round, ordinals, |member| {
            if member.effect == "capture" { on() } else { visit(member) }
        })
    }

    /// The number of members of `round`. Each is read whole, as every later
    /// reading reads it, so a member that cannot be read fails the attempt
    /// before any business decision, as when the round was read at once.
    fn count_members(&self, id: &OperationId, round: u32) -> Result<usize, PersistenceError> {
        let mut count = 0usize;
        let ControlFlow::Continue(()) = self.each_member::<std::convert::Infallible>(id, round, ALL, |_| {
            count += 1;
            on()
        })?;
        Ok(count)
    }

    /// The business rows of the round: the number of outputs registered.
    /// The operation's context is decoded, and its text dropped, before any
    /// member is read.
    fn business(
        &self,
        id: &OperationId,
        round: u32,
        label: &str,
        project_id: i64,
        context: Option<String>,
    ) -> Decided<usize> {
        if project_id > 0 && !self.project_exists(project_id)? {
            return Ok(Err("the project no longer exists".to_owned()));
        }
        let context = context.and_then(|text| decoded(&text, &OPERATION_SHAPE));
        let version = context.as_ref().and_then(|c| c.get("version")).and_then(Value::as_i64);
        let operation = context.as_ref().and_then(|c| c.get("operation")).and_then(Value::as_str);
        let supported = matches!(version, Some(HISTORICAL_VERSION | VERSION)) && project_id > 0;
        match (label, operation) {
            (ARCHIVE_LABEL, Some("archives")) if supported => {
                if version == Some(VERSION) {
                    self.archives(id, round, project_id)
                } else {
                    self.historical_archives(id, round, project_id)
                }
            }
            (WATERMARK_LABEL | REMOVING, Some("watermark")) if supported && (label == WATERMARK_LABEL || version == Some(VERSION)) => {
                let context = context.as_ref().expect("supported implies a context");
                let watermark_id = context.get("watermarkId").and_then(positive);
                let mode = context.get("mode").and_then(Value::as_str);
                let (Some(watermark_id), Some(mode)) = (watermark_id, mode) else {
                    return Ok(Err("the registration round is not a native Watermark operation".to_owned()));
                };
                if version == Some(VERSION) {
                    Ok(match self.watermarks(id, round, project_id, watermark_id, mode)? {
                        Ok(outputs) if label == REMOVING => self.removed_sources(id, round, project_id)?.map(|()| outputs),
                        decided => decided,
                    })
                } else {
                    self.historical_watermarks(id, round, project_id, watermark_id, mode)
                }
            }
            // Its facts are read from storage after its effects, not recorded, so
            // nothing but its own job can register it.
            (label, _) if super::conversions::rewrites(label) => Err(PersistenceError::Conflict(format!(
                "{}: a {}'s round is registered only by its own transaction",
                id.as_str(),
                super::conversions::noun(label)
            ))),
            _ => Ok(Err(format!("the registration round is not a native {label} operation"))),
        }
    }

    /// Version 2 Archive: each archive's artifact row inserted or updated
    /// under its admitted authorization, and its indexed comic companion's
    /// source facts with it. Every publication is validated, in one reading,
    /// before the first statement.
    fn archives(&self, id: &OperationId, round: u32, project_id: i64) -> Decided<usize> {
        let invalid = |ordinal: u32| format!("the registration round's item {ordinal} is not a native Archive publication");
        let mut archives = 0usize;
        let validated = self.each_publication(id, round, ALL, |member| match archive_publication(&member) {
            Some((_, authorization, _)) if authorization.watermark.is_none() => {
                archives += 1;
                on()
            }
            _ => stop(invalid(member.ordinal)),
        })?;
        if let Err(refusal) = refusal(validated) {
            return Ok(Err(refusal));
        }
        let applied = self.each_publication(id, round, ALL, |member| {
            let Some(publication) = archive_publication(&member) else {
                return Err(changed());
            };
            Ok(match self.archive_row(id, round, project_id, &member, publication)? {
                Ok(()) => ControlFlow::Continue(()),
                Err(refusal) => ControlFlow::Break(refusal),
            })
        })?;
        Ok(refusal(applied).map(|()| archives))
    }

    /// The artifact row of the archive `member` published, inserted or updated
    /// under its admitted authorization, and its indexed comic companion's
    /// source facts with it. An archive of watermarked images is the
    /// Watermark's, referenced as its images are ([`Write::watermarks`]).
    fn archive_row(
        &self,
        id: &OperationId,
        round: u32,
        project_id: i64,
        member: &Member,
        (facts, authorization, comic_type): (Facts, ArchiveAuthorization, Option<String>),
    ) -> Decided<()> {
        const IDENTITY: &str = "EXISTS (SELECT 1 FROM watermarks WHERE id = :watermark AND storage_key = :storage_key)";
        let producer = authorization.producer();
        let ArchiveAuthorization { kind, artifact, comic, watermark } = authorization;
        let mode = watermark.as_ref().map_or("standalone", |watermark| watermark.mode.as_str());
        let (watermark_id, storage_key) =
            watermark.as_ref().map_or((None, None), |watermark| (Some(watermark.id), Some(watermark.storage_key.as_str())));
        let row = match artifact {
            None => self.refusing(self.conn.query_row(
                &format!(
                    "INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, generated_mode,
                         generated_watermark_id, sha256, size_bytes, output_provenance)
                     VALUES (:project, :path, :kind, :producer, :mode, CASE WHEN {IDENTITY} THEN :watermark END,
                         :sha256, :size, :provenance)
                     RETURNING id"
                ),
                named_params! {
                    ":project": project_id, ":path": member.path, ":kind": kind, ":producer": producer, ":mode": mode,
                    ":watermark": watermark_id, ":storage_key": storage_key, ":sha256": facts.sha256,
                    ":size": facts.size_bytes, ":provenance": facts.provenance,
                },
                |row| row.get::<_, i64>(0),
            ).optional())?,
            Some(artifact) => self.refusing(self.conn.query_row(
                &format!(
                    "UPDATE generated_artifacts
                     SET sha256 = :sha256, size_bytes = :size, generated_mode = :mode,
                         generated_watermark_id = CASE WHEN {IDENTITY} THEN :watermark END,
                         output_provenance = :provenance, updated_at = datetime('now')
                     WHERE project_id = :project AND id = :id AND relative_path = :path AND kind = :kind
                       AND generated_by = :producer AND sha256 = :expected
                       AND generated_watermark_id IS CASE WHEN {IDENTITY} THEN :watermark END
                       AND output_provenance IS :expected_provenance
                     RETURNING id"
                ),
                named_params! {
                    ":sha256": facts.sha256, ":size": facts.size_bytes, ":provenance": facts.provenance, ":mode": mode,
                    ":watermark": watermark_id, ":storage_key": storage_key,
                    ":project": project_id, ":id": artifact.id, ":path": member.path, ":kind": kind,
                    ":producer": producer, ":expected": artifact.sha256,
                    ":expected_provenance": artifact.output_provenance,
                },
                |row| row.get::<_, i64>(0),
            ).optional())?,
        };
        match row {
            Err(refusal) => return Ok(Err(refusal)),
            Ok(None) => return Ok(Err("the native Archive registration did not match its admitted authorization".to_owned())),
            Ok(Some(entity)) => self.record_identity(id, round, member.ordinal, ARTIFACT, entity)?,
        }
        if let Some(comic) = comic {
            let updated = self.refusing(self.conn.query_row(
                &format!(
                    "UPDATE assets
                     SET size_bytes = ?1, modified_at = ?2, source_animated = NULL,
                         source_generation = source_generation + 1, is_present = 1,
                         last_seen_at = datetime('now'), missing_since = NULL, updated_at = datetime('now')
                     WHERE project_id = ?3 AND id = ?4 AND relative_path = ?5
                       AND lower(extension) = ?6 AND source_generation < {MAX_SAFE}
                     RETURNING id"
                ),
                params![facts.size_bytes, facts.modified_at, project_id, comic, member.path, comic_type],
                |row| row.get::<_, i64>(0),
            ).optional())?;
            match updated {
                Err(refusal) => return Ok(Err(refusal)),
                Ok(None) => {
                    return Ok(Err(
                        "the indexed comic of a native Archive no longer matches its admitted authorization"
                            .to_owned(),
                    ));
                }
                Ok(Some(entity)) => self.record_identity(id, round, member.ordinal, ASSET, entity)?,
            }
        }
        Ok(Ok(()))
    }

    /// Deletes the rows of the sources a Watermark took out, in the transaction
    /// that registers what it made of them: where none of them is now of a
    /// published release, and each is still recorded where it was. A source is a
    /// capture of the round that no replacement follows. Its asset is the one
    /// the images made of it name, which follow the selection as the captures
    /// do, so both are read once.
    fn removed_sources(&self, id: &OperationId, round: u32, project_id: i64) -> Decided<()> {
        let mut captures = self.conn.prepare(
            "SELECT path FROM native_operation_items AS item
             WHERE operation_id = ?1 AND registered_round = ?2 AND effect = 'capture'
               AND NOT EXISTS (SELECT 1 FROM native_operation_items AS replacement
                   WHERE replacement.operation_id = item.operation_id AND replacement.ordinal = item.ordinal + 1
                     AND replacement.effect = 'replace' AND replacement.path = item.path)
             ORDER BY ordinal",
        )?;
        let mut images = self.conn.prepare(
            "SELECT json_extract(registration_context, '$.authorization.watermark.source.id'),
                    json_extract(registration_context, '$.authorization.watermark.source.path')
             FROM native_operation_items
             WHERE operation_id = ?1 AND registered_round = ?2 AND effect <> 'capture'
               AND json_type(registration_context, '$.authorization.watermark') IS NOT NULL
             ORDER BY ordinal",
        )?;
        let mut published = self.conn.prepare(IN_PUBLISHED)?;
        let mut deleting = self
            .conn
            .prepare(&format!("DELETE FROM assets WHERE project_id = ?1 AND id = ?2 AND {SEPARATED} = ?3"))?;
        let mut captures = captures.query(params![id.as_str(), round])?;
        let mut images = images.query(params![id.as_str(), round])?;
        let mut removed = 0usize;
        while let Some(capture) = captures.next()? {
            self.check_interrupted()?;
            let path: String = capture.get(0)?;
            let asset = loop {
                match images.next()? {
                    Some(image) if image.get_ref(1)?.as_str().ok() == Some(path.as_str()) => break image.get::<_, i64>(0)?,
                    Some(_) => {}
                    None => return Ok(Err(format!("nothing was made of the source {:?}", crate::specification::shown(&path)))),
                }
            };
            if published.exists(params![asset, project_id])? {
                return Ok(Err(published_refusal(&[asset])));
            }
            if deleting.execute(params![project_id, asset, path])? != 1 {
                return Ok(Err(format!("asset {asset} is no longer recorded at {:?}", crate::specification::shown(&path))));
            }
            removed += 1;
        }
        Ok(if removed > 0 { Ok(()) } else { Err("no source was taken out".to_owned()) })
    }

    /// Version 2 Watermark: each image's row inserted, or the owned row
    /// planning read updated under its generated facts, and each archive's. The managed Watermark
    /// is referenced only while the admitted original (identifier and unique
    /// storage key) still exists (WP3-D4). Every publication is validated, in
    /// one reading, before the first statement.
    fn watermarks(&self, id: &OperationId, round: u32, project_id: i64, watermark_id: i64, mode: &str) -> Decided<usize> {
        let invalid = |ordinal: u32| format!("the registration round's item {ordinal} is not a native Watermark publication");
        let mut outputs = 0usize;
        let validated = self.each_publication(id, round, ALL, |member| {
            let valid = watermark_publication(&member, watermark_id, mode).is_some()
                || watermark_archive(&member, watermark_id, mode).is_some();
            if !valid {
                return stop(invalid(member.ordinal));
            }
            outputs += 1;
            on()
        })?;
        if let Err(refusal) = refusal(validated) {
            return Ok(Err(refusal));
        }
        const IDENTITY: &str = "EXISTS (SELECT 1 FROM watermarks WHERE id = :watermark AND storage_key = :storage_key)";
        let applied = self.each_publication(id, round, ALL, |member| {
            let Some((facts, authorization, filename, extension)) = watermark_publication(&member, watermark_id, mode)
            else {
                let archive = watermark_archive(&member, watermark_id, mode).ok_or_else(changed)?;
                return Ok(match self.archive_row(id, round, project_id, &member, archive)? {
                    Ok(()) => ControlFlow::Continue(()),
                    Err(refusal) => ControlFlow::Break(refusal),
                });
            };
            let WatermarkAuthorization { watermark, mode, variant, source, category, nested_path, destination } =
                authorization;
            let animated: Option<i64> = (extension == "webp").then_some(0);
            // An update keeps the row's category (`category_id IS :category`),
            // so only an insertion writes the deferred reference.
            if destination.is_none()
                && let Err(refusal) = self.category_exists(project_id, &category.map_or(Sql::Null, Sql::Integer))?
            {
                return stop(refusal);
            }
            let row = match destination {
                None => self.refusing(self.conn.query_row(
                    &format!(
                        "INSERT INTO assets (project_id, relative_path, category_id, nested_path, filename, extension,
                             mime_type, size_bytes, modified_at, source_animated, is_present, last_seen_at,
                             missing_since, generated_by, generated_source_asset_id, generated_source_relative_path,
                             generated_mode, generated_variant, generated_output_sha256, generated_watermark_id,
                             generated_output_provenance)
                         VALUES (:project, :path, :category, :nested, :filename, :extension, :mime, :size, :modified,
                             :animated, 1, datetime('now'), NULL, 'watermark', :source, :source_path, :mode, :variant,
                             :sha256, CASE WHEN {IDENTITY} THEN :watermark END, :provenance)
                         RETURNING id"
                    ),
                    named_params! {
                        ":project": project_id, ":path": member.path, ":category": category, ":nested": nested_path,
                        ":filename": filename, ":extension": extension, ":mime": mime(&extension),
                        ":size": facts.size_bytes, ":modified": facts.modified_at, ":animated": animated,
                        ":source": source.0, ":source_path": source.1, ":mode": mode, ":variant": variant,
                        ":sha256": facts.sha256, ":watermark": watermark.0, ":storage_key": watermark.1,
                        ":provenance": facts.provenance,
                    },
                    |row| row.get::<_, i64>(0),
                ).optional())?,
                Some(expected) => self.refusing(self.conn.query_row(
                    &format!(
                        "UPDATE assets
                         SET filename = :filename, extension = :extension, mime_type = :mime,
                             size_bytes = :size, modified_at = :modified, source_animated = :animated,
                             is_present = 1, last_seen_at = datetime('now'), missing_since = NULL,
                             generated_source_asset_id = :source, generated_source_relative_path = :source_path,
                             generated_mode = :mode, generated_variant = :variant, generated_output_sha256 = :sha256,
                             generated_watermark_id = CASE WHEN {IDENTITY} THEN :watermark END,
                             generated_output_provenance = :provenance,
                             source_generation = source_generation + 1, updated_at = datetime('now')
                         WHERE project_id = :project AND id = :id AND relative_path = :path
                           AND generated_by = 'watermark'
                           AND generated_source_asset_id IS :expected_source
                           AND generated_source_relative_path IS :expected_source_path
                           AND generated_mode IS :expected_mode AND generated_variant IS :expected_variant
                           AND generated_output_sha256 IS :expected_sha256
                           AND generated_output_provenance IS :expected_provenance
                           AND category_id IS :category AND nested_path = :nested
                           AND ((generated_watermark_id IS :expected_watermark AND {IDENTITY})
                             OR (generated_watermark_id IS NULL AND NOT {IDENTITY}))
                           AND source_generation < {MAX_SAFE}
                         RETURNING id"
                    ),
                    named_params! {
                        ":project": project_id, ":id": expected.id, ":path": member.path, ":category": category,
                        ":nested": nested_path, ":filename": filename, ":extension": extension,
                        ":mime": mime(&extension), ":size": facts.size_bytes, ":modified": facts.modified_at,
                        ":animated": animated, ":source": source.0, ":source_path": source.1, ":mode": mode,
                        ":variant": variant, ":sha256": facts.sha256, ":watermark": watermark.0,
                        ":storage_key": watermark.1, ":provenance": facts.provenance,
                        ":expected_source": expected.source_asset_id,
                        ":expected_source_path": expected.source_relative_path, ":expected_mode": expected.mode,
                        ":expected_variant": expected.variant, ":expected_sha256": expected.sha256,
                        ":expected_provenance": expected.provenance, ":expected_watermark": expected.watermark_id,
                    },
                    |row| row.get::<_, i64>(0),
                ).optional())?,
            };
            match row {
                Err(refusal) => stop(refusal),
                Ok(None) => stop("the native Watermark output registration did not match its admitted authorization".to_owned()),
                Ok(Some(entity)) => {
                    self.record_identity(id, round, member.ordinal, ASSET, entity)?;
                    on()
                }
            }
        })?;
        Ok(refusal(applied).map(|()| outputs))
    }

    /// Version 1 Archive: the artifact changes and captured comic-source
    /// updates its plans recorded, under their recorded expectations. The
    /// publications are validated and the comic updates checked before any
    /// statement; the comic updates are applied first, then the replacements
    /// and then the new artifacts, each in ordinal order, as the plans were
    /// applied.
    fn historical_archives(&self, id: &OperationId, round: u32, project_id: i64) -> Decided<usize> {
        let mut plans = 0usize;
        let validated = self.each_publication(id, round, ALL, |member| {
            let valid = Facts::read(&member, false)
                .is_some_and(|facts| member.effect != "replace" || facts.historical_artifact().is_some());
            if !valid {
                return stop(format!("the registration round's item {} is not a native Archive publication", member.ordinal));
            }
            plans += 1;
            on()
        })?;
        if let Err(refusal) = refusal(validated) {
            return Ok(Err(refusal));
        }
        let historical = |why: &str| format!("a historical Archive registration was refused: {why}");
        if let Some(why) = self.historical_comic_conflict(id, round)? {
            return Ok(Err(historical(why)));
        }
        let comics = self.each_publication(id, round, ALL, |member| {
            let facts = validated_facts(&member)?;
            let Some(update) = facts.historical_comic().and_then(ComicUpdate::read) else { return on() };
            let updated = self.refusing(self.conn.query_row(
                "UPDATE assets
                 SET size_bytes = ?1, modified_at = ?2, source_animated = NULL,
                     source_generation = source_generation + 1, is_present = 1,
                     last_seen_at = datetime('now'), missing_since = NULL, updated_at = datetime('now')
                 WHERE project_id = ?3 AND id = ?4 AND relative_path = ?5
                   AND extension = ?6 AND size_bytes = ?7 AND modified_at IS ?8
                   AND is_present = ?9 AND source_animated IS ?10 AND source_generation = ?11
                 RETURNING id",
                params![
                    facts.size_bytes, facts.modified_at, project_id, update.asset_id, update.path,
                    update.extension, update.size_bytes, update.modified_at, update.present, update.animated,
                    update.generation
                ],
                |row| row.get::<_, i64>(0),
            ).optional())?;
            match updated {
                Err(refusal) => stop(refusal),
                Ok(None) => stop(historical("the comic source update did not match the expected database state")),
                Ok(Some(entity)) => {
                    self.record_identity(id, round, member.ordinal, ASSET, entity)?;
                    on()
                }
            }
        })?;
        if let Err(refusal) = refusal(comics) {
            return Ok(Err(refusal));
        }
        // Replacements before new artifacts, as the plans were applied: one
        // reading of the members for each.
        for replacements in [true, false] {
            let applied = self.each_publication(id, round, ALL, |member| {
                let facts = validated_facts(&member)?;
                let artifact = facts.historical_artifact();
                if artifact.is_some() != replacements {
                    return on();
                }
                let Some(kind) = facts.plan.get("kind").and_then(Value::as_str) else {
                    return stop(historical("its plan names no artifact kind"));
                };
                let row = match artifact {
                    Some(artifact) => {
                        let (Ok(artifact_id), Ok(expected), Ok(expected_provenance)) = (
                            sql(artifact.get("id")),
                            sql(artifact.get("sha256")),
                            sql(artifact.get("output_provenance")),
                        ) else {
                            return stop(historical("its recorded artifact is malformed"));
                        };
                        self.refusing(self.conn.query_row(
                            "UPDATE generated_artifacts
                             SET sha256 = ?1, size_bytes = ?2, generated_by = ?3, generated_mode = 'standalone',
                                 generated_watermark_id = NULL, output_provenance = ?4, updated_at = datetime('now')
                             WHERE project_id = ?5 AND id = ?6 AND relative_path = ?7 AND kind = ?8 AND sha256 = ?9
                               AND generated_watermark_id IS NULL AND output_provenance IS ?10
                             RETURNING id",
                            params![
                                facts.sha256, facts.size_bytes, ARCHIVE_PRODUCER, facts.provenance, project_id,
                                artifact_id, member.path, kind, expected, expected_provenance
                            ],
                            |row| row.get::<_, i64>(0),
                        ).optional())?
                    }
                    None => self.refusing(self.conn.query_row(
                        "INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, generated_mode,
                             generated_watermark_id, sha256, size_bytes, output_provenance)
                         VALUES (?1, ?2, ?3, ?4, 'standalone', NULL, ?5, ?6, ?7)
                         RETURNING id",
                        params![project_id, member.path, kind, ARCHIVE_PRODUCER, facts.sha256, facts.size_bytes, facts.provenance],
                        |row| row.get::<_, i64>(0),
                    ).optional())?,
                };
                match row {
                    Err(refusal) => stop(refusal),
                    Ok(None) => stop(historical("the generated artifact replacement did not match the expected database state")),
                    Ok(Some(entity)) => {
                        self.record_identity(id, round, member.ordinal, ARTIFACT, entity)?;
                        on()
                    }
                }
            })?;
            if let Err(refusal) = refusal(applied) {
                return Ok(Err(refusal));
            }
        }
        Ok(Ok(plans))
    }

    /// The comic source updates' own validation (version 1 Archive), before
    /// any statement, with the decision reading every plan at once made: in
    /// ordinal order, the first update that cannot be read, or that
    /// conflicts with its publication destination, refuses the round. An
    /// update conflicts when the round has no single publication at its path,
    /// when that publication recorded another size than the update's own
    /// publication, or when an earlier update names the same asset or path.
    ///
    /// The updates are compared in blocks, so that nothing held grows with
    /// the round (D2-REG01): a block ([`ComicBlock`]) keeps the asset, path
    /// and publication size of at most [`COMIC_BLOCK_KEYS`] updates and
    /// [`COMIC_BLOCK_PATH_BYTES`] of their paths, each compared with the
    /// block's earlier ones as it is read. Once the block is read, one more
    /// reading of the round ([`Write::compare_block`]) counts the
    /// publications at each kept update's path and compares the block with
    /// every earlier update, so each block costs two readings whatever the
    /// number of its updates.
    ///
    /// Every conflict of a kept update refuses the round with the same
    /// reason, and every kept update comes before whatever stopped the
    /// block, so a kept update's conflict, found after the block was read,
    /// decides the round before the block's stop, exactly as the update's
    /// own place in ordinal order does.
    ///
    /// Earlier validation in this transaction read every publication whole,
    /// and the transaction changes no member before these readings, so they
    /// read only the members they compare (`COMIC_SHAPE`, `Node::fields`); a
    /// member that no longer reads as validated fails the attempt
    /// ([`changed`]).
    fn historical_comic_conflict(&self, id: &OperationId, round: u32) -> Result<Option<&'static str>, PersistenceError> {
        const UNREADABLE: &str = "a comic source update requires a canonical comic path and captured source state";
        const CONFLICTING: &str = "a comic source update conflicts with its publication destination";
        let mut checked = -1i64;
        loop {
            self.check_interrupted()?;
            #[cfg(test)]
            observed::block();
            let earlier = checked;
            let mut kept = ComicBlock::new();
            let block = self.each_publication(id, round, (checked, i64::MAX), |member| {
                let (comic, size_bytes) = comic_facts(&member)?;
                let Some(comic) = comic else {
                    checked = i64::from(member.ordinal);
                    return on();
                };
                let Some(update) = ComicUpdate::read(&comic) else { return stop(Some(UNREADABLE)) };
                if kept.is_full_for(update.path) {
                    // This update starts the next block.
                    return stop(None);
                }
                if !kept.keep(update.asset_id, update.path, size_bytes) {
                    return stop(Some(CONFLICTING));
                }
                checked = i64::from(member.ordinal);
                on()
            })?;
            if !kept.is_empty() && self.compare_block(id, round, earlier, &mut kept)? {
                return Ok(Some(CONFLICTING));
            }
            match block {
                ControlFlow::Continue(()) => return Ok(None),
                ControlFlow::Break(Some(why)) => return Ok(Some(why)),
                ControlFlow::Break(None) => {}
            }
        }
    }

    /// Whether a kept update of `block` conflicts with the rest of the round,
    /// in one reading of the round's members: a kept update conflicts when
    /// the round has not exactly one publication at its path, when that
    /// publication's recorded size differs from the update's own
    /// publication's, or when an update of a publication at an ordinal up to
    /// `earlier` (every earlier block's) names its asset or path. Each
    /// member is looked up in the block by its path and, up to `earlier`, by
    /// its update's asset and path, so a member costs a bounded search of the
    /// block, never a comparison with each kept update. Only a destination's
    /// size and an earlier update's asset and path are read from a context,
    /// and a destination's only at its first match.
    fn compare_block(&self, id: &OperationId, round: u32, earlier: i64, block: &mut ComicBlock) -> Result<bool, PersistenceError> {
        let mut statement = self.conn.prepare(
            "SELECT ordinal, effect, path, registration_context FROM native_operation_items
             WHERE operation_id = ?1 AND registered_round = ?2
             ORDER BY ordinal",
        )?;
        let mut rows = statement.query(params![id.as_str(), round])?;
        let mut conflicting = false;
        while let Some(row) = rows.next()? {
            self.check_interrupted()?;
            #[cfg(test)]
            observed::row(true);
            if borrowed(row, 1)? == "capture" {
                continue;
            }
            let ordinal: i64 = row.get(0)?;
            if let Some(target) = block.target_mut(borrowed(row, 2)?) {
                if target.destinations == 0 {
                    target.destination_size = destination_size(borrowed_context(row)?)?;
                }
                target.destinations = target.destinations.saturating_add(1).min(2);
            }
            if ordinal <= earlier {
                if let Some((asset_id, path)) = earlier_comic(borrowed_context(row)?)? {
                    if block.holds(asset_id, &path) {
                        conflicting = true;
                        break;
                    }
                }
            }
        }
        drop(rows);
        #[cfg(test)]
        observed::statement(true, &statement);
        Ok(conflicting
            || block.targets.iter().any(|target| target.destinations != 1 || target.destination_size != target.size_bytes))
    }

    /// Version 1 Watermark: each output's row inserted, or the destination
    /// row its plan read updated under that row's complete recorded state.
    /// Every publication is validated before any statement; the replacements
    /// are applied first and then the insertions, each in ordinal order.
    fn historical_watermarks(&self, id: &OperationId, round: u32, project_id: i64, watermark_id: i64, mode: &str) -> Decided<usize> {
        let mut outputs = 0usize;
        let validated = self.each_publication(id, round, ALL, |member| {
            let valid = Facts::read(&member, false).is_some_and(|facts| {
                let plan = &facts.plan;
                let destination = facts.historical_destination();
                plan.get("sourceAssetId").and_then(positive).is_some()
                    && plan.get("sourceRelativePath").is_some_and(Value::is_string)
                    && facts.plan_text("filename").is_some()
                    && facts.plan_text("extension").is_some()
                    && destination.is_none_or(|destination| destination.get("id").and_then(positive).is_some())
                    && (member.effect != "replace" || destination.is_some())
            });
            if !valid {
                return stop(format!("the registration round's item {} is not a native Watermark publication", member.ordinal));
            }
            outputs += 1;
            on()
        })?;
        if let Err(refusal) = refusal(validated) {
            return Ok(Err(refusal));
        }
        let historical = |why: &str| format!("a historical Watermark registration was refused: {why}");
        // Every row of the round references the managed Watermark
        // (`assets.generated_watermark_id`, an immediate foreign key): its
        // existence is the business precondition, checked here so that a
        // Watermark deleted meanwhile refuses the round instead of failing
        // it as a constraint error that no later attempt could pass.
        if !self.watermark_exists(watermark_id)? {
            return Ok(Err(historical("the managed Watermark its outputs reference no longer exists")));
        }
        // Replacements before insertions: one reading of the members for each.
        for replacements in [true, false] {
            let applied = self.each_publication(id, round, ALL, |member| {
                let facts = validated_facts(&member)?;
                let destination = facts.historical_destination();
                if destination.is_some() != replacements {
                    return on();
                }
                let plan = &facts.plan;
                let extension = facts.plan_text("extension").unwrap_or_default();
                let fields = [
                    sql(plan.get("categoryId")),
                    sql(plan.get("nestedPath").or(Some(&json!("")))),
                    sql(plan.get("variant")),
                ];
                let [Ok(category), Ok(nested), Ok(variant)] = fields else {
                    return stop(historical("its plan is malformed"));
                };
                let nested = if nested == Sql::Null { Sql::Text(String::new()) } else { nested };
                // Both the insertion and the update write the category.
                if let Err(refusal) = self.category_exists(project_id, &category)? {
                    return stop(historical(&refusal));
                }
                let (source, source_path) = (plan.get("sourceAssetId").and_then(positive), plan["sourceRelativePath"].as_str());
                let row = match destination {
                    Some(row) => {
                        let Some(generation) = row.get("source_generation").and_then(Value::as_i64).filter(|g| g.abs() <= MAX_SAFE) else {
                            return stop(historical("a replacement requires the expected source generation"));
                        };
                        let expected: Result<Vec<Sql>, ()> = [
                            "generated_source_asset_id", "generated_source_relative_path", "generated_mode",
                            "generated_variant", "generated_output_sha256", "generated_watermark_id", "provenance",
                            "extension", "size_bytes", "modified_at",
                        ]
                        .iter()
                        .map(|field| sql(row.get(*field)))
                        .collect();
                        let (Ok(expected), Ok(animated)) = (expected, number(row.get("source_animated"))) else {
                            return stop(historical("its recorded destination row is malformed"));
                        };
                        let present = i64::from(row.get("is_present").is_some_and(truthy));
                        let values: Vec<Sql> = vec![
                            Sql::Text(member.path.clone()), Sql::Text(facts.plan_text("filename").unwrap_or_default()),
                            Sql::Text(extension.clone()), Sql::Text(mime(&extension).to_owned()), category, nested,
                            Sql::Integer(facts.size_bytes), Sql::Text(facts.modified_at.clone()),
                            (extension == "webp").then_some(Sql::Integer(0)).unwrap_or(Sql::Null),
                            source.map_or(Sql::Null, Sql::Integer), Sql::Text(source_path.unwrap_or_default().to_owned()),
                            Sql::Text(mode.to_owned()), variant, Sql::Text(facts.sha256.clone()), Sql::Integer(watermark_id),
                            facts.provenance.clone().map_or(Sql::Null, Sql::Text), Sql::Integer(project_id),
                            sql(row.get("id")).unwrap_or(Sql::Null), Sql::Text(member.path.clone()),
                        ]
                        .into_iter()
                        .chain(expected)
                        .chain([Sql::Integer(present), animated, Sql::Integer(generation)])
                        .collect();
                        self.refusing(self.conn.query_row(
                            "UPDATE assets
                             SET relative_path = ?1, filename = ?2, extension = ?3, mime_type = ?4, category_id = ?5,
                                 nested_path = ?6, size_bytes = ?7, modified_at = ?8, source_animated = ?9,
                                 is_present = 1, last_seen_at = datetime('now'), missing_since = NULL,
                                 generated_by = 'watermark', generated_source_asset_id = ?10,
                                 generated_source_relative_path = ?11, generated_mode = ?12, generated_variant = ?13,
                                 generated_output_sha256 = ?14, generated_watermark_id = ?15,
                                 generated_output_provenance = ?16, source_generation = source_generation + 1,
                                 updated_at = datetime('now')
                             WHERE project_id = ?17 AND id = ?18 AND relative_path = ?19 AND generated_by = 'watermark'
                               AND generated_source_asset_id IS ?20 AND generated_source_relative_path IS ?21
                               AND generated_mode IS ?22 AND generated_variant IS ?23
                               AND generated_output_sha256 IS ?24 AND generated_watermark_id IS ?25
                               AND generated_output_provenance IS ?26 AND extension IS ?27 AND size_bytes IS ?28
                               AND modified_at IS ?29 AND is_present = ?30 AND source_animated IS ?31
                               AND source_generation = ?32
                             RETURNING id",
                            params_from_iter(values),
                            |row| row.get::<_, i64>(0),
                        ).optional())?
                    }
                    None => self.refusing(self.conn.query_row(
                        "INSERT INTO assets (project_id, relative_path, category_id, nested_path, filename, extension,
                             mime_type, size_bytes, modified_at, is_present, last_seen_at, missing_since, generated_by,
                             generated_source_asset_id, generated_source_relative_path, generated_mode,
                             generated_variant, generated_output_sha256, generated_watermark_id,
                             generated_output_provenance)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, datetime('now'), NULL, 'watermark',
                             ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                         RETURNING id",
                        params_from_iter([
                            Sql::Integer(project_id), Sql::Text(member.path.clone()), category, nested,
                            Sql::Text(facts.plan_text("filename").unwrap_or_default()), Sql::Text(extension.clone()),
                            Sql::Text(mime(&extension).to_owned()), Sql::Integer(facts.size_bytes),
                            Sql::Text(facts.modified_at.clone()), source.map_or(Sql::Null, Sql::Integer),
                            Sql::Text(source_path.unwrap_or_default().to_owned()), Sql::Text(mode.to_owned()), variant,
                            Sql::Text(facts.sha256.clone()), Sql::Integer(watermark_id),
                            facts.provenance.clone().map_or(Sql::Null, Sql::Text),
                        ]),
                        |row| row.get::<_, i64>(0),
                    ).optional())?,
                };
                match row {
                    Err(refusal) => stop(refusal),
                    Ok(None) => stop(historical("the Watermark replacement did not match the expected database state")),
                    Ok(Some(entity)) => {
                        self.record_identity(id, round, member.ordinal, ASSET, entity)?;
                        on()
                    }
                }
            })?;
            if let Err(refusal) = refusal(applied) {
                return Ok(Err(refusal));
            }
        }
        Ok(Ok(outputs))
    }

    /// A destination another catalogue row already holds (a uniqueness
    /// constraint of the destination) is a business refusal. Every other
    /// failure, another constraint included, is an error: the business
    /// preconditions a constraint would otherwise enforce (the project, an
    /// output's category, a historical round's managed Watermark) are checked
    /// explicitly before the statements, so a
    /// constraint that still fails is a consistency or implementation
    /// failure, never a decision about the round.
    pub(super) fn refusing<T>(&self, result: rusqlite::Result<T>) -> Decided<T> {
        match result {
            Ok(value) => Ok(Ok(value)),
            Err(rusqlite::Error::SqliteFailure(failure, detail))
                if matches!(
                    failure.extended_code,
                    rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE | rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY
                ) =>
            {
                Ok(Err(format!(
                    "the catalogue refused the registration: its destination is held by another row ({})",
                    detail.as_deref().unwrap_or("uniqueness constraint")
                )))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Whether the project still exists, the precondition of every business
    /// row of the round.
    pub(super) fn project_exists(&self, project_id: i64) -> Result<bool, PersistenceError> {
        Ok(self
            .conn
            .query_row("SELECT EXISTS (SELECT 1 FROM projects WHERE id = ?1)", [project_id], |row| row.get(0))?)
    }

    fn watermark_exists(&self, watermark_id: i64) -> Result<bool, PersistenceError> {
        Ok(self
            .conn
            .query_row("SELECT EXISTS (SELECT 1 FROM watermarks WHERE id = ?1)", [watermark_id], |row| row.get(0))?)
    }

    /// The category an asset row is written with must exist in the project:
    /// the catalogue's foreign key to it is deferred to the commit
    /// (`migrations/001_initial.sql`), where its failure could no longer be
    /// told from any other failed commit, so it is checked here, inside the
    /// same transaction, as the business precondition it is. `NULL` names
    /// no category.
    fn category_exists(&self, project_id: i64, category: &Sql) -> Decided<()> {
        if *category == Sql::Null {
            return Ok(Ok(()));
        }
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM project_asset_categories WHERE project_id = ?1 AND id = ?2)",
            params![project_id, category],
            |row| row.get(0),
        )?;
        Ok(if exists {
            Ok(())
        } else {
            Err("the output's category no longer exists".to_owned())
        })
    }
}

/// A version 2 Archive publication as its registration reads it: its facts,
/// its admitted authorization and its destination's comic type; `None` if it
/// is not one.
fn archive_publication(member: &Member) -> Option<(Facts, ArchiveAuthorization, Option<String>)> {
    let mut facts = Facts::read(member, true)?;
    let Some(Authorization::Archive(authorization)) = facts.authorization(member) else {
        return None;
    };
    if member.effect == "replace" && authorization.artifact.is_none() {
        return None;
    }
    let comic_type = comic_type(&member.path);
    if authorization.comic.is_some() && comic_type.is_none() {
        return None;
    }
    Some((facts, authorization, comic_type))
}

/// A version 2 archive of images watermarked with the operation's Watermark and
/// mode, as [`archive_publication`] reads it; `None` if it is not one.
fn watermark_archive(member: &Member, watermark_id: i64, mode: &str) -> Option<(Facts, ArchiveAuthorization, Option<String>)> {
    archive_publication(member).filter(|(_, authorization, _)| {
        authorization.watermark.as_ref().is_some_and(|watermark| watermark.id == watermark_id && watermark.mode == mode)
    })
}

/// A version 2 Watermark publication of the operation's Watermark and mode
/// as its registration reads it: its facts, its admitted authorization, and
/// its planned filename and extension; `None` if it is not one.
fn watermark_publication(
    member: &Member,
    watermark_id: i64,
    mode: &str,
) -> Option<(Facts, WatermarkAuthorization, String, String)> {
    let mut facts = Facts::read(member, true)?;
    let Some(Authorization::Watermark(authorization)) = facts.authorization(member) else {
        return None;
    };
    let (Some(filename), Some(extension)) = (facts.plan_text("filename"), facts.plan_text("extension")) else {
        return None;
    };
    if authorization.watermark.0 != watermark_id
        || authorization.mode != mode
        || (member.effect == "replace" && authorization.destination.is_none())
    {
        return None;
    }
    Some((facts, authorization, filename, extension))
}

/// The facts of a publication an earlier reading in the same transaction
/// validated.
fn validated_facts(member: &Member) -> Result<Facts, PersistenceError> {
    Facts::read(member, false).ok_or_else(changed)
}

/// A member validated earlier in the registration's transaction no longer
/// reads as it did. The transaction changes no member, so this is never a
/// decision about the round, only a failure of the attempt.
fn changed() -> PersistenceError {
    PersistenceError::Conflict("a registration round's member changed during its registration".to_owned())
}

/// The facts an operation recorded with a published item's context.
struct Facts {
    plan: Map<String, Value>,
    authorization: Option<Value>,
    sha256: String,
    size_bytes: i64,
    modified_at: String,
    provenance: Option<String>,
}

impl Facts {
    /// The facts of a `publish` or `replace` member whose plan names its
    /// path, with a digest, a positive size and a modification time. Only the
    /// members the registration reads are decoded ([`CONTEXT_SHAPE`]).
    fn read(member: &Member, authorized: bool) -> Option<Facts> {
        if !matches!(member.effect.as_str(), "publish" | "replace") {
            return None;
        }
        #[cfg(test)]
        observed::whole();
        let mut context = decoded(member.context.as_deref()?, &CONTEXT_SHAPE)?;
        let Some(Value::Object(plan)) = context.remove("plan") else {
            return None;
        };
        if plan.get("relativePath").and_then(Value::as_str) != Some(member.path.as_str()) {
            return None;
        }
        let sha256 = context.get("sha256").and_then(Value::as_str).filter(|s| is_sha256(s))?.to_owned();
        let size_bytes = context.get("size_bytes").and_then(positive)?;
        let modified_at = modified_at(context.get("modified")?)?;
        let provenance = context
            .get("provenance")
            .and_then(Value::as_str)
            .filter(|p| is_provenance(p))
            .map(str::to_owned);
        Some(Facts {
            authorization: if authorized { context.remove("authorization") } else { None },
            plan,
            sha256,
            size_bytes,
            modified_at,
            provenance,
        })
    }

    /// The admitted authorization bound to the item, in its canonical form.
    /// The decoded member it is read from is dropped.
    fn authorization(&mut self, member: &Member) -> Option<Authorization> {
        Authorization::parse(self.authorization.take().as_ref(), &member.path, None).ok()
    }

    fn plan_text(&self, field: &str) -> Option<String> {
        self.plan.get(field).and_then(Value::as_str).map(str::to_owned)
    }

    /// A version 1 Archive plan's recorded artifact: a replacement's.
    fn historical_artifact(&self) -> Option<&Value> {
        self.plan.get("artifact").filter(|artifact| truthy(artifact))
    }

    /// A version 1 Archive plan's captured comic source update.
    fn historical_comic(&self) -> Option<&Value> {
        self.plan.get("comicSourceUpdate").filter(|update| truthy(update))
    }

    /// A version 1 Watermark plan's recorded destination row: a
    /// replacement's.
    fn historical_destination(&self) -> Option<&Value> {
        self.plan.get("destination").filter(|destination| truthy(destination))
    }
}

/// A historical comic source update, captured when its archive was planned.
struct ComicUpdate<'v> {
    asset_id: i64,
    path: &'v str,
    extension: &'v str,
    generation: i64,
    size_bytes: i64,
    modified_at: Option<&'v str>,
    present: i64,
    animated: Sql,
}

impl<'v> ComicUpdate<'v> {
    fn read(update: &'v Value) -> Option<ComicUpdate<'v>> {
        let path = update.get("relativePath")?.as_str()?;
        let extension = update.get("expectedExtension")?.as_str()?;
        let canonical = !path.chars().any(|c| matches!(c, '\\' | ':' | '\u{0}'..='\u{1f}' | '\u{7f}'))
            && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..");
        let lower = extension.to_lowercase();
        let comic = ["cbz", "cbr", "cb7"].contains(&lower.as_str())
            && path.to_lowercase().ends_with(&format!(".{lower}"));
        let generation = update.get("expectedSourceGeneration")?.as_i64().filter(|g| (0..MAX_SAFE).contains(g))?;
        let size_bytes = update.get("expectedSizeBytes")?.as_i64().filter(|s| (0..=MAX_SAFE).contains(s))?;
        let modified_at = match update.get("expectedModifiedAt")? {
            Value::Null => None,
            Value::String(text) => Some(text.as_str()),
            _ => return None,
        };
        let flag = |value: &Value, nullable: bool| match value {
            Value::Bool(flag) => Some(Sql::Integer(i64::from(*flag))),
            Value::Number(n) if matches!(n.as_i64(), Some(0 | 1)) => Some(Sql::Integer(n.as_i64()?)),
            Value::Null if nullable => Some(Sql::Null),
            _ => None,
        };
        let Sql::Integer(present) = flag(update.get("expectedIsPresent")?, false)? else { return None };
        let animated = flag(update.get("expectedSourceAnimated")?, true)?;
        let asset_id = update.get("assetId").and_then(positive)?;
        (canonical && comic).then_some(ComicUpdate {
            asset_id,
            path,
            extension,
            generation,
            size_bytes,
            modified_at,
            present,
            animated,
        })
    }
}

/// One block of historical comic source updates
/// ([`Write::historical_comic_conflict`]): at most [`COMIC_BLOCK_KEYS`]
/// updates and [`COMIC_BLOCK_PATH_BYTES`] of their paths, each with what its
/// destination's resolution found, and the block's slots ordered by path and
/// by asset, so that finding a path or an asset in the block is a binary
/// search. Paths are compared as Rust compares strings, byte for byte, so a
/// path is found exactly when it is equal.
struct ComicBlock {
    targets: Vec<Target>,
    by_path: Vec<u16>,
    by_asset: Vec<u16>,
    path_bytes: usize,
}

/// A kept update: its asset and path, its own publication's recorded size,
/// and the publications found at its path (counted up to 2) with the first
/// one's recorded size.
struct Target {
    asset_id: i64,
    size_bytes: i64,
    destination_size: i64,
    destinations: u8,
    path: String,
}

const _: () = assert!(COMIC_BLOCK_KEYS <= u16::MAX as usize + 1);

impl ComicBlock {
    fn new() -> ComicBlock {
        ComicBlock {
            targets: Vec::with_capacity(COMIC_BLOCK_KEYS),
            by_path: Vec::with_capacity(COMIC_BLOCK_KEYS),
            by_asset: Vec::with_capacity(COMIC_BLOCK_KEYS),
            path_bytes: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// Whether an update of `path` starts the next block: the block keeps
    /// at least one update, however long its path.
    fn is_full_for(&self, path: &str) -> bool {
        !self.is_empty()
            && (self.targets.len() == COMIC_BLOCK_KEYS || self.path_bytes + path.len() > COMIC_BLOCK_PATH_BYTES)
    }

    fn at_path(&self, path: &str) -> Result<usize, usize> {
        self.by_path.binary_search_by(|slot| self.targets[usize::from(*slot)].path.as_str().cmp(path))
    }

    fn at_asset(&self, asset_id: i64) -> Result<usize, usize> {
        self.by_asset.binary_search_by_key(&asset_id, |slot| self.targets[usize::from(*slot)].asset_id)
    }

    /// Keeps an update; `false`, keeping nothing, when the block already
    /// holds its asset or its path.
    fn keep(&mut self, asset_id: i64, path: &str, size_bytes: i64) -> bool {
        let (Err(at_path), Err(at_asset)) = (self.at_path(path), self.at_asset(asset_id)) else {
            return false;
        };
        let slot = u16::try_from(self.targets.len()).expect("a block's slots fit their index");
        self.targets.push(Target {
            asset_id,
            size_bytes,
            destination_size: 0,
            destinations: 0,
            path: path.to_owned(),
        });
        self.by_path.insert(at_path, slot);
        self.by_asset.insert(at_asset, slot);
        self.path_bytes += path.len();
        true
    }

    /// Whether the block keeps an update of this asset or this path.
    fn holds(&self, asset_id: i64, path: &str) -> bool {
        self.at_asset(asset_id).is_ok() || self.at_path(path).is_ok()
    }

    /// The kept update of this path.
    fn target_mut(&mut self, path: &str) -> Option<&mut Target> {
        let at = self.at_path(path).ok()?;
        let slot = usize::from(self.by_path[at]);
        Some(&mut self.targets[slot])
    }
}

/// The comic source update a validated publication's plan records, if it
/// is truthy, and the publication's recorded size, as [`Facts`] reads them
/// (`Facts::historical_comic`, `Facts::size_bytes`) from the same decoding
/// of only these members ([`COMIC_SHAPE`]).
fn comic_facts(member: &Member) -> Result<(Option<Value>, i64), PersistenceError> {
    #[cfg(test)]
    observed::comic_read();
    let mut context = member.context.as_deref().and_then(|text| decoded(text, &COMIC_SHAPE)).ok_or_else(changed)?;
    let size_bytes = context.get("size_bytes").and_then(positive).ok_or_else(changed)?;
    let Some(Value::Object(mut plan)) = context.remove("plan") else {
        return Err(changed());
    };
    Ok((plan.remove("comicSourceUpdate").filter(truthy), size_bytes))
}

/// The root object of a validated publication's context, located in its
/// text without building a tree, as [`decoded`] locates it.
fn located(context: Option<&str>) -> Result<Node<'_>, PersistenceError> {
    let text = context.ok_or_else(changed)?;
    json::validate(text.as_bytes(), &|| false).map_err(|_| changed())?;
    let root = Node::root(text.as_bytes());
    if root.is_object() { Ok(root) } else { Err(changed()) }
}

/// A validated publication's recorded size, as [`Facts`] reads it: the last
/// `size_bytes` member, a positive safe integer.
fn destination_size(context: Option<&str>) -> Result<i64, PersistenceError> {
    #[cfg(test)]
    observed::destination_read();
    let [size] = located(context)?.fields(["size_bytes"]);
    size.map(|size| size.value()).as_ref().and_then(positive).ok_or_else(changed)
}

/// The asset and path of the comic source update an earlier block kept
/// from this validated publication, if its plan records one: each the last
/// member of its key, keys decoded from their escapes, read as
/// [`ComicUpdate::read`] reads them. A recorded update that is not readable
/// would have stopped its own block, so it fails the attempt here.
fn earlier_comic(context: Option<&str>) -> Result<Option<(i64, Cow<'_, str>)>, PersistenceError> {
    #[cfg(test)]
    observed::earlier_read();
    let [plan] = located(context)?.fields(["plan"]);
    let [comic] = plan.filter(Node::is_object).ok_or_else(changed)?.fields(["comicSourceUpdate"]);
    let Some(comic) = comic.filter(|comic| truthy(&comic.value())) else {
        return Ok(None);
    };
    let [asset_id, path] = comic.fields(["assetId", "relativePath"]);
    match (asset_id.map(|asset_id| asset_id.value()).as_ref().and_then(positive), path.and_then(|path| path.text())) {
        (Some(asset_id), Some(path)) => Ok(Some((asset_id, path))),
        _ => Err(changed()),
    }
}

/// A text column of a member's row, borrowed from the statement; `None`
/// for `NULL`. Any other type, or text that is not UTF-8, fails as reading
/// the column as an owned string does.
fn borrowed_text<'r>(row: &'r rusqlite::Row<'_>, column: usize) -> rusqlite::Result<Option<&'r str>> {
    match row.get_ref(column)? {
        ValueRef::Null => Ok(None),
        ValueRef::Text(text) => std::str::from_utf8(text)
            .map(Some)
            .map_err(|error| rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(error))),
        other => Err(rusqlite::Error::InvalidColumnType(
            column,
            row.as_ref().column_name(column)?.to_owned(),
            other.data_type(),
        )),
    }
}

/// A member's effect or path: never `NULL`.
fn borrowed<'r>(row: &'r rusqlite::Row<'_>, column: usize) -> rusqlite::Result<&'r str> {
    borrowed_text(row, column)?.ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(column, row.as_ref().column_name(column).unwrap_or("").to_owned(), Type::Null)
    })
}

/// A member's context.
fn borrowed_context<'r>(row: &'r rusqlite::Row<'_>) -> rusqlite::Result<Option<&'r str>> {
    borrowed_text(row, 3)
}

/// What the readings of the registrations on this thread did, counted so
/// that tests can establish the work of a registration from the
/// implementation itself rather than from its result.
#[cfg(test)]
pub(super) mod observed {
    use std::cell::Cell;

    use rusqlite::StatementStatus;

    /// Statements prepared and run to their end or stop, the rows they
    /// handed on, and SQLite's virtual machine steps they took
    /// (`SQLITE_STMTSTATUS_VM_STEP`), which count the rows SQLite visited
    /// whether or not it handed them on.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Readings {
        pub statements: u64,
        pub rows: u64,
        pub steps: u64,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Observed {
        /// Readings of the members one at a time (`Write::each_member`).
        pub members: Readings,
        /// The readings that compare a block of comic source updates with
        /// the round (`Write::compare_block`).
        pub comparisons: Readings,
        /// Blocks of comic source updates read.
        pub blocks: u64,
        /// Contexts decoded whole ([`super::CONTEXT_SHAPE`]).
        pub whole: u64,
        /// Contexts read for a block's comic source updates.
        pub comics: u64,
        /// Destination sizes read.
        pub destinations: u64,
        /// Earlier comic source updates read.
        pub earlier: u64,
    }

    thread_local! {
        static OBSERVED: Cell<Observed> = Cell::new(Observed {
            members: Readings { statements: 0, rows: 0, steps: 0 },
            comparisons: Readings { statements: 0, rows: 0, steps: 0 },
            blocks: 0,
            whole: 0,
            comics: 0,
            destinations: 0,
            earlier: 0,
        });
    }

    fn update(change: impl FnOnce(&mut Observed)) {
        OBSERVED.with(|cell| {
            let mut observed = cell.get();
            change(&mut observed);
            cell.set(observed);
        });
    }

    /// What was counted on this thread since the last call.
    pub(crate) fn take() -> Observed {
        OBSERVED.with(Cell::take)
    }

    fn readings(observed: &mut Observed, comparing: bool) -> &mut Readings {
        if comparing { &mut observed.comparisons } else { &mut observed.members }
    }

    pub(super) fn row(comparing: bool) {
        update(|observed| readings(observed, comparing).rows += 1);
    }

    pub(super) fn statement(comparing: bool, statement: &rusqlite::Statement<'_>) {
        let steps = u64::try_from(statement.get_status(StatementStatus::VmStep)).unwrap_or(0);
        update(|observed| {
            let readings = readings(observed, comparing);
            readings.statements += 1;
            readings.steps += steps;
        });
    }

    pub(super) fn block() {
        update(|observed| observed.blocks += 1);
    }

    pub(super) fn whole() {
        update(|observed| observed.whole += 1);
    }

    pub(super) fn comic_read() {
        update(|observed| observed.comics += 1);
    }

    pub(super) fn destination_read() {
        update(|observed| observed.destinations += 1);
    }

    pub(super) fn earlier_read() {
        update(|observed| observed.earlier += 1);
    }
}

/// The object `text` holds, holding only the members `shape` names, each
/// exactly as a parsed `serde_json` object holds it: `None` where `text` is
/// not JSON or not an object, as a parse of it finds. The text is checked by
/// `serde_json` itself and its named members located in it
/// (`crate::specification::json`), so no tree of the whole text is built.
fn decoded(text: &str, shape: &Shape) -> Option<Map<String, Value>> {
    json::validate(text.as_bytes(), &|| false).ok()?;
    let root = Node::root(text.as_bytes());
    if !root.is_object() {
        return None;
    }
    match root.pruned(shape) {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

/// Every member of an operation's registration context the registration
/// reads.
const OPERATION_SHAPE: Shape = Shape::Object(&[
    ("version", Shape::Leaf),
    ("operation", Shape::Leaf),
    ("watermarkId", Shape::Leaf),
    ("mode", Shape::Leaf),
]);

/// Every member of a published item's context the registration of any
/// version reads ([`Facts`], [`ComicUpdate`], `Authorization::parse`).
const CONTEXT_SHAPE: Shape = Shape::Object(&[
    (
        "plan",
        Shape::Object(&[
            ("relativePath", Shape::Leaf),
            ("filename", Shape::Leaf),
            ("extension", Shape::Leaf),
            ("kind", Shape::Leaf),
            (
                "artifact",
                Shape::Object(&[("id", Shape::Leaf), ("sha256", Shape::Leaf), ("output_provenance", Shape::Leaf)]),
            ),
            ("comicSourceUpdate", COMIC_UPDATE_SHAPE),
            ("sourceAssetId", Shape::Leaf),
            ("sourceRelativePath", Shape::Leaf),
            ("categoryId", Shape::Leaf),
            ("nestedPath", Shape::Leaf),
            ("variant", Shape::Leaf),
            (
                "destination",
                Shape::Object(&[
                    ("id", Shape::Leaf),
                    ("source_generation", Shape::Leaf),
                    ("generated_source_asset_id", Shape::Leaf),
                    ("generated_source_relative_path", Shape::Leaf),
                    ("generated_mode", Shape::Leaf),
                    ("generated_variant", Shape::Leaf),
                    ("generated_output_sha256", Shape::Leaf),
                    ("generated_watermark_id", Shape::Leaf),
                    ("provenance", Shape::Leaf),
                    ("extension", Shape::Leaf),
                    ("size_bytes", Shape::Leaf),
                    ("modified_at", Shape::Leaf),
                    ("is_present", Shape::Leaf),
                    ("source_animated", Shape::Leaf),
                ]),
            ),
        ]),
    ),
    ("sha256", Shape::Leaf),
    ("size_bytes", Shape::Leaf),
    ("modified", Shape::Object(&[("seconds", Shape::Leaf), ("nanoseconds", Shape::Leaf)])),
    ("provenance", Shape::Leaf),
    ("authorization", Authorization::SHAPE),
]);

/// Every member of a historical comic source update [`ComicUpdate::read`]
/// reads.
const COMIC_UPDATE_SHAPE: Shape = Shape::Object(&[
    ("assetId", Shape::Leaf),
    ("relativePath", Shape::Leaf),
    ("expectedExtension", Shape::Leaf),
    ("expectedSourceGeneration", Shape::Leaf),
    ("expectedSizeBytes", Shape::Leaf),
    ("expectedModifiedAt", Shape::Leaf),
    ("expectedIsPresent", Shape::Leaf),
    ("expectedSourceAnimated", Shape::Leaf),
]);

/// What a block of historical comic source updates reads of a validated
/// publication ([`comic_facts`]): the members of [`CONTEXT_SHAPE`] that
/// [`ComicUpdate`] and the publication's size are read from, each pruned
/// exactly as there.
const COMIC_SHAPE: Shape = Shape::Object(&[
    ("plan", Shape::Object(&[("comicSourceUpdate", COMIC_UPDATE_SHAPE)])),
    ("size_bytes", Shape::Leaf),
]);

/// The most historical comic source updates one block compares at once
/// ([`Write::historical_comic_conflict`]).
const COMIC_BLOCK_KEYS: usize = 256;
/// The most bytes of their paths one block keeps; at least one path at its
/// column's limit.
const COMIC_BLOCK_PATH_BYTES: usize = 64 << 10;
const _: () = assert!(COMIC_BLOCK_PATH_BYTES as u64 >= PATH_BYTES);

/// What one allocation of `bytes` occupies in the allocation model of
/// `crate::specification`, usable in a constant.
const fn allocated(bytes: u64) -> u64 {
    if bytes == 0 { 0 } else { bytes + ALLOCATION_OVERHEAD }
}

/// The column limits of what the registration reads (`schema/effects.sql`):
/// a member's path (4 096 characters of at most 4 bytes), its context, the
/// operation's context, a receipt's reply, a label (200 characters) and an
/// identifier or permit.
const PATH_BYTES: u64 = 4 * 4096;
const ITEM_CONTEXT_BYTES: u64 = 16 << 10;
const OPERATION_CONTEXT_BYTES: u64 = 64 << 10;
const REPLY_BYTES: u64 = 64 << 10;
const LABEL_BYTES: u64 = 4 * 200;
const TOKEN_BYTES: u64 = 32;

/// What a decoded context's tree holds beyond its leaves' bytes: for each of
/// at most 96 named members ([`CONTEXT_SHAPE`] names fewer) its key and the
/// allowances of its key and leaf, a B-tree node of at most 1 KiB for every
/// 8 of them, and the slots `json::Node::pruned` keeps while it locates them.
const TREE_FIXED_BYTES: u64 = 96 * (allocated(32) + ALLOCATION_OVERHEAD) + 12 * allocated(1024) + 4 * allocated(1024);

/// What decoding a context of `bytes` holds beside its text at most: the
/// syntax check's scratch buffer, at most 3 times the longest escaped string
/// (old and new at once while it grows); then the located members' leaves,
/// decoded from disjoint spans, so at most `bytes`, beside the one being
/// decoded, at most 3 times its own span, with its key's or its own scratch
/// buffer; and the tree's allowances.
const fn decoding(bytes: u64) -> u64 {
    3 * bytes + TREE_FIXED_BYTES
}

/// A member as it is read: its effect, path and context.
const MEMBER_ROW_BYTES: u64 = allocated(8) + allocated(PATH_BYTES) + allocated(ITEM_CONTEXT_BYTES);

/// The texts of a member's [`Facts`] beside its tree: a digest, a
/// modification time and a provenance, each under 128 bytes.
const FACTS_TEXT_BYTES: u64 = 3 * allocated(128);

/// A member while its context is decoded.
const MEMBER_DECODING_BYTES: u64 = MEMBER_ROW_BYTES + decoding(ITEM_CONTEXT_BYTES);

/// A member decoded and held: its row, its tree (its leaves at most the
/// context's bytes) and its facts' texts.
const MEMBER_HELD_BYTES: u64 = MEMBER_ROW_BYTES + ITEM_CONTEXT_BYTES + TREE_FIXED_BYTES + FACTS_TEXT_BYTES;

/// A member while its statement is bound: held, with its typed
/// authorization or a refused parse's message (copies of its leaves, at most
/// the context's bytes, and 8 KiB of allowances and fixed parts), and the
/// statement's parameters: at most three copies of its path, copies of its
/// leaves of at most twice the context's bytes, a copy of the operation's
/// mode and 4 KiB of parameter vectors.
const MEMBER_BINDING_BYTES: u64 = MEMBER_HELD_BYTES
    + ITEM_CONTEXT_BYTES
    + (8 << 10)
    + 3 * allocated(PATH_BYTES)
    + 2 * ITEM_CONTEXT_BYTES
    + allocated(OPERATION_CONTEXT_BYTES)
    + (4 << 10);

/// One block of historical comic source updates ([`ComicBlock`]), allocated
/// at its full capacity when it is created: its targets, its two orders of
/// slots, and each kept path with its allowance.
const COMIC_BLOCK_BYTES: u64 = allocated((COMIC_BLOCK_KEYS * std::mem::size_of::<Target>()) as u64)
    + 2 * allocated((COMIC_BLOCK_KEYS * std::mem::size_of::<u16>()) as u64)
    + COMIC_BLOCK_KEYS as u64 * ALLOCATION_OVERHEAD
    + COMIC_BLOCK_PATH_BYTES as u64;

/// What reading the members holds at once, at its largest: one member while
/// it is decoded or bound, or, while historical comic updates are compared,
/// one block beside one member while it is decoded. Reading a block decodes
/// one member at a time, and comparing a block decodes, from its borrowed
/// row, one destination's size or one earlier update's asset and path at a
/// time (at most [`decoding`] of its context); neither holds another member
/// meanwhile.
const MEMBERS_BYTES: u64 = max(
    max(MEMBER_DECODING_BYTES, MEMBER_BINDING_BYTES),
    MEMBER_DECODING_BYTES + COMIC_BLOCK_BYTES,
);

/// The business registration at its largest: the operation's context while
/// it is decoded, or its tree (at most its bytes) while the members are read;
/// and a refusal's message, of fixed texts, ordinals and the catalogue's
/// constraint names, under 1 KiB, possibly inside another.
const BUSINESS_BYTES: u64 = max(
    allocated(OPERATION_CONTEXT_BYTES) + decoding(OPERATION_CONTEXT_BYTES),
    OPERATION_CONTEXT_BYTES + TREE_FIXED_BYTES + MEMBERS_BYTES,
) + 2 * allocated(1024);

/// What one registration attempt ([`Write::register_generated`]) holds at
/// once on the writer's thread beyond the texts it hands on (its receipt's
/// reply or its refusal's reason, `generated::registration`'s settlement
/// texts), whatever the round's members (D2-REG01): the request's standing
/// read before it (a committed reply at most), the operation's state and
/// label and the round's refusal, held throughout; then the business
/// registration ([`BUSINESS_BYTES`]) or the settlement ([`SETTLEMENT_BYTES`]),
/// never both. Derived from the column limits and the representation's
/// lifetimes, not measured (RS-01).
pub(crate) const WORKING_BYTES: u64 = allocated(REPLY_BYTES)
    + 4 * allocated(TOKEN_BYTES)
    + allocated(LABEL_BYTES)
    + allocated(TOKEN_BYTES)
    + allocated(REASON_BYTES as u64)
    + max(BUSINESS_BYTES, SETTLEMENT_BYTES);

/// A round's settlement in the attempt, at its largest when a committed
/// round is replayed: the operation's context, read before its receipt is
/// found and held until the attempt returns, and the settlement's reading of
/// the operation's state and of the receipt with its permit, its reply, and
/// the copy of that reply it notes, beside the reply of the receipt the
/// attempt hands on. With the standing's reply read before the attempt, a
/// replay holds five texts of up to 64 KiB at once (C2B-R1-O1): four counted
/// in [`WORKING_BYTES`], the reply handed on in the registration texts
/// (`generated::registration::SETTLEMENT_TEXT_BYTES`).
const SETTLEMENT_BYTES: u64 = allocated(OPERATION_CONTEXT_BYTES) + 2 * allocated(REPLY_BYTES) + 5 * allocated(TOKEN_BYTES);

const fn max(a: u64, b: u64) -> u64 {
    if a > b { a } else { b }
}

/// A refusal's reason as it is recorded: at most [`REASON_BYTES`], cut at a
/// character boundary, never empty.
fn bounded(reason: &str) -> String {
    let mut end = reason.len().min(REASON_BYTES);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    match &reason[..end] {
        "" => "the business registration refused the round".to_owned(),
        cut => cut.to_owned(),
    }
}

/// A positive integer within the application's safe range.
fn positive(value: &Value) -> Option<i64> {
    value.as_i64().filter(|n| (1..=MAX_SAFE).contains(n))
}

/// JavaScript truthiness of a recorded value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// A recorded scalar as the statement binds it; a missing member is `NULL`.
/// A structured value or a boolean was never bindable, so it refuses.
fn sql(value: Option<&Value>) -> Result<Sql, ()> {
    match value {
        None | Some(Value::Null) => Ok(Sql::Null),
        Some(Value::String(text)) => Ok(Sql::Text(text.clone())),
        Some(Value::Number(n)) => Ok(n.as_i64().map(Sql::Integer).or_else(|| n.as_f64().map(Sql::Real)).ok_or(())?),
        Some(_) => Err(()),
    }
}

/// A recorded flag bound as a number, `NULL` when absent.
fn number(value: Option<&Value>) -> Result<Sql, ()> {
    match value {
        None | Some(Value::Null) => Ok(Sql::Null),
        Some(Value::Bool(flag)) => Ok(Sql::Integer(i64::from(*flag))),
        other => sql(other),
    }
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The output provenance the catalogue records: `v1:<dev>:<ino>:<birth ns>`
/// in canonical decimal, a nonzero inode.
fn is_provenance(text: &str) -> bool {
    let canonical = |part: &str, max: usize, nonzero: bool| {
        !part.is_empty()
            && part.len() <= max
            && part.bytes().all(|b| b.is_ascii_digit())
            && (part == "0" && !nonzero || !part.starts_with('0'))
    };
    let parts: Vec<&str> = text.split(':').collect();
    matches!(parts.as_slice(), ["v1", dev, ino, birth]
        if canonical(dev, 20, false) && canonical(ino, 20, true) && canonical(birth, 30, false))
}

/// The comic type of a destination path, as its extension names it.
fn comic_type(path: &str) -> Option<String> {
    let dot = path.rfind('.').filter(|dot| *dot > 0)?;
    let extension = path[dot + 1..].to_lowercase();
    ["cbz", "cbr", "cb7"].contains(&extension.as_str()).then_some(extension)
}

/// The MIME type the application records for an output extension.
fn mime(extension: &str) -> &'static str {
    match extension {
        "png" => "image/png",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        "bmp" => "image/bmp",
        "gif" => "image/gif",
        "tif" | "tiff" => "image/tiff",
        "kra" | "krz" => "application/x-krita",
        "webm" => "video/webm",
        "mp4" => "video/mp4",
        "cbz" => "application/vnd.comicbook+zip",
        "cbr" => "application/vnd.comicbook-rar",
        "cb7" => "application/x-cb7",
        _ => "application/octet-stream",
    }
}

/// A recorded modification time `{ "seconds", "nanoseconds" }` as the
/// catalogue records it, in the ISO 8601 form `YYYY-MM-DDTHH:MM:SS.sssZ` (an
/// extended year beyond 0000 to 9999).
///
/// The catalogue holds a file's time as Node.js presents it
/// (`fs.statSync(path).mtime.toISOString()`). Scans and previews compare that
/// text exactly, and to a scan a different value is a new source instance whose
/// source generation advances. Node.js derives that `Date` from the stat's
/// seconds and nanoseconds in double-precision arithmetic,
/// `Math.round(seconds * 1000 + nanoseconds / 1e6)`, which near a half
/// millisecond differs from exact rounding at current epochs (499878 ns past
/// a second rounds up). The same arithmetic is used here and by the scan
/// (`crate::backup::modified_millis`), so a registered row and a later scan of
/// the same file agree.
fn modified_at(modified: &Value) -> Option<String> {
    let seconds = modified.get("seconds")?.as_i64().filter(|s| s.abs() <= MAX_SAFE)?;
    let nanoseconds = modified.get("nanoseconds")?.as_i64().filter(|n| (0..1_000_000_000).contains(n))?;
    let millis = js_round(seconds as f64 * 1000.0 + nanoseconds as f64 / 1e6);
    // The range of an ECMAScript date.
    if !millis.is_finite() || millis.abs() > 8_640_000_000_000_000.0 {
        return None;
    }
    let millis = millis as i64;
    let (days, day_ms) = (millis.div_euclid(86_400_000), millis.rem_euclid(86_400_000));
    let (year, month, day) = civil(days);
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{}{:06}", if year < 0 { '-' } else { '+' }, year.abs())
    };
    Some(format!(
        "{year}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        day_ms / 3_600_000,
        day_ms / 60_000 % 60,
        day_ms / 1000 % 60,
        day_ms % 1000
    ))
}

/// ECMAScript `Math.round`: the closest integral value, a tie rounded toward
/// positive infinity. `x - floor(x)` is exact at the magnitudes of a date.
fn js_round(x: f64) -> f64 {
    let floor = x.floor();
    if x - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// The proleptic Gregorian date of a day count from 1970-01-01.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A registration attempt that established no decision about its round
/// (REG-01): never a refusal. The round stays `registering` under its
/// permit, its effects protected, for a later attempt.
#[derive(Debug)]
pub struct Unregistered {
    pub error: PersistenceError,
    /// Whether an attempt's commit may have applied: only the receipt a
    /// later attempt reads establishes whether it did. `false` once every
    /// attempt is known not to have committed.
    pub may_have_committed: bool,
}

impl std::fmt::Display for Unregistered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.may_have_committed {
            write!(f, "{} (its commit may have applied; its receipt decides)", self.error)
        } else {
            self.error.fmt(f)
        }
    }
}

impl Store {
    /// [`Write::register_generated`] in its own transaction. A commit whose
    /// confirmation was lost is recovered by attempting the same body again,
    /// which recognizes the committed decision from the records; if that
    /// attempt fails too, the original error is returned and the round's
    /// outcome stays for a later attempt to establish. A failure is never a
    /// refusal.
    pub fn register_generated(
        &mut self,
        request: &RegistrationRequest,
        next: Phase,
    ) -> Result<Registered, PersistenceError> {
        self.attempt_generated(request, next).map_err(|unregistered| unregistered.error)
    }

    /// [`Store::register_generated`], telling a failure known not to have
    /// committed apart from one whose commit may have applied.
    pub fn attempt_generated(
        &mut self,
        request: &RegistrationRequest,
        next: Phase,
    ) -> Result<Registered, Unregistered> {
        match self.attempt(|w| w.register_generated(request, next)) {
            Attempted::Committed(decided) => Ok(decided),
            Attempted::NotCommitted(error) => Err(Unregistered {
                error,
                may_have_committed: false,
            }),
            Attempted::Uncertain(error) => match self.attempt(|w| w.register_generated(request, next)) {
                Attempted::Committed(decided) => Ok(decided),
                Attempted::NotCommitted(_) | Attempted::Uncertain(_) => Err(Unregistered {
                    error,
                    may_have_committed: true,
                }),
            },
        }
    }
}

#[cfg(test)]
mod tests;
