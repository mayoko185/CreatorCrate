//! The historical application sessions: read from the application database
//! through one private read-only connection, one consistent statement at a
//! time, each row classified on its own (NAA-WP4-D05, R4).
//!
//! The connection never changes the application database: it is opened
//! read-only and query-only, without creation, never following a symbolic
//! link, and never changes the journal mode or the schema. Its page cache is
//! set to the connection allowance the conversion reserves.
//!
//! Every value is measured (`typeof`, `octet_length`, read from the record
//! header without loading content) before it is read. A value is read only
//! if a usable value of its column could be that long: an identifier of 64
//! hexadecimal digits, the operator's name, a CSRF secret of 43 Base64url
//! characters, a timestamp of at most [`timestamp::LONGEST`] characters, in
//! the database's encoding. A longer value cannot be one, so its row is
//! classified by the measurement alone, with an explicit disposition: no
//! row is dropped unclassified and none is rejected for anything but what it
//! holds.

use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest as _, Sha256};

use super::super::service;
use super::super::store::CACHE_KIB;
use super::timestamp;
use super::{ConversionError, SourceDefect};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// The columns the outgoing session representation has.
const COLUMNS: [&str; 5] = ["id", "username", "csrf_secret", "created_at", "expires_at"];
const ID_LEN: u64 = 64;
const CSRF_LEN: u64 = 43;
/// The longest canonical timestamp a row is imported with
/// (`toISOString` of a six-digit year).
pub(super) const CANONICAL_LONGEST: u64 = 27;

/// Why a historical session row is not imported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exclusion {
    /// Its expiration has passed.
    Expired,
    /// Its expiration is malformed or not determined by its text.
    Expiration,
    /// No CSRF secret (rows from before the column existed).
    MissingCsrf,
    /// A CSRF secret not of the form the outgoing implementation generates.
    InvalidCsrf,
    /// Bound to another username than the authority's operator.
    Username,
    /// Not a session identifier the outgoing implementation derives.
    Identifier,
    /// A value of another storage class, or a creation time that is not an
    /// instant.
    Representation,
}

/// How many rows were examined and what became of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) rows: u64,
    pub(crate) imported: u64,
    pub(crate) expired: u64,
    pub(crate) expiration: u64,
    pub(crate) missing_csrf: u64,
    pub(crate) invalid_csrf: u64,
    pub(crate) username: u64,
    pub(crate) identifier: u64,
    pub(crate) representation: u64,
}

impl Counts {
    fn exclude(&mut self, exclusion: Exclusion) {
        let count = match exclusion {
            Exclusion::Expired => &mut self.expired,
            Exclusion::Expiration => &mut self.expiration,
            Exclusion::MissingCsrf => &mut self.missing_csrf,
            Exclusion::InvalidCsrf => &mut self.invalid_csrf,
            Exclusion::Username => &mut self.username,
            Exclusion::Identifier => &mut self.identifier,
            Exclusion::Representation => &mut self.representation,
        };
        *count += 1;
    }
}

/// An eligible session in the stored representation the native store
/// keeps: the same identifier and CSRF secret, and the same instants in
/// canonical text.
pub(super) struct Eligible {
    pub(super) id: String,
    pub(super) csrf: zeroize::Zeroizing<String>,
    pub(super) created_at: String,
    pub(super) expires_at: String,
}

/// The read-only connection to the application database.
pub(super) struct Source {
    conn: Option<Connection>,
    utf16: bool,
}

fn failed(error: rusqlite::Error) -> ConversionError {
    let code = match &error {
        rusqlite::Error::SqliteFailure(failure, _) => failure.extended_code,
        _ => -1,
    };
    ConversionError::Source(SourceDefect::Database(code))
}

impl Source {
    /// Opens the application database at the absolute `path` read-only and
    /// confirms it has the outgoing session representation.
    pub(super) fn open(path: &Path) -> Result<Source, ConversionError> {
        if !path.is_absolute() {
            return Err(ConversionError::Source(SourceDefect::SessionTable));
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let conn = Connection::open_with_flags(path, flags).map_err(failed)?;
        let source = Source { conn: Some(conn), utf16: false };
        let conn = source.conn.as_ref().expect("just opened");
        conn.busy_timeout(BUSY_TIMEOUT).map_err(failed)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true).map_err(failed)?;
        conn.pragma_update(None, "trusted_schema", false).map_err(failed)?;
        conn.pragma_update(None, "query_only", true).map_err(failed)?;
        conn.pragma_update(None, "cache_size", CACHE_KIB).map_err(failed)?;
        let encoding: String = conn.pragma_query_value(None, "encoding", |row| row.get(0)).map_err(failed)?;
        let mut statement = conn.prepare("SELECT name FROM pragma_table_info('sessions')").map_err(failed)?;
        let names: Vec<String> = statement
            .query_map([], |row| row.get(0))
            .map_err(failed)?
            .collect::<rusqlite::Result<_>>()
            .map_err(failed)?;
        drop(statement);
        if !COLUMNS.iter().all(|column| names.iter().any(|name| name == column)) {
            return Err(ConversionError::Source(SourceDefect::SessionTable));
        }
        Ok(Source { utf16: encoding.to_ascii_uppercase().starts_with("UTF-16"), ..source })
    }

    fn conn(&self) -> &Connection {
        self.conn.as_ref().expect("open until closed")
    }

    /// Closes the connection. Should SQLite refuse even after finalizing
    /// every statement, the connection is kept open for the rest of the
    /// process rather than its descriptors closed under a lock it may hold.
    pub(super) fn close(mut self) -> Result<(), ConversionError> {
        let conn = self.conn.take().expect("open until closed");
        match conn.close() {
            Ok(()) => Ok(()),
            Err((conn, error)) => {
                std::mem::forget(conn);
                Err(failed(error))
            }
        }
    }

    /// Streams every row in identifier order in one statement (one
    /// consistent snapshot), adding what was measured and read of each row
    /// to `acquired`, classifying each against `operator` at `now`, and
    /// handing every eligible one to `each`.
    pub(super) fn stream(
        &self,
        operator: &str,
        now: i64,
        acquired: &mut Sha256,
        mut each: impl FnMut(Eligible) -> Result<(), ConversionError>,
    ) -> Result<Counts, ConversionError> {
        let factor = if self.utf16 { 2 } else { 1 };
        let bounds = [ID_LEN, operator.len() as u64, CSRF_LEN, timestamp::LONGEST, timestamp::LONGEST].map(|n| n * factor);
        let mut select = String::from("SELECT ");
        for (i, column) in COLUMNS.iter().enumerate() {
            if i > 0 {
                select.push_str(", ");
            }
            select.push_str(&format!(
                "typeof({column}), octet_length({column}), \
                 CASE WHEN typeof({column}) = 'text' AND octet_length({column}) <= ?{} THEN {column} END",
                i + 1
            ));
        }
        select.push_str(" FROM sessions ORDER BY id");
        let mut statement = self.conn().prepare(&select).map_err(failed)?;
        let mut rows = statement.query(rusqlite::params_from_iter(bounds.iter().map(|n| *n as i64))).map_err(failed)?;
        let mut counts = Counts::default();
        while let Some(row) = rows.next().map_err(failed)? {
            counts.rows += 1;
            let mut values: [Option<String>; 5] = Default::default();
            let mut texts = true;
            for (i, value) in values.iter_mut().enumerate() {
                let kind: String = row.get(3 * i).map_err(failed)?;
                let length: Option<i64> = row.get(3 * i + 1).map_err(failed)?;
                *value = row.get(3 * i + 2).map_err(failed)?;
                acquired.update(kind.as_bytes());
                acquired.update([0u8]);
                acquired.update(length.unwrap_or(-1).to_le_bytes());
                if let Some(text) = value.as_deref() {
                    acquired.update((text.len() as u64).to_le_bytes());
                    acquired.update(text.as_bytes());
                }
                texts &= kind == "text";
            }
            let [id, username, csrf, created, expires] = values;
            let csrf = csrf.map(zeroize::Zeroizing::new);
            match classify(texts, id, username, csrf, created, expires, operator, now) {
                Ok(eligible) => {
                    counts.imported += 1;
                    each(eligible)?;
                }
                Err(exclusion) => counts.exclude(exclusion),
            }
        }
        Ok(counts)
    }
}

/// Whether `csrf` is exactly what `generateCsrfSecret` writes: 32 bytes in
/// canonical unpadded Base64url.
fn csrf_valid(csrf: &str) -> bool {
    csrf.len() as u64 == CSRF_LEN
        && base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(csrf).is_ok_and(|bytes| bytes.len() == 32)
}

#[allow(clippy::too_many_arguments)]
fn classify(
    texts: bool,
    id: Option<String>,
    username: Option<String>,
    csrf: Option<zeroize::Zeroizing<String>>,
    created: Option<String>,
    expires: Option<String>,
    operator: &str,
    now: i64,
) -> Result<Eligible, Exclusion> {
    if !texts {
        return Err(Exclusion::Representation);
    }
    let id = id.filter(|id| id.len() as u64 == ID_LEN && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    let id = id.ok_or(Exclusion::Identifier)?;
    if username.as_deref() != Some(operator) {
        return Err(Exclusion::Username);
    }
    let csrf = match csrf {
        Some(csrf) if csrf.is_empty() => return Err(Exclusion::MissingCsrf),
        Some(csrf) if csrf_valid(&csrf) => csrf,
        _ => return Err(Exclusion::InvalidCsrf),
    };
    let expiry = expires.as_deref().and_then(timestamp::instant).ok_or(Exclusion::Expiration)?;
    let expires_at = service::iso_timestamp(expiry).ok_or(Exclusion::Expiration)?;
    if expiry <= now {
        return Err(Exclusion::Expired);
    }
    let created_at = created
        .as_deref()
        .and_then(timestamp::instant)
        .and_then(service::iso_timestamp)
        .ok_or(Exclusion::Representation)?;
    Ok(Eligible { id, csrf, created_at, expires_at })
}
