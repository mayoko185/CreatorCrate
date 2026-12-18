//! The standalone initializer's failure report: one JSON line of at most
//! [`REPORT_BYTES`] bytes with its newline, whatever the error holds. The
//! texts it carries are bounded as they are written, by their JSON-escaped
//! size, so no failure text (a SQLite message, a file path, a migration
//! filename) is ever held or emitted beyond its share.

use std::fmt::{self, Write as _};

use serde_json::{json, Value};

use super::InitializeError;

/// One report line, newline included: within `PIPE_BUF`, so a reader of
/// the initializer's pipe receives it in one write.
pub const REPORT_BYTES: usize = 4096;
/// The escaped bytes of the detail text: room for every required filename
/// of an incomplete inventory.
const DETAIL_BYTES: usize = 3072;
/// The escaped bytes of a migration filename (a Linux filename is at most
/// 255 bytes).
const NAME_BYTES: usize = 256;
/// Marks a text cut at its bound.
const CUT: &str = "...";

/// The failure report line, without its newline.
pub fn failure_line(error: &InitializeError) -> String {
    let mut report = json!({ "initialized": false, "stage": error.stage() });
    let mut cut = false;
    match error {
        InitializeError::Migration { filename, .. } => {
            report["migration"] = json!(bounded(NAME_BYTES, format_args!("{filename}"), &mut cut));
        }
        InitializeError::Incomplete { missing, .. } => {
            report["migration"] = json!(missing.first());
            report["missing_count"] = json!(missing.len());
        }
        _ => {}
    }
    if let Some(sqlite) = error.sqlite() {
        report["sqlite"] = sqlite_fields(sqlite);
    }
    report["detail"] = json!(bounded(DETAIL_BYTES, format_args!("{error}"), &mut cut));
    if cut {
        report["truncated"] = json!(true);
    }
    let line = report.to_string();
    if line.len() < REPORT_BYTES {
        return line;
    }
    // Unreachable while the bounds above leave room for the fixed fields;
    // kept so the line bound never depends on that arithmetic alone.
    json!({
        "initialized": false,
        "stage": error.stage(),
        "detail": "the failure report exceeded its bound",
        "truncated": true,
    })
    .to_string()
}

/// The extended result code, and the input offset where SQLite gave one.
fn sqlite_fields(error: &rusqlite::Error) -> Value {
    match error {
        rusqlite::Error::SqlInputError { error, offset, .. } => {
            json!({ "code": error.extended_code, "offset": offset })
        }
        rusqlite::Error::SqliteFailure(error, _) => json!({ "code": error.extended_code }),
        _ => json!({}),
    }
}

/// `text` within `limit` JSON-escaped bytes, cut at a character boundary
/// and marked with [`CUT`] when it does not fit; `cut` records that.
fn bounded(limit: usize, text: fmt::Arguments<'_>, cut: &mut bool) -> String {
    let mut within = Within { text: String::new(), escaped: 0, mark: 0, limit };
    if within.write_fmt(text).is_err() {
        within.text.truncate(within.mark);
        within.text.push_str(CUT);
        *cut = true;
    }
    within.text
}

/// Accepts text while its escaped size stays within `limit`, remembering
/// in `mark` the longest prefix that still leaves room for [`CUT`]; refuses
/// the first character past `limit`, which stops the formatting.
struct Within {
    text: String,
    escaped: usize,
    mark: usize,
    limit: usize,
}

impl fmt::Write for Within {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        for c in part.chars() {
            let size = escaped(c);
            if self.escaped + size > self.limit {
                return Err(fmt::Error);
            }
            self.text.push(c);
            self.escaped += size;
            if self.escaped + CUT.len() <= self.limit {
                self.mark = self.text.len();
            }
        }
        Ok(())
    }
}

/// The bytes serde_json writes for `c` inside a string.
fn escaped(c: char) -> usize {
    match c {
        '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
        c if u32::from(c) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_texts_count_escapes_and_cut_on_character_boundaries() {
        for unit in ["a", "é", "€", "😀", "\"", "\\", "\n", "\u{1}", "a\u{1}é😀\"\\"] {
            for limit in [CUT.len(), 7, 64, 65, 66, 67] {
                let text = unit.repeat(200);
                let mut cut = false;
                let bounded = bounded(limit, format_args!("{text}"), &mut cut);
                let serialized = json!(bounded).to_string();
                assert!(cut, "{unit:?} {limit}");
                assert!(serialized.len() - 2 <= limit, "{unit:?} {limit}: {}", serialized.len());
                assert!(bounded.ends_with(CUT));
                assert!(text.starts_with(&bounded[..bounded.len() - CUT.len()]));
            }
            let mut cut = false;
            let whole = bounded(4096, format_args!("{unit}"), &mut cut);
            assert_eq!((whole.as_str(), cut), (unit, false));
        }
        // A text that fits exactly is never cut.
        let mut cut = false;
        assert_eq!(bounded(4, format_args!("\"\""), &mut cut), "\"\"");
        assert!(!cut);
    }
}
