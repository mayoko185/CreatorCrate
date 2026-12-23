//! The legacy records read one at a time, and the database generation each
//! of them belongs to (see "One record at a time" and "Source generations" in
//! the parent's documentation).

use serde_json::{Map, json};

use super::*;

/// The most bytes a path of an evidence row holds: 1024 characters, as the
/// legacy schema bounds it.
const PATH_BYTES: i64 = 1024 * 4;
const METADATA: i64 = METADATA_BYTES as i64;

/// The `app_meta` key of the source generations of the legacy records a
/// managed Restore carried over: a JSON array of `{ "generation", "until" }`
/// in time order, each naming the generation of the records written after the
/// entry before it and up to `until`. The array is empty where the Restore
/// carried none over; without the key, no Restore that records them has
/// rotated the database's generation.
pub const SOURCES_KEY: &str = "native_legacy_recovery_sources";
/// The most entries kept: beyond it the oldest is dropped, and its records
/// count as the next one's, which are historical too.
const SOURCES: usize = 32;
const SOURCES_BYTES: i64 = 4096;
const LIFECYCLE_BYTES: i64 = 4096;
/// The length of a `toISOString()` timestamp.
const TIMESTAMP_BYTES: usize = 24;

/// Why a legacy record is left as it is under its legacy ownership. It names
/// the record by its row, whose text may be what is wrong with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unadoptable {
    /// Its stored text is longer than adopted metadata or a legacy path may
    /// be, so it could not be kept whole.
    OverBound,
    /// A stored value is not of its column's type or not the value a legacy
    /// writer writes there, so what it says is not established.
    Malformed,
    /// Its identifier already names a native record of this database.
    Contradictory,
    /// It was written before a Restore that recorded no source generation,
    /// so the generation it belongs to is unknown.
    Unattributed,
}

impl Unadoptable {
    pub fn name(self) -> &'static str {
        match self {
            Unadoptable::OverBound => "over_bound",
            Unadoptable::Malformed => "malformed",
            Unadoptable::Contradictory => "contradictory",
            Unadoptable::Unattributed => "unattributed",
        }
    }
}

/// A record's row and the record, or why it cannot be adopted.
pub type Stepped<T> = Option<(i64, Result<T, Unadoptable>)>;

/// The generation a legacy record belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Belongs<'s> {
    /// The database's own.
    Current,
    /// An earlier one: the record came with a Backup.
    Earlier(&'s str),
    Unknown,
}

/// One recorded source: the generation of the records written up to `until`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    generation: String,
    until: String,
}

/// Which database generation the legacy records belong to, by the time each
/// was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sources {
    /// As the rotations of the database's Restores recorded it.
    Recorded(Vec<Source>),
    /// The database was restored before Restores recorded it; everything
    /// written until then is unattributed.
    Unrecorded { until: String },
    /// What was recorded cannot be read.
    Unreadable,
}

/// Whether `text` has the fixed form of a `toISOString()` timestamp, which
/// orders lexicographically.
fn timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == TIMESTAMP_BYTES
        && bytes.iter().enumerate().all(|(at, byte)| match at {
            4 | 7 => *byte == b'-',
            10 => *byte == b'T',
            13 | 16 => *byte == b':',
            19 => *byte == b'.',
            23 => *byte == b'Z',
            _ => byte.is_ascii_digit(),
        })
}

impl Sources {
    fn parse(text: &str) -> Sources {
        let parsed = || -> Option<Vec<Source>> {
            let Value::Array(entries) = serde_json::from_str(text).ok()? else {
                return None;
            };
            let mut sources: Vec<Source> = Vec::with_capacity(entries.len());
            for entry in &entries {
                let source = Source {
                    generation: text_of(entry, "generation").filter(|generation| is_hex128(generation))?,
                    until: text_of(entry, "until").filter(|until| timestamp(until))?,
                };
                if sources.last().is_some_and(|last| last.until > source.until) {
                    return None;
                }
                sources.push(source);
            }
            Some(sources)
        };
        parsed().map_or(Sources::Unreadable, Sources::Recorded)
    }

    /// The generation of a record written at `at`. A record whose time is
    /// not a writer's timestamp cannot be told from the restored ones, so
    /// where there are any it counts as one of the latest.
    pub fn of(&self, at: Option<&str>) -> Belongs<'_> {
        let at = at.filter(|at| timestamp(at));
        match self {
            Sources::Recorded(sources) => match at {
                Some(at) => sources.iter().find(|source| at <= source.until.as_str()),
                None => sources.last(),
            }
            .map_or(Belongs::Current, |source| Belongs::Earlier(&source.generation)),
            Sources::Unrecorded { until } => match at {
                Some(at) if at > until.as_str() => Belongs::Current,
                _ => Belongs::Unknown,
            },
            Sources::Unreadable => Belongs::Unknown,
        }
    }
}

fn text_of(value: &Value, key: &str) -> Option<String> {
    super::text(value, key)
}

/// A gate row's value as a legacy writer writes it: the version, when it was
/// written and, for a row written ahead of a job, that job's `hold`.
/// Anything else in it would be lost with the row, so it is not readable.
struct GateValue {
    since: String,
    hold: Option<String>,
}

impl GateValue {
    fn parse(value: &str) -> Option<GateValue> {
        let Value::Object(object) = serde_json::from_str(value).ok()? else {
            return None;
        };
        let known = |object: &Map<String, Value>| object.keys().all(|key| matches!(key.as_str(), "version" | "since" | "hold"));
        if object.get("version")?.as_u64() != Some(1) || !known(&object) {
            return None;
        }
        Some(GateValue {
            since: object.get("since")?.as_str()?.to_owned(),
            hold: match object.get("hold") {
                None => None,
                Some(hold) => Some(hold.as_str()?.to_owned()),
            },
        })
    }
}

/// What a project's gate row says about its outgoing writer. Every writer
/// holds the row, written ahead under its own `hold`, from before its first
/// mutation group until after its last record, and none begins while any row
/// is present, so the row is the writer's lease on the project's records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lease {
    /// No row: no writer of the project is running.
    Free,
    /// A row no writer holds, only a restriction left by one.
    Unheld,
    /// The row of the writer whose `hold` this is, which may be running.
    Held(String),
    /// A row that does not say.
    Unreadable,
}

/// A record whose read failed for what it holds, not for the database.
fn read<T>(result: rusqlite::Result<T>) -> Result<Result<T, Unadoptable>, PersistenceError> {
    match result {
        Ok(value) => Ok(Ok(value)),
        Err(
            rusqlite::Error::InvalidColumnType(..)
            | rusqlite::Error::FromSqlConversionFailure(..)
            | rusqlite::Error::IntegralValueOutOfRange(..)
            | rusqlite::Error::Utf8Error(..),
        ) => Ok(Err(Unadoptable::Malformed)),
        Err(error) => Err(error.into()),
    }
}

impl<'a> Write<'a> {
    /// The typed statements inside the caller's own open transaction of the
    /// private stage `conn` of a Restore, whose generation is `generation`.
    pub(crate) fn staged(conn: &'a Connection, generation: &'a str) -> Write<'a> {
        Write::new(conn, generation)
    }
}

impl Write<'_> {
    /// The first legacy group of row after `after`, of `project` or of any,
    /// without its evidence.
    pub fn next_group(&self, project: Option<i64>, after: i64) -> Result<Stepped<LegacyGroup>, PersistenceError> {
        const COLUMNS: &str = "group_id, project_id, operation, run_id, item_key, checkpoint, checkpoint_at, created_at";
        let found: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT rowid, coalesce(octet_length(group_id), 0) + coalesce(octet_length(operation), 0)
                        + coalesce(octet_length(run_id), 0) + coalesce(octet_length(item_key), 0)
                        + coalesce(octet_length(checkpoint), 0) + coalesce(octet_length(checkpoint_at), 0)
                        + coalesce(octet_length(created_at), 0)
                 FROM processing_recovery_mutation_groups
                 WHERE rowid > ?1 AND (?2 IS NULL OR project_id = ?2)
                 ORDER BY rowid LIMIT 1",
                params![after, project],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((row, bytes)) = found else { return Ok(None) };
        // Every one of these columns is kept in the adopted metadata.
        if bytes > METADATA {
            return Ok(Some((row, Err(Unadoptable::OverBound))));
        }
        let group = read(self.conn.query_row(
            &format!("SELECT {COLUMNS} FROM processing_recovery_mutation_groups WHERE rowid = ?1"),
            [row],
            |row| {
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
            },
        ))?;
        Ok(Some((row, group)))
    }

    /// The first evidence row of `group` after row `after`.
    pub fn next_evidence(&self, group: &LegacyGroup, after: i64) -> Result<Stepped<LegacyEvidence>, PersistenceError> {
        let found: Option<(i64, i64, i64)> = self
            .conn
            .query_row(
                "SELECT rowid,
                        coalesce(octet_length(evidence_id), 0) + coalesce(octet_length(artifact_role), 0)
                        + coalesce(octet_length(retention_reason), 0) + coalesce(octet_length(identity_dev), 0)
                        + coalesce(octet_length(identity_ino), 0) + coalesce(octet_length(identity_birthtime_ns), 0)
                        + coalesce(octet_length(expected_sha256), 0) + coalesce(octet_length(lifecycle), 0)
                        + coalesce(octet_length(observation), 0),
                        max(coalesce(octet_length(artifact_path), 0), coalesce(octet_length(source_path), 0),
                            coalesce(octet_length(destination_path), 0))
                 FROM processing_recovery_evidence
                 WHERE mutation_group_id = ?1 AND rowid > ?2
                 ORDER BY rowid LIMIT 1",
                params![group.group_id, after],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((row, metadata, path)) = found else { return Ok(None) };
        if metadata > METADATA || path > PATH_BYTES {
            return Ok(Some((row, Err(Unadoptable::OverBound))));
        }
        let evidence = self
            .conn
            .query_row(
                &format!("SELECT {EVIDENCE_COLUMNS} FROM processing_recovery_evidence WHERE rowid = ?1 AND project_id = ?2"),
                params![row, group.project_id],
                evidence_row,
            )
            .optional();
        // None: evidence that names another project than its group's.
        Ok(Some((row, read(evidence)?.and_then(|evidence| evidence.ok_or(Unadoptable::Contradictory)))))
    }

    /// The first gate row after row `after`, of any project.
    pub fn next_gate(&self, after: i64) -> Result<Stepped<LegacyGate>, PersistenceError> {
        let found: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT rowid, octet_length(key) + octet_length(value) FROM app_meta
                 WHERE rowid > ?1 AND substr(key, 1, ?2) = ?3 ORDER BY rowid LIMIT 1",
                params![after, GATE_PREFIX.len() as i64, GATE_PREFIX],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        found.map(|(row, bytes)| Ok((row, self.gate_at(row, bytes)?))).transpose()
    }

    /// The gate row of `project`.
    pub fn project_gate(&self, project: i64) -> Result<Stepped<LegacyGate>, PersistenceError> {
        let found: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT rowid, octet_length(key) + octet_length(value) FROM app_meta WHERE key = ?1",
                [format!("{GATE_PREFIX}{project}")],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        found.map(|(row, bytes)| Ok((row, self.gate_at(row, bytes)?))).transpose()
    }

    /// The gate at `row`, whose key and value hold `bytes`: only one a
    /// legacy writer wrote for a project is adoptable.
    fn gate_at(&self, row: i64, bytes: i64) -> Result<Result<LegacyGate, Unadoptable>, PersistenceError> {
        if bytes > METADATA {
            return Ok(Err(Unadoptable::OverBound));
        }
        let stored = read(self.conn.query_row(
            "SELECT key, value FROM app_meta WHERE rowid = ?1",
            [row],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ))?;
        let (key, value) = match stored {
            Ok(stored) => stored,
            Err(why) => return Ok(Err(why)),
        };
        let (Some(project_id), Some(read)) = (gate_project(&key), GateValue::parse(&value)) else {
            return Ok(Err(Unadoptable::Malformed));
        };
        let project_exists: bool =
            self.conn.query_row("SELECT EXISTS (SELECT 1 FROM projects WHERE id = ?1)", [project_id], |row| row.get(0))?;
        Ok(Ok(LegacyGate {
            key,
            project_id,
            value,
            held: read.hold.is_some(),
            since: Some(read.since),
            project_exists,
        }))
    }

    /// What `project`'s gate row says about its writer.
    pub fn writer_lease(&self, project: i64) -> Result<Lease, PersistenceError> {
        Ok(match self.project_gate(project)? {
            None => Lease::Free,
            Some((_, Err(_))) => Lease::Unreadable,
            Some((_, Ok(gate))) => match GateValue::parse(&gate.value).and_then(|value| value.hold) {
                Some(hold) => Lease::Held(hold),
                None => Lease::Unheld,
            },
        })
    }

    /// Whether any legacy group of `project` is left.
    pub fn has_groups(&self, project: i64) -> Result<bool, PersistenceError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM processing_recovery_mutation_groups WHERE project_id = ?1)",
            [project],
            |row| row.get(0),
        )?)
    }

    /// Whether an unsettled adopted record of `project` came from a
    /// checkpointed group, and so carries the restriction of its gate.
    pub fn restricted_by_adopted(&self, project: i64) -> Result<bool, PersistenceError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM native_operations
                 WHERE project_id = ?1 AND phase <> 'settled' AND origin = 'legacy'
                   AND CASE WHEN json_valid(legacy) THEN json_extract(legacy, '$.checkpoint') END IS NOT NULL)",
            [project],
            |row| row.get(0),
        )?)
    }

    /// Whether `id` names a native record in this database, and whether it
    /// does in the database attached as `live`, if `beside` one.
    pub fn names_operation(
        &self,
        id: &super::super::records::OperationId,
        beside: bool,
    ) -> Result<(bool, bool), PersistenceError> {
        let named = |schema: &str| -> Result<bool, PersistenceError> {
            let native: bool = self.conn.query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM {schema}.sqlite_master WHERE type = 'table' AND name = 'native_operations')"),
                [],
                |row| row.get(0),
            )?;
            if !native {
                return Ok(false);
            }
            Ok(self.conn.query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM {schema}.native_operations WHERE operation_id = ?1)"),
                [id.as_str()],
                |row| row.get(0),
            )?)
        };
        Ok((named("main")?, beside && named("live")?))
    }

    /// The `app_meta` value of `key` if it is text of at most `limit` bytes;
    /// `Some(None)` for anything else stored there.
    fn short_meta(&self, key: &str, limit: i64) -> Result<Option<Option<String>>, PersistenceError> {
        let found: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT CASE WHEN typeof(value) = 'text' AND octet_length(value) <= ?2 THEN value END
                 FROM main.app_meta WHERE key = ?1",
                params![key, limit],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found)
    }

    /// Which generations this database's legacy records belong to.
    pub fn sources(&self) -> Result<Sources, PersistenceError> {
        match self.short_meta(SOURCES_KEY, SOURCES_BYTES)? {
            Some(Some(recorded)) => return Ok(Sources::parse(&recorded)),
            Some(None) => return Ok(Sources::Unreadable),
            None => {}
        }
        // A Restore that recorded none left only its reset of the generated
        // images, whose record is updated afterwards but never dated earlier.
        let lifecycle = self
            .short_meta(PUBLICATION_LIFECYCLE_KEY, LIFECYCLE_BYTES)?
            .flatten()
            .and_then(|record| serde_json::from_str::<Value>(&record).ok())
            .filter(|record| text_of(record, "mode").as_deref() == Some("restore"));
        Ok(match lifecycle {
            None => Sources::Recorded(Vec::new()),
            Some(record) => match text_of(&record, "updatedAt").filter(|at| timestamp(at)) {
                Some(until) => Sources::Unrecorded { until },
                None => Sources::Unreadable,
            },
        })
    }

    /// Records, in the transaction that rotates this generation at `now`,
    /// that every legacy record left in the database belongs to it, or to
    /// the earlier one already recorded for it. The boundary is no earlier
    /// than any of them, so a clock that ran ahead leaves none out.
    pub fn retain_sources(&self, now: &str) -> Result<(), PersistenceError> {
        let (left, latest): (bool, Option<String>) = self.conn.query_row(
            "WITH left_over(at) AS (
                 SELECT created_at FROM main.processing_recovery_mutation_groups
                 UNION ALL
                 SELECT CASE WHEN octet_length(value) <= ?1 AND json_valid(value) THEN json_extract(value, '$.since') END
                 FROM main.app_meta WHERE substr(key, 1, ?2) = ?3)
             SELECT count(*) > 0,
                    max(CASE WHEN typeof(at) = 'text' AND octet_length(at) = ?4 AND at GLOB '[0-9][0-9][0-9][0-9]-*Z' THEN at END)
             FROM left_over",
            params![METADATA, GATE_PREFIX.len() as i64, GATE_PREFIX, TIMESTAMP_BYTES as i64],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut sources = Vec::new();
        if left {
            if let Some(Some(recorded)) = self.short_meta(SOURCES_KEY, SOURCES_BYTES)?
                && let Sources::Recorded(recorded) = Sources::parse(&recorded)
            {
                sources = recorded;
            }
            let until = [Some(now.to_owned()), latest, sources.last().map(|last| last.until.clone())]
                .into_iter()
                .flatten()
                .filter(|at| timestamp(at))
                .max()
                .ok_or_else(|| PersistenceError::Conflict(format!("{now:?} is not a timestamp")))?;
            if sources.len() >= SOURCES {
                sources.remove(0);
            }
            sources.push(Source {
                generation: self.generation.to_owned(),
                until,
            });
        }
        let recorded = Value::Array(
            sources.into_iter().map(|Source { generation, until }| json!({ "generation": generation, "until": until })).collect(),
        );
        self.conn.execute(
            "INSERT INTO main.app_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SOURCES_KEY, recorded.to_string()],
        )?;
        Ok(())
    }
}
