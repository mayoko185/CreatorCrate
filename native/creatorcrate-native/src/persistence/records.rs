//! Typed native operation and item records and the statements that write them.

use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{PersistenceError, now_ms};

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

            fn parse(value: &str) -> Option<Self> {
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
    /// Opaque business context for the Node.js registration transaction,
    /// recorded with the operation so it survives worker and Node restarts.
    pub registration_context: Option<String>,
}

pub struct NewItem {
    pub ordinal: u32,
    pub effect: Effect,
    pub path: String,
    pub source_path: Option<String>,
    /// Opaque business context of this item, interpreted only by Node.js.
    pub registration_context: Option<String>,
}

/// The physical facts recorded for an item. Every field is written as given,
/// so a caller records the complete current state of the item at once.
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
}

impl<'a> Write<'a> {
    pub(super) fn new(conn: &'a Connection, generation: &'a str) -> Write<'a> {
        Write { conn, generation }
    }

    /// Creates a native record in the `preparing` phase, stamped with the
    /// current generation, before its private directory exists.
    pub fn insert_operation(&self, operation: &NewOperation) -> Result<(), PersistenceError> {
        self.insert(operation, Origin::Native, None)
    }

    /// Adopts a legacy recovery record as an operation of legacy origin in
    /// the `preparing` phase, with its immutable historical metadata. It
    /// carries no registration context, and nothing ever registers it.
    pub fn adopt_legacy_operation(
        &self,
        operation: &NewOperation,
        legacy: &str,
    ) -> Result<(), PersistenceError> {
        if operation.registration_context.is_some() {
            return Err(PersistenceError::Conflict(format!(
                "{}: an adopted legacy record carries no registration context",
                operation.id.as_str()
            )));
        }
        self.insert(operation, Origin::Legacy, Some(legacy))
    }

    fn insert(
        &self,
        operation: &NewOperation,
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
                self.generation,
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

    /// Adds a `planned`, pending item to a native operation.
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
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)",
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
        self.touch(id)
    }

    /// Records the item's physical facts. The state of an item that is a
    /// member of a registration round never changes: the round's physical
    /// eligibility was fixed when it was issued.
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
            "UPDATE native_operation_items
             SET state = ?3, stage_name = ?4, stage_length = ?5, retained_slot = ?6,
                 retained_kind = ?7, pending = ?8, detail = ?9
             WHERE operation_id = ?1 AND ordinal = ?2
               AND (registered_round IS NULL OR state = ?3)",
            params![
                id.as_str(),
                ordinal,
                outcome.state.as_str(),
                outcome.stage_name,
                stage_length,
                outcome.retained_slot,
                outcome.retained_kind.map(RetainedKind::as_str),
                outcome.pending,
                outcome.detail,
            ],
        )?;
        if changed == 0 {
            return Err(PersistenceError::Conflict(format!(
                "item {} of {} does not exist, or is a registration round member whose state is fixed",
                ordinal,
                id.as_str()
            )));
        }
        self.touch(id)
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

    fn touch(&self, id: &OperationId) -> Result<(), PersistenceError> {
        let changed = self.conn.execute(
            "UPDATE native_operations SET updated_at = max(?2, created_at) WHERE operation_id = ?1",
            params![id.as_str(), now_ms()],
        )?;
        if changed == 0 {
            return Err(PersistenceError::Conflict(format!(
                "{} does not exist",
                id.as_str()
            )));
        }
        Ok(())
    }
}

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
    let mut statement = conn.prepare(
        "SELECT ordinal, effect, path, source_path, state, stage_name, stage_length,
                retained_slot, retained_kind, pending, registered_round, detail,
                registration_context, legacy
         FROM native_operation_items WHERE operation_id = ?1 ORDER BY ordinal",
    )?;
    let items = statement
        .query_map([id.as_str()], |row| {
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
