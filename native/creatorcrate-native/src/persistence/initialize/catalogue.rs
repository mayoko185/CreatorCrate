//! The validator migration 034 applies to the persisted Status catalogue: a
//! serialized document is valid exactly when JavaScript parses it and
//! `isProjectOptionCatalogueV1DocumentValid`
//! (`src/services/project-option-catalogue-v1.js`) accepts the result.
//!
//! The text is parsed as `JSON.parse` parses it: the same grammar, strings
//! as UTF-16 code units (a `\u` escape may leave an unpaired surrogate),
//! numbers rounded to the nearest double, and a repeated object key keeping
//! its last value. Parsing is iterative and the parsed values live in one
//! flat list, so neither parsing nor dropping a deeply nested document
//! recurses (`JSON.parse` has no depth limit either).
//!
//! The document is then judged as the JavaScript function judges it. Its
//! result depends only on whether every check passes: a check that throws
//! inside it is caught and is a refusal as well. `COLOR_PATTERN.test` is
//! applied to the color without a type check, so it tests `String(color)`:
//! a string, or an array of exactly one element whose own string matches
//! (an array joins its elements with commas, which the pattern excludes;
//! every other value's string starts with something other than `#`).
//!
//! **Known divergence.** V8 converts a nested array recursively and throws
//! `RangeError` once its stack is exhausted, so a color nested in thousands
//! of single-element arrays is refused by the application at a depth that
//! depends on its stack use; here such a color is judged by its content.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use super::functions::lower_utf16;
use crate::persistence::category::management::js_trim;

const VERSION: f64 = 1.0;
const NAME_MAX: usize = 100;
const RESERVED_VALUES: [&str; 1] = ["all"];

enum Value {
    Null,
    Boolean,
    Number(f64),
    String(Vec<u16>),
    Array(Vec<usize>),
    /// Members with distinct keys, in first-occurrence order.
    Object(Vec<(Vec<u16>, usize)>),
}

struct Document {
    values: Vec<Value>,
    root: usize,
}

impl Document {
    fn value(&self, id: usize) -> &Value {
        &self.values[id]
    }

    fn member(&self, members: &[(Vec<u16>, usize)], key: &str) -> Option<&Value> {
        members
            .iter()
            .find(|(name, _)| name.iter().copied().eq(key.encode_utf16()))
            .map(|(_, id)| self.value(*id))
    }
}

/// An object under construction: its members, the position of each key,
/// and the key whose value is being parsed.
#[derive(Default)]
struct Members {
    list: Vec<(Vec<u16>, usize)>,
    positions: HashMap<Vec<u16>, usize>,
    key: Vec<u16>,
}

impl Members {
    fn insert(&mut self, value: usize) {
        let key = std::mem::take(&mut self.key);
        match self.positions.entry(key) {
            Entry::Occupied(at) => self.list[*at.get()].1 = value,
            Entry::Vacant(slot) => {
                self.list.push((slot.key().clone(), value));
                slot.insert(self.list.len() - 1);
            }
        }
    }
}

enum Frame {
    Array(Vec<usize>),
    Object(Members),
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
    values: Vec<Value>,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        if found {
            self.at += 1;
        }
        found
    }

    fn literal(&mut self, word: &str, value: Value) -> Option<Value> {
        self.text[self.at..].starts_with(word).then(|| {
            self.at += word.len();
            value
        })
    }

    fn push(&mut self, value: Value) -> usize {
        self.values.push(value);
        self.values.len() - 1
    }

    /// A string at the current position, as UTF-16 code units.
    fn string(&mut self) -> Option<Vec<u16>> {
        if !self.eat(b'"') {
            return None;
        }
        let mut units = Vec::new();
        loop {
            let byte = self.peek()?;
            match byte {
                b'"' => {
                    self.at += 1;
                    return Some(units);
                }
                b'\\' => {
                    self.at += 1;
                    let escape = self.peek()?;
                    self.at += 1;
                    units.push(match escape {
                        b'"' => 0x22,
                        b'\\' => 0x5C,
                        b'/' => 0x2F,
                        b'b' => 0x08,
                        b'f' => 0x0C,
                        b'n' => 0x0A,
                        b'r' => 0x0D,
                        b't' => 0x09,
                        b'u' => {
                            let hex = self.text.get(self.at..self.at + 4)?;
                            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                                return None;
                            }
                            self.at += 4;
                            u16::from_str_radix(hex, 16).ok()?
                        }
                        _ => return None,
                    });
                }
                0x00..=0x1F => return None,
                _ => {
                    let c = self.text[self.at..].chars().next()?;
                    self.at += c.len_utf8();
                    let mut buffer = [0u16; 2];
                    units.extend_from_slice(c.encode_utf16(&mut buffer));
                }
            }
        }
    }

    /// A number at the current position: the JSON grammar, then the nearest
    /// double (Rust's parsing rounds correctly, as JavaScript's does).
    fn number(&mut self) -> Option<f64> {
        let start = self.at;
        self.eat(b'-');
        let digits = |parser: &mut Self| {
            let from = parser.at;
            while parser.peek().is_some_and(|b| b.is_ascii_digit()) {
                parser.at += 1;
            }
            parser.at - from
        };
        if self.eat(b'0') {
        } else if self.peek().is_some_and(|b| b.is_ascii_digit()) {
            digits(self);
        } else {
            return None;
        }
        if self.eat(b'.') && digits(self) == 0 {
            return None;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if !self.eat(b'+') {
                self.eat(b'-');
            }
            if digits(self) == 0 {
                return None;
            }
        }
        self.text[start..self.at].parse().ok()
    }
}

/// `JSON.parse(text)`, or `None` where it throws.
fn parse(text: &str) -> Option<Document> {
    let mut parser = Parser { text, at: 0, values: Vec::new() };
    let mut stack: Vec<Frame> = Vec::new();
    'value: loop {
        parser.skip_whitespace();
        let value = match parser.peek()? {
            b'{' => {
                parser.at += 1;
                parser.skip_whitespace();
                if parser.eat(b'}') {
                    Value::Object(Vec::new())
                } else {
                    let key = parser.string()?;
                    parser.skip_whitespace();
                    if !parser.eat(b':') {
                        return None;
                    }
                    stack.push(Frame::Object(Members { key, ..Members::default() }));
                    continue 'value;
                }
            }
            b'[' => {
                parser.at += 1;
                parser.skip_whitespace();
                if parser.eat(b']') {
                    Value::Array(Vec::new())
                } else {
                    stack.push(Frame::Array(Vec::new()));
                    continue 'value;
                }
            }
            b'"' => Value::String(parser.string()?),
            b't' => parser.literal("true", Value::Boolean)?,
            b'f' => parser.literal("false", Value::Boolean)?,
            b'n' => parser.literal("null", Value::Null)?,
            b'-' | b'0'..=b'9' => Value::Number(parser.number()?),
            _ => return None,
        };
        let mut id = parser.push(value);
        // Attach the completed value to its container, closing every
        // container the value completes.
        loop {
            parser.skip_whitespace();
            match stack.last_mut() {
                None => {
                    return (parser.at == text.len()).then_some(Document {
                        values: parser.values,
                        root: id,
                    });
                }
                Some(Frame::Array(items)) => {
                    items.push(id);
                    if parser.eat(b',') {
                        continue 'value;
                    }
                    if !parser.eat(b']') {
                        return None;
                    }
                    let Some(Frame::Array(items)) = stack.pop() else {
                        unreachable!("the frame just examined")
                    };
                    id = parser.push(Value::Array(items));
                }
                Some(Frame::Object(members)) => {
                    members.insert(id);
                    if parser.eat(b',') {
                        parser.skip_whitespace();
                        members.key = parser.string()?;
                        parser.skip_whitespace();
                        if !parser.eat(b':') {
                            return None;
                        }
                        continue 'value;
                    }
                    if !parser.eat(b'}') {
                        return None;
                    }
                    let Some(Frame::Object(members)) = stack.pop() else {
                        unreachable!("the frame just examined")
                    };
                    id = parser.push(Value::Object(members.list));
                }
            }
        }
    }
}

/// `/^[a-z0-9]+(?:-[a-z0-9]+)*$/`.
fn value_pattern(units: &[u16]) -> bool {
    !units.is_empty()
        && units.split(|&u| u == u16::from(b'-')).all(|segment| {
            !segment.is_empty()
                && segment
                    .iter()
                    .all(|&u| matches!(u, 0x30..=0x39 | 0x61..=0x7A))
        })
}

/// Whether `String.prototype.trim` removes the code unit. Every ECMAScript
/// white space and line terminator is a single BMP code unit.
fn trimmed_unit(unit: u16) -> bool {
    char::from_u32(u32::from(unit)).is_some_and(|c| {
        let mut buffer = [0u8; 4];
        js_trim(c.encode_utf8(&mut buffer)).is_empty()
    })
}

/// `COLOR_PATTERN.test(color)`, `/^#[0-9A-F]{6}$/` against `String(color)`.
fn color_matches(document: &Document, mut id: usize) -> bool {
    loop {
        match document.value(id) {
            Value::String(units) => {
                return units.len() == 7
                    && units[0] == u16::from(b'#')
                    && units[1..]
                        .iter()
                        .all(|&u| matches!(u, 0x30..=0x39 | 0x41..=0x46));
            }
            Value::Array(items) if items.len() == 1 => id = items[0],
            _ => return false,
        }
    }
}

/// Whether `serialized` is a valid catalogue document.
pub fn serialized_valid(serialized: &str) -> bool {
    parse(serialized).is_some_and(|document| document_valid(&document))
}

/// `isProjectOptionCatalogueV1DocumentValid(document)`.
fn document_valid(document: &Document) -> bool {
    let Value::Object(members) = document.value(document.root) else {
        return false;
    };
    if !matches!(document.member(members, "version"), Some(Value::Number(n)) if *n == VERSION) {
        return false;
    }
    let Some(Value::Array(entries)) = document.member(members, "entries") else {
        return false;
    };
    let mut values: std::collections::HashSet<&[u16]> = std::collections::HashSet::new();
    let mut labels: std::collections::HashSet<Vec<u16>> = std::collections::HashSet::new();
    for &entry in entries {
        let Value::Object(members) = document.value(entry) else {
            return false;
        };
        if members.len() != 3 {
            return false;
        }
        let (Some(Value::String(value)), Some(Value::String(label)), Some(color)) = (
            document.member(members, "value"),
            document.member(members, "label"),
            members
                .iter()
                .find(|(name, _)| name.iter().copied().eq("color".encode_utf16()))
                .map(|(_, id)| *id),
        ) else {
            return false;
        };
        if !value_pattern(value)
            || RESERVED_VALUES
                .iter()
                .any(|reserved| value.iter().copied().eq(reserved.encode_utf16()))
            || label.is_empty()
            || label.len() > NAME_MAX
            || trimmed_unit(label[0])
            || trimmed_unit(label[label.len() - 1])
            || !color_matches(document, color)
            || !values.insert(value.as_slice())
            || !labels.insert(lower_utf16(label))
        {
            return false;
        }
    }
    true
}
