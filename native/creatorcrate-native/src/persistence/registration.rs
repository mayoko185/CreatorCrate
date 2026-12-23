//! Registration rounds: the native side of the business registration receipt.
//!
//! Rust decides which recorded physical effects may be registered and fixes
//! them as one numbered round before any registration request exists. A round
//! holds every eligible `applied` item not already in an earlier round; its
//! members carry the round number in `registered_round`, so the round is
//! reconstructed from the records after any restart, and a retry of the round
//! can never pick up an item that became eligible later. Round membership is
//! not registration: a round is committed only when its registration
//! transaction has written its receipt, atomically with the business rows: the
//! native one for a generated operation (`super::generated`, AP-08) and for
//! a category deletion (`super::category`, L2).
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
//! or replaces a round. A generated operation's refusal is recorded with it
//! (`native_registration_refusals`, REG-02): only that record, never the
//! `attention` phase alone, establishes it (`super::generated`).
//!
//! **Removal rounds** (RC-02-WP3-C2B, decision C1B-D1). A round of a
//! positively identified category deletion (`super::category::identify`)
//! whose every member is a standalone capture (no replacement takes the
//! captured path) registers the removal of what it captured; a generic
//! standalone capture's round is not one (RC-02 Finding 3). Its
//! definitive refusal is not left for a retry: the round is **closed** in the
//! transaction that establishes that it has no committed receipt
//! (`Write::close_registration`). Closing withdraws the round's permit,
//! replacing it with [`CLOSED_PERMIT`], which no registration transaction
//! accepts, and moves the operation to `cleanup`, where the category
//! deletion's settlement hands it to the shared resumable cleanup, which
//! restores the captured entries (`crate::category::Settling`,
//! `crate::generated::cleanup`). From then on no request,
//! delayed or retried, can commit the round: the Node.js transaction requires
//! the operation to be `registering` under the request's permit, and nothing
//! moves a closed operation back to `registering` (`issue_registration`
//! needs the previous round's receipt, `retry_registration` refuses a removal
//! round, and `settle_round` acts only on a `registering` one). The native
//! category registration (`Write::register_category`) closes a round it
//! refuses in its own transaction. A receipt
//! already committed is never affected: closing refuses a round that has one.
//! Only a closed round's members may record a later physical outcome of their
//! entry (`Write::record_item`), such as an uncertain restoration.
//!
//! A standalone capture whose own lookup established that nothing was at its
//! path is recorded `not_applied` and kept pending (`durable::Executing::capture_if`):
//! nothing was moved, and its removal is settled in records only. It is a
//! member of the next round like an applied item, so the removal's records
//! are registered, or its round closed, under the same continuous protection.
//!
//! An adopted legacy record (origin `legacy`) never takes part: issuance,
//! retry and receipt settlement all refuse it, and the schema keeps its
//! round at 0 and its items out of every round.
//!
//! The registration request carries only the round's authority. The
//! transaction reads the round's members and their opaque registration context
//! from the records inside its own transaction, so the request stays a few
//! hundred bytes however large the round, and the content registered is
//! exactly the content Rust fixed.

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use super::records::{OperationId, Phase, Write};
use super::{PersistenceError, Store};

/// The permit a closed round holds instead of its own (see "Removal rounds"
/// above). Every issued permit is random and refused if it equals this
/// value, so no issued request ever carries it.
pub const CLOSED_PERMIT: &str = "00000000000000000000000000000000";

/// A member that registration may take: an applied item that is not the
/// capture half of a replacement whose publication is not applied, or a
/// standalone capture recorded `not_applied` that keeps its protection
/// because its entry was established absent. `item` is the candidate row.
const ELIGIBLE: &str = "((item.state = 'applied'
        AND NOT (item.effect = 'capture' AND EXISTS (
            SELECT 1 FROM native_operation_items AS replacement
            WHERE replacement.operation_id = item.operation_id
              AND replacement.ordinal = item.ordinal + 1
              AND replacement.effect = 'replace'
              AND replacement.path = item.path
              AND replacement.state <> 'applied')))
     OR (item.state = 'not_applied' AND item.effect = 'capture' AND item.pending = 1
        AND NOT EXISTS (
            SELECT 1 FROM native_operation_items AS replacement
            WHERE replacement.operation_id = item.operation_id
              AND replacement.ordinal = item.ordinal + 1
              AND replacement.effect = 'replace'
              AND replacement.path = item.path)))";

/// The authority for one registration round, exactly as the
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

pub(super) struct OperationState {
    pub(super) generation: String,
    pub(super) phase: String,
    pub(super) round: u32,
    pub(super) permit_token: Option<String>,
    origin: String,
}

impl Write<'_> {
    /// The registration state of an operation that registration may act on.
    pub(super) fn operation_state(&self, id: &OperationId) -> Result<OperationState, PersistenceError> {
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
    pub(super) fn receipt(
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

    /// `(permit_token, reason)` of the authoritative refusal of `round`, if
    /// any (REG-02).
    pub(super) fn refusal(
        &self,
        id: &OperationId,
        round: u32,
    ) -> Result<Option<(String, String)>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT permit_token, reason FROM native_registration_refusals
                 WHERE operation_id = ?1 AND registration_round = ?2",
                params![id.as_str(), round],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    /// Fixes the next registration round of an `executing` or `attention`
    /// operation and moves it to `registering`: every eligible item not in an
    /// earlier round becomes a member ([`ELIGIBLE`]), under a new permit token. Returns
    /// `None`, changing nothing, when no item is eligible. Refused while the
    /// previous round has no committed receipt.
    ///
    /// Refused, changing nothing, for malformed category evidence and for a
    /// category deletion, versioned or historical (RC-02 Finding 3, L2-D1):
    /// only its eligibility transition (`Write::complete_category`) issues
    /// its round.
    pub fn issue_registration(
        &self,
        id: &OperationId,
    ) -> Result<Option<RegistrationRequest>, PersistenceError> {
        if let Some(why) = super::category::withheld(self.conn, id)? {
            return Err(PersistenceError::Conflict(why));
        }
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
        self.issue_round(id, from)
    }

    /// [`Write::issue_registration`] from `from`, without the eligibility
    /// guard: for the category eligibility transition, which establishes it.
    pub(super) fn issue_round(
        &self,
        id: &OperationId,
        from: Phase,
    ) -> Result<Option<RegistrationRequest>, PersistenceError> {
        let state = self.operation_state(id)?;
        if state.phase != from.as_str() {
            return Err(PersistenceError::Conflict(format!(
                "{} left phase {}",
                id.as_str(),
                from.as_str()
            )));
        }
        if state.round > 0 && self.receipt(id, state.round)?.is_none() {
            return Err(PersistenceError::Conflict(format!(
                "round {} of {} has no committed receipt",
                state.round,
                id.as_str()
            )));
        }
        let round = state.round + 1;
        let members = self.conn.execute(
            &format!(
                "UPDATE native_operation_items AS item SET registered_round = ?2
                 WHERE operation_id = ?1 AND registered_round IS NULL AND {ELIGIBLE}"
            ),
            params![id.as_str(), round],
        )?;
        if members == 0 {
            return Ok(None);
        }
        // SQLite seeds randomblob() from the operating system's randomness.
        let permit_token: String =
            self.conn
                .query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
        if permit_token == CLOSED_PERMIT {
            return Err(PersistenceError::Conflict(
                "the permit drawn equals the closed permit; issue the round again".to_owned(),
            ));
        }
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
    ///
    /// A refusal reported here records nothing: for a generated operation,
    /// only its native registration transaction records a refusal (REG-02),
    /// so a round of one moved to `attention` here is unconfirmed, as
    /// historical application registration left such rounds, never refused.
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
    /// that matched its permit before the operation is moved on. A definitive
    /// refusal of a removal round closes it instead of moving the operation
    /// to `attention`, in this same transaction.
    pub(super) fn settle_round(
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
                // A receipt is written only for the permit of the round its
                // registration transaction verified, so any other token is a
                // corrupted record.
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
                    if self.removal_round(id, round)? {
                        self.close_round(id, &state, Phase::Registering)?;
                    } else {
                        self.advance(id, Phase::Registering, Phase::Attention)?;
                    }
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
    ///
    /// This is the explicit retry a recorded refusal requires (REG-02,
    /// REG-03): the round's refusal, bound to the same round and permit, is
    /// removed in this same transaction, so the round being registered again
    /// never carries the refusal of its earlier attempt. A refusal under
    /// another permit contradicts the round and refuses the retry, changing
    /// nothing.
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
        if permit_token == CLOSED_PERMIT || self.removal_round(id, state.round)? {
            return Err(PersistenceError::Conflict(format!(
                "round {} of {} registers a removal, which is closed and its entries restored, never retried",
                state.round,
                id.as_str()
            )));
        }
        // Malformed category evidence is never requested again, whatever
        // its operation's label (RC-02 Finding 3).
        if let Some(why) = super::category::withheld(self.conn, id)? {
            return Err(PersistenceError::Conflict(why));
        }
        if let Some((refused, _)) = self.refusal(id, state.round)? {
            if refused != permit_token {
                return Err(PersistenceError::Conflict(format!(
                    "round {} of {} was refused under another permit",
                    state.round,
                    id.as_str()
                )));
            }
            self.conn.execute(
                "DELETE FROM native_registration_refusals
                 WHERE operation_id = ?1 AND registration_round = ?2 AND permit_token = ?3",
                params![id.as_str(), state.round, permit_token],
            )?;
        }
        self.advance(id, Phase::Attention, Phase::Registering)?;
        Ok(RegistrationRequest {
            operation_id: id.clone(),
            generation: state.generation,
            round: state.round,
            permit_token,
        })
    }

    /// Whether every member of `round` is a standalone capture: a removal
    /// round ("Removal rounds" above). A round without members is not one.
    pub fn removal_round(&self, id: &OperationId, round: u32) -> Result<bool, PersistenceError> {
        removal_round(self.conn, id, round)
    }

    /// Closes the current, uncommitted removal round `round` of a
    /// `registering` operation that no request may commit any more (the
    /// worker never delivered its permit, or its registration was definitively
    /// refused), or of an `attention` operation whose removal round was
    /// refused before closing existed: verifies, in this transaction, that
    /// the round has no committed receipt, withdraws its permit and moves the
    /// operation to `cleanup`, where recovery restores what the round
    /// captured. Refused for a round with a receipt, any other round, an
    /// already closed round and a round that is not a removal.
    pub fn close_registration(&self, id: &OperationId, round: u32) -> Result<(), PersistenceError> {
        let state = self.operation_state(id)?;
        let from = match state.phase.as_str() {
            "registering" => Phase::Registering,
            "attention" => Phase::Attention,
            other => {
                return Err(PersistenceError::Conflict(format!(
                    "{} cannot close a registration round from phase {other}",
                    id.as_str()
                )));
            }
        };
        if state.round != round || round == 0 {
            return Err(PersistenceError::Conflict(format!(
                "round {round} of {} is not its current round",
                id.as_str()
            )));
        }
        if self.receipt(id, round)?.is_some() {
            return Err(PersistenceError::Conflict(format!(
                "round {round} of {} is committed",
                id.as_str()
            )));
        }
        if !self.removal_round(id, round)? {
            return Err(PersistenceError::Conflict(format!(
                "round {round} of {} does not register a removal, so it is never closed",
                id.as_str()
            )));
        }
        self.close_round(id, &state, from)
    }

    pub(super) fn close_round(
        &self,
        id: &OperationId,
        state: &OperationState,
        from: Phase,
    ) -> Result<(), PersistenceError> {
        let Some(permit) = state.permit_token.as_deref().filter(|p| *p != CLOSED_PERMIT) else {
            return Err(PersistenceError::Conflict(format!(
                "round {} of {} is already closed",
                state.round,
                id.as_str()
            )));
        };
        let changed = self.conn.execute(
            "UPDATE native_operations
             SET phase = 'cleanup', permit_token = ?4, updated_at = max(?5, created_at)
             WHERE operation_id = ?1 AND phase = ?2 AND registration_round = ?3
               AND permit_token = ?6",
            params![
                id.as_str(),
                from.as_str(),
                state.round,
                CLOSED_PERMIT,
                super::now_ms(),
                permit
            ],
        )?;
        if changed == 0 {
            return Err(PersistenceError::Conflict(format!(
                "{} left phase {}",
                id.as_str(),
                from.as_str()
            )));
        }
        Ok(())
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

    /// [`Write::removal_round`], read outside a write.
    pub fn removal_round(&self, id: &OperationId, round: u32) -> Result<bool, PersistenceError> {
        removal_round(&self.conn, id, round)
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

/// The authoritative standing of one registration round of an operation, as
/// a consumer acting on its members' effects needs it (cleanup authority):
/// what the receipts, the recorded refusals and the operation's current round
/// and permit establish together ([`Standings`]). A receipt's presence alone
/// is never the standing: a receipt beside a refusal, under another permit,
/// or of a round that was never issued contradicts the records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoundStanding {
    /// The round's registration committed: the current round's receipt is
    /// under its current permit, or an earlier round has the receipt that
    /// let the next round be issued, and no refusal is recorded for it.
    Committed,
    /// The current round waits in `attention` with its refusal recorded
    /// under its permit (REG-02): only the explicit retry requests it again.
    Refused,
    /// The current round waits in `attention` with neither a receipt nor a
    /// recorded refusal (REG-03): historical, never a refusal by itself.
    Unconfirmed,
    /// The current round is `registering` without a receipt: unresolved
    /// (REG-01) until a registration commits or is refused.
    Registering,
    /// A closed removal round: its permit withdrawn, so it never commits.
    Closed,
    /// Not read from the records: a registration of this session whose
    /// commit may have applied and whose reconciliation established nothing
    /// (`generated::registration::Recovered::standing`).
    Uncertain,
    /// Not the records' authority: the operation does not exist, belongs to
    /// another database generation or is an adopted legacy record, or the
    /// round is not one of its rounds.
    Unauthorized {
        authority: super::generated::Authority,
        reason: String,
    },
    /// The records contradict each other about the round (see above): never
    /// acted on.
    Contradicted(String),
}

impl RoundStanding {
    /// Whether the round's registration is authoritatively committed.
    pub fn committed(&self) -> bool {
        matches!(self, RoundStanding::Committed)
    }
}

/// The standings of the rounds of one operation, read together in one
/// transaction (`Write::standings`, `Store::standings`): the shared
/// registration authority of the consumers that restore, dispose of or
/// unprotect what a round's members retain. A retained item belongs to the
/// round that registered it, so an earlier committed round keeps authorizing
/// its own members while a later one is merely unresolved (registering,
/// unconfirmed, refused, closed or uncertain). Evidence that contradicts the
/// operation's registration anywhere withholds that authority from every
/// round ([`Standings::authority`]): an earlier receipt is never destructive
/// authority beside a contradiction.
///
/// Bounded whatever the operation's history (D2-HIST02): a round before the
/// current one is committed (its receipt let the next round be issued) or
/// contradicted, so the earlier rounds are wholly described by the first
/// contradicted one, if any. Every earlier round before it is committed; the
/// rounds after it are not kept, since that contradiction already withholds
/// every round's authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standings {
    /// The operation's current round, 0 while none was issued.
    pub current: u32,
    /// The current round's standing; `None` while no round was issued, or
    /// where `whole` decides every round.
    present: Option<RoundStanding>,
    /// The first round before the current one that the records contradict,
    /// with its contradiction.
    earlier: Option<(u32, String)>,
    /// What every round is, where the records establish it for the whole
    /// operation: an operation that is not the records' authority, or
    /// evidence about a round that was never issued.
    whole: Option<RoundStanding>,
}

impl Standings {
    /// The standing of `round`. Of an earlier round after the first
    /// contradicted one, its own evidence is not kept: that first
    /// contradiction, which withholds it as it withholds every round
    /// ([`Standings::authority`]), is its standing.
    pub fn of(&self, round: u32) -> RoundStanding {
        if let Some(whole) = &self.whole {
            return whole.clone();
        }
        let not_a_round = || RoundStanding::Unauthorized {
            authority: super::generated::Authority::Operation,
            reason: format!("round {round} is not a round of the operation"),
        };
        if round == 0 || round > self.current {
            return not_a_round();
        }
        if round == self.current {
            return self.present.clone().unwrap_or_else(not_a_round);
        }
        match &self.earlier {
            Some((first, why)) if round >= *first => RoundStanding::Contradicted(why.clone()),
            _ => RoundStanding::Committed,
        }
    }

    /// The heap storage these standings hold: their texts only.
    #[cfg(test)]
    pub fn heap_bytes(&self) -> u64 {
        let text = |standing: &RoundStanding| match standing {
            RoundStanding::Unauthorized { reason, .. } | RoundStanding::Contradicted(reason) => {
                crate::specification::string(reason)
            }
            _ => 0,
        };
        self.present.iter().chain(&self.whole).map(text).sum::<u64>()
            + self.earlier.as_ref().map_or(0, |(_, why)| crate::specification::string(why))
    }

    /// The standing of `round` as authority for acting on its members'
    /// effects: [`Standings::of`], except that a contradiction anywhere in
    /// the operation's registration evidence is every round's standing. The
    /// one cleanup-eligibility reading of live and recovered consumers.
    pub fn authority(&self, round: u32) -> RoundStanding {
        match self.contradiction() {
            Some(why) => RoundStanding::Contradicted(why.to_owned()),
            None => self.of(round),
        }
    }

    /// Whether `round`'s registration authorizes acting on its members'
    /// effects as registered: committed, with nothing in the operation's
    /// registration evidence contradicting the records.
    pub fn committed(&self, round: u32) -> bool {
        self.authority(round).committed()
    }

    /// These standings, read before a registration of this session, with
    /// the current round's advanced to `current`, what that registration then
    /// established about it in a later transaction (committed, refused,
    /// uncertain, unauthorized or contradicted). An unauthorized or
    /// contradicted current round is every round's standing: the operation's
    /// own authority, or its records, no longer support acting on any of its
    /// rounds. A contradiction the records already held is never replaced:
    /// no later result makes contradictory evidence consistent.
    ///
    /// Only for standings read *before* that registration. Standings read
    /// after it are the newer evidence, and only
    /// [`Standings::restricted_by`] may combine them with it.
    pub fn with_current(mut self, current: RoundStanding) -> Standings {
        if self.whole.is_some() {
            return self;
        }
        match current {
            RoundStanding::Contradicted(_) | RoundStanding::Unauthorized { .. } => {
                self.whole = Some(current);
            }
            current => {
                if let Some(slot) = self
                    .present
                    .as_mut()
                    .filter(|slot| !matches!(slot, RoundStanding::Contradicted(_)))
                {
                    *slot = current;
                }
            }
        }
        self
    }

    /// These standings, read *after* a registration of this session
    /// established `session` about `round`, restricted by what that
    /// registration established and never widened by it: the records read
    /// now are the authority, and an earlier result of the session may only
    /// add a restriction or an uncertainty they cannot show.
    ///
    /// - An unauthorized or contradicted session result is every round's
    ///   standing, as for [`Standings::with_current`].
    /// - A committed session result changes nothing: it never raises a round
    ///   the records do not hold committed.
    /// - An uncertain session result (a commit that may have applied) makes
    ///   a round the records hold `registering` or unconfirmed uncertain, so
    ///   nothing treats a round whose commit may have applied as refused; a
    ///   round the records hold committed, refused or closed keeps that
    ///   decisive standing.
    /// - Any other session result beside a round the records hold committed
    ///   contradicts them: that round is contradicted, which withholds every
    ///   round ([`Standings::authority`]).
    /// - A round the records hold contradicted stays contradicted.
    pub fn restricted_by(mut self, round: u32, session: RoundStanding) -> Standings {
        if self.whole.is_some() {
            return self;
        }
        match session {
            RoundStanding::Contradicted(_) | RoundStanding::Unauthorized { .. } => {
                self.whole = Some(session);
            }
            RoundStanding::Committed => {}
            session => {
                let committed_yet = |session: &RoundStanding| {
                    format!("round {round} is committed in the records, yet this session's registration established {session:?}")
                };
                if round == 0 || round > self.current {
                    return self;
                }
                if round < self.current {
                    // An earlier round is committed before the first
                    // contradicted one; from that one on, the first
                    // contradiction already withholds it and stays first.
                    if self.earlier.as_ref().is_none_or(|(first, _)| round < *first)
                        && session != RoundStanding::Uncertain
                    {
                        self.earlier = Some((round, committed_yet(&session)));
                    }
                    return self;
                }
                let Some(slot) = self.present.as_mut() else {
                    return self;
                };
                match (&*slot, &session) {
                    (RoundStanding::Contradicted(_), _) | (RoundStanding::Committed, RoundStanding::Uncertain) => {}
                    (RoundStanding::Committed, session) => {
                        *slot = RoundStanding::Contradicted(committed_yet(session));
                    }
                    (RoundStanding::Registering | RoundStanding::Unconfirmed, RoundStanding::Uncertain) => {
                        *slot = RoundStanding::Uncertain;
                    }
                    _ => {}
                }
            }
        }
        self
    }

    /// Why the operation itself is not the records' authority, if it is not:
    /// it does not exist, belongs to another database generation, is an
    /// adopted legacy record, or a registration's own authority was refused
    /// ([`Standings::with_current`]).
    pub fn unauthorized(&self) -> Option<&str> {
        match &self.whole {
            Some(RoundStanding::Unauthorized { reason, .. }) => Some(reason.as_str()),
            _ => None,
        }
    }

    /// The first contradiction in the operation's registration evidence:
    /// the whole operation's, then the earlier rounds' in round order, then
    /// the current round's.
    pub fn contradiction(&self) -> Option<&str> {
        fn contradicted(standing: &RoundStanding) -> Option<&str> {
            match standing {
                RoundStanding::Contradicted(why) => Some(why.as_str()),
                _ => None,
            }
        }
        self.whole
            .as_ref()
            .and_then(contradicted)
            .or_else(|| self.earlier.as_ref().map(|(_, why)| why.as_str()))
            .or_else(|| self.present.as_ref().and_then(contradicted))
    }
}

/// The bounded facts of an operation's records its recovery is entered from
/// and revalidated against, read with aggregates only: no item, registration
/// context, plan or detail is materialized for them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extent {
    pub label: String,
    pub phase: String,
    pub round: u32,
    /// The current round's permit, if one was issued.
    pub permit: Option<String>,
    /// Whether the record is a native record, and of the store's generation.
    pub native: bool,
    pub current_generation: bool,
    /// Every item the operation records.
    pub items: usize,
    /// The members of its current round.
    pub members: usize,
    /// The captures that took an incumbent (applied or uncertain), those
    /// already restored or disposed of included: each one's restoration or
    /// disposal is recorded before the next is issued.
    pub retained: usize,
}

impl Write<'_> {
    /// [`Standings`] of the operation `id`, read in this transaction.
    pub fn standings(&self, id: &OperationId) -> Result<Standings, PersistenceError> {
        standings(self.conn, self.generation, id)
    }

    /// [`Extent`] of the operation `id`, read in this transaction; `None`
    /// if it does not exist.
    pub fn extent(&self, id: &OperationId) -> Result<Option<Extent>, PersistenceError> {
        extent(self.conn, self.generation, id)
    }

    /// Checks `round`'s members and the captures the operation retains
    /// against what [`Extent`] counted of them in this transaction
    /// (`members`, `retained`): neither holds more, and each of their
    /// ordinals is one a round can name (`u32`). One aggregate reads it and
    /// no ordinal is kept: the records stay the authority for the round's
    /// members, their order and the captures retained (D2-HIST02).
    pub fn check_round(
        &self,
        id: &OperationId,
        round: u32,
        members: usize,
        retained: usize,
    ) -> Result<(), PersistenceError> {
        let (found_members, found_retained): (i64, i64) = self.conn.query_row(
            "SELECT COALESCE(SUM(registered_round = ?2), 0),
                    MAX(CASE WHEN registered_round = ?2 THEN ordinal END),
                    COALESCE(SUM(effect = 'capture' AND state IN ('applied', 'uncertain')), 0),
                    MAX(CASE WHEN effect = 'capture' AND state IN ('applied', 'uncertain') THEN ordinal END)
             FROM native_operation_items WHERE operation_id = ?1",
            params![id.as_str(), round],
            |row| {
                // Read as a round's ordinals are: an ordinal beyond `u32`
                // is an error, as reading it would be.
                let _: Option<u32> = row.get(1)?;
                let _: Option<u32> = row.get(3)?;
                Ok((row.get(0)?, row.get(2)?))
            },
        )?;
        for (found, count) in [(found_members, members), (found_retained, retained)] {
            if usize::try_from(found).map_or(true, |found| found > count) {
                return Err(PersistenceError::Conflict(format!(
                    "{}: more than the {count} ordinals counted in this transaction",
                    id.as_str()
                )));
            }
        }
        Ok(())
    }
}

impl Store {
    /// [`Write::standings`], read outside a write: the registration authority
    /// of the synchronous recovery pass, its explicit decisions and Recovery
    /// Details (`crate::recovery::withholding`).
    pub fn standings(&self, id: &OperationId) -> Result<Standings, PersistenceError> {
        standings(&self.conn, &self.generation, id)
    }

    /// [`Write::extent`], read outside a write.
    pub fn extent(&self, id: &OperationId) -> Result<Option<Extent>, PersistenceError> {
        extent(&self.conn, &self.generation, id)
    }
}

fn extent(
    conn: &rusqlite::Connection,
    generation: &str,
    id: &OperationId,
) -> Result<Option<Extent>, PersistenceError> {
    type Record = (String, String, String, String, u32, Option<String>);
    let record: Option<Record> = conn
        .query_row(
            "SELECT generation, origin, label, phase, registration_round, permit_token
             FROM native_operations WHERE operation_id = ?1",
            [id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .optional()?;
    let Some((owner, origin, label, phase, round, permit)) = record else {
        return Ok(None);
    };
    let (items, members, retained): (i64, i64, i64) = conn.query_row(
        "SELECT COUNT(*),
                COALESCE(SUM(registered_round IS NOT NULL AND registered_round = ?2), 0),
                COALESCE(SUM(effect = 'capture' AND state IN ('applied', 'uncertain')), 0)
         FROM native_operation_items WHERE operation_id = ?1",
        params![id.as_str(), round],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let count = |value: i64| usize::try_from(value).unwrap_or(usize::MAX);
    Ok(Some(Extent {
        label,
        phase,
        round,
        permit,
        native: origin == "native",
        current_generation: owner == generation,
        items: count(items),
        members: count(members),
        retained: count(retained),
    }))
}

/// What the receipts or the recorded refusals of an operation establish for
/// its standings, read as one bounded aggregate of the table's rows of the
/// operation (by its primary key), whatever their number; neither a reply
/// nor a reason is read.
struct Evidence {
    /// The lowest round outside `1..=current`: evidence of a round never
    /// issued.
    outside: Option<u32>,
    /// How many rows are of a round before the current one.
    earlier: i64,
    /// The lowest round before the current one with a row.
    first_earlier: Option<u32>,
    /// The permit of the current round's row.
    current: Option<String>,
}

fn evidence(
    conn: &rusqlite::Connection,
    table: &str,
    id: &OperationId,
    current: u32,
) -> Result<Evidence, PersistenceError> {
    let sql = format!(
        "SELECT MIN(CASE WHEN registration_round < 1 OR registration_round > ?2 THEN registration_round END),
                MAX(CASE WHEN registration_round < 1 OR registration_round > ?2 THEN registration_round END),
                COUNT(CASE WHEN registration_round >= 1 AND registration_round < ?2 THEN 1 END),
                MIN(CASE WHEN registration_round >= 1 AND registration_round < ?2 THEN registration_round END),
                MAX(CASE WHEN registration_round = ?2 THEN permit_token END)
         FROM {table} WHERE operation_id = ?1"
    );
    let evidence = conn.query_row(&sql, params![id.as_str(), current], |row| {
        // Every round is read as a round: one beyond `u32` is an error,
        // as reading its row would be.
        let _: Option<u32> = row.get(1)?;
        Ok(Evidence {
            outside: row.get(0)?,
            earlier: row.get(2)?,
            first_earlier: row.get(3)?,
            current: row.get(4)?,
        })
    })?;
    Ok(evidence)
}

/// The lowest round before `current` without a receipt, where the receipts
/// of the earlier rounds are fewer than those rounds; `None` if there is
/// none.
fn first_unreceipted(conn: &rusqlite::Connection, id: &OperationId, current: u32) -> Result<Option<u32>, PersistenceError> {
    let round = conn.query_row(
        "SELECT CASE
             WHEN NOT EXISTS (SELECT 1 FROM native_registration_receipts
                              WHERE operation_id = ?1 AND registration_round = 1) THEN 1
             ELSE (SELECT MIN(receipt.registration_round) + 1 FROM native_registration_receipts AS receipt
                   WHERE receipt.operation_id = ?1
                     AND receipt.registration_round >= 1 AND receipt.registration_round + 1 < ?2
                     AND NOT EXISTS (SELECT 1 FROM native_registration_receipts AS next
                                     WHERE next.operation_id = ?1
                                       AND next.registration_round = receipt.registration_round + 1))
         END",
        params![id.as_str(), current],
        |row| row.get(0),
    )?;
    Ok(round)
}

fn standings(conn: &rusqlite::Connection, generation: &str, id: &OperationId) -> Result<Standings, PersistenceError> {
    let whole = |standing: RoundStanding| Standings {
        current: 0,
        present: None,
        earlier: None,
        whole: Some(standing),
    };
    let unauthorized = |why: &str| {
        whole(RoundStanding::Unauthorized {
            authority: super::generated::Authority::Operation,
            reason: format!("{}: {why}", id.as_str()),
        })
    };
    let record: Option<(String, String, String, u32, Option<String>)> = conn
        .query_row(
            "SELECT generation, origin, phase, registration_round, permit_token
             FROM native_operations WHERE operation_id = ?1",
            [id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?;
    let Some((owner, origin, phase, current, permit)) = record else {
        return Ok(unauthorized("the operation does not exist"));
    };
    if owner != generation {
        return Ok(unauthorized("the operation belongs to another database generation"));
    }
    if origin != "native" {
        return Ok(unauthorized("an adopted legacy record has no native registration"));
    }
    // Every issued round has at least one member, and an item is a member of
    // one round only (`Write::issue_registration`), so a current round beyond
    // the operation's item count is not one the records can hold: it is
    // refused as a contradiction before anything is sized from it.
    let items: i64 = conn.query_row(
        "SELECT COUNT(*) FROM native_operation_items WHERE operation_id = ?1",
        [id.as_str()],
        |row| row.get(0),
    )?;
    if i64::from(current) > items {
        return Ok(Standings {
            current,
            present: None,
            earlier: None,
            whole: Some(RoundStanding::Contradicted(format!(
                "{}: round {current} was issued, yet the operation records {items} items",
                id.as_str()
            ))),
        });
    }
    let receipts = evidence(conn, "native_registration_receipts", id, current)?;
    let refusals = evidence(conn, "native_registration_refusals", id, current)?;
    if let Some(round) = receipts.outside.or(refusals.outside) {
        return Ok(Standings {
            current,
            present: None,
            earlier: None,
            whole: Some(RoundStanding::Contradicted(format!(
                "{}: round {round} has a receipt or a refusal, yet it was never issued",
                id.as_str()
            ))),
        });
    }
    let contradicted = |round: u32, why: &str| format!("{}: round {round} {why}", id.as_str());
    // An earlier round without a receipt, or with a refusal beside its
    // receipt, is contradicted; only the first such round is kept. A refused
    // round before the first one without a receipt has its receipt.
    let unreceipted = if receipts.earlier < i64::from(current.saturating_sub(1)) {
        first_unreceipted(conn, id, current)?
    } else {
        None
    };
    let earlier = match (unreceipted, refusals.first_earlier) {
        (Some(missing), Some(refused)) if refused < missing => {
            Some((refused, contradicted(refused, "has both a receipt and a recorded refusal")))
        }
        (Some(missing), _) => Some((missing, contradicted(missing, "has no receipt, yet a later round was issued"))),
        (None, Some(refused)) => Some((refused, contradicted(refused, "has both a receipt and a recorded refusal"))),
        (None, None) => None,
    };
    let present = (current > 0).then(|| {
        let contradicted = |why: &str| RoundStanding::Contradicted(contradicted(current, why));
        match (permit.as_deref(), receipts.current, refusals.current) {
            (Some(CLOSED_PERMIT), None, None) => RoundStanding::Closed,
            (Some(CLOSED_PERMIT), ..) => contradicted("is closed, yet has a receipt or a recorded refusal"),
            (None, ..) => contradicted("has no permit"),
            (Some(_), Some(_), Some(_)) => contradicted("has both a receipt and a recorded refusal"),
            (Some(permit), Some(receipt), None) if receipt == permit => RoundStanding::Committed,
            (Some(_), Some(_), None) => contradicted("is committed under another permit"),
            (Some(permit), None, Some(refused)) if refused != permit => contradicted("was refused under another permit"),
            (Some(_), None, Some(_)) if phase == Phase::Attention.as_str() => RoundStanding::Refused,
            (Some(_), None, Some(_)) => contradicted(&format!("was refused, yet its operation is {phase}")),
            (Some(_), None, None) if phase == Phase::Registering.as_str() => RoundStanding::Registering,
            (Some(_), None, None) if phase == Phase::Attention.as_str() => RoundStanding::Unconfirmed,
            (Some(_), None, None) => contradicted(&format!("has no receipt, yet its operation is {phase}")),
        }
    });
    Ok(Standings {
        current,
        present,
        earlier,
        whole: None,
    })
}

fn removal_round(
    conn: &rusqlite::Connection,
    id: &OperationId,
    round: u32,
) -> Result<bool, PersistenceError> {
    // Only a positively identified category deletion registers a removal
    // (RC-02 Finding 3): a generic standalone capture keeps the generic
    // refusal, retry and attention rules, and malformed category evidence is
    // never closed and restored on the category's authority.
    if !super::category::is_category(conn, id)? {
        return Ok(false);
    }
    let (members, standalone): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(item.effect = 'capture' AND NOT EXISTS (
             SELECT 1 FROM native_operation_items AS replacement
             WHERE replacement.operation_id = item.operation_id
               AND replacement.ordinal = item.ordinal + 1
               AND replacement.effect = 'replace'
               AND replacement.path = item.path)), 0)
         FROM native_operation_items AS item
         WHERE item.operation_id = ?1 AND item.registered_round = ?2",
        params![id.as_str(), round],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(members > 0 && members == standalone)
}
