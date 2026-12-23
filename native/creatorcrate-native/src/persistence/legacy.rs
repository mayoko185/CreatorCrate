//! The legacy processing recovery records, read and retired only inside the
//! ownership-transfer transaction (`recovery::legacy::transfer`).
//!
//! **One record at a time.** [`Write::legacy_cohort`] reads a whole cohort
//! into memory, which only a disposable database's qualification does. The
//! adoption that startup, a staged Restore and a completed writer run
//! (`recovery::legacy::adoption`) reads one group, then one evidence row,
//! then one gate at a time ([`Write::next_group`], [`Write::next_evidence`],
//! [`Write::next_gate`]), each measured by SQLite before any of it is read, so
//! what it holds never depends on how many records there are. A record that
//! could not be adopted without losing something is reported
//! [`Unadoptable`] and left exactly as it is.
//!
//! **Source generations.** A legacy record names no database generation; it
//! belongs to the one that was current when it was written. The rotation of a
//! staged Restore therefore records, for whatever legacy records it leaves,
//! which generation they came from ([`Write::retain_sources`]), so an adoption
//! after it never takes them for the new generation's ([`Sources`]).
//!
//! Three record kinds hold the legacy authority, all written by Node.js:
//! the mutation groups and evidence rows of migration 045 and the
//! `app_meta` recovery gate rows (`processing-recovery-gate-repository.js`).
//! Rust never writes them otherwise. Reading the cohort and deleting it run
//! in the same `BEGIN IMMEDIATE` transaction that adopts it into native
//! records, so no legacy writer can change it in between.
//!
//! **The frozen cohort.** Convert and Workflow Prompt keep writing fresh
//! legacy records after the cohort is transferred, so the cohort is bounded
//! by the time it was frozen at: groups created at or before `frozen_at`,
//! with every one of their evidence rows, and gate rows written at or before
//! it. A gate is adopted only when no legacy group of its project stays
//! behind; otherwise it still restricts the project on behalf of the records
//! that remain under legacy ownership. A repeat transfer with the same bound
//! finds nothing left of what it adopted and leaves later records alone.
//! Timestamps are the application's `toISOString()` UTC text, whose fixed
//! format orders lexicographically.

use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::{Value, json};

use super::records::{Write, is_hex128};
use super::{PUBLICATION_LIFECYCLE_KEY, PersistenceError};

mod stepwise;

#[cfg(test)]
pub use stepwise::SOURCES_KEY;
pub use stepwise::{Belongs, Lease, Sources, Unadoptable};

/// The key prefix of a project's gate row; the suffix is its project ID.
pub const GATE_PREFIX: &str = "processing.recovery_required.v1.project.";

#[derive(Debug, Clone)]
pub struct LegacyGate {
    pub key: String,
    pub project_id: i64,
    /// The recorded value, kept exactly as read; any value gates.
    pub value: String,
    /// `since` of a readable value.
    pub since: Option<String>,
    /// Whether the value carries a job's `hold`: the row was written ahead
    /// of a job that never removed it.
    pub held: bool,
    pub project_exists: bool,
}

#[derive(Debug, Clone)]
pub struct LegacyGroup {
    pub group_id: String,
    pub project_id: i64,
    pub operation: String,
    pub run_id: String,
    pub item_key: Option<String>,
    /// Non-null while a public mutation of the group may have begun.
    pub checkpoint: Option<String>,
    pub checkpoint_at: Option<String>,
    pub created_at: String,
    pub evidence: Vec<LegacyEvidence>,
}

#[derive(Debug, Clone)]
pub struct LegacyEvidence {
    pub evidence_id: String,
    pub asset_id: Option<i64>,
    pub artifact_role: String,
    pub retention_reason: String,
    /// Project-relative, like the source and destination paths.
    pub artifact_path: String,
    pub source_path: Option<String>,
    pub destination_path: Option<String>,
    /// The identity recorded when CreatorCrate created the copy, exactly as
    /// recorded: dev and ino are both present or both absent.
    pub identity: Option<Identity>,
    pub expected_size: Option<i64>,
    pub expected_sha256: Option<String>,
    pub lifecycle: String,
    pub observation: String,
}

/// A recorded filesystem identity: unsigned decimal text, as the writers
/// record it, because the values can exceed JavaScript's exact range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub dev: String,
    pub ino: String,
    pub birthtime_ns: Option<String>,
}

impl Identity {
    /// The identity as numbers, or `None` if it identifies nothing: a
    /// recorded part that is not a canonical unsigned decimal in range, or an
    /// unknown identity as the writers define it (`owned-file.js`): inode
    /// zero, which shares such as SMB report for every file, or a recorded
    /// zero birth time, which cannot tell a reused inode apart. A birth time
    /// that was never recorded is optional and does not make it unknown.
    pub fn exact(&self) -> Option<(u64, u64, Option<u128>)> {
        fn decimal<T: std::str::FromStr>(text: &str) -> Option<T> {
            let canonical = !text.is_empty()
                && (text == "0" || !text.starts_with('0'))
                && text.bytes().all(|b| b.is_ascii_digit());
            canonical.then(|| text.parse().ok()).flatten()
        }
        let birth = match &self.birthtime_ns {
            Some(text) => Some(decimal::<u128>(text).filter(|&birth| birth != 0)?),
            None => None,
        };
        let ino = decimal::<u64>(&self.ino).filter(|&ino| ino != 0)?;
        Some((decimal(&self.dev)?, ino, birth))
    }
}

/// The bound of each column of immutable historical metadata.
pub const METADATA_BYTES: usize = 2048;

/// The immutable historical metadata of an adopted legacy operation
/// (`native_operations.legacy`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoricalOperation {
    /// A recovery gate row.
    Gate {
        key: String,
        since: Option<String>,
        held: bool,
    },
    /// A mutation group.
    Group {
        group: String,
        operation: String,
        run: String,
        item: Option<String>,
        /// Non-null while a public mutation of the group may have begun.
        checkpoint: Option<String>,
        checkpoint_at: Option<String>,
        created_at: String,
    },
}

/// The immutable historical metadata of an adopted legacy item
/// (`native_operation_items.legacy`): the evidence row as recorded. `stage`
/// is the staged file name the import validated for a private role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoricalItem {
    pub evidence: String,
    pub role: String,
    pub reason: String,
    pub lifecycle: String,
    pub observation: String,
    pub stage: Option<String>,
    pub identity: Option<Identity>,
    pub size: Option<u64>,
    /// Informational only: content is never proven from it.
    pub sha256: Option<String>,
    pub asset: Option<i64>,
}

/// The metadata of `record` as stored. Historical evidence is never
/// truncated, substituted or discarded: metadata beyond its bound refuses the
/// adoption, whose transaction then leaves every legacy record as it was.
fn bounded(value: &Value, record: &str) -> Result<String, PersistenceError> {
    let text = value.to_string();
    if text.len() <= METADATA_BYTES {
        return Ok(text);
    }
    Err(PersistenceError::Conflict(format!(
        "legacy import refused: the historical metadata of {record} is {} bytes, beyond the \
         {METADATA_BYTES}-byte bound, so it cannot be adopted without losing evidence; nothing \
         was transferred and every legacy record stays under legacy ownership",
        text.len()
    )))
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

/// A key that must be present, holding null or text.
fn optional_text(value: &Value, key: &str) -> Option<Option<String>> {
    match value.get(key)? {
        Value::Null => Some(None),
        Value::String(text) => Some(Some(text.clone())),
        _ => None,
    }
}

impl HistoricalOperation {
    pub fn to_json(&self) -> Result<String, PersistenceError> {
        let record = match self {
            HistoricalOperation::Gate { key, .. } => format!("legacy gate {key}"),
            HistoricalOperation::Group { group, .. } => format!("legacy group {group}"),
        };
        let value = match self {
            HistoricalOperation::Gate { key, since, held } => {
                json!({ "kind": "gate", "gate": key, "since": since, "held": held })
            }
            HistoricalOperation::Group {
                group,
                operation,
                run,
                item,
                checkpoint,
                checkpoint_at,
                created_at,
            } => json!({
                "kind": "group",
                "group": group,
                "operation": operation,
                "run": run,
                "item": item,
                "checkpoint": checkpoint,
                "checkpoint_at": checkpoint_at,
                "created_at": created_at,
            }),
        };
        bounded(&value, &record)
    }

    /// `None` for anything that is not metadata this module wrote.
    pub fn parse(text_value: &str) -> Option<HistoricalOperation> {
        let value: Value = serde_json::from_str(text_value).ok()?;
        match value.get("kind")?.as_str()? {
            "gate" => Some(HistoricalOperation::Gate {
                key: text(&value, "gate")?,
                since: optional_text(&value, "since")?,
                held: value.get("held")?.as_bool()?,
            }),
            "group" => Some(HistoricalOperation::Group {
                group: text(&value, "group")?,
                operation: text(&value, "operation")?,
                run: text(&value, "run")?,
                item: optional_text(&value, "item")?,
                checkpoint: optional_text(&value, "checkpoint")?,
                checkpoint_at: optional_text(&value, "checkpoint_at")?,
                created_at: text(&value, "created_at")?,
            }),
            _ => None,
        }
    }
}

impl HistoricalItem {
    pub fn to_json(&self) -> Result<String, PersistenceError> {
        let identity = self.identity.as_ref().map(|identity| {
            json!({
                "dev": identity.dev,
                "ino": identity.ino,
                "birthtime_ns": identity.birthtime_ns,
            })
        });
        let value = json!({
            "evidence": self.evidence,
            "role": self.role,
            "reason": self.reason,
            "lifecycle": self.lifecycle,
            "observation": self.observation,
            "stage": self.stage,
            "identity": identity,
            "size": self.size,
            "sha256": self.sha256,
            "asset": self.asset,
        });
        bounded(&value, &format!("legacy evidence {}", self.evidence))
    }

    /// `None` for anything that is not metadata this module wrote.
    pub fn parse(text_value: &str) -> Option<HistoricalItem> {
        let value: Value = serde_json::from_str(text_value).ok()?;
        let identity = match value.get("identity")? {
            Value::Null => None,
            identity => Some(Identity {
                dev: text(identity, "dev")?,
                ino: text(identity, "ino")?,
                birthtime_ns: optional_text(identity, "birthtime_ns")?,
            }),
        };
        let number = |key: &str| -> Option<Option<Value>> {
            match value.get(key)? {
                Value::Null => Some(None),
                number @ Value::Number(_) => Some(Some(number.clone())),
                _ => None,
            }
        };
        let size = match number("size")? {
            Some(size) => Some(size.as_u64()?),
            None => None,
        };
        let asset = match number("asset")? {
            Some(asset) => Some(asset.as_i64()?),
            None => None,
        };
        Some(HistoricalItem {
            evidence: text(&value, "evidence")?,
            role: text(&value, "role")?,
            reason: text(&value, "reason")?,
            lifecycle: text(&value, "lifecycle")?,
            observation: text(&value, "observation")?,
            stage: optional_text(&value, "stage")?,
            identity,
            size,
            sha256: optional_text(&value, "sha256")?,
            asset,
        })
    }
}

/// The legacy records one transfer adopts and retires.
#[derive(Debug, Default)]
pub struct LegacyCohort {
    pub gates: Vec<LegacyGate>,
    pub groups: Vec<LegacyGroup>,
    /// Gate keys left under legacy ownership: malformed keys, gates written
    /// after the bound, and gates of projects with legacy groups that stay.
    pub excluded_gates: Vec<String>,
}

fn gate_project(key: &str) -> Option<i64> {
    let digits = key.strip_prefix(GATE_PREFIX)?;
    let canonical = !digits.is_empty()
        && !digits.starts_with('0')
        && digits.bytes().all(|b| b.is_ascii_digit());
    canonical.then(|| digits.parse().ok()).flatten()
}

const EVIDENCE_COLUMNS: &str = "evidence_id, asset_id, artifact_role, retention_reason, artifact_path,
     source_path, destination_path, identity_dev, identity_ino, identity_birthtime_ns,
     expected_size, expected_sha256, lifecycle, observation";

/// An evidence row selected as [`EVIDENCE_COLUMNS`].
fn evidence_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LegacyEvidence> {
    let dev: Option<String> = row.get(7)?;
    let ino: Option<String> = row.get(8)?;
    let birthtime_ns: Option<String> = row.get(9)?;
    Ok(LegacyEvidence {
        evidence_id: row.get(0)?,
        asset_id: row.get(1)?,
        artifact_role: row.get(2)?,
        retention_reason: row.get(3)?,
        artifact_path: row.get(4)?,
        source_path: row.get(5)?,
        destination_path: row.get(6)?,
        identity: dev.zip(ino).map(|(dev, ino)| Identity {
            dev,
            ino,
            birthtime_ns,
        }),
        expected_size: row.get(10)?,
        expected_sha256: row.get(11)?,
        lifecycle: row.get(12)?,
        observation: row.get(13)?,
    })
}

fn read_groups(conn: &Connection, frozen_at: &str) -> Result<Vec<LegacyGroup>, PersistenceError> {
    let mut statement = conn.prepare(
        "SELECT group_id, project_id, operation, run_id, item_key, checkpoint, checkpoint_at,
                created_at
         FROM processing_recovery_mutation_groups
         WHERE created_at <= ?1
         ORDER BY project_id, created_at, group_id",
    )?;
    let mut groups = statement
        .query_map([frozen_at], |row| {
            Ok(LegacyGroup {
                group_id: row.get(0)?,
                project_id: row.get(1)?,
                operation: row.get(2)?,
                run_id: row.get(3)?,
                item_key: row.get(4)?,
                checkpoint: row.get(5)?,
                checkpoint_at: row.get(6)?,
                created_at: row.get(7)?,
                evidence: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut evidence = conn.prepare(&format!(
        "SELECT {EVIDENCE_COLUMNS} FROM processing_recovery_evidence
         WHERE mutation_group_id = ?1 AND project_id = ?2
         ORDER BY created_at, evidence_id",
    ))?;
    for group in &mut groups {
        group.evidence = evidence
            .query_map(params![group.group_id, group.project_id], evidence_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
    }
    Ok(groups)
}

impl Write<'_> {
    /// Reads the cohort frozen at `frozen_at` (see the module documentation).
    pub fn legacy_cohort(&self, frozen_at: &str) -> Result<LegacyCohort, PersistenceError> {
        let groups = read_groups(self.conn, frozen_at)?;
        let mut cohort = LegacyCohort {
            groups,
            ..LegacyCohort::default()
        };
        let mut statement = self.conn.prepare(
            "SELECT key, value FROM app_meta WHERE substr(key, 1, ?1) = ?2 ORDER BY key",
        )?;
        let rows = statement
            .query_map(params![GATE_PREFIX.len() as i64, GATE_PREFIX], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut remaining = self.conn.prepare(
            "SELECT EXISTS (SELECT 1 FROM processing_recovery_mutation_groups
                            WHERE project_id = ?1 AND created_at > ?2)",
        )?;
        let mut exists = self
            .conn
            .prepare("SELECT EXISTS (SELECT 1 FROM projects WHERE id = ?1)")?;
        for (key, value) in rows {
            let Some(project_id) = gate_project(&key) else {
                cohort.excluded_gates.push(key);
                continue;
            };
            let parsed: Option<serde_json::Value> = serde_json::from_str(&value).ok();
            let since = parsed
                .as_ref()
                .and_then(|v| v.get("since"))
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            let held = parsed.as_ref().is_some_and(|v| v.get("hold").is_some());
            // An unreadable value cannot be dated; no writer produces one, so
            // it is as old as the cohort.
            let later = since.as_deref().is_some_and(|since| since > frozen_at);
            let stays: bool =
                remaining.query_row(params![project_id, frozen_at], |row| row.get(0))?;
            if later || stays {
                cohort.excluded_gates.push(key);
                continue;
            }
            let project_exists: bool = exists.query_row([project_id], |row| row.get(0))?;
            cohort.gates.push(LegacyGate {
                key,
                project_id,
                value,
                since,
                held,
                project_exists,
            });
        }
        Ok(cohort)
    }

    /// Deletes every record of `cohort`, as read in this same transaction:
    /// its evidence rows, then its groups, then its gate rows. The evidence
    /// foreign key refuses the deletion of a group that still has evidence,
    /// and a changed gate value is refused, so a failure leaves the whole
    /// transaction, and every legacy record, as it was.
    pub fn retire_legacy(&self, cohort: &LegacyCohort) -> Result<(), PersistenceError> {
        for group in &cohort.groups {
            self.retire_group(group, group.evidence.len())?;
        }
        for gate in &cohort.gates {
            self.retire_gate(gate)?;
        }
        Ok(())
    }

    /// Deletes `group` and its `evidence` rows, exactly as many as were
    /// adopted.
    pub fn retire_group(&self, group: &LegacyGroup, evidence: usize) -> Result<(), PersistenceError> {
        let removed = self.conn.execute(
            "DELETE FROM processing_recovery_evidence WHERE mutation_group_id = ?1 AND project_id = ?2",
            params![group.group_id, group.project_id],
        )?;
        let removed_group = self.conn.execute(
            "DELETE FROM processing_recovery_mutation_groups WHERE group_id = ?1 AND project_id = ?2",
            params![group.group_id, group.project_id],
        )?;
        if removed != evidence || removed_group != 1 {
            return Err(PersistenceError::Conflict(format!(
                "legacy group {} changed while it was being transferred",
                group.group_id
            )));
        }
        Ok(())
    }

    /// Deletes `gate`'s row while it still holds the value that was read.
    pub fn retire_gate(&self, gate: &LegacyGate) -> Result<(), PersistenceError> {
        let removed = self.conn.execute(
            "DELETE FROM app_meta WHERE key = ?1 AND value = ?2",
            params![gate.key, gate.value],
        )?;
        if removed != 1 {
            return Err(PersistenceError::Conflict(format!(
                "legacy gate {} changed while it was being transferred",
                gate.key
            )));
        }
        Ok(())
    }

    /// A fresh operation identifier from SQLite's randomness, as permits are.
    /// Used for adopted records that have no legacy UUID to keep.
    pub fn random_operation_id(&self) -> Result<super::records::OperationId, PersistenceError> {
        let id: String = self
            .conn
            .query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
        super::records::OperationId::parse(&id)
            .ok_or_else(|| PersistenceError::Conflict(format!("malformed random id {id:?}")))
    }
}

impl super::Store {
    /// `(private_dir, stage_name)` of every adopted legacy item of the
    /// scope that still records a staged copy, settled or not: the names
    /// the legacy staging directories hold on a record's behalf.
    pub fn legacy_stages(
        &self,
        project_id: Option<i64>,
        root_label: &str,
    ) -> Result<Vec<(String, String)>, PersistenceError> {
        let mut statement = self.conn.prepare(
            "SELECT operation.private_dir, item.stage_name
             FROM native_operation_items AS item
             JOIN native_operations AS operation ON operation.operation_id = item.operation_id
             WHERE operation.origin = 'legacy' AND item.stage_name IS NOT NULL
               AND operation.project_id IS ?1 AND operation.root_label = ?2",
        )?;
        let stages = statement
            .query_map(params![project_id, root_label], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(stages)
    }
}
