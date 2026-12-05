//! Registration rounds: the native side of the business registration receipt.
//!
//! Rust decides which recorded physical effects may be registered and fixes
//! them as one numbered round before any registration request exists. A round
//! holds every eligible `applied` item not already in an earlier round; its
//! members carry the round number in `registered_round`, so the round is
//! reconstructed from the records after any restart, and a retry of the round
//! can never pick up an item that became eligible later. Round membership is
//! not registration: a round is committed only when the Node.js registration
//! transaction has written its receipt, atomically with the business rows.
//! A member's state never changes afterwards (`Write::record_item`).
//!
//! An applied item is eligible unless it is the capture half of a public
//! replacement whose publication is not applied: a `capture` immediately
//! followed by a `replace` of the same path. The captured incumbent then left
//! its name without a replacement taking it, and registering that alone would
//! record a removal nobody requested; the pair becomes eligible together once
//! the replacement is applied.
//!
//! A new round is issued only once the previous round has a committed
//! receipt, so at most one round of an operation is ever unconfirmed. A round
//! that was definitively refused stays unconfirmed, and its operation waits in
//! `attention` for an explicit recovery decision; its members are never
//! offered again automatically. The decision to retry requests the same round
//! again under its own permit (`Write::retry_registration`); nothing withdraws
//! or replaces a round.
//!
//! An adopted legacy record (origin `legacy`) never takes part: issuance,
//! retry and receipt settlement all refuse it, and the schema keeps its
//! round at 0 and its items out of every round.
//!
//! The registration request carries only the round's authority. The Node.js
//! transaction reads the round's members and their opaque registration context
//! from the records inside its own transaction, so the request stays a few
//! hundred bytes however large the round, and the content registered is
//! exactly the content Rust fixed.

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use super::records::{OperationId, Phase, Write};
use super::{PersistenceError, Store};

/// The authority for one registration round, exactly as the Node.js
/// registration transaction verifies it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistrationRequest {
    pub operation_id: OperationId,
    pub generation: String,
    pub round: u32,
    pub permit_token: String,
}

impl RegistrationRequest {
    pub fn to_json(&self) -> Value {
        json!({
            "operation_id": self.operation_id.as_str(),
            "generation": self.generation,
            "round": self.round,
            "permit_token": self.permit_token,
        })
    }
}

/// What the durable records say about a round once the registration request
/// has been attempted, or after a restart in which its reply was lost.
#[derive(Debug, PartialEq, Eq)]
pub enum RoundSettlement {
    /// The receipt exists, so the business registration committed. `reply`
    /// is the reply that transaction recorded. `unsettled` is the error that
    /// kept the operation from moving on once the receipt was established
    /// ([`Store::settle_registration`]): it stays `registering`, and recovery
    /// settles it from the same receipt.
    Committed {
        reply: String,
        unsettled: Option<String>,
    },
    /// No receipt exists. The business registration has not committed, which
    /// says nothing about the physical effects of the round.
    Uncommitted,
}

struct OperationState {
    generation: String,
    phase: String,
    round: u32,
    permit_token: Option<String>,
    origin: String,
}

impl Write<'_> {
    /// The registration state of an operation that registration may act on.
    fn operation_state(&self, id: &OperationId) -> Result<OperationState, PersistenceError> {
        let state = self
            .conn
            .query_row(
                "SELECT generation, phase, registration_round, permit_token, origin
                 FROM native_operations WHERE operation_id = ?1",
                [id.as_str()],
                |row| {
                    Ok(OperationState {
                        generation: row.get(0)?,
                        phase: row.get(1)?,
                        round: row.get(2)?,
                        permit_token: row.get(3)?,
                        origin: row.get(4)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| PersistenceError::Conflict(format!("{} does not exist", id.as_str())))?;
        // A record from another database generation, such as one restored
        // from an older snapshot, never authorizes registration by itself.
        if state.generation != self.generation {
            return Err(PersistenceError::Conflict(format!(
                "{} belongs to another database generation",
                id.as_str()
            )));
        }
        // An adopted legacy record has no business registration to make: its
        // effects were never fixed by a native round.
        if state.origin != "native" {
            return Err(PersistenceError::Conflict(format!(
                "{} is an adopted legacy record, which is never registered",
                id.as_str()
            )));
        }
        Ok(state)
    }

    /// `(permit_token, reply)` of the committed receipt of `round`, if any.
    fn receipt(
        &self,
        id: &OperationId,
        round: u32,
    ) -> Result<Option<(String, String)>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT permit_token, reply FROM native_registration_receipts
                 WHERE operation_id = ?1 AND registration_round = ?2",
                params![id.as_str(), round],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    /// Fixes the next registration round of an `executing` or `attention`
    /// operation and moves it to `registering`: every eligible `applied` item
    /// not in an earlier round becomes a member, under a new permit token. Returns
    /// `None`, changing nothing, when no item is eligible. Refused while the
    /// previous round has no committed receipt.
    pub fn issue_registration(
        &self,
        id: &OperationId,
    ) -> Result<Option<RegistrationRequest>, PersistenceError> {
        let state = self.operation_state(id)?;
        let from = match state.phase.as_str() {
            "executing" => Phase::Executing,
            "attention" => Phase::Attention,
            other => {
                return Err(PersistenceError::Conflict(format!(
                    "{} cannot register from phase {other}",
                    id.as_str()
                )));
            }
        };
        if state.round > 0 && self.receipt(id, state.round)?.is_none() {
            return Err(PersistenceError::Conflict(format!(
                "round {} of {} has no committed receipt",
                state.round,
                id.as_str()
            )));
        }
        let round = state.round + 1;
        let members = self.conn.execute(
            "UPDATE native_operation_items AS item SET registered_round = ?2
             WHERE operation_id = ?1 AND state = 'applied' AND registered_round IS NULL
               AND NOT (effect = 'capture' AND EXISTS (
                   SELECT 1 FROM native_operation_items AS replacement
                   WHERE replacement.operation_id = item.operation_id
                     AND replacement.ordinal = item.ordinal + 1
                     AND replacement.effect = 'replace'
                     AND replacement.path = item.path
                     AND replacement.state <> 'applied'))",
            params![id.as_str(), round],
        )?;
        if members == 0 {
            return Ok(None);
        }
        // SQLite seeds randomblob() from the operating system's randomness.
        let permit_token: String =
            self.conn
                .query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
        let changed = self.conn.execute(
            "UPDATE native_operations
             SET phase = 'registering', registration_round = ?3, permit_token = ?4,
                 updated_at = max(?5, created_at)
             WHERE operation_id = ?1 AND phase = ?2",
            params![
                id.as_str(),
                from.as_str(),
                round,
                permit_token,
                super::now_ms()
            ],
        )?;
        if changed == 0 {
            return Err(PersistenceError::Conflict(format!(
                "{} left phase {}",
                id.as_str(),
                from.as_str()
            )));
        }
        Ok(Some(RegistrationRequest {
            operation_id: id.clone(),
            generation: self.generation.to_owned(),
            round,
            permit_token,
        }))
    }

    /// Settles `round` from the receipt alone, never from a reply. With a
    /// committed receipt the operation moves from `registering` to `next`
    /// (`executing`, `cleanup` or `attention`); a round already settled that
    /// way is reported committed again without change. Without a receipt the
    /// operation stays `registering`, so the same round can be retried under
    /// the same permit, unless the registration was definitively `refused`:
    /// then it moves to `attention` and the round stays unconfirmed. Item
    /// records, their pending protection and retained data are never changed.
    pub fn settle_registration(
        &self,
        id: &OperationId,
        round: u32,
        next: Phase,
        refused: bool,
    ) -> Result<RoundSettlement, PersistenceError> {
        self.settle_round(id, round, next, refused, &mut None)
    }

    /// `settle_registration`, noting in `established` the reply of a receipt
    /// that matched its permit before the operation is moved on.
    fn settle_round(
        &self,
        id: &OperationId,
        round: u32,
        next: Phase,
        refused: bool,
        established: &mut Option<String>,
    ) -> Result<RoundSettlement, PersistenceError> {
        if !matches!(next, Phase::Executing | Phase::Cleanup | Phase::Attention) {
            return Err(PersistenceError::Conflict(format!(
                "a settled round cannot move to phase {}",
                next.as_str()
            )));
        }
        let state = self.operation_state(id)?;
        let registering = state.phase == Phase::Registering.as_str() && state.round == round;
        match self.receipt(id, round)? {
            Some((permit_token, reply)) => {
                // Node.js writes a receipt only for the permit of the round it
                // verified, so any other token is a corrupted record.
                if state.round < round
                    || (state.round == round && state.permit_token.as_ref() != Some(&permit_token))
                {
                    return Err(PersistenceError::Conflict(format!(
                        "receipt of round {round} of {} does not match its permit",
                        id.as_str()
                    )));
                }
                *established = Some(reply.clone());
                if registering {
                    self.advance(id, Phase::Registering, next)?;
                }
                Ok(RoundSettlement::Committed {
                    reply,
                    unsettled: None,
                })
            }
            None if registering => {
                if refused {
                    self.advance(id, Phase::Registering, Phase::Attention)?;
                }
                Ok(RoundSettlement::Uncommitted)
            }
            None => Err(PersistenceError::Conflict(format!(
                "round {round} of {} is not the round being registered",
                id.as_str()
            ))),
        }
    }

    /// Requests a definitively refused round again: moves an `attention`
    /// operation whose current round has no committed receipt back to
    /// `registering`, under the same round, members and permit, and returns
    /// that same request. Nothing about the round changes, so a receipt can
    /// still only ever commit it once, and no later round can be issued
    /// before it commits.
    pub fn retry_registration(
        &self,
        id: &OperationId,
    ) -> Result<RegistrationRequest, PersistenceError> {
        let state = self.operation_state(id)?;
        let refused = state.phase == Phase::Attention.as_str() && state.round > 0;
        let (true, Some(permit_token)) = (refused, state.permit_token) else {
            return Err(PersistenceError::Conflict(format!(
                "{} has no refused registration round",
                id.as_str()
            )));
        };
        if self.receipt(id, state.round)?.is_some() {
            return Err(PersistenceError::Conflict(format!(
                "round {} of {} is already committed",
                state.round,
                id.as_str()
            )));
        }
        self.advance(id, Phase::Attention, Phase::Registering)?;
        Ok(RegistrationRequest {
            operation_id: id.clone(),
            generation: state.generation,
            round: state.round,
            permit_token,
        })
    }
}

impl Store {
    /// [`Write::settle_registration`] in its own transaction. A receipt that
    /// matched its permit establishes the committed registration whatever
    /// follows: if moving the operation on, or committing that move, then
    /// fails, the round is still reported committed, with the error as
    /// `unsettled`. Any error before the receipt was established is returned
    /// as it is, since nothing about the round is then known.
    pub fn settle_registration(
        &mut self,
        id: &OperationId,
        round: u32,
        next: Phase,
        refused: bool,
    ) -> Result<RoundSettlement, PersistenceError> {
        let mut established = None;
        let settled = self.write(|w| w.settle_round(id, round, next, refused, &mut established));
        match (settled, established) {
            (Err(error), Some(reply)) => Ok(RoundSettlement::Committed {
                reply,
                unsettled: Some(error.to_string()),
            }),
            (settled, _) => settled,
        }
    }

    /// The rounds of the operation that have a committed receipt, ascending.
    pub fn committed_rounds(&self, id: &OperationId) -> Result<Vec<u32>, PersistenceError> {
        let mut statement = self.conn.prepare(
            "SELECT registration_round FROM native_registration_receipts
             WHERE operation_id = ?1 ORDER BY registration_round",
        )?;
        let rounds = statement
            .query_map([id.as_str()], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<u32>>>()?;
        Ok(rounds)
    }

    /// Every operation of this database generation that is waiting for its
    /// current round to settle, in creation order: after a restart, each is
    /// settled from its receipt, or its round requested again unchanged.
    /// Operations of other generations are left to restored-record
    /// classification.
    pub fn registering(&self) -> Result<Vec<RegistrationRequest>, PersistenceError> {
        let mut statement = self.conn.prepare(
            "SELECT operation_id, registration_round, permit_token FROM native_operations
             WHERE phase = 'registering' AND generation = ?1
             ORDER BY created_at, operation_id",
        )?;
        let requests = statement
            .query_map([&self.generation], |row| {
                let id: String = row.get(0)?;
                Ok((id, row.get(1)?, row.get(2)?))
            })?
            .map(|row| {
                let (id, round, permit_token): (String, u32, String) = row?;
                let operation_id = OperationId::parse(&id).ok_or_else(|| {
                    PersistenceError::Conflict(format!("malformed operation id {id:?}"))
                })?;
                Ok(RegistrationRequest {
                    operation_id,
                    generation: self.generation.clone(),
                    round,
                    permit_token,
                })
            })
            .collect::<Result<Vec<_>, PersistenceError>>()?;
        Ok(requests)
    }
}
