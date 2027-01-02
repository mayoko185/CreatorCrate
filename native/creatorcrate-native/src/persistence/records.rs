//! Typed native operation and item records and the statements that write them.

use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, named_params, params};

use super::{PersistenceError, now_ms};
use crate::filesystem::workspace::noted;

pub(super) fn is_hex128(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A durable operation identifier: a lowercase hex 128-bit value, unique
/// across restarts, unlike the session-scoped job IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationId(String);

impl OperationId {
    pub fn parse(value: &str) -> Option<OperationId> {
        is_hex128(value).then(|| OperationId(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

macro_rules! text_enum {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }

            pub(crate) fn parse(value: &str) -> Option<Self> {
                match value { $($text => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

text_enum!(Phase {
    Preparing => "preparing",
    Executing => "executing",
    Registering => "registering",
    Cleanup => "cleanup",
    Attention => "attention",
    Settled => "settled",
});

text_enum!(Effect {
    Publish => "publish",
    Copy => "copy",
    Move => "move",
    Replace => "replace",
    Capture => "capture",
    Remove => "remove",
    // The exclusive creation of one direct-child directory (L3-D1): applied
    // only when this operation's own `mkdir` created it.
    CreateDirectory => "create_directory",
});

text_enum!(ItemState {
    Planned => "planned",
    Applied => "applied",
    NotApplied => "not_applied",
    Uncertain => "uncertain",
});

text_enum!(RetainedKind {
    File => "file",
    Directory => "directory",
});

text_enum!(Origin {
    Native => "native",
    Legacy => "legacy",
});

fn text_column<T>(
    row: &Row<'_>,
    index: usize,
    parse: fn(&str) -> Option<T>,
) -> rusqlite::Result<T> {
    let text: String = row.get(index)?;
    parse(&text).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            Type::Text,
            format!("unrecognized value {text:?}").into(),
        )
    })
}

fn optional_text_column<T>(
    row: &Row<'_>,
    index: usize,
    parse: fn(&str) -> Option<T>,
) -> rusqlite::Result<Option<T>> {
    match row.get_ref(index)? {
        rusqlite::types::ValueRef::Null => Ok(None),
        _ => text_column(row, index, parse).map(Some),
    }
}

pub struct NewOperation {
    pub id: OperationId,
    pub label: String,
    pub project_id: Option<i64>,
    pub root_label: String,
    /// The name of the operation's private directory in the composition's
    /// native workspace area. Unlike item paths, it is not relative to the
    /// root.
    pub private_dir: String,
    /// Opaque business context for the registration transaction, recorded
    /// with the operation so it survives worker and Node restarts.
    pub registration_context: Option<String>,
}

impl NewOperation {
    fn fields(&self) -> OperationFields<'_> {
        OperationFields {
            id: &self.id,
            label: &self.label,
            project_id: self.project_id,
            root_label: &self.root_label,
            private_dir: &self.private_dir,
            registration_context: self.registration_context.as_deref(),
        }
    }
}

/// The fields of a native operation's record, borrowed from what the
/// preparation already owns, so recording or recognizing the record copies
/// none of them: the operation's registration context may be as large as
/// its column (`schema/effects.sql`).
#[derive(Clone, Copy)]
pub struct OperationFields<'a> {
    pub id: &'a OperationId,
    pub label: &'a str,
    pub project_id: Option<i64>,
    pub root_label: &'a str,
    pub private_dir: &'a str,
    pub registration_context: Option<&'a str>,
}

/// One item of an operation's complete plan, borrowed from the intent the
/// operation owns ([`Write::insert_plan`], [`Write::plan_matches`]).
#[derive(Clone, Copy)]
pub struct PlannedItem<'a> {
    pub effect: Effect,
    pub path: &'a str,
    pub source_path: Option<&'a str>,
    pub registration_context: Option<&'a str>,
}

/// The phase and registration facts of an operation, without its
/// registration context or legacy metadata ([`Write::phase_record`]).
#[derive(Debug, PartialEq, Eq)]
pub struct PhaseRecord {
    pub phase: Phase,
    pub generation: String,
    pub registration_round: u32,
    pub permit_token: Option<String>,
}

pub struct NewItem {
    pub ordinal: u32,
    pub effect: Effect,
    pub path: String,
    pub source_path: Option<String>,
    /// Opaque business context of this item, read by its registration.
    pub registration_context: Option<String>,
}

/// The physical facts recorded for an item. Every field is written as given,
/// so a caller records the complete current state of the item at once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemOutcome {
    pub state: ItemState,
    /// Where a kept stage is, relative to the operation's private directory:
    /// `<stage>` in the directory itself, or `<workspace>/<stage>` in one of
    /// its workspaces.
    pub stage_name: Option<String>,
    pub stage_length: Option<u64>,
    /// The name of a retention slot in the operation's private directory.
    pub retained_slot: Option<String>,
    /// The kind of the retained entry in the slot, which alone authorizes
    /// its restoration or disposal. A slot recorded without a kind holds no
    /// authorized entry any more, because its entry was restored or its
    /// disposal was issued: only the empty slot itself may still be removed.
    pub retained_kind: Option<RetainedKind>,
    pub pending: bool,
    pub detail: Option<String>,
}

/// What [`Write::transition_item`] or [`Write::settle_exact`] established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transition {
    /// The expected prior facts were recorded and are now the result.
    Applied,
    /// Exactly the result was already recorded; nothing was changed.
    Replayed,
}

/// What [`Write::record_outcome`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recording {
    /// The planned item now holds the outcome.
    Recorded,
    /// The item already held exactly this outcome; nothing was changed.
    AlreadyRecorded,
}

#[derive(Debug, PartialEq, Eq)]
pub struct OperationRecord {
    pub id: OperationId,
    pub generation: String,
    pub label: String,
    pub project_id: Option<i64>,
    pub root_label: String,
    pub private_dir: String,
    pub phase: Phase,
    pub registration_round: u32,
    pub permit_token: Option<String>,
    pub registration_context: Option<String>,
    pub outcome: Option<String>,
    pub acknowledged_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub origin: Origin,
    /// The immutable historical metadata of an adopted legacy record.
    pub legacy: Option<String>,
}

impl OperationRecord {
    /// Whether its current registration round was closed: no request can
    /// commit it any more (`Write::close_registration`).
    pub fn registration_closed(&self) -> bool {
        self.registration_round > 0
            && self.permit_token.as_deref() == Some(super::registration::CLOSED_PERMIT)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ItemRecord {
    /// The operation the item belongs to.
    pub operation_id: OperationId,
    pub ordinal: u32,
    pub effect: Effect,
    pub path: String,
    pub source_path: Option<String>,
    pub state: ItemState,
    pub stage_name: Option<String>,
    pub stage_length: Option<u64>,
    pub retained_slot: Option<String>,
    pub retained_kind: Option<RetainedKind>,
    pub pending: bool,
    pub registered_round: Option<u32>,
    pub detail: Option<String>,
    pub registration_context: Option<String>,
    /// The immutable historical metadata of an adopted legacy item.
    pub legacy: Option<String>,
}

/// The statements available inside one generation-guarded transaction.
pub struct Write<'a> {
    pub(super) conn: &'a Connection,
    pub(super) generation: &'a str,
    interruption: Option<&'a super::Interruption>,
    /// The items this transaction made pending ([`super::holds`]).
    admitted: super::holds::Admitted,
}

impl<'a> Write<'a> {
    pub(super) fn new(conn: &'a Connection, generation: &'a str) -> Write<'a> {
        Write::interruptible(conn, generation, None)
    }

    pub(super) fn interruptible(
        conn: &'a Connection,
        generation: &'a str,
        interruption: Option<&'a super::Interruption>,
    ) -> Write<'a> {
        Write { conn, generation, interruption, admitted: super::holds::Admitted::default() }
    }

    /// The items made pending, to be published once the transaction ended.
    pub(super) fn into_admitted(self) -> super::holds::Admitted {
        self.admitted
    }

    /// Fails with [`super::Failure::Interrupted`] once the attempt this
    /// transaction belongs to is to stop, asked to or because the
    /// retirement's drain has ended ([`super::Interruption::stopping`],
    /// [`super::Store::attempt_interruptible`]); the attempt then rolls the
    /// transaction back. Called between the items of every loop here that
    /// grows with an operation's items, so a request that arrives while no
    /// statement runs, which SQLite discards, is still observed within one
    /// item, and so is a drain that ends while no one asks. Only a stop:
    /// never a refusal, a mismatch or a decision.
    pub fn check_interrupted(&self) -> Result<(), PersistenceError> {
        match self.interruption {
            Some(interruption) if interruption.stopping() => Err(super::interrupted()),
            _ => Ok(()),
        }
    }

    /// The database generation confirmed when the transaction began.
    pub fn generation(&self) -> &str {
        self.generation
    }

    /// The transaction's connection, for tests that execute a statement of
    /// their own inside an attempt.
    #[cfg(test)]
    pub(crate) fn connection(&self) -> &Connection {
        self.conn
    }

    /// Creates a native record in the `preparing` phase, stamped with the
    /// current generation, before its private directory exists.
    pub fn insert_operation(&self, operation: &NewOperation) -> Result<(), PersistenceError> {
        self.insert(self.generation, &operation.fields(), Origin::Native, None)
    }

    /// [`Write::insert_operation`] from borrowed fields.
    pub fn insert_native_operation(&self, operation: &OperationFields<'_>) -> Result<(), PersistenceError> {
        self.insert(self.generation, operation, Origin::Native, None)
    }

    /// The phase of operation `operation.id`, if it exists, and whether it
    /// is a native record of exactly `operation`'s fields. Each field is
    /// compared in SQLite, byte for byte (the columns' binary collation, and
    /// `IS` taking two absent values as equal), so nothing of the stored
    /// record, its registration context included, is copied out of the row.
    pub fn recorded_as(
        &self,
        operation: &OperationFields<'_>,
    ) -> Result<Option<(Phase, bool)>, PersistenceError> {
        let found = self
            .conn
            .query_row(
                "SELECT phase,
                        origin = 'native' AND label = ?2 AND project_id IS ?3 AND root_label = ?4
                        AND private_dir = ?5 AND registration_context IS ?6
                 FROM native_operations WHERE operation_id = ?1",
                params![
                    operation.id.as_str(),
                    operation.label,
                    operation.project_id,
                    operation.root_label,
                    operation.private_dir,
                    operation.registration_context,
                ],
                |row| Ok((text_column(row, 0, Phase::parse)?, row.get::<_, bool>(1)?)),
            )
            .optional()?;
        Ok(found)
    }

    /// Adopts a legacy recovery record as an operation of legacy origin in
    /// the `preparing` phase, with its immutable historical metadata. It
    /// carries no registration context, and nothing ever registers it.
    pub fn adopt_legacy_operation(
        &self,
        operation: &NewOperation,
        legacy: &str,
    ) -> Result<(), PersistenceError> {
        self.adopt_legacy_operation_of(self.generation, operation, legacy)
    }

    /// [`Write::adopt_legacy_operation`] of a record that belongs to
    /// `generation`: the database's own, or the earlier one the legacy record
    /// was written in (`legacy::Sources`), which makes the adopted record
    /// historical from the start.
    pub fn adopt_legacy_operation_of(
        &self,
        generation: &str,
        operation: &NewOperation,
        legacy: &str,
    ) -> Result<(), PersistenceError> {
        if operation.registration_context.is_some() {
            return Err(PersistenceError::Conflict(format!(
                "{}: an adopted legacy record carries no registration context",
                operation.id.as_str()
            )));
        }
        self.insert(generation, &operation.fields(), Origin::Legacy, Some(legacy))
    }

    fn insert(
        &self,
        generation: &str,
        operation: &OperationFields<'_>,
        origin: Origin,
        legacy: Option<&str>,
    ) -> Result<(), PersistenceError> {
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO native_operations
                (operation_id, generation, label, project_id, root_label, private_dir, phase,
                 registration_context, created_at, updated_at, origin, legacy)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10, ?11)",
            params![
                operation.id.as_str(),
                generation,
                operation.label,
                operation.project_id,
                operation.root_label,
                operation.private_dir,
                Phase::Preparing.as_str(),
                operation.registration_context,
                now,
                origin.as_str(),
                legacy,
            ],
        )?;
        Ok(())
    }

    /// The origin of an existing operation, if it exists.
    fn origin(&self, id: &OperationId) -> Result<Option<Origin>, PersistenceError> {
        let origin: Option<String> = self
            .conn
            .query_row(
                "SELECT origin FROM native_operations WHERE operation_id = ?1",
                [id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(origin.as_deref().and_then(Origin::parse))
    }

    /// Adds a `planned` item to a native operation, not yet admitted and so
    /// protecting nothing (`pending` 0): recording a plan reserves no path.
    /// Only its admission ([`Write::admit_item`]) makes it pending, right
    /// before its effect may be issued. Before admission existed every
    /// planned item was recorded pending, so a planned item that is not
    /// pending is always a plan that was never admitted, while a pending one
    /// may have been issued.
    pub fn insert_item(&self, id: &OperationId, item: &NewItem) -> Result<(), PersistenceError> {
        if self.origin(id)? == Some(Origin::Legacy) {
            return Err(PersistenceError::Conflict(format!(
                "{} is an adopted legacy record: only its adoption adds items",
                id.as_str()
            )));
        }
        self.conn.execute(
            "INSERT INTO native_operation_items
                (operation_id, ordinal, effect, path, source_path, state, pending,
                 registration_context)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
            params![
                id.as_str(),
                item.ordinal,
                item.effect.as_str(),
                item.path,
                item.source_path,
                ItemState::Planned.as_str(),
                item.registration_context,
            ],
        )?;
        self.touch(id)
    }

    /// Adds the complete plan `items` to a native operation, with ordinals
    /// from 0 in their order, each as [`Write::insert_item`] adds one:
    /// `planned`, not yet admitted. One statement is prepared for all of
    /// them and binds each item's fields borrowed; each insertion also
    /// confirms in SQLite that the operation is native, so an adopted legacy
    /// record is refused as [`Write::insert_item`] refuses it. The operation's
    /// update time is not touched for each item: the caller records the plan
    /// in the transaction that also moves the operation's phase, which sets
    /// it ([`Write::advance`]).
    pub fn insert_plan<'i>(
        &self,
        id: &OperationId,
        items: impl IntoIterator<Item = PlannedItem<'i>>,
    ) -> Result<(), PersistenceError> {
        let mut insert = self.conn.prepare(
            "INSERT INTO native_operation_items
                (operation_id, ordinal, effect, path, source_path, state, pending,
                 registration_context)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, 0, ?7
             FROM native_operations WHERE operation_id = ?1 AND origin = 'native'",
        )?;
        for (ordinal, item) in (0u32..).zip(items) {
            self.check_interrupted()?;
            let changed = insert.execute(params![
                id.as_str(),
                ordinal,
                item.effect.as_str(),
                item.path,
                item.source_path,
                ItemState::Planned.as_str(),
                item.registration_context,
            ])?;
            if changed == 0 {
                return Err(PersistenceError::Conflict(match self.origin(id)? {
                    Some(Origin::Legacy) => format!(
                        "{} is an adopted legacy record: only its adoption adds items",
                        id.as_str()
                    ),
                    _ => format!("{} does not exist", id.as_str()),
                }));
            }
        }
        Ok(())
    }

    /// Whether the items of `id` are exactly `items`: as many, and in
    /// ordinal order each with the item's effect, path, source and
    /// registration context. One statement reads the rows in order and
    /// compares each, borrowed from the row, with the item, so the stored
    /// plan is never copied; the first difference ends the comparison.
    pub fn plan_matches<'i>(
        &self,
        id: &OperationId,
        items: impl IntoIterator<Item = PlannedItem<'i>>,
    ) -> Result<bool, PersistenceError> {
        let mut statement = self.conn.prepare(
            "SELECT ordinal, effect, path, source_path, registration_context
             FROM native_operation_items WHERE operation_id = ?1 ORDER BY ordinal",
        )?;
        let mut rows = statement.query([id.as_str()])?;
        let mut items = items.into_iter();
        loop {
            // A stop is an error, never a difference: the comparison is not
            // decided.
            self.check_interrupted()?;
            match (rows.next()?, items.next()) {
                (None, None) => return Ok(true),
                (Some(row), Some(item)) => {
                    if !records_item(row, &item)? {
                        return Ok(false);
                    }
                }
                // A missing or an additional row.
                _ => return Ok(false),
            }
        }
    }

    /// The operation's phase and registration facts as this transaction
    /// sees them, read without its registration context or legacy
    /// metadata.
    pub fn phase_record(&self, id: &OperationId) -> Result<Option<PhaseRecord>, PersistenceError> {
        let found = self
            .conn
            .query_row(
                "SELECT phase, generation, registration_round, permit_token
                 FROM native_operations WHERE operation_id = ?1",
                [id.as_str()],
                |row| {
                    Ok(PhaseRecord {
                        phase: text_column(row, 0, Phase::parse)?,
                        generation: row.get(1)?,
                        registration_round: row.get(2)?,
                        permit_token: row.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(found)
    }

    /// Adds an item, with its immutable historical metadata and its recorded
    /// physical facts, to a legacy operation that is still being adopted.
    /// The schema refuses a retention slot or registration on it.
    pub fn adopt_legacy_item(
        &self,
        id: &OperationId,
        item: &NewItem,
        legacy: &str,
        outcome: &ItemOutcome,
    ) -> Result<(), PersistenceError> {
        let stage_length = outcome
            .stage_length
            .map(i64::try_from)
            .transpose()
            .map_err(|_| PersistenceError::Conflict("stage length out of range".to_owned()))?;
        let changed = self.conn.execute(
            "INSERT INTO native_operation_items
                (operation_id, ordinal, effect, path, source_path, state, stage_name, stage_length,
                 retained_slot, retained_kind, pending, detail, registration_context, legacy)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14
             FROM native_operations
             WHERE operation_id = ?1 AND origin = 'legacy' AND phase = 'preparing'",
            params![
                id.as_str(),
                item.ordinal,
                item.effect.as_str(),
                item.path,
                item.source_path,
                outcome.state.as_str(),
                outcome.stage_name,
                stage_length,
                outcome.retained_slot,
                outcome.retained_kind.map(RetainedKind::as_str),
                outcome.pending,
                outcome.detail,
                item.registration_context,
                legacy,
            ],
        )?;
        if changed == 0 {
            return Err(PersistenceError::Conflict(format!(
                "{} is not a legacy operation being adopted",
                id.as_str()
            )));
        }
        if outcome.pending {
            self.admitted.note(id, item.ordinal);
        }
        self.touch(id)
    }

    /// Records the item's physical facts. The state of an item that is a
    /// member of a registration round never changes while that round can
    /// still commit: the round's physical eligibility was fixed when it was
    /// issued. A member of a closed round (`Write::close_registration`) may
    /// record what later happened to its entry, such as an uncertain
    /// restoration.
    pub fn record_item(
        &self,
        id: &OperationId,
        ordinal: u32,
        outcome: &ItemOutcome,
    ) -> Result<(), PersistenceError> {
        let stage_length = outcome
            .stage_length
            .map(i64::try_from)
            .transpose()
            .map_err(|_| PersistenceError::Conflict("stage length out of range".to_owned()))?;
        let changed = self.conn.execute(
            &format!(
                "UPDATE native_operation_items
                 SET state = :state, stage_name = :stage_name, stage_length = :stage_length,
                     retained_slot = :retained_slot, retained_kind = :retained_kind,
                     pending = :pending, detail = :detail
                 WHERE operation_id = :id AND ordinal = :ordinal AND {RECORDABLE}"
            ),
            named_params! {
                ":id": id.as_str(),
                ":ordinal": ordinal,
                ":state": outcome.state.as_str(),
                ":stage_name": outcome.stage_name,
                ":stage_length": stage_length,
                ":retained_slot": outcome.retained_slot,
                ":retained_kind": outcome.retained_kind.map(RetainedKind::as_str),
                ":pending": outcome.pending,
                ":detail": outcome.detail,
                ":closed": super::registration::CLOSED_PERMIT,
            },
        )?;
        if changed == 0 {
            return Err(unrecordable(id, ordinal));
        }
        if outcome.pending {
            self.admitted.note(id, ordinal);
        }
        self.touch(id)
    }

    /// Records `outcome` for every item of `id` whose ordinal lies in
    /// `range`, exactly as [`Write::record_item`] records it for each, with
    /// the same protection of a registration round member's state, in one
    /// statement and one update of the operation's time. If any item of the
    /// range does not exist or is a member whose state is fixed, it is
    /// refused as [`Write::record_item`] refuses the first such item; the
    /// caller's transaction then rolls back what the statement changed.
    pub fn record_items(
        &self,
        id: &OperationId,
        range: std::ops::Range<u32>,
        outcome: &ItemOutcome,
    ) -> Result<(), PersistenceError> {
        if range.is_empty() {
            return Ok(());
        }
        let stage_length = outcome
            .stage_length
            .map(i64::try_from)
            .transpose()
            .map_err(|_| PersistenceError::Conflict("stage length out of range".to_owned()))?;
        let changed = self.conn.execute(
            &format!(
                "UPDATE native_operation_items
                 SET state = :state, stage_name = :stage_name, stage_length = :stage_length,
                     retained_slot = :retained_slot, retained_kind = :retained_kind,
                     pending = :pending, detail = :detail
                 WHERE operation_id = :id AND ordinal >= :start AND ordinal < :end AND {RECORDABLE}"
            ),
            named_params! {
                ":id": id.as_str(),
                ":start": range.start,
                ":end": range.end,
                ":state": outcome.state.as_str(),
                ":stage_name": outcome.stage_name,
                ":stage_length": stage_length,
                ":retained_slot": outcome.retained_slot,
                ":retained_kind": outcome.retained_kind.map(RetainedKind::as_str),
                ":pending": outcome.pending,
                ":detail": outcome.detail,
                ":closed": super::registration::CLOSED_PERMIT,
            },
        )?;
        if changed != (range.end - range.start) as usize {
            // Only on the way to a rollback: every item the statement changed
            // now holds the state, so the first item that still fails the
            // protection, or is missing, is the one refused.
            let mut check = self.conn.prepare(&format!(
                "SELECT {RECORDABLE} FROM native_operation_items
                 WHERE operation_id = :id AND ordinal = :ordinal"
            ))?;
            for ordinal in range.clone() {
                self.check_interrupted()?;
                let recordable: Option<bool> = check
                    .query_row(
                        named_params! {
                            ":id": id.as_str(),
                            ":ordinal": ordinal,
                            ":state": outcome.state.as_str(),
                            ":closed": super::registration::CLOSED_PERMIT,
                        },
                        |row| row.get(0),
                    )
                    .optional()?;
                if recordable != Some(true) {
                    return Err(unrecordable(id, ordinal));
                }
            }
            return Err(PersistenceError::Conflict(format!(
                "items {}..{} of {} were not all recorded",
                range.start,
                range.end,
                id.as_str()
            )));
        }
        if outcome.pending {
            for ordinal in range {
                self.admitted.note(id, ordinal);
            }
        }
        self.touch(id)
    }

    /// Records the outcome of an item that is still `planned`, or recognizes
    /// that exactly this outcome is already recorded, as it is when a commit
    /// whose confirmation was lost is replayed: then nothing changes. An item
    /// that holds any other outcome is refused with `Conflict` and left as it
    /// is, so a replay never overwrites an established outcome or repeats a
    /// transition. A registration round member's state is fixed as
    /// [`Write::record_item`] fixes it.
    ///
    /// It records an outcome after its physical effect, so it copies nothing
    /// out of the item's row: SQLite compares every recorded fact with the
    /// outcome, and only the state, borrowed, and whether it is pending are
    /// read. An item its admission made pending was published with that; only
    /// one that becomes pending here is noted. A refusal's text is
    /// written into bounded storage obtained fallibly
    /// (`filesystem::workspace::noted`), so losing it loses only text.
    pub fn record_outcome(
        &self,
        id: &OperationId,
        ordinal: u32,
        outcome: &ItemOutcome,
    ) -> Result<Recording, PersistenceError> {
        let refused = |text: std::fmt::Arguments<'_>| PersistenceError::Conflict(noted(text));
        let Ok(stage_length) = outcome.stage_length.map(i64::try_from).transpose() else {
            return Err(refused(format_args!("stage length out of range")));
        };
        let state = outcome.state.as_str();
        let retained_kind = outcome.retained_kind.map(RetainedKind::as_str);
        // Every recorded fact must be equal; `IS` takes two absent values as
        // equal.
        let current = self
            .conn
            .query_row(
                "SELECT state,
                        state = ?3 AND stage_name IS ?4 AND stage_length IS ?5
                        AND retained_slot IS ?6 AND retained_kind IS ?7 AND pending = ?8
                        AND detail IS ?9,
                        pending
                 FROM native_operation_items WHERE operation_id = ?1 AND ordinal = ?2",
                params![
                    id.as_str(),
                    ordinal,
                    state,
                    outcome.stage_name,
                    stage_length,
                    outcome.retained_slot,
                    retained_kind,
                    outcome.pending,
                    outcome.detail,
                ],
                |row| {
                    let found = match row.get_ref(0)? {
                        rusqlite::types::ValueRef::Text(text) => {
                            std::str::from_utf8(text).ok().and_then(ItemState::parse)
                        }
                        _ => None,
                    };
                    Ok((found, row.get::<_, bool>(1)?, row.get::<_, bool>(2)?))
                },
            )
            .optional()?;
        match current {
            Some((_, true, _)) => Ok(Recording::AlreadyRecorded),
            Some((Some(ItemState::Planned), false, protected)) => {
                let changed = self.conn.execute(
                    "UPDATE native_operation_items
                     SET state = ?3, stage_name = ?4, stage_length = ?5, retained_slot = ?6,
                         retained_kind = ?7, pending = ?8, detail = ?9
                     WHERE operation_id = ?1 AND ordinal = ?2 AND state = 'planned'
                       AND (registered_round IS NULL OR state = ?3 OR EXISTS (
                           SELECT 1 FROM native_operations AS operation
                           WHERE operation.operation_id = ?1
                             AND operation.registration_round = native_operation_items.registered_round
                             AND operation.permit_token = ?10))",
                    params![
                        id.as_str(),
                        ordinal,
                        state,
                        outcome.stage_name,
                        stage_length,
                        outcome.retained_slot,
                        retained_kind,
                        outcome.pending,
                        outcome.detail,
                        super::registration::CLOSED_PERMIT,
                    ],
                )?;
                if changed == 0 {
                    return Err(refused(format_args!(
                        "item {ordinal} of {} is a registration round member whose state is fixed",
                        id.as_str()
                    )));
                }
                if outcome.pending && !protected {
                    self.admitted.note(id, ordinal);
                }
                self.touch(id)?;
                Ok(Recording::Recorded)
            }
            Some((Some(found), false, _)) => Err(refused(format_args!(
                "item {ordinal} of {} already holds the outcome {}",
                id.as_str(),
                found.as_str()
            ))),
            Some((None, false, _)) => Err(refused(format_args!(
                "item {ordinal} of {} holds an unrecognized state",
                id.as_str()
            ))),
            None => Err(refused(format_args!(
                "item {ordinal} of {} does not exist",
                id.as_str()
            ))),
        }
    }

    /// Changes the item's recorded facts from exactly `before` to exactly
    /// `after`: a cleanup transition of facts already recorded, such as the
    /// withdrawal that precedes a disposal or what a restoration then
    /// established. Every fact of both is compared in SQLite, as
    /// [`Write::record_outcome`] compares an outcome, copying nothing out of
    /// the row. The item holding exactly `after` is a replay of a transition
    /// whose confirmation was lost: nothing changes. The item holding
    /// exactly `before` is changed. Any third state contradicts the
    /// transition and is refused with `Conflict`, the item left as it is. A
    /// registration round member's state is fixed as [`Write::record_item`]
    /// fixes it.
    pub fn transition_item(
        &self,
        id: &OperationId,
        ordinal: u32,
        before: &ItemOutcome,
        after: &ItemOutcome,
    ) -> Result<Transition, PersistenceError> {
        let refused = |text: std::fmt::Arguments<'_>| PersistenceError::Conflict(noted(text));
        let length = |outcome: &ItemOutcome| outcome.stage_length.map(i64::try_from).transpose();
        let (Ok(before_length), Ok(after_length)) = (length(before), length(after)) else {
            return Err(refused(format_args!("stage length out of range")));
        };
        // `IS` takes two absent values as equal.
        let found = self
            .conn
            .query_row(
                "SELECT state = ?3 AND stage_name IS ?4 AND stage_length IS ?5 AND retained_slot IS ?6
                        AND retained_kind IS ?7 AND pending = ?8 AND detail IS ?9,
                        state = ?10 AND stage_name IS ?11 AND stage_length IS ?12 AND retained_slot IS ?13
                        AND retained_kind IS ?14 AND pending = ?15 AND detail IS ?16
                 FROM native_operation_items WHERE operation_id = ?1 AND ordinal = ?2",
                params![
                    id.as_str(),
                    ordinal,
                    after.state.as_str(),
                    after.stage_name,
                    after_length,
                    after.retained_slot,
                    after.retained_kind.map(RetainedKind::as_str),
                    after.pending,
                    after.detail,
                    before.state.as_str(),
                    before.stage_name,
                    before_length,
                    before.retained_slot,
                    before.retained_kind.map(RetainedKind::as_str),
                    before.pending,
                    before.detail,
                ],
                |row| Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?)),
            )
            .optional()?;
        match found {
            None => Err(refused(format_args!("item {ordinal} of {} does not exist", id.as_str()))),
            Some((true, _)) => Ok(Transition::Replayed),
            Some((false, true)) => {
                self.record_item(id, ordinal, after)?;
                Ok(Transition::Applied)
            }
            Some((false, false)) => Err(refused(format_args!(
                "item {ordinal} of {} holds neither the facts the transition expects nor its result",
                id.as_str()
            ))),
        }
    }

    /// Settles the operation from `from` with `outcome`, or recognizes that
    /// exactly that settlement is already recorded (a replay whose
    /// confirmation was lost): then nothing changes. An operation in any
    /// other phase, or settled with another outcome, contradicts it and is
    /// refused with `Conflict`, unchanged.
    pub fn settle_exact(
        &self,
        id: &OperationId,
        from: Phase,
        outcome: &str,
    ) -> Result<Transition, PersistenceError> {
        let found: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT phase, outcome FROM native_operations WHERE operation_id = ?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match found {
            Some((phase, Some(recorded))) if phase == Phase::Settled.as_str() && recorded == outcome => {
                Ok(Transition::Replayed)
            }
            Some((phase, _)) if phase == from.as_str() => {
                self.settle(id, from, outcome)?;
                Ok(Transition::Applied)
            }
            Some((phase, recorded)) => Err(PersistenceError::Conflict(format!(
                "{} is {phase} ({}), not {} awaiting settlement as {outcome}",
                id.as_str(),
                recorded.as_deref().unwrap_or("no outcome"),
                from.as_str()
            ))),
            None => Err(PersistenceError::Conflict(format!("{} does not exist", id.as_str()))),
        }
    }

    /// The items of `id` whose ordinals lie in `start..end`, as this
    /// transaction sees them.
    pub fn items_in(
        &self,
        id: &OperationId,
        start: u32,
        end: u32,
    ) -> Result<Vec<ItemRecord>, PersistenceError> {
        read_item_range(self.conn, id, start, end)
    }

    /// The first item of `id` whose ordinal lies in `range` and that is no
    /// longer a plan never admitted: admitted (`planned` and pending, so
    /// possibly issued) or holding an outcome. `(ordinal, state, pending)`,
    /// or `None` if every item there is still a plan never admitted. One
    /// range of the items' primary key is searched and at most one row is
    /// read, however long the range.
    pub fn first_attempted(
        &self,
        id: &OperationId,
        range: std::ops::Range<u32>,
    ) -> Result<Option<(u32, ItemState, bool)>, PersistenceError> {
        let found = self
            .conn
            .query_row(
                FIRST_ATTEMPTED,
                params![id.as_str(), range.start, range.end],
                |row| Ok((row.get(0)?, text_column(row, 1, ItemState::parse)?, row.get(2)?)),
            )
            .optional()?;
        Ok(found)
    }

    /// Admits a planned item that is not yet admitted: it becomes pending,
    /// so its paths are protected from here on and the item is taken as
    /// possibly issued after an interruption. Refused for any other item.
    pub fn admit_item(&self, id: &OperationId, ordinal: u32) -> Result<(), PersistenceError> {
        let changed = self.conn.execute(
            "UPDATE native_operation_items SET pending = 1
             WHERE operation_id = ?1 AND ordinal = ?2 AND state = 'planned' AND pending = 0",
            params![id.as_str(), ordinal],
        )?;
        if changed == 0 {
            return Err(PersistenceError::Conflict(format!(
                "item {ordinal} of {} is not a planned item awaiting admission",
                id.as_str()
            )));
        }
        self.admitted.note(id, ordinal);
        self.touch(id)
    }

    /// Admits the whole plan of `id`, its `count` items, each as
    /// [`Write::admit_item`] admits one.
    pub fn admit_plan(&self, id: &OperationId, count: u32) -> Result<(), PersistenceError> {
        let changed = self.conn.execute(
            "UPDATE native_operation_items SET pending = 1 WHERE operation_id = ?1 AND state = 'planned' AND pending = 0",
            [id.as_str()],
        )?;
        if changed != count as usize {
            return Err(PersistenceError::Conflict(format!("{} is not a plan of {count} items awaiting admission", id.as_str())));
        }
        for ordinal in 0..count {
            self.admitted.note(id, ordinal);
        }
        self.touch(id)
    }

    /// The pending items, of any database generation and origin, of the
    /// unsettled operations other than `except` recorded under the project
    /// and root label: everything an admission in this transaction must be
    /// compatible with.
    pub fn pending_effects(
        &self,
        project_id: Option<i64>,
        root_label: &str,
        except: &OperationId,
    ) -> Result<Vec<PendingEffect>, PersistenceError> {
        let mut statement = self.conn.prepare(
            "SELECT item.operation_id, item.ordinal, item.effect, item.path, item.source_path,
                    item.state
             FROM native_operation_items AS item
             JOIN native_operations AS operation ON operation.operation_id = item.operation_id
             WHERE item.pending = 1 AND operation.phase <> 'settled'
               AND operation.project_id IS ?1 AND operation.root_label = ?2
               AND operation.operation_id <> ?3
             ORDER BY operation.created_at, item.operation_id, item.ordinal",
        )?;
        let effects = statement
            .query_map(params![project_id, root_label, except.as_str()], |row| {
                Ok(PendingEffect {
                    operation_id: text_column(row, 0, OperationId::parse)?,
                    ordinal: row.get(1)?,
                    effect: text_column(row, 2, Effect::parse)?,
                    path: row.get(3)?,
                    source_path: row.get(4)?,
                    state: text_column(row, 5, ItemState::parse)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(effects)
    }

    /// The first pending item, of any database generation and origin, of an
    /// unsettled operation recorded under the project and root label, whose
    /// effect, path and source path `affects` selects (EA-13: an outstanding
    /// physical obligation a reader's sources depend on). Rows are read one
    /// at a time with their texts borrowed, and the reading stops at the
    /// first selected, so it holds nothing per row however many are pending.
    pub fn first_pending_effect(
        &self,
        project_id: Option<i64>,
        root_label: &str,
        affects: &mut dyn FnMut(Effect, &str, Option<&str>) -> bool,
    ) -> Result<Option<PendingObligation>, PersistenceError> {
        let mut statement = self.conn.prepare(
            "SELECT item.operation_id, item.ordinal, item.effect, item.path, item.source_path,
                    operation.generation
             FROM native_operation_items AS item
             JOIN native_operations AS operation ON operation.operation_id = item.operation_id
             WHERE item.pending = 1 AND operation.phase <> 'settled'
               AND operation.project_id IS ?1 AND operation.root_label = ?2
             ORDER BY operation.created_at, item.operation_id, item.ordinal",
        )?;
        let mut rows = statement.query(params![project_id, root_label])?;
        fn text<'r>(row: &'r Row<'_>, index: usize) -> rusqlite::Result<Option<&'r str>> {
            borrowed_text(row, index)?
                .map(|bytes| {
                    std::str::from_utf8(bytes)
                        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(e)))
                })
                .transpose()
        }
        while let Some(row) = rows.next()? {
            let Some(effect) = text(row, 2)?.and_then(Effect::parse) else {
                // Unrecognized: read as `text_column` reads it, to fail as it does.
                text_column(row, 2, Effect::parse)?;
                continue;
            };
            let Some(path) = text(row, 3)? else {
                continue;
            };
            if affects(effect, path, text(row, 4)?) {
                return Ok(Some(PendingObligation {
                    operation_id: text_column(row, 0, OperationId::parse)?,
                    ordinal: row.get(1)?,
                    generation: row.get(5)?,
                }));
            }
        }
        Ok(None)
    }

    /// The project directory ownership binding of `project_id`
    /// (`project_directory_ownership`): its token and whether it is bound,
    /// as the application's ownership protocol records it (pending until
    /// its marker is verified). `None` where the project has no binding.
    pub fn project_ownership(&self, project_id: i64) -> Result<Option<(String, bool)>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT token, state = 'bound' FROM project_directory_ownership WHERE project_id = ?1",
                [project_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    /// Moves the operation from `from` to `to`, refusing if it is not in
    /// `from`. Settling goes through [`Write::settle`], which records the
    /// outcome with the phase.
    pub fn advance(
        &self,
        id: &OperationId,
        from: Phase,
        to: Phase,
    ) -> Result<(), PersistenceError> {
        self.set_phase(id, from, to, None)
    }

    pub fn settle(
        &self,
        id: &OperationId,
        from: Phase,
        outcome: &str,
    ) -> Result<(), PersistenceError> {
        self.set_phase(id, from, Phase::Settled, Some(outcome))
    }

    fn set_phase(
        &self,
        id: &OperationId,
        from: Phase,
        to: Phase,
        outcome: Option<&str>,
    ) -> Result<(), PersistenceError> {
        let changed = self.conn.execute(
            "UPDATE native_operations SET phase = ?3, outcome = ?4, updated_at = max(?5, created_at)
             WHERE operation_id = ?1 AND phase = ?2",
            params![id.as_str(), from.as_str(), to.as_str(), outcome, now_ms()],
        )?;
        if changed == 0 {
            return Err(PersistenceError::Conflict(format!(
                "{} is not in phase {}",
                id.as_str(),
                from.as_str()
            )));
        }
        Ok(())
    }

    /// Records that a settled operation was seen. Nothing else about the
    /// record changes; an unsettled or already acknowledged record is refused.
    pub fn acknowledge(&self, id: &OperationId) -> Result<(), PersistenceError> {
        let changed = self.conn.execute(
            "UPDATE native_operations SET acknowledged_at = max(?2, created_at)
             WHERE operation_id = ?1 AND phase = 'settled' AND acknowledged_at IS NULL",
            params![id.as_str(), now_ms()],
        )?;
        if changed == 0 {
            return Err(PersistenceError::Conflict(format!(
                "{} is not an unacknowledged settled operation",
                id.as_str()
            )));
        }
        Ok(())
    }

    /// The operation as this transaction sees it, so that a decision and
    /// the write it authorizes are made on the same records.
    pub fn operation(&self, id: &OperationId) -> Result<Option<OperationRecord>, PersistenceError> {
        read_operation(self.conn, id)
    }

    pub fn items(&self, id: &OperationId) -> Result<Vec<ItemRecord>, PersistenceError> {
        read_items(self.conn, id)
    }

    /// Also part of recording an outcome after its effect, so its refusal's
    /// text is written as [`Write::record_outcome`] writes one.
    fn touch(&self, id: &OperationId) -> Result<(), PersistenceError> {
        let changed = self.conn.execute(
            "UPDATE native_operations SET updated_at = max(?2, created_at) WHERE operation_id = ?1",
            params![id.as_str(), now_ms()],
        )?;
        if changed == 0 {
            return Err(PersistenceError::Conflict(noted(format_args!(
                "{} does not exist",
                id.as_str()
            ))));
        }
        Ok(())
    }
}

/// The protection of a registration round member's state
/// ([`Write::record_item`]): an item outside any round, an item whose state
/// stays `:state`, or a member of the operation `:id`'s current round once
/// that round is closed (`:closed`, the closed permit).
const RECORDABLE: &str = "(registered_round IS NULL OR state = :state OR EXISTS (
        SELECT 1 FROM native_operations AS operation
        WHERE operation.operation_id = :id
          AND operation.registration_round = native_operation_items.registered_round
          AND operation.permit_token = :closed))";

fn unrecordable(id: &OperationId, ordinal: u32) -> PersistenceError {
    PersistenceError::Conflict(format!(
        "item {} of {} does not exist, or is a registration round member whose state is fixed",
        ordinal,
        id.as_str()
    ))
}

/// The text of column `index` of a plan row, borrowed from the row, if it
/// holds text: compared without copying it.
fn borrowed_text<'r>(row: &'r Row<'_>, index: usize) -> rusqlite::Result<Option<&'r [u8]>> {
    Ok(match row.get_ref(index)? {
        rusqlite::types::ValueRef::Text(text) => Some(text),
        _ => None,
    })
}

/// Whether a plan row, `ordinal, effect, path, source_path,
/// registration_context`, records `item`. Its effect is recognized as
/// [`text_column`] recognizes one, so an unrecognized value fails as reading
/// it would.
fn records_item(row: &Row<'_>, item: &PlannedItem<'_>) -> rusqlite::Result<bool> {
    let effect = borrowed_text(row, 1)?
        .and_then(|text| std::str::from_utf8(text).ok())
        .and_then(Effect::parse);
    let Some(effect) = effect else {
        return text_column(row, 1, Effect::parse).map(|_| false);
    };
    let same_text = |index: usize, expected: Option<&str>| -> rusqlite::Result<bool> {
        Ok(match (row.get_ref(index)?, expected) {
            (rusqlite::types::ValueRef::Null, None) => true,
            (rusqlite::types::ValueRef::Text(text), Some(expected)) => text == expected.as_bytes(),
            _ => false,
        })
    };
    Ok(effect == item.effect
        && same_text(2, Some(item.path))?
        && same_text(3, item.source_path)?
        && same_text(4, item.registration_context)?)
}

/// [`Write::first_attempted`]'s statement.
pub(super) const FIRST_ATTEMPTED: &str = "SELECT ordinal, state, pending FROM native_operation_items
     WHERE operation_id = ?1 AND ordinal >= ?2 AND ordinal < ?3
       AND (state <> 'planned' OR pending = 1)
     ORDER BY ordinal LIMIT 1";

const OPERATION_COLUMNS: &str = "operation_id, generation, label, project_id, root_label,
    private_dir, phase, registration_round, permit_token, registration_context, outcome,
    acknowledged_at, created_at, updated_at, origin, legacy";

fn operation_row(row: &Row<'_>) -> rusqlite::Result<OperationRecord> {
    Ok(OperationRecord {
        id: text_column(row, 0, OperationId::parse)?,
        generation: row.get(1)?,
        label: row.get(2)?,
        project_id: row.get(3)?,
        root_label: row.get(4)?,
        private_dir: row.get(5)?,
        phase: text_column(row, 6, Phase::parse)?,
        registration_round: row.get(7)?,
        permit_token: row.get(8)?,
        registration_context: row.get(9)?,
        outcome: row.get(10)?,
        acknowledged_at: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
        origin: text_column(row, 14, Origin::parse)?,
        legacy: row.get(15)?,
    })
}

pub(super) fn read_operation(
    conn: &Connection,
    id: &OperationId,
) -> Result<Option<OperationRecord>, PersistenceError> {
    let record = conn
        .query_row(
            &format!("SELECT {OPERATION_COLUMNS} FROM native_operations WHERE operation_id = ?1"),
            [id.as_str()],
            operation_row,
        )
        .optional()?;
    Ok(record)
}

/// Every unsettled operation recorded under the project and root label, of
/// any database generation, in creation order.
pub(super) fn read_unsettled(
    conn: &Connection,
    project_id: Option<i64>,
    root_label: &str,
) -> Result<Vec<OperationRecord>, PersistenceError> {
    let mut statement = conn.prepare(&format!(
        "SELECT {OPERATION_COLUMNS} FROM native_operations
         WHERE phase <> 'settled' AND project_id IS ?1 AND root_label = ?2
         ORDER BY created_at, operation_id"
    ))?;
    let records = statement
        .query_map(params![project_id, root_label], operation_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(records)
}

/// At most `limit` of the unsettled operations [`read_unsettled`] selects,
/// in the same order, after `from` (`created_at` and ID), or from it when
/// `including`; from the first without `from`. Successive batches read the
/// selection with memory bounded by `limit`.
pub(super) fn read_unsettled_batch(
    conn: &Connection,
    project_id: Option<i64>,
    root_label: &str,
    from: Option<(i64, &OperationId)>,
    including: bool,
    limit: u32,
) -> Result<Vec<OperationRecord>, PersistenceError> {
    let mut statement = conn.prepare(&format!(
        "SELECT {OPERATION_COLUMNS} FROM native_operations
         WHERE phase <> 'settled' AND project_id IS ?1 AND root_label = ?2
           AND (?3 IS NULL OR created_at > ?3
                OR (created_at = ?3 AND (operation_id > ?4 OR (?5 AND operation_id = ?4))))
         ORDER BY created_at, operation_id
         LIMIT ?6"
    ))?;
    let records = statement
        .query_map(
            params![
                project_id,
                root_label,
                from.map(|(at, _)| at),
                from.map(|(_, id)| id.as_str()),
                including,
                i64::from(limit),
            ],
            operation_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(records)
}

/// The unacknowledged settled operations of the project and root label that
/// may be notices, newest settlement first, strictly after `after` (`updated_at`
/// and ID of the last one read), at most `limit`. Adopted legacy records are
/// all selected; a native one only with an outcome in `notable`, or with the
/// outcome `restored` while it records an applied capture whose replacement was
/// not applied. The selection only narrows: the recovery module decides from
/// the records whether each is a notice.
pub(super) fn read_notices(
    conn: &Connection,
    project_id: Option<i64>,
    root_label: &str,
    notable: &[&str],
    restored: &str,
    after: Option<(i64, &OperationId)>,
    limit: u32,
) -> Result<Vec<OperationRecord>, PersistenceError> {
    let notable_slots = (0..notable.len())
        .map(|index| format!("?{}", index + 7))
        .collect::<Vec<_>>()
        .join(", ");
    let mut statement = conn.prepare(&format!(
        "SELECT {OPERATION_COLUMNS} FROM native_operations AS operation
         WHERE phase = 'settled' AND acknowledged_at IS NULL
           AND project_id IS ?1 AND root_label = ?2
           AND (?3 IS NULL OR updated_at < ?3 OR (updated_at = ?3 AND operation_id < ?4))
           AND (origin = 'legacy' OR outcome IN ({notable_slots})
                OR (outcome = ?5 AND EXISTS (
                    SELECT 1 FROM native_operation_items AS capture
                    JOIN native_operation_items AS replacement
                      ON replacement.operation_id = capture.operation_id
                     AND replacement.ordinal = capture.ordinal + 1
                    WHERE capture.operation_id = operation.operation_id
                      AND capture.effect = 'capture' AND capture.state = 'applied'
                      AND replacement.effect = 'replace' AND replacement.path = capture.path
                      AND replacement.state <> 'applied')))
         ORDER BY updated_at DESC, operation_id DESC
         LIMIT ?6"
    ))?;
    let mut values: Vec<rusqlite::types::Value> = vec![
        project_id.into(),
        root_label.to_owned().into(),
        after.map(|(at, _)| at).into(),
        after.map(|(_, id)| id.as_str().to_owned()).into(),
        restored.to_owned().into(),
        i64::from(limit).into(),
    ];
    values.extend(notable.iter().map(|outcome| (*outcome).to_owned().into()));
    let records = statement
        .query_map(rusqlite::params_from_iter(values), operation_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(records)
}

/// A path that an unsettled operation still protects from other writers:
/// the destination of a pending item and, for a copy or movement, its
/// source.
#[derive(Debug, PartialEq, Eq)]
pub struct PendingPath {
    pub operation_id: OperationId,
    pub ordinal: u32,
    pub path: String,
    pub source_path: Option<String>,
}

/// An outstanding durable obligation a reader found its sources depend on
/// ([`Write::first_pending_effect`]): the operation, of `generation`, and
/// the ordinal of its pending item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingObligation {
    pub operation_id: OperationId,
    pub ordinal: u32,
    pub generation: String,
}

/// A pending item of another operation, as a durable admission compares it.
#[derive(Debug, PartialEq, Eq)]
pub struct PendingEffect {
    pub operation_id: OperationId,
    pub ordinal: u32,
    pub effect: Effect,
    pub path: String,
    pub source_path: Option<String>,
    pub state: ItemState,
}

/// The pending items of the unsettled operations recorded under the project
/// and root label, of any database generation. Protection is per item:
/// an unsettled operation restricts only the paths of its pending items, so
/// an operation with none, such as one left in `preparing`, restricts none.
pub(super) fn read_pending(
    conn: &Connection,
    project_id: Option<i64>,
    root_label: &str,
) -> Result<Vec<PendingPath>, PersistenceError> {
    let mut statement = conn.prepare(
        "SELECT item.operation_id, item.ordinal, item.path, item.source_path
         FROM native_operation_items AS item
         JOIN native_operations AS operation ON operation.operation_id = item.operation_id
         WHERE item.pending = 1 AND operation.phase <> 'settled'
           AND operation.project_id IS ?1 AND operation.root_label = ?2
         ORDER BY operation.created_at, item.operation_id, item.ordinal",
    )?;
    let pending = statement
        .query_map(params![project_id, root_label], |row| {
            Ok(PendingPath {
                operation_id: text_column(row, 0, OperationId::parse)?,
                ordinal: row.get(1)?,
                path: row.get(2)?,
                source_path: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(pending)
}

pub(super) fn read_items(
    conn: &Connection,
    id: &OperationId,
) -> Result<Vec<ItemRecord>, PersistenceError> {
    read_item_range(conn, id, 0, u32::MAX)
}

/// The items of `id` whose ordinals lie in `start..end`, in ordinal order.
fn read_item_range(
    conn: &Connection,
    id: &OperationId,
    start: u32,
    end: u32,
) -> Result<Vec<ItemRecord>, PersistenceError> {
    let mut statement = conn.prepare(
        "SELECT ordinal, effect, path, source_path, state, stage_name, stage_length,
                retained_slot, retained_kind, pending, registered_round, detail,
                registration_context, legacy
         FROM native_operation_items
         WHERE operation_id = ?1 AND ordinal >= ?2 AND ordinal < ?3 ORDER BY ordinal",
    )?;
    let items = statement
        .query_map(params![id.as_str(), start, end], |row| {
            Ok(ItemRecord {
                operation_id: id.clone(),
                ordinal: row.get(0)?,
                effect: text_column(row, 1, Effect::parse)?,
                path: row.get(2)?,
                source_path: row.get(3)?,
                state: text_column(row, 4, ItemState::parse)?,
                stage_name: row.get(5)?,
                // The schema's CHECK keeps the column non-negative.
                stage_length: row.get::<_, Option<i64>>(6)?.map(i64::cast_unsigned),
                retained_slot: row.get(7)?,
                retained_kind: optional_text_column(row, 8, RetainedKind::parse)?,
                pending: row.get(9)?,
                registered_round: row.get(10)?,
                detail: row.get(11)?,
                registration_context: row.get(12)?,
                legacy: row.get(13)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(items)
}

/// Which item a planning read ([`Write::planning_item`]) finds, in ordinal
/// order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    /// The first at or after this ordinal.
    From(u32),
    /// The first after this ordinal.
    After(u32),
    /// The last before this ordinal.
    Before(u32),
}

/// What a planning read keeps of the item it finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    /// Every column a planning decision about the item itself reads; its
    /// registration context only where it is exactly the marker asked for,
    /// its legacy metadata never.
    Whole,
    /// What a decision about an adjacent item reads of it: its effect, path,
    /// state, stage length, retained kind, protection and round; its texts
    /// beside its path (source path, stage, slot, detail, context, legacy)
    /// are not read.
    Neighbour,
}

/// The records of the application's former processing writers that recovery has
/// not taken over ([`super::Store::unadopted_legacy`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnadoptedLegacy {
    pub groups: u64,
    /// The files they name as evidence.
    pub files: u64,
    /// A writer that ended without establishing the state of the project's files
    /// left the project closed to processing. Nothing but an adoption opens it.
    pub gated: bool,
}

impl super::Store {
    /// What the application's former processing writers recorded of `project`
    /// and no adoption has taken over.
    pub fn unadopted_legacy(&self, project: Option<i64>) -> Result<UnadoptedLegacy, PersistenceError> {
        let count = |table: &str| -> Result<u64, PersistenceError> {
            let found: i64 = self.conn.query_row(&format!("SELECT count(*) FROM {table} WHERE project_id = ?1"), [project], |row| row.get(0))?;
            Ok(found.unsigned_abs())
        };
        let gated = match project {
            Some(project) => self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM app_meta WHERE key = ?1)",
                [format!("{}{project}", super::legacy::GATE_PREFIX)],
                |row| row.get(0),
            )?,
            None => false,
        };
        Ok(UnadoptedLegacy {
            groups: count("processing_recovery_mutation_groups")?,
            files: count("processing_recovery_evidence")?,
            gated,
        })
    }
}

impl Write<'_> {
    /// One item of `id` as a cleanup's planning reads it (D2-READ01): found
    /// `at`, keeping what `kept` says, its registration context only where it
    /// equals `marker`. Planning walks an operation's items one at a time
    /// with their neighbours, so it holds a bounded window of records rather
    /// than every record, whatever the operation's size, and never its
    /// items' registration contexts, which only the registration reads.
    ///
    /// Its path and source path are read only within `max_path` bytes, the
    /// bound of every path a native operation records, so the window's
    /// storage is bounded by what native execution can write rather than by
    /// the column's limit: a longer one is refused as a conflict, never
    /// materialized.
    pub fn planning_item(
        &self,
        id: &OperationId,
        at: At,
        kept: Kept,
        marker: &str,
        max_path: usize,
    ) -> Result<Option<ItemRecord>, PersistenceError> {
        let columns = match kept {
            Kept::Whole => {
                "ordinal, effect, CASE WHEN length(CAST(path AS BLOB)) <= ?4 THEN path END,
                 CASE WHEN length(CAST(source_path AS BLOB)) <= ?4 THEN source_path END,
                 state, stage_name, stage_length, retained_slot,
                 retained_kind, pending, registered_round, detail,
                 CASE WHEN registration_context = ?3 THEN registration_context END,
                 source_path IS NOT NULL"
            }
            Kept::Neighbour => {
                "ordinal, effect, CASE WHEN length(CAST(path AS BLOB)) <= ?4 THEN path END, NULL,
                 state, NULL, stage_length, NULL,
                 retained_kind, pending, registered_round, NULL, CASE WHEN ?3 IS NULL THEN NULL END, 0"
            }
        };
        let place = match at {
            At::From(_) => "ordinal >= ?2 ORDER BY ordinal",
            At::After(_) => "ordinal > ?2 ORDER BY ordinal",
            At::Before(_) => "ordinal < ?2 ORDER BY ordinal DESC",
        };
        let ordinal = match at {
            At::From(ordinal) | At::After(ordinal) | At::Before(ordinal) => ordinal,
        };
        let sql = format!("SELECT {columns} FROM native_operation_items WHERE operation_id = ?1 AND {place} LIMIT 1");
        let mut statement = self.conn.prepare(&sql)?;
        let max = i64::try_from(max_path).unwrap_or(i64::MAX);
        let mut rows = statement.query(params![id.as_str(), ordinal, marker, max])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let item: u32 = row.get(0)?;
        let source_path: Option<String> = row.get(3)?;
        let (Some(path), true) = (row.get::<_, Option<String>>(2)?, source_path.is_some() || !row.get::<_, bool>(13)?)
        else {
            return Err(PersistenceError::Conflict(format!(
                "{} item {item} records a path longer than {max_path} bytes, which no native operation records",
                id.as_str()
            )));
        };
        Ok(Some(ItemRecord {
            operation_id: id.clone(),
            ordinal: item,
            effect: text_column(row, 1, Effect::parse)?,
            path,
            source_path,
            state: text_column(row, 4, ItemState::parse)?,
            stage_name: row.get(5)?,
            // The schema's CHECK keeps the column non-negative.
            stage_length: row.get::<_, Option<i64>>(6)?.map(i64::cast_unsigned),
            retained_slot: row.get(7)?,
            retained_kind: optional_text_column(row, 8, RetainedKind::parse)?,
            pending: row.get(9)?,
            registered_round: row.get(10)?,
            detail: row.get(11)?,
            registration_context: row.get(12)?,
            legacy: None,
        }))
    }
}

#[cfg(test)]
mod tests;
