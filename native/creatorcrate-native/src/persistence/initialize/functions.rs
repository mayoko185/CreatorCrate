//! The application-defined SQL functions: `cc_js_lower`, which the
//! application's own connections register too (`src/db.js`), and
//! `is_project_option_catalogue_v1_valid`, which only migration 034 calls
//! and only the initializer registers ([`super::catalogue`]). Both give the
//! results of their JavaScript definitions for the values better-sqlite3
//! delivers to them, returned to SQLite as better-sqlite3 returns those
//! results.
//!
//! **Values.** better-sqlite3 passes NULL as `null`, INTEGER and REAL as a
//! JavaScript number (an INTEGER converted to the nearest double), TEXT as a
//! string decoded from UTF-8 with U+FFFD for each ill-formed subsequence,
//! and BLOB as a `Buffer`, which `String()` decodes the same way
//! ([`String::from_utf8_lossy`] substitutes by the same maximal-subpart
//! rule). A JavaScript string returns as TEXT and a number as REAL.
//!
//! **Lower case.** JavaScript's `toLowerCase`, and `toLocaleLowerCase` for
//! `en-US`, which has no tailoring, is the Unicode default full lowercase
//! mapping with the Final_Sigma context, which [`str::to_lowercase`]
//! implements. The two runtimes agree only as far as their Unicode data
//! agrees; the differential qualification compares every code point.

use rusqlite::Connection;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::ValueRef;

use super::catalogue;

pub const JS_LOWER: &str = "cc_js_lower";
pub const CATALOGUE_V1_VALID: &str = "is_project_option_catalogue_v1_valid";

const FLAGS: FunctionFlags = FunctionFlags::SQLITE_UTF8.union(FunctionFlags::SQLITE_DETERMINISTIC);

/// Registers `cc_js_lower` alone, for the connections the application's own
/// catalogue is read through.
pub fn register_lower(conn: &Connection) -> rusqlite::Result<()> {
    conn.create_scalar_function(JS_LOWER, 1, FLAGS, |ctx| Ok(js_lower(ctx.get_raw(0))))
}

/// Registers both functions on `conn`: one argument each, deterministic,
/// and not direct-only, as the application registers them, so an index or
/// trigger expression may call them.
pub fn register(conn: &Connection) -> rusqlite::Result<()> {
    register_lower(conn)?;
    conn.create_scalar_function(CATALOGUE_V1_VALID, 1, FLAGS, |ctx| {
        Ok(catalogue_v1_valid(ctx.get_raw(0)))
    })
}

/// `value === null || value === undefined ? null : String(value).toLowerCase()`.
fn js_lower(value: ValueRef<'_>) -> Option<String> {
    let text = match value {
        ValueRef::Null => return None,
        // A deliberate rounding conversion: better-sqlite3 delivers an
        // INTEGER as the nearest double unless safe integers are enabled.
        ValueRef::Integer(n) => number_to_string(n as f64),
        ValueRef::Real(x) => number_to_string(x),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => String::from_utf8_lossy(bytes).into_owned(),
    };
    Some(text.to_lowercase())
}

/// Whether a value is a valid serialized catalogue ([`catalogue`]): 1.0 or
/// 0.0, REAL as better-sqlite3 returns every number. Only TEXT is a string.
fn catalogue_v1_valid(value: ValueRef<'_>) -> f64 {
    match value {
        ValueRef::Text(bytes) if catalogue::serialized_valid(&String::from_utf8_lossy(bytes)) => 1.0,
        _ => 0.0,
    }
}

/// ECMAScript `Number::toString(x)` in radix 10, from the shortest digits
/// that round-trip to `x`, which Rust's exponential formatting yields.
pub fn number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_owned();
    }
    if x == 0.0 {
        return "0".to_owned();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.to_owned();
    }
    if x < 0.0 {
        return format!("-{}", number_to_string(-x));
    }
    let scientific = format!("{x:e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("exponential formatting carries an exponent");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i64;
    let n = exponent.parse::<i64>().expect("a decimal exponent") + 1;
    if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        let (whole, fraction) = digits.split_at(n as usize);
        format!("{whole}.{fraction}")
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let sign = if e < 0 { '-' } else { '+' };
        let (first, rest) = digits.split_at(1);
        if rest.is_empty() {
            format!("{first}e{sign}{}", e.abs())
        } else {
            format!("{first}.{rest}e{sign}{}", e.abs())
        }
    }
}

/// JavaScript `toLowerCase` of a string of UTF-16 code units, which may hold
/// unpaired surrogates (a JSON `\u` escape can produce one). An unpaired
/// surrogate maps to itself and, being neither cased nor case-ignorable,
/// ends any Final_Sigma context, so the well-formed runs between them are
/// lowercased independently.
pub fn lower_utf16(units: &[u16]) -> Vec<u16> {
    let mut lowered = Vec::with_capacity(units.len());
    let mut run = String::new();
    for decoded in char::decode_utf16(units.iter().copied()) {
        match decoded {
            Ok(c) => run.push(c),
            Err(unpaired) => {
                lowered.extend(run.to_lowercase().encode_utf16());
                run.clear();
                lowered.push(unpaired.unpaired_surrogate());
            }
        }
    }
    lowered.extend(run.to_lowercase().encode_utf16());
    lowered
}
