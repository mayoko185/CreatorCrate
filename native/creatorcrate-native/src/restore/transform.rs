//! The Restore-specific changes of a private staged database (DBF-L4 WP4):
//! the four inseparable transactions of a staged Restore, with exactly the
//! semantics of the outgoing application's (`prepareStagedRestore` in
//! `src/services/backup-service.js` of the `dual-mode` historical
//! reference, `tests/native-qualification/historical-reference.mjs`), and
//! the workspace compatibility of the staged database with the
//! installation's reserved native workspace (L4-DEC-WORKSPACE).
//!
//! Every function here runs on the private stage, inside the caller's one
//! transaction, with the live database attached read-only as `live`.
//!
//! **Stored values.** A value of a Backup is never assumed to respect the
//! limits its producers apply now. Nothing here extracts a stored TEXT or
//! BLOB value into the process unless its size is known first and covered:
//! `typeof()` and `octet_length()` of a column never read its content (an
//! overflow value included), so a value is selected only when it is short
//! enough to matter, or, for the one stored settings document, when the
//! reservation the preparation made for its measured length covers it.
//! Record comparisons are made by SQLite itself and never extracted.

use rusqlite::types::{Type, ValueRef};
use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::{Map, Value, json};

use crate::persistence::{GENERATION_KEY, PUBLICATION_LIFECYCLE_KEY, WORKSPACE_TOKEN_KEY, storage_class as storage};
use crate::specification::ALLOCATION_OVERHEAD;

/// `BACKFILL_OUTCOMES`, in the application's order.
const BACKFILL_OUTCOMES: [&str; 11] = [
    "imported",
    "alreadyPublished",
    "recoveryPending",
    "gone",
    "missing",
    "malformed",
    "unreadable",
    "invalid",
    "incomplete",
    "stale",
    "unnormalizable",
];

/// `resetGeneratedImagePublicationsForRestore`: every committed publication,
/// derivative and intent is removed and the database is marked for
/// regeneration (`regenerationRecord('restore', now)`), never for the legacy
/// cache import. The generated cache directories are not touched.
pub(super) fn reset_generated_images(conn: &Connection, now: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM generated_image_derivatives", [])?;
    conn.execute("DELETE FROM generated_image_publications", [])?;
    conn.execute("DELETE FROM generated_image_publication_intents", [])?;
    let counts: Map<String, Value> = BACKFILL_OUTCOMES.iter().map(|outcome| ((*outcome).to_owned(), json!(0))).collect();
    let mut record = Map::new();
    record.insert("version".into(), json!(1));
    record.insert("mode".into(), json!("restore"));
    record.insert("phase".into(), json!("completed"));
    record.insert("cursor".into(), json!(0));
    record.insert("upperBound".into(), json!(0));
    record.insert("repairRequired".into(), json!(true));
    record.insert("counts".into(), Value::Object(counts));
    record.insert("updatedAt".into(), json!(now));
    set_meta(conn, PUBLICATION_LIFECYCLE_KEY, &Value::Object(record).to_string())
}

/// `invalidateNoteDeletionSnapshotsForRestore`: every page deletion Undo
/// opportunity of the restored copy is removed.
pub(super) fn invalidate_note_deletion_snapshots(conn: &Connection) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM note_deletion_snapshots", [])
}

/// `rotateCreationGenerationForRestore`, with the fresh generation chosen
/// by the caller: the stage's generation `previous` is replaced by
/// `generation` only where it is still `previous`. Historical operation
/// records keep the generation they were issued in.
pub(super) fn rotate_generation(conn: &Connection, previous: &str, generation: &str) -> Result<(), String> {
    let changed = conn
        .execute("UPDATE app_meta SET value = ?1 WHERE key = ?2 AND value = ?3", params![generation, GENERATION_KEY, previous])
        .map_err(|e| format!("the creation generation cannot be rotated: {e}"))?;
    if changed == 1 { Ok(()) } else { Err("the creation generation could not be rotated".to_owned()) }
}

/// `appMetaRepository.setValue`.
fn set_meta(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO app_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map(|_| ())
}

/// An `app_meta` value, extracted only as TEXT of at most a given length.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Meta {
    Absent,
    Null,
    Text(String),
    /// TEXT longer than the limit: known by its length, never read.
    Long,
    /// Another storage class, which reading the value as text refuses.
    Other(Type),
}

impl Meta {
    /// The refusal reading a value of storage class `kind` as text gives.
    pub(super) fn refusal(kind: Type) -> rusqlite::Error {
        rusqlite::Error::InvalidColumnType(1, "value".to_owned(), kind)
    }
}

/// The database of a connection an `app_meta` value is read from: the
/// connection's own (the stage, or a database opened alone) or the live
/// database attached beside the stage.
#[derive(Clone, Copy)]
pub(super) enum Schema {
    Main,
    Live,
}

/// `key`'s value in `schema`'s `app_meta`, loaded only when it is TEXT of at
/// most `limit` octets: its storage class and length are known first, from
/// the record alone.
pub(super) fn bounded_meta(conn: &Connection, schema: Schema, key: &str, limit: usize) -> rusqlite::Result<Meta> {
    let sql = match schema {
        Schema::Main => {
            "SELECT typeof(value), CASE WHEN typeof(value) = 'text' AND octet_length(value) <= ?2 THEN value END
             FROM main.app_meta WHERE key = ?1"
        }
        Schema::Live => {
            "SELECT typeof(value), CASE WHEN typeof(value) = 'text' AND octet_length(value) <= ?2 THEN value END
             FROM live.app_meta WHERE key = ?1"
        }
    };
    conn.query_row(
        sql,
        params![key, i64::try_from(limit).unwrap_or(i64::MAX)],
        |row| {
            Ok(match storage(row.get_ref(0)?) {
                Type::Null => Meta::Null,
                Type::Text => match row.get_ref(1)? {
                    ValueRef::Text(bytes) => Meta::Text(std::str::from_utf8(bytes).map_err(|e| rusqlite::Error::Utf8Error(1, e))?.to_owned()),
                    _ => Meta::Long,
                },
                kind => Meta::Other(kind),
            })
        },
    )
    .optional()
    .map(|meta| meta.unwrap_or(Meta::Absent))
}

pub(super) mod notifications {
    //! Release notifications never resume from a restored database: an enabled
    //! notification configuration is saved disabled exactly as the user's own
    //! disable saves it (which cancels the unsent work of every channel it
    //! deactivates with `notifications_disabled`), keeping every preference,
    //! and then every unsent delivery left is cancelled with the stale reason
    //! the application gives it. How a stored document, a schedule and a stale
    //! delivery are read is the live application's own
    //! (`crate::persistence::notifications`).

    use rusqlite::Connection;

    use crate::persistence::notifications::schedule::{self, Destinations, Looked, Rules, Scope};
    use crate::persistence::notifications::settings;
    pub(crate) use crate::persistence::notifications::schedule::zone_name;
    pub(crate) use crate::persistence::notifications::settings::{SETTINGS_KEY, demand, stored_bytes};
    #[cfg(test)]
    pub(crate) use crate::persistence::notifications::settings::{normalize, tree};

    /// What the transformation did: whether it saved the configuration
    /// disabled, and how many unsent deliveries it cancelled in all.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Disabled {
        pub(crate) disabled: bool,
        pub(crate) cancelled: usize,
    }

    /// The fingerprint of a schedule that resolves.
    #[cfg(test)]
    pub(crate) fn fingerprint(planned_date: Option<&str>, planned_time: Option<&str>, date_only_time: &str, zone: &str) -> Option<String> {
        schedule::resolve(planned_date, planned_time, date_only_time, zone)
            .map(|schedule| String::from_utf8_lossy(&schedule.fingerprint).into_owned())
    }

    fn exceeds() -> rusqlite::Error {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_TOOBIG),
            Some("the stored release notification settings are longer than the preparation reserved for them".to_owned()),
        )
    }

    /// Disables the stage's release notifications for Restore at `now`,
    /// with schedules fingerprinted under `zone`; the stored settings
    /// document is read only if it is at most `covered` bytes, the length
    /// the caller's reservation ([`demand`]) covers. Under disabled settings
    /// every unsent delivery is stale, so none is left; they are classified in
    /// batches of [`schedule::BATCH`], however many there are.
    pub(crate) fn disable(conn: &Connection, now: &str, zone: &str, covered: u64) -> rusqlite::Result<Disabled> {
        let mut settings = settings::stored(conn, covered)?.ok_or_else(exceeds)?;
        let mut done = Disabled::default();
        if settings.enabled {
            let deactivated: Vec<&'static str> = settings::CHANNELS.into_iter().filter(|channel| settings.active(channel)).collect();
            settings.enabled = false;
            super::set_meta(conn, SETTINGS_KEY, &settings.document().to_string())?;
            for channel in deactivated {
                done.cancelled += schedule::cancel(conn, "channel = ?3", &[&"notifications_disabled", &now, &channel])?;
            }
            done.disabled = true;
        }
        // No reason under disabled settings depends on the instant.
        let rules = Rules { settings: &settings, zone, destinations: &Destinations::default(), now_ms: 0, now };
        let Looked { seen, cancelled } = schedule::cancel_stale(conn, Scope::All, &rules, || Ok::<_, rusqlite::Error>(()))?;
        if seen != cancelled {
            return Err(rusqlite::Error::ToSqlConversionFailure("an unsent delivery could not be cancelled".into()));
        }
        done.cancelled += cancelled;
        Ok(done)
    }
}

pub(super) mod workspace {
    //! Workspace compatibility of a staged database (L4-DEC-WORKSPACE, the
    //! approved scenarios A to L, bounded by L4-R3), decided only from the
    //! existing native authorities: the ownership token each database holds,
    //! the reserved workspace's marker and entries, and the native operation
    //! records of both databases. Nothing is cleared, restamped, merged,
    //! relocated or removed; the only binding change is scenario F's
    //! staged-only transfer of the current verified token.

    use super::*;

    const OPERATION: &str = "operation_id, generation, label, project_id, root_label, private_dir, phase, registration_round,
         permit_token, registration_context, outcome, acknowledged_at, created_at, updated_at, origin, legacy";
    const ITEM: &str = "ordinal, effect, path, source_path, state, stage_name, stage_length, retained_slot, retained_kind,
         pending, registered_round, detail, registration_context, legacy";
    /// The most of an operation's identifier a refusal names.
    const ID_BYTES: usize = 256;
    /// A stage-only operation's retention slots, in ordinal order: a slot of
    /// TEXT or BLOB is selected only at a length a workspace entry's name can
    /// have (`NAME_MAX`, 255 bytes); a longer one names nothing a workspace
    /// can hold.
    const SLOTS: &str = "SELECT typeof(i.retained_slot),
             CASE WHEN typeof(i.retained_slot) IN ('integer', 'real') OR octet_length(i.retained_slot) <= 255
                  THEN i.retained_slot END
         FROM main.native_operation_items AS i
         WHERE i.operation_id = (SELECT operation_id FROM main.native_operations WHERE rowid = ?1)
         ORDER BY i.ordinal";

    /// The most bytes each compared column of a native operation can hold
    /// under the native schema's CHECK constraints (`schema/effects.sql`): a
    /// bound in characters is taken at four bytes a character, an integer at
    /// its longest text (20 bytes).
    pub(crate) const OPERATION_BOUNDS: [(&str, u64); 16] = [
        ("operation_id", 32),
        ("generation", 32),
        ("label", 200 * 4),
        ("project_id", 20),
        ("root_label", 64 * 4),
        ("private_dir", 4096 * 4),
        ("phase", 11),
        ("registration_round", 20),
        ("permit_token", 32),
        ("registration_context", 65536),
        ("outcome", 64 * 4),
        ("acknowledged_at", 20),
        ("created_at", 20),
        ("updated_at", 20),
        ("origin", 6),
        ("legacy", 2048),
    ];
    /// The same for the columns of an item, its operation's identifier
    /// included.
    pub(crate) const ITEM_BOUNDS: [(&str, u64); 15] = [
        ("operation_id", 32),
        ("ordinal", 20),
        ("effect", 16),
        ("path", 4096 * 4),
        ("source_path", 4096 * 4),
        ("state", 11),
        ("stage_name", 255 * 4),
        ("stage_length", 20),
        ("retained_slot", 255 * 4),
        ("retained_kind", 9),
        ("pending", 1),
        ("registered_round", 20),
        ("detail", 1024),
        ("registration_context", 16384),
        ("legacy", 2048),
    ];

    const fn total(bounds: &[(&str, u64)]) -> u64 {
        let (mut total, mut i) = (0, 0);
        while i < bounds.len() {
            total += bounds[i].1;
            i += 1;
        }
        total
    }

    /// The most bytes a record the native schema admits holds in all its
    /// columns together: 85,493 for an operation, 54,393 for an item.
    pub(crate) const OPERATION_ROW_BYTES: u64 = total(&OPERATION_BOUNDS);
    pub(crate) const ITEM_ROW_BYTES: u64 = total(&ITEM_BOUNDS);
    const _: () = assert!(OPERATION_ROW_BYTES == 85_493 && ITEM_ROW_BYTES == 54_393);

    /// What SQLite holds at most of compared values: a live and a staged
    /// operation and, within them, a live and a staged item, each column's
    /// value loaded at most once into its own buffer. A value is loaded only
    /// to be compared with one of the same storage class and length, and only
    /// once no record of either database is longer than the schema admits.
    pub(crate) const COMPARED_BYTES: u64 =
        2 * (OPERATION_ROW_BYTES + ITEM_ROW_BYTES) + 2 * (OPERATION_BOUNDS.len() + ITEM_BOUNDS.len()) as u64 * ALLOCATION_OVERHEAD;

    /// What one comparison holds at most besides the job's other texts: its
    /// statement texts while they are built and prepared, a reported
    /// identifier (at most [`ID_BYTES`], as text), a retention slot's name
    /// (at most 255 bytes, as text) and the first unknown entry's name, all
    /// measured by `a_comparison_stays_within_its_working_set`; and the
    /// compared values SQLite loads ([`COMPARED_BYTES`]).
    pub(crate) const COMPARISON_BYTES: u64 = (48 << 10) + COMPARED_BYTES;

    /// Whether `schema` holds a native record longer than the native schema
    /// admits, decided from the stored lengths alone (SQLite reads no value
    /// to measure it): its comparison is never covered.
    fn oversized(conn: &Connection, schema: &str) -> rusqlite::Result<bool> {
        let length = |bounds: &[(&str, u64)]| bounds.iter().map(|(column, _)| format!("coalesce(octet_length({column}), 0)")).collect::<Vec<_>>().join(" + ");
        conn.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM {schema}.native_operations WHERE {operation} > ?1)
                     OR EXISTS (SELECT 1 FROM {schema}.native_operation_items WHERE {item} > ?2)",
                operation = length(&OPERATION_BOUNDS),
                item = length(&ITEM_BOUNDS),
            ),
            [OPERATION_ROW_BYTES as i64, ITEM_ROW_BYTES as i64],
            |row| row.get(0),
        )
    }

    fn uncovered() -> rusqlite::Error {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_TOOBIG),
            Some("a native operation record is longer than the native schema admits; its comparison is not covered".to_owned()),
        )
    }

    /// Whether `schema` of `conn` has the native operation schema; one that
    /// has not has no records.
    fn native(conn: &Connection, schema: &str) -> rusqlite::Result<bool> {
        conn.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM {schema}.sqlite_master WHERE type = 'table' AND name = 'native_operations')"),
            [],
            |row| row.get(0),
        )
    }

    /// Every column of `columns` of rows `a` and `b` holds the identical
    /// stored value: the same storage class and the same value, bytewise for
    /// TEXT and BLOB (NULL only to NULL, TEXT never to BLOB, an integer never
    /// to a text). Decided by SQLite, in the order written: the storage class
    /// and length first, from the record alone, so that SQLite loads a value
    /// only to compare it with one of the same class and length.
    fn identical(a: &str, b: &str, columns: &str) -> String {
        let mut predicate = String::new();
        for column in columns.split(',').map(str::trim) {
            if !predicate.is_empty() {
                predicate.push_str(" AND ");
            }
            predicate.push_str(&format!(
                "typeof({a}.{column}) = typeof({b}.{column}) AND octet_length({a}.{column}) IS octet_length({b}.{column})
                 AND {a}.{column} IS {b}.{column} COLLATE BINARY"
            ));
        }
        predicate
    }

    /// Live operation `l` and staged operation `s` of the same identifier are
    /// both unsettled and held identically: every column, and the same items
    /// (as many, each identical to the one of its ordinal, which the
    /// primary key makes unique).
    fn held_identically() -> String {
        format!(
            "l.phase IS NOT 'settled' AND s.phase IS NOT 'settled' AND {operations}
             AND (SELECT count(*) FROM live.native_operation_items WHERE operation_id = l.operation_id)
                 = (SELECT count(*) FROM main.native_operation_items WHERE operation_id = s.operation_id)
             AND NOT EXISTS (SELECT 1 FROM live.native_operation_items AS li WHERE li.operation_id = l.operation_id
                 AND NOT EXISTS (SELECT 1 FROM main.native_operation_items AS si
                     WHERE si.operation_id = s.operation_id AND {items}))",
            operations = identical("l", "s", OPERATION),
            items = identical("li", "si", ITEM),
        )
    }

    /// An identifier as a refusal names it, from at most [`ID_BYTES`] of it.
    fn reported(value: ValueRef<'_>) -> String {
        match value {
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            ValueRef::Integer(v) => v.to_string(),
            ValueRef::Real(v) => v.to_string(),
            ValueRef::Null => String::new(),
        }
    }

    /// Whether stage-only operation (row) `operation` names a retained
    /// original `workspace` no longer holds, its slots looked up one at a
    /// time; `Err` when the workspace cannot be inspected.
    fn retained_missing(slots: &mut rusqlite::Statement<'_>, operation: i64, workspace: &dyn Entries) -> rusqlite::Result<std::io::Result<bool>> {
        let mut rows = slots.query([operation])?;
        while let Some(item) = rows.next()? {
            let name: std::borrow::Cow<'_, str> = match (storage(item.get_ref(0)?), item.get_ref(1)?) {
                (Type::Null, _) => continue,
                (_, ValueRef::Integer(v)) => v.to_string().into(),
                (_, ValueRef::Real(v)) => v.to_string().into(),
                (_, ValueRef::Text(bytes) | ValueRef::Blob(bytes)) => String::from_utf8_lossy(bytes),
                // Longer than any directory entry's name: nothing holds it.
                (_, ValueRef::Null) => return Ok(Ok(true)),
            };
            if !plain_entry(&name) {
                return Ok(Ok(true));
            }
            match workspace.holds(&name) {
                Ok(true) => {}
                Ok(false) => return Ok(Ok(true)),
                Err(e) => return Ok(Err(e)),
            }
        }
        Ok(Ok(false))
    }

    /// Why a staged database is not workspace compatible.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum Incompatible {
        /// H: another workspace's token.
        OtherWorkspace,
        /// I: a malformed token, or a workspace whose marker does not hold
        /// the current token.
        Ownership(&'static str),
        /// G: a pre-binding database whose native operations used a workspace.
        PreBindingDependent,
        /// C: a later unsettled operation the stage omits or holds otherwise.
        Omitted(String),
        /// D: the stage's unsettled operation is settled, or recorded
        /// otherwise, in the current database.
        Historical(String),
        /// K: the stage's operation names a retained original the workspace
        /// no longer holds.
        RetainedMissing(String),
        /// L: a workspace entry no record of the stage names.
        Unknown(String),
        /// L: storage that could not be inspected.
        Inaccessible(String),
    }

    impl Incompatible {
        pub(crate) fn code(&self) -> &'static str {
            match self {
                Incompatible::OtherWorkspace => "other_workspace",
                Incompatible::Ownership(_) => "workspace_ownership",
                Incompatible::PreBindingDependent => "prebinding_dependent",
                Incompatible::Omitted(_) => "unsettled_omitted",
                Incompatible::Historical(_) => "historical_conflict",
                Incompatible::RetainedMissing(_) => "retained_missing",
                Incompatible::Unknown(_) => "unknown_workspace_entry",
                Incompatible::Inaccessible(_) => "workspace_inaccessible",
            }
        }

        pub(crate) fn detail(&self) -> String {
            match self {
                Incompatible::OtherWorkspace => "the Backup is bound to another native workspace".to_owned(),
                Incompatible::Ownership(why) => format!("the workspace ownership cannot be established: {why}"),
                Incompatible::PreBindingDependent => "the Backup holds no workspace token but native operations that used a workspace".to_owned(),
                Incompatible::Omitted(id) => format!("the Backup omits or differs on the unsettled native operation {id}"),
                Incompatible::Historical(id) => format!("the Backup's unsettled native operation {id} has incompatible later evidence"),
                Incompatible::RetainedMissing(id) => format!("a retained original of the Backup's native operation {id} is no longer held"),
                Incompatible::Unknown(name) => format!("the native workspace holds an entry no record of the Backup names ({name})"),
                Incompatible::Inaccessible(why) => format!("the native workspace cannot be inspected: {why}"),
            }
        }
    }

    /// How the stage is bound.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Binding {
        /// A to D: the stage holds the current token.
        Matching,
        /// F: a pre-binding stage, given the current verified token.
        Transferred,
    }

    impl Binding {
        pub(crate) fn name(self) -> &'static str {
            match self {
                Binding::Matching => "matching",
                Binding::Transferred => "transferred",
            }
        }
    }

    fn token_shaped(token: &str) -> bool {
        token.len() == 64 && token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }

    /// Binds the stage to the installation's workspace whose verified token
    /// is `current`: a stage holding it is matching; a pre-binding stage with
    /// no native operation of `root_label` is given it (F); anything else is
    /// refused (G, H, I).
    pub(crate) fn bind(stage: &Connection, current: &str, root_label: &str) -> Result<Binding, Incompatible> {
        // Only a token that can equal the current one or be well formed is
        // read; any other length is malformed whatever it holds.
        let held = bounded_meta(stage, Schema::Main, WORKSPACE_TOKEN_KEY, current.len().max(64)).map_err(|e| Incompatible::Inaccessible(e.to_string()))?;
        match held {
            Meta::Text(token) if token == current => Ok(Binding::Matching),
            Meta::Text(token) if !token_shaped(&token) => Err(Incompatible::Ownership("the Backup's workspace token is malformed")),
            Meta::Text(_) => Err(Incompatible::OtherWorkspace),
            Meta::Long => Err(Incompatible::Ownership("the Backup's workspace token is malformed")),
            Meta::Other(kind) => Err(Incompatible::Inaccessible(Meta::refusal(kind).to_string())),
            Meta::Absent | Meta::Null => {
                let dependent: bool = stage
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM main.native_operations WHERE origin = 'native' AND root_label = ?1)",
                        [root_label],
                        |row| row.get(0),
                    )
                    .map_err(|e| Incompatible::Inaccessible(e.to_string()))?;
                if dependent {
                    return Err(Incompatible::PreBindingDependent);
                }
                stage
                    .execute("INSERT INTO main.app_meta (key, value) VALUES (?1, ?2)", params![WORKSPACE_TOKEN_KEY, current])
                    .map_err(|e| Incompatible::Inaccessible(e.to_string()))?;
                Ok(Binding::Transferred)
            }
        }
    }

    /// The reserved workspace as the comparison examines it: whether it holds
    /// an entry of a name, and each of its entries but the ownership marker,
    /// visited one at a time in no particular order. Nothing proportional to
    /// the workspace is held to answer either.
    pub(crate) trait Entries {
        fn holds(&self, name: &str) -> std::io::Result<bool>;
        fn visit(&self, each: &mut dyn FnMut(&str) -> std::io::Result<()>) -> std::io::Result<()>;
    }

    impl Entries for cap_std::fs::Dir {
        fn holds(&self, name: &str) -> std::io::Result<bool> {
            match self.symlink_metadata(name) {
                Ok(_) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e),
            }
        }

        fn visit(&self, each: &mut dyn FnMut(&str) -> std::io::Result<()>) -> std::io::Result<()> {
            for entry in self.entries()? {
                let name = entry?.file_name();
                let name = name.to_str().ok_or_else(|| std::io::Error::other("a workspace entry's name is not UTF-8"))?;
                if name != crate::recovery::job::WORKSPACE_MARKER {
                    each(name)?;
                }
            }
            Ok(())
        }
    }

    /// Whether `name` can be a workspace entry other than the marker: one
    /// plain path component. No other name is ever held, so it is never
    /// looked up.
    fn plain_entry(name: &str) -> bool {
        !name.is_empty() && name != "." && name != ".." && name != crate::recovery::job::WORKSPACE_MARKER && !name.contains(['/', '\0'])
    }

    /// Whether an unsettled operation of the stage names `name`, as its
    /// private directory or as an item's retention slot.
    const NAMED: &str = "SELECT EXISTS (SELECT 1 FROM main.native_operations
                                   WHERE phase IS NOT 'settled' AND CAST(private_dir AS TEXT) = ?1)
                         OR EXISTS (SELECT 1 FROM main.native_operation_items AS i
                                    JOIN main.native_operations AS o ON o.operation_id = i.operation_id
                                    WHERE o.phase IS NOT 'settled' AND CAST(i.retained_slot AS TEXT) = ?1)";

    /// Compares the native operation records of the stage (`main`) with
    /// those of the live database (attached as `live`), in the connection's
    /// current transaction: every unsettled operation of the live database
    /// must be held identically by the stage (A, B, C), and every unsettled
    /// operation of the stage not held identically by the live database must
    /// be unknown to it (D) and keep its retained originals (J, K). With the
    /// reserved `workspace`, once relevant physical issue has stopped, every
    /// entry must be one the stage's unsettled records name (L). The first
    /// violation of the first of those three rules is reported, in
    /// identifier order then entry-name order.
    ///
    /// Both databases' records are compared by SQLite, in identifier order
    /// (the primary key's), each operation looked up in the other database
    /// by its identifier and its items by their ordinals: no record value is
    /// extracted into this process, and SQLite loads only values of records
    /// the native schema admits ([`COMPARED_BYTES`]); a database holding a
    /// longer record is refused (`SQLITE_TOOBIG`) before any is compared. The
    /// workspace is visited one entry at a time, each looked up in the stage:
    /// nothing proportional to the records or to the workspace is held but
    /// the first unknown entry's name.
    pub(crate) fn compare(conn: &Connection, workspace: Option<&dyn Entries>) -> rusqlite::Result<Result<(), Incompatible>> {
        let inaccessible = |e: std::io::Error| Incompatible::Inaccessible(e.to_string());
        let (live_native, staged_native) = (native(conn, "live")?, native(conn, "main")?);
        if (live_native && oversized(conn, "live")?) || (staged_native && oversized(conn, "main")?) {
            return Err(uncovered());
        }
        // C: the first unsettled operation of the live database the stage
        // does not hold identically.
        if live_native {
            let held = if staged_native {
                format!("EXISTS (SELECT 1 FROM main.native_operations AS s WHERE s.operation_id = l.operation_id AND {})", held_identically())
            } else {
                "0".to_owned()
            };
            let omitted = conn
                .query_row(
                    &format!(
                        "SELECT substr(CAST(l.operation_id AS BLOB), 1, {ID_BYTES}) FROM live.native_operations AS l
                         WHERE l.phase IS NOT 'settled' AND NOT {held} ORDER BY l.operation_id LIMIT 1"
                    ),
                    [],
                    |row| Ok(reported(row.get_ref(0)?)),
                )
                .optional()?;
            if let Some(id) = omitted {
                return Ok(Err(Incompatible::Omitted(id)));
            }
        }
        // D, J, K: each unsettled operation of the stage the live database
        // does not hold identically, in order, until one the live database
        // knows (D) or one whose retained original is gone (K).
        if staged_native {
            let (known, held) = if live_native {
                (
                    "EXISTS (SELECT 1 FROM live.native_operations AS l WHERE l.operation_id = s.operation_id)".to_owned(),
                    format!("EXISTS (SELECT 1 FROM live.native_operations AS l WHERE l.operation_id = s.operation_id AND {})", held_identically()),
                )
            } else {
                ("0".to_owned(), "0".to_owned())
            };
            let mut later = conn.prepare(&format!(
                "SELECT substr(CAST(s.operation_id AS BLOB), 1, {ID_BYTES}), {known}, s.rowid FROM main.native_operations AS s
                 WHERE s.phase IS NOT 'settled' AND NOT {held} ORDER BY s.operation_id"
            ))?;
            drop((known, held));
            let mut slots = workspace.is_some().then(|| conn.prepare(SLOTS)).transpose()?;
            let mut rows = later.query([])?;
            while let Some(row) = rows.next()? {
                if row.get::<_, bool>(1)? {
                    return Ok(Err(Incompatible::Historical(reported(row.get_ref(0)?))));
                }
                if let (Some(workspace), Some(slots)) = (workspace, slots.as_mut()) {
                    match retained_missing(slots, row.get(2)?, workspace)? {
                        Ok(false) => {}
                        Ok(true) => return Ok(Err(Incompatible::RetainedMissing(reported(row.get_ref(0)?)))),
                        Err(e) => return Ok(Err(inaccessible(e))),
                    }
                }
            }
        }
        let Some(workspace) = workspace else {
            return Ok(Ok(()));
        };
        let mut named = staged_native.then(|| conn.prepare(NAMED)).transpose()?;
        let mut first: Option<String> = None;
        let mut failure: Option<rusqlite::Error> = None;
        let visited = workspace.visit(&mut |name| {
            if first.as_deref().is_some_and(|first| first <= name) {
                return Ok(());
            }
            let known = match named.as_mut() {
                Some(statement) => match statement.query_row([name], |row| row.get::<_, bool>(0)) {
                    Ok(known) => known,
                    Err(e) => {
                        failure = Some(e);
                        return Err(std::io::Error::other("the stage's records cannot be read"));
                    }
                },
                None => false,
            };
            if !known {
                first = Some(name.to_owned());
            }
            Ok(())
        });
        if let Some(e) = failure {
            return Err(e);
        }
        if let Err(e) = visited {
            return Ok(Err(inaccessible(e)));
        }
        Ok(first.map_or(Ok(()), |name| Err(Incompatible::Unknown(name))))
    }
}
