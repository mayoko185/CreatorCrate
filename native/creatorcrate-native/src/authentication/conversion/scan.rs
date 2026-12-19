//! The bounded pre-examination of the legacy files (A-D02 limitation B):
//! what the converted authority's computation term will be, established
//! from the sized files through one fixed buffer before either is
//! materialized, so that the full examination can be held in an allocation
//! that already carries the installed credential.
//!
//! Each file is read once from its start through the buffer, digested and
//! read as one JSON object, and accepted only as the full examination
//! accepts it: the enablement record exactly by [`layout::enablement_valid`],
//! the credential record by its two members, the username by
//! [`layout::username_valid`] and the encoded credential by [`Inspection`]
//! (the fields, parameters and decoded lengths of [`credentials::inspect`]).
//! Duplicate members are read as `JSON.parse` and the full examination read
//! them: the last one counts, whatever the earlier ones held.
//!
//! The reading is never looser than the full examination's
//! (`serde_json`): it validates every byte of syntax, UTF-8, escapes and
//! surrogate pairs, but refuses numbers whose magnitude might exceed an
//! `f64` and containers nested deeper than [`DEPTH`], where `serde_json`'s
//! own limits lie further out. A record it does not accept establishes
//! nothing, which leaves that examination as it was before this refinement
//! (held without the installed term): never a refusal the full examination
//! would not make. What it establishes is confirmed against the full
//! examination (the same bytes by digest, the same enablement and
//! computation term), and any disagreement stops the conversion.
//!
//! [`credentials::inspect`]: super::super::credentials::inspect

use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use super::super::allocation::installed_need;
use super::super::credentials::{Inspected, Inspection};
use super::super::layout;
use super::legacy::{Opened, Sized};
use super::{ConversionError, LegacyFile};

/// The one read buffer's bytes at most: an ordinary implementation buffer,
/// held inside the reservation the approved formula gives the bytes it can
/// hold at once ([`super::scan_bytes`]).
pub(super) const CHUNK: usize = 8_192;

/// The most containers open at once (the record's own included), well
/// within `serde_json`'s recursion limit of 127.
const DEPTH: u8 = 64;

/// The largest decimal exponent of a number's magnitude accepted: every
/// number below `10^308` is a finite `f64`.
const MAGNITUDE: u64 = 308;

/// What the pre-examination established from both files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Established {
    pub(super) enabled: bool,
    /// The converted authority's installed computation term (zero when
    /// disabled, or when no computation verifies the credential).
    pub(super) installed: u64,
    pub(super) enablement: [u8; 32],
    pub(super) credential: Option<[u8; 32]>,
}

/// Reads both sized files through one buffer of at most [`CHUNK`] bytes.
/// `None`: nothing established (a record the reading does not accept, or
/// one the full examination would not accept).
pub(super) fn scan(sized: &Sized) -> Result<Option<Established>, ConversionError> {
    let (enablement_bytes, credential_bytes) = sized.sizes();
    let length = usize::try_from(enablement_bytes.max(credential_bytes)).unwrap_or(CHUNK).clamp(1, CHUNK);
    let mut buffer = Zeroizing::new(vec![0u8; length]);

    let mut enablement_record = Record::new(&ENABLEMENT_MEMBERS, [Kind::Text(64), Kind::Text(64), Kind::Text(24), Kind::Text(0)]);
    let Some(enablement) = read(&sized.enablement, LegacyFile::Enablement, &mut buffer, &mut enablement_record)? else {
        return Ok(None);
    };
    let Some(enabled) = enablement_record.enablement() else {
        return Ok(None);
    };
    let (installed, credential) = match &sized.credential {
        None => (0, None),
        Some(opened) => {
            let mut record = Record::new(&CREDENTIAL_MEMBERS, [Kind::Text(64), Kind::Encoded, Kind::Text(0), Kind::Text(0)]);
            let Some(digest) = read(opened, LegacyFile::Credential, &mut buffer, &mut record)? else {
                return Ok(None);
            };
            let Some((inspected, encoded_len)) = record.credential() else {
                return Ok(None);
            };
            (if enabled { installed_need(inspected, encoded_len) } else { 0 }, Some(digest))
        }
    };
    Ok(Some(Established { enabled, installed, enablement, credential }))
}

/// Reads `opened` from its start into `record`, digesting it. `None` when
/// the record was not accepted.
fn read(opened: &Opened, which: LegacyFile, buffer: &mut [u8], record: &mut Record) -> Result<Option<[u8; 32]>, ConversionError> {
    let mut reader = Reader::default();
    let mut digest = Sha256::new();
    let complete = opened.stream(which, buffer, |bytes| {
        digest.update(bytes);
        bytes.iter().all(|&byte| reader.byte(byte, record))
    })?;
    Ok((complete && reader.finished()).then(|| digest.finalize().into()))
}

const ENABLEMENT_MEMBERS: [&str; 4] = ["csrfPepper", "sessionSecret", "updatedAt", "enabled"];
const CREDENTIAL_MEMBERS: [&str; 4] = ["username", "passwordHash", "", ""];

/// How a member's string value is kept.
#[derive(Clone, Copy)]
enum Kind {
    /// Up to this many bytes; a longer value is never one the record
    /// accepts.
    Text(usize),
    /// Inspected as an encoded credential, nothing of it kept.
    Encoded,
}

/// A member's last value.
enum Found {
    Absent,
    /// The kept bytes, and whether the value was longer than its bound.
    Text(Zeroizing<Vec<u8>>, bool),
    Encoded(Inspection),
    Bool(bool),
    Null,
    /// A number, an array or an object.
    Other,
}

/// One record's known members and their last values.
struct Record {
    names: &'static [&'static str; 4],
    kinds: [Kind; 4],
    found: [Found; 4],
    /// While a member's name is read: the names it may still be.
    matching: [bool; 4],
    name_length: usize,
    /// The member whose value is being read.
    current: usize,
}

impl Record {
    fn new(names: &'static [&'static str; 4], kinds: [Kind; 4]) -> Record {
        Record {
            names,
            kinds,
            found: [Found::Absent, Found::Absent, Found::Absent, Found::Absent],
            matching: [false; 4],
            name_length: 0,
            current: 0,
        }
    }

    fn name_begin(&mut self) {
        self.matching = (*self.names).map(|name| !name.is_empty());
        self.name_length = 0;
    }

    fn name_char(&mut self, c: char) {
        let at = self.name_length;
        for (matching, name) in self.matching.iter_mut().zip(self.names) {
            *matching &= c.is_ascii() && name.as_bytes().get(at) == Some(&(c as u8));
        }
        self.name_length = at.saturating_add(1);
    }

    /// The member just named; `false` for a name the record never accepts.
    fn name_end(&mut self) -> bool {
        let length = self.name_length;
        match self.matching.iter().zip(self.names).position(|(matching, name)| *matching && name.len() == length) {
            Some(member) => {
                self.current = member;
                true
            }
            None => false,
        }
    }

    fn text_begin(&mut self) {
        self.found[self.current] = match self.kinds[self.current] {
            Kind::Text(limit) => Found::Text(Zeroizing::new(Vec::with_capacity(limit)), false),
            Kind::Encoded => Found::Encoded(Inspection::default()),
        };
    }

    fn text_char(&mut self, c: char) {
        let limit = match self.kinds[self.current] {
            Kind::Text(limit) => limit,
            Kind::Encoded => 0,
        };
        match &mut self.found[self.current] {
            Found::Text(text, over) => {
                let mut bytes = [0u8; 4];
                let bytes = c.encode_utf8(&mut bytes).as_bytes();
                if *over || text.len() + bytes.len() > limit {
                    *over = true;
                } else {
                    text.extend_from_slice(bytes);
                }
            }
            Found::Encoded(inspection) => inspection.push(c),
            _ => unreachable!("a string value was begun"),
        }
    }

    fn value(&mut self, found: Found) {
        self.found[self.current] = found;
    }

    /// Whether authentication is enabled, for an enablement record the full
    /// examination accepts: its members as that record holds them, a number
    /// or container standing as a value that is neither a string nor a
    /// Boolean, which is all the validation distinguishes.
    fn enablement(&self) -> Option<bool> {
        let mut map = Map::new();
        for (name, found) in self.names.iter().zip(&self.found) {
            let value = match found {
                Found::Absent => continue,
                Found::Text(_, true) | Found::Encoded(_) => return None,
                Found::Text(text, false) => Value::String(String::from_utf8(text.to_vec()).ok()?),
                Found::Bool(value) => Value::Bool(*value),
                Found::Null => Value::Null,
                Found::Other => Value::Array(Vec::new()),
            };
            map.insert((*name).to_owned(), value);
        }
        layout::enablement_valid(&map).then(|| map.get("enabled") == Some(&Value::Bool(true)))
    }

    /// The inspected credential and its UTF-8 length, for a credential
    /// record the full examination accepts: exactly the two members, both
    /// strings.
    fn credential(&self) -> Option<(Inspected, usize)> {
        let [Found::Text(username, false), Found::Encoded(inspection), Found::Absent, Found::Absent] = &self.found else {
            return None;
        };
        let username = std::str::from_utf8(username).ok()?;
        let (inspected, length) = inspection.finish();
        // `password_hash_valid` accepts exactly what `inspect` reads as its
        // fields.
        (layout::username_valid(username) && inspected != Inspected::Invalid).then_some((inspected, length))
    }
}

/// What the reading expects next, outside a token.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Expect {
    /// The record's opening brace.
    #[default]
    Record,
    Value,
    /// After `[`: a value or `]`.
    ValueOrClose,
    Name,
    /// After `{`: a name or `}`.
    NameOrClose,
    Colon,
    /// After a value: `,` or the container's close.
    Next,
    /// After the record's close: nothing but whitespace.
    End,
}

/// The token being read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Token {
    #[default]
    None,
    Text {
        name: bool,
    },
    Literal {
        word: &'static [u8],
        at: usize,
    },
    Number(Number),
}

/// Where a number is: `-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Sign,
    Zero,
    Integer,
    Point,
    Fraction,
    Exponent,
    ExponentSign,
    ExponentDigits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Number {
    part: Part,
    /// Digits of a nonzero integer part.
    digits: u64,
    exponent: u64,
    negative_exponent: bool,
}

impl Number {
    fn start(byte: u8) -> Number {
        let part = match byte {
            b'-' => Part::Sign,
            b'0' => Part::Zero,
            _ => Part::Integer,
        };
        Number { part, digits: u64::from(part == Part::Integer), exponent: 0, negative_exponent: false }
    }

    /// Takes `byte` as part of the number; `false` where it is not.
    fn accept(&mut self, byte: u8) -> bool {
        let digit = byte.is_ascii_digit();
        self.part = match (self.part, byte) {
            (Part::Sign, b'0') => Part::Zero,
            (Part::Sign, _) | (Part::Integer, _) if digit => {
                self.digits = self.digits.saturating_add(1);
                Part::Integer
            }
            (Part::Zero | Part::Integer, b'.') => Part::Point,
            (Part::Zero | Part::Integer | Part::Fraction, b'e' | b'E') => Part::Exponent,
            (Part::Point | Part::Fraction, _) if digit => Part::Fraction,
            (Part::Exponent, b'+') => Part::ExponentSign,
            (Part::Exponent, b'-') => {
                self.negative_exponent = true;
                Part::ExponentSign
            }
            (Part::Exponent | Part::ExponentSign | Part::ExponentDigits, _) if digit => {
                self.exponent = self.exponent.saturating_mul(10).saturating_add(u64::from(byte - b'0'));
                Part::ExponentDigits
            }
            _ => return false,
        };
        true
    }

    /// A complete number whose magnitude is below `10^MAGNITUDE`: below
    /// `10^(digits + exponent)`, or `10^(digits - exponent)` for a negative
    /// exponent. A negative exponent lowers the bound but never removes it:
    /// `serde_json` refuses any number whose value is not a finite `f64`
    /// (an integer part of 351 digits stays out of range after `e-1`), and
    /// it reads an underflowing one as zero.
    fn complete(&self) -> bool {
        let magnitude =
            if self.negative_exponent { self.digits.saturating_sub(self.exponent) } else { self.digits.saturating_add(self.exponent) };
        matches!(self.part, Part::Zero | Part::Integer | Part::Fraction | Part::ExponentDigits) && magnitude <= MAGNITUDE
    }
}

/// A string's escape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Escape {
    #[default]
    None,
    Backslash,
    Unicode {
        digits: u8,
        unit: u16,
    },
}

/// The streaming reading of one record: its syntax, UTF-8, escapes and
/// surrogate pairs throughout, each decoded character of the record's own
/// member names and string values handed to the record.
#[derive(Default)]
struct Reader {
    expect: Expect,
    token: Token,
    /// Open containers: bit `i` is set when the one at depth `i + 1` is an
    /// object. The record itself is at depth 1.
    objects: u64,
    depth: u8,
    escape: Escape,
    /// A high surrogate escape awaiting its low surrogate escape.
    high: Option<u16>,
    /// The code point being decoded from UTF-8, its bytes still needed and
    /// the least value its length may encode.
    point: u32,
    needed: u8,
    least: u32,
}

const WHITESPACE: [u8; 4] = [b' ', b'\t', b'\n', b'\r'];

impl Reader {
    /// Takes one byte; `false` once the record is not accepted.
    fn byte(&mut self, byte: u8, record: &mut Record) -> bool {
        match self.token {
            Token::Text { .. } => return self.string_byte(byte, record),
            Token::Literal { word, at } => {
                if word.get(at) != Some(&byte) {
                    return false;
                }
                if at + 1 < word.len() {
                    self.token = Token::Literal { word, at: at + 1 };
                    return true;
                }
                self.token = Token::None;
                if self.depth == 1 {
                    record.value(match word {
                        b"true" => Found::Bool(true),
                        b"false" => Found::Bool(false),
                        _ => Found::Null,
                    });
                }
                self.expect = Expect::Next;
                return true;
            }
            Token::Number(mut number) => {
                if number.accept(byte) {
                    self.token = Token::Number(number);
                    return true;
                }
                if !number.complete() {
                    return false;
                }
                self.token = Token::None;
                if self.depth == 1 {
                    record.value(Found::Other);
                }
                self.expect = Expect::Next;
            }
            Token::None => {}
        }
        self.structural(byte, record)
    }

    fn in_object(&self) -> bool {
        self.depth > 0 && self.objects & (1 << (self.depth - 1)) != 0
    }

    fn structural(&mut self, byte: u8, record: &mut Record) -> bool {
        if WHITESPACE.contains(&byte) {
            return true;
        }
        match (self.expect, byte) {
            (Expect::Record, b'{') => self.open(true),
            (Expect::Value | Expect::ValueOrClose, b'"') => {
                if self.depth == 1 {
                    record.text_begin();
                }
                self.token = Token::Text { name: false };
                true
            }
            (Expect::Value | Expect::ValueOrClose, b't' | b'f' | b'n') => {
                let word: &'static [u8] = match byte {
                    b't' => b"true",
                    b'f' => b"false",
                    _ => b"null",
                };
                self.token = Token::Literal { word, at: 1 };
                true
            }
            (Expect::Value | Expect::ValueOrClose, b'-' | b'0'..=b'9') => {
                self.token = Token::Number(Number::start(byte));
                true
            }
            (Expect::Value | Expect::ValueOrClose, b'[' | b'{') => {
                if self.depth == 1 {
                    record.value(Found::Other);
                }
                self.open(byte == b'{')
            }
            (Expect::ValueOrClose, b']') => self.close(),
            (Expect::Name | Expect::NameOrClose, b'"') => {
                if self.depth == 1 {
                    record.name_begin();
                }
                self.token = Token::Text { name: true };
                true
            }
            (Expect::NameOrClose, b'}') => self.close(),
            (Expect::Colon, b':') => {
                self.expect = Expect::Value;
                true
            }
            (Expect::Next, b',') => {
                self.expect = if self.in_object() { Expect::Name } else { Expect::Value };
                true
            }
            (Expect::Next, b'}') if self.in_object() => self.close(),
            (Expect::Next, b']') if !self.in_object() => self.close(),
            _ => false,
        }
    }

    fn open(&mut self, object: bool) -> bool {
        if self.depth >= DEPTH {
            return false;
        }
        if object {
            self.objects |= 1 << self.depth;
        } else {
            self.objects &= !(1 << self.depth);
        }
        self.depth += 1;
        self.expect = if object { Expect::NameOrClose } else { Expect::ValueOrClose };
        true
    }

    fn close(&mut self) -> bool {
        self.depth -= 1;
        self.expect = if self.depth == 0 { Expect::End } else { Expect::Next };
        true
    }

    /// One byte inside a name or a string value.
    fn string_byte(&mut self, byte: u8, record: &mut Record) -> bool {
        if self.needed > 0 {
            if byte & 0xC0 != 0x80 {
                return false;
            }
            self.point = (self.point << 6) | u32::from(byte & 0x3F);
            self.needed -= 1;
            if self.needed > 0 {
                return true;
            }
            // Overlong forms, surrogates and values beyond U+10FFFF.
            return match char::from_u32(self.point).filter(|_| self.point >= self.least) {
                Some(c) => self.char(c, record),
                None => false,
            };
        }
        match self.escape {
            Escape::Backslash => {
                let c = match byte {
                    b'"' => '"',
                    b'\\' => '\\',
                    b'/' => '/',
                    b'b' => '\u{8}',
                    b'f' => '\u{c}',
                    b'n' => '\n',
                    b'r' => '\r',
                    b't' => '\t',
                    b'u' => {
                        self.escape = Escape::Unicode { digits: 0, unit: 0 };
                        return true;
                    }
                    _ => return false,
                };
                self.escape = Escape::None;
                return self.char(c, record);
            }
            Escape::Unicode { digits, unit } => {
                let Some(digit) = char::from(byte).to_digit(16) else {
                    return false;
                };
                let unit = (unit << 4) | digit as u16;
                if digits < 3 {
                    self.escape = Escape::Unicode { digits: digits + 1, unit };
                    return true;
                }
                self.escape = Escape::None;
                return self.unit(unit, record);
            }
            Escape::None => {}
        }
        // A high surrogate escape must be followed at once by its low one.
        if self.high.is_some() && byte != b'\\' {
            return false;
        }
        match byte {
            b'\\' => {
                self.escape = Escape::Backslash;
                true
            }
            b'"' => self.string_end(record),
            0x00..=0x1F => false,
            0x20..=0x7F => self.char(char::from(byte), record),
            0xC2..=0xDF => self.begin(u32::from(byte & 0x1F), 1, 0x80),
            0xE0..=0xEF => self.begin(u32::from(byte & 0x0F), 2, 0x800),
            0xF0..=0xF4 => self.begin(u32::from(byte & 0x07), 3, 0x1_0000),
            _ => false,
        }
    }

    fn begin(&mut self, point: u32, needed: u8, least: u32) -> bool {
        (self.point, self.needed, self.least) = (point, needed, least);
        true
    }

    /// One UTF-16 unit from a `\u` escape.
    fn unit(&mut self, unit: u16, record: &mut Record) -> bool {
        match (self.high.take(), unit) {
            (None, 0xD800..=0xDBFF) => {
                self.high = Some(unit);
                true
            }
            (Some(high), 0xDC00..=0xDFFF) => {
                let point = 0x1_0000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(unit) - 0xDC00);
                char::from_u32(point).is_some_and(|c| self.char(c, record))
            }
            // A lone surrogate of either kind.
            (None, 0xDC00..=0xDFFF) | (Some(_), _) => false,
            (None, _) => char::from_u32(u32::from(unit)).is_some_and(|c| self.char(c, record)),
        }
    }

    fn char(&mut self, c: char, record: &mut Record) -> bool {
        if self.high.is_some() {
            return false;
        }
        if self.depth == 1 {
            match self.token {
                Token::Text { name: true } => record.name_char(c),
                _ => record.text_char(c),
            }
        }
        true
    }

    fn string_end(&mut self, record: &mut Record) -> bool {
        let Token::Text { name } = self.token else { unreachable!("inside a string") };
        self.token = Token::None;
        if name {
            self.expect = Expect::Colon;
            self.depth != 1 || record.name_end()
        } else {
            self.expect = Expect::Next;
            true
        }
    }

    /// Whether exactly one record was read, and nothing after it.
    fn finished(&self) -> bool {
        self.expect == Expect::End && self.token == Token::None
    }
}
