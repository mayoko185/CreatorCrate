//! The permanent logical identity of the application database
//! (NAA-WP7-C-D11.1): 128 bits from the kernel's random source, stored in
//! the existing `app_meta` facility under [`IDENTITY_KEY`] as exactly 32
//! lowercase hex digits. It travels with the database's contents, so it is
//! the same across process restarts, container recreation, host restarts
//! and storage remounts, and independent of device numbering, while
//! independently established databases hold different identities.
//!
//! It is not the creation generation (which a managed Restore rotates and
//! native durable operations bind), and not the native workspace ownership
//! token (which binds the reserved workspace, exists only once a workspace is
//! bound, and may be bound only while no native operation depends on an
//! earlier workspace). The file's device and inode remain runtime continuity
//! within one invocation only (D11.2).
//!
//! **Validation.** A stored value is relied on only if it is text of exactly
//! the canonical form; anything else under the key (another form, another
//! type) is [`Invalid`], never treated as absent, so it can never lead to a
//! second identity being written.
//!
//! **Limits (D11.6).** The identity distinguishes independently established
//! databases. An exact copy, a restored snapshot or a coordinated external
//! rollback carries the same identity and is not told apart by it. How the
//! identity is preserved or changed by Backup, Restore and adoption belongs to
//! those lifecycle owners (DBF-L4); nothing here adopts, overrides or rotates
//! it.

use std::fmt;

use rusqlite::{Connection, OptionalExtension};
use rustix::io::Errno;
use rustix::rand::{GetRandomFlags, getrandom};

use super::PersistenceError;
use super::records::Write;

/// The reserved `app_meta` key of the logical identity.
pub const IDENTITY_KEY: &str = "application_database_identity";

/// A logical application database identity.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct DatabaseIdentity([u8; 16]);

/// An identity's canonical text, held without allocation.
#[derive(Clone, Copy)]
pub struct Hex([u8; 32]);

impl Hex {
    pub fn as_str(&self) -> &str {
        // Lowercase hex digits by construction.
        std::str::from_utf8(&self.0).unwrap_or_default()
    }
}

impl DatabaseIdentity {
    /// A fresh identity from `getrandom(2)`, blocking until the kernel pool
    /// is initialized and never `GRND_INSECURE` (the source of every
    /// authentication secret, NAA-WP3-D01); nothing weaker replaces it.
    pub fn generate() -> Result<DatabaseIdentity, Errno> {
        let mut bytes = [0u8; 16];
        let mut filled = 0;
        while filled < bytes.len() {
            match getrandom(&mut bytes[filled..], GetRandomFlags::empty()) {
                Ok(0) => return Err(Errno::IO),
                Ok(count) => filled += count,
                Err(Errno::INTR) => {}
                Err(errno) => return Err(errno),
            }
        }
        Ok(DatabaseIdentity(bytes))
    }

    /// Exactly 32 lowercase hex digits.
    pub fn parse(text: &str) -> Option<DatabaseIdentity> {
        let digits = text.as_bytes();
        if digits.len() != 32 {
            return None;
        }
        let value = |digit: u8| match digit {
            b'0'..=b'9' => Some(digit - b'0'),
            b'a'..=b'f' => Some(digit - b'a' + 10),
            _ => None,
        };
        let mut bytes = [0u8; 16];
        for (byte, pair) in bytes.iter_mut().zip(digits.chunks(2)) {
            *byte = (value(pair[0])? << 4) | value(pair[1])?;
        }
        Some(DatabaseIdentity(bytes))
    }

    pub fn bytes(&self) -> &[u8; 16] {
        &self.0
    }

    pub fn hex(&self) -> Hex {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut text = [0u8; 32];
        for (pair, byte) in text.chunks_mut(2).zip(self.0) {
            pair[0] = DIGITS[usize::from(byte >> 4)];
            pair[1] = DIGITS[usize::from(byte & 0xf)];
        }
        Hex(text)
    }
}

impl fmt::Debug for DatabaseIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.hex().as_str())
    }
}

/// What the database holds under [`IDENTITY_KEY`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Established(DatabaseIdentity),
    /// No identity yet: an existing database established before identities
    /// were enrolled.
    Absent,
}

/// The value under [`IDENTITY_KEY`] is not a canonical identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid;

/// The most octets a canonical identity's 32 ASCII characters are stored in,
/// in any SQLite text encoding (two each in UTF-16). Only TEXT this short is
/// ever loaded; [`DatabaseIdentity::parse`] then requires the exact form.
const STORED_BYTES: i64 = 64;

/// Reads the identity's standing through `conn`, in whatever transaction
/// or snapshot `conn` is reading. The database may be an untrusted copy
/// (a Restore's private stage), so the value is projected only when its
/// storage class and stored length (`typeof`, `octet_length`, which SQLite
/// answers from the record header without loading the value) admit the
/// canonical form: a longer or non-text value is [`Invalid`] without being
/// loaded. Nothing is copied out of the row but the identity's 16 bytes.
pub fn read(conn: &Connection) -> rusqlite::Result<Result<Standing, Invalid>> {
    let found = conn
        .query_row(
            "SELECT CASE WHEN typeof(value) = 'text' AND octet_length(value) <= ?2 THEN value END FROM app_meta WHERE key = ?1",
            rusqlite::params![IDENTITY_KEY, STORED_BYTES],
            |row| {
                Ok(match row.get_ref(0)? {
                    rusqlite::types::ValueRef::Text(value) => std::str::from_utf8(value).ok().and_then(DatabaseIdentity::parse),
                    _ => None,
                })
            },
        )
        .optional()?;
    Ok(match found {
        None => Ok(Standing::Absent),
        Some(Some(identity)) => Ok(Standing::Established(identity)),
        Some(None) => Err(Invalid),
    })
}

impl Write<'_> {
    /// Enrolls `proposed` in this transaction only where the database holds
    /// no identity: an established identity is never overwritten or
    /// regenerated, and an invalid one is refused (`Conflict`), so the
    /// transaction writes nothing else.
    pub fn enroll_identity(&self, proposed: DatabaseIdentity) -> Result<(), PersistenceError> {
        match read(self.conn)? {
            Ok(Standing::Absent) => {}
            Ok(Standing::Established(_)) => {
                return Err(PersistenceError::Conflict("the application database already holds a logical identity".to_owned()));
            }
            Err(Invalid) => {
                return Err(PersistenceError::Conflict(format!("{IDENTITY_KEY} is not a canonical identity")));
            }
        }
        let hex = proposed.hex();
        self.conn.execute("INSERT INTO app_meta (key, value) VALUES (?1, ?2)", [IDENTITY_KEY, hex.as_str()])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_are_canonical_random_and_validated() {
        let (a, b) = (DatabaseIdentity::generate().unwrap(), DatabaseIdentity::generate().unwrap());
        assert_ne!(a, b, "independently generated");
        assert_eq!(DatabaseIdentity::parse(a.hex().as_str()), Some(a));
        assert_eq!(a.hex().as_str().len(), 32);
        for text in ["", "0123456789abcdef0123456789abcde", "0123456789ABCDEF0123456789ABCDEF", "0123456789abcdef0123456789abcdeg", " 0123456789abcdef0123456789abcde", "0123456789abcdef0123456789abcdef0"] {
            assert_eq!(DatabaseIdentity::parse(text), None, "{text:?}");
        }
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)").unwrap();
        assert_eq!(read(&conn).unwrap(), Ok(Standing::Absent));
        for (value, expected) in [
            (rusqlite::types::Value::Text(a.hex().as_str().to_owned()), Ok(Standing::Established(a))),
            (rusqlite::types::Value::Text(a.hex().as_str().to_uppercase()), Err(Invalid)),
            (rusqlite::types::Value::Text(String::new()), Err(Invalid)),
            (rusqlite::types::Value::Blob(a.bytes().to_vec()), Err(Invalid)),
        ] {
            conn.execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, ?2)", rusqlite::params![IDENTITY_KEY, value]).unwrap();
            assert_eq!(read(&conn).unwrap(), expected);
        }
    }

    /// C2-R1-F02: every value other than the canonical text is invalid,
    /// never absent, whatever its storage class or length; the canonical
    /// text is read in either text encoding.
    #[test]
    fn every_stored_form_is_classified_by_its_representation() {
        use rusqlite::types::Value;
        let a = DatabaseIdentity::generate().unwrap();
        let canonical = a.hex().as_str().to_owned();
        for encoding in ["UTF-8", "UTF-16le"] {
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(&format!("PRAGMA encoding = '{encoding}'; CREATE TABLE app_meta (key TEXT PRIMARY KEY, value)")).unwrap();
            assert_eq!(read(&conn).unwrap(), Ok(Standing::Absent), "{encoding}");
            for (value, expected) in [
                (Value::Text(canonical.clone()), Ok(Standing::Established(a))),
                (Value::Null, Err(Invalid)),
                (Value::Integer(1), Err(Invalid)),
                (Value::Real(1.5), Err(Invalid)),
                (Value::Blob(canonical.clone().into_bytes()), Err(Invalid)),
                (Value::Text(format!("{canonical}0")), Err(Invalid)),
                (Value::Text(canonical.repeat(2)), Err(Invalid)),
                (Value::Text(canonical.repeat(3)), Err(Invalid)),
                (Value::Text("0".repeat(1 << 20)), Err(Invalid)),
                (Value::Blob(vec![b'0'; 1 << 20]), Err(Invalid)),
            ] {
                conn.execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, ?2)", rusqlite::params![IDENTITY_KEY, value]).unwrap();
                assert_eq!(read(&conn).unwrap(), expected, "{encoding}");
            }
        }
    }
}
