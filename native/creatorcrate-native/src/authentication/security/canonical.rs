//! The JavaScript text forms the outgoing derivations depend on, reproduced
//! exactly: `JSON.stringify` of a string (Page deletion Undo messages) and
//! the creation-ticket payload check, which accepts a payload only if
//! `JSON.parse` succeeds and `JSON.stringify` of the result reproduces the
//! same bytes (`decodeTicketPayload`).
//!
//! The payload check never builds a value tree: it walks the text once and
//! decides whether it is exactly what `JSON.stringify` would emit for what
//! `JSON.parse` reads from it. That is the case only for text with no
//! whitespace, numbers in ECMAScript `Number::toString` form, strings with
//! exactly the escapes `JSON.stringify` writes (the short escapes, lowercase
//! `\u00XX` for other controls, lowercase `\uDXXX` for an unpaired
//! surrogate), and objects without repeated keys whose array-index keys come
//! first in ascending order (the property order of a parsed object). Input
//! that is not valid UTF-8 can never reproduce itself (`toString('utf8')`
//! substitutes U+FFFD).

/// Writes `JSON.stringify(text)` to `out`. A Rust string holds no unpaired
/// surrogate, so only the short escapes and `\u00XX` occur.
pub(super) fn json_string(text: &str, out: &mut impl FnMut(&[u8])) {
    out(b"\"");
    let bytes = text.as_bytes();
    let mut plain = 0;
    for (i, &byte) in bytes.iter().enumerate() {
        let short: &[u8] = match byte {
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            0x08 => b"\\b",
            0x0C => b"\\f",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\t' => b"\\t",
            0x00..=0x1F => b"",
            _ => continue,
        };
        out(&bytes[plain..i]);
        if short.is_empty() {
            const DIGITS: &[u8; 16] = b"0123456789abcdef";
            out(&[b'\\', b'u', b'0', b'0', DIGITS[usize::from(byte >> 4)], DIGITS[usize::from(byte & 0x0F)]]);
        } else {
            out(short);
        }
        plain = i + 1;
    }
    out(&bytes[plain..]);
    out(b"\"");
}

/// Writes a safe integer as `JSON.stringify` and `String` do: its decimal
/// digits, with a leading `-` when negative.
pub(super) fn decimal(value: i64, out: &mut impl FnMut(&[u8])) {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    let mut rest = value.unsigned_abs();
    loop {
        at -= 1;
        digits[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if value < 0 {
        out(b"-");
    }
    out(&digits[at..]);
}

/// The claims of a canonical version-1 ticket payload, borrowed from it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Claims<'p> {
    pub(super) installation: &'p str,
    pub(super) generation: &'p str,
    pub(super) operation: &'p str,
    pub(super) operation_type: &'p str,
    pub(super) target_scope: &'p str,
    pub(super) deadline: i64,
}

/// What `decodeTicketPayload` and the claim checks of `verifyTicket` make
/// of a payload, in their order.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decoded<'p> {
    /// Not a canonical seven-element JSON array, or its claims are invalid.
    Malformed,
    /// Canonical, but its version is not the number 1.
    UnsupportedVersion,
    Claims(Claims<'p>),
}

pub(super) const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const TICKET_FIELDS: usize = 7;
/// The largest array index of a JavaScript object property (2^32 - 2).
const MAX_ARRAY_INDEX: u64 = 4_294_967_294;

pub(super) fn ticket_claims(payload: &[u8]) -> Decoded<'_> {
    let Ok(text) = std::str::from_utf8(payload) else { return Decoded::Malformed };
    let Some(elements) = canonical_array(text) else { return Decoded::Malformed };
    if elements[0] != "1" {
        return Decoded::UnsupportedVersion;
    }
    fn unquoted(raw: &str) -> Option<&str> {
        raw.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
    }
    fn hex32(raw: &str) -> Option<&str> {
        unquoted(raw).filter(|s| lower_hex(s, 32))
    }
    let (Some(installation), Some(generation), Some(operation)) = (hex32(elements[1]), hex32(elements[2]), hex32(elements[3])) else {
        return Decoded::Malformed;
    };
    let (Some(operation_type), Some(target_scope)) =
        (unquoted(elements[4]).filter(|s| operation_type(s)), unquoted(elements[5]).filter(|s| target_scope(s)))
    else {
        return Decoded::Malformed;
    };
    let Some(deadline) = positive_safe_integer(elements[6]) else { return Decoded::Malformed };
    Decoded::Claims(Claims { installation, generation, operation, operation_type, target_scope, deadline })
}

/// `Number.isSafeInteger(d) && d >= 1` for a canonical number's text: plain
/// digits (every integer below 10^21 is written so).
fn positive_safe_integer(raw: &str) -> Option<i64> {
    let digits = raw.as_bytes();
    if digits.is_empty() || digits.len() > 16 || digits[0] == b'0' || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    raw.parse::<i64>().ok().filter(|value| *value <= MAX_SAFE_INTEGER)
}

pub(super) fn lower_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `/^[a-z][a-z0-9._-]{0,63}$/` (`isCreationOperationType`).
pub(super) fn operation_type(text: &str) -> bool {
    let b = text.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..].iter().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

/// `/^[a-z0-9][a-z0-9:._/-]{0,199}$/` (`isCreationTargetScope`).
pub(super) fn target_scope(text: &str) -> bool {
    let b = text.as_bytes();
    (1..=200).contains(&b.len())
        && matches!(b[0], b'a'..=b'z' | b'0'..=b'9')
        && b[1..].iter().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b':' | b'.' | b'_' | b'/' | b'-'))
}

/// The raw text of the seven elements of `text` if it is exactly what
/// `JSON.stringify(JSON.parse(text))` produces and an array of seven.
fn canonical_array(text: &str) -> Option<[&str; TICKET_FIELDS]> {
    let mut parser = Parser { text, at: 0 };
    let mut elements = [""; TICKET_FIELDS];
    parser.byte(b'[')?;
    for (index, element) in elements.iter_mut().enumerate() {
        if index > 0 {
            parser.byte(b',')?;
        }
        let start = parser.at;
        parser.value()?;
        *element = &text[start..parser.at];
    }
    parser.byte(b']')?;
    (parser.at == text.len()).then_some(elements)
}

struct Parser<'t> {
    text: &'t str,
    at: usize,
}

impl<'t> Parser<'t> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn byte(&mut self, expected: u8) -> Option<()> {
        (self.peek()? == expected).then(|| self.at += 1)
    }

    fn literal(&mut self, word: &str) -> Option<()> {
        self.text[self.at..].starts_with(word).then(|| self.at += word.len())
    }

    /// One canonical value. Nesting is bounded by the payload, itself
    /// bounded by the ticket length.
    fn value(&mut self) -> Option<()> {
        match self.peek()? {
            b'[' => {
                self.at += 1;
                if self.byte(b']').is_some() {
                    return Some(());
                }
                loop {
                    self.value()?;
                    if self.byte(b']').is_some() {
                        return Some(());
                    }
                    self.byte(b',')?;
                }
            }
            b'{' => self.object(),
            b'"' => self.string().map(|_| ()),
            b't' => self.literal("true"),
            b'f' => self.literal("false"),
            b'n' => self.literal("null"),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }

    /// An object whose parsed property order and keys reproduce it: no key
    /// twice, array-index keys first and ascending. A canonical key's text
    /// identifies its value, so keys are compared as text.
    fn object(&mut self) -> Option<()> {
        self.at += 1;
        if self.byte(b'}').is_some() {
            return Some(());
        }
        let mut keys: Vec<&'t str> = Vec::new();
        let mut last_index: Option<u64> = None;
        let mut named = false;
        loop {
            let key = self.string()?;
            if keys.contains(&key) {
                return None;
            }
            match array_index(key) {
                Some(index) => {
                    if named || last_index.is_some_and(|last| index <= last) {
                        return None;
                    }
                    last_index = Some(index);
                }
                None => named = true,
            }
            keys.push(key);
            self.byte(b':')?;
            self.value()?;
            if self.byte(b'}').is_some() {
                return Some(());
            }
            self.byte(b',')?;
        }
    }

    /// A string written exactly as `JSON.stringify` writes what it parses
    /// to; its raw text between the quotes.
    fn string(&mut self) -> Option<&'t str> {
        self.byte(b'"')?;
        let start = self.at;
        let text = self.text;
        let bytes = text.as_bytes();
        loop {
            let byte = *bytes.get(self.at)?;
            self.at += 1;
            match byte {
                b'"' => return Some(&text[start..self.at - 1]),
                0x00..=0x1F => return None,
                b'\\' => {
                    let escape = *bytes.get(self.at)?;
                    self.at += 1;
                    match escape {
                        b'"' | b'\\' | b'b' | b'f' | b'n' | b'r' | b't' => {}
                        b'u' => {
                            let unit = self.unit()?;
                            let control = unit < 0x20 && !matches!(unit, 0x08 | 0x09 | 0x0A | 0x0C | 0x0D);
                            let high = (0xD800..=0xDBFF).contains(&unit);
                            let low = (0xDC00..=0xDFFF).contains(&unit);
                            if !(control || high || low) {
                                return None;
                            }
                            // A high surrogate followed by an escaped low one
                            // parses to a pair, which JSON.stringify writes
                            // as the character itself.
                            if high && self.text[self.at..].starts_with("\\u") {
                                let after = self.at;
                                self.at += 2;
                                let next = self.unit();
                                self.at = after;
                                if next.is_none_or(|next| (0xDC00..=0xDFFF).contains(&next)) {
                                    return None;
                                }
                            }
                        }
                        _ => return None,
                    }
                }
                _ => {}
            }
        }
    }

    /// Four lowercase hexadecimal digits (`JSON.stringify` never writes
    /// uppercase ones).
    fn unit(&mut self) -> Option<u32> {
        let digits = self.text.as_bytes().get(self.at..self.at + 4)?;
        let mut unit = 0u32;
        for &d in digits {
            unit = unit * 16
                + match d {
                    b'0'..=b'9' => u32::from(d - b'0'),
                    b'a'..=b'f' => u32::from(d - b'a' + 10),
                    _ => return None,
                };
        }
        self.at += 4;
        Some(unit)
    }

    /// A JSON number whose value `Number::toString` writes as the same text.
    fn number(&mut self) -> Option<()> {
        let bytes = self.text.as_bytes();
        let start = self.at;
        let digits = |p: &mut Parser<'_>| {
            let from = p.at;
            while p.peek().is_some_and(|b| b.is_ascii_digit()) {
                p.at += 1;
            }
            p.at > from
        };
        let _ = self.byte(b'-');
        if self.byte(b'0').is_none() && !digits(self) {
            return None;
        }
        if self.byte(b'.').is_some() && !digits(self) {
            return None;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if !digits(self) {
                return None;
            }
        }
        let raw = &self.text[start..self.at];
        let value: f64 = raw.parse().ok()?;
        (value.is_finite() && js_number(value).as_bytes() == &bytes[start..self.at]).then_some(())
    }
}

/// A property key that is an array index: the canonical decimal form of an
/// integer from 0 to 2^32 - 2.
fn array_index(key: &str) -> Option<u64> {
    let b = key.as_bytes();
    if b.is_empty() || b.len() > 10 || (b.len() > 1 && b[0] == b'0') || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    key.parse::<u64>().ok().filter(|index| *index <= MAX_ARRAY_INDEX)
}

/// ECMAScript `Number::toString(10)` of a finite number, from its shortest
/// round-trip decimal digits.
pub(super) fn js_number(value: f64) -> String {
    if value == 0.0 {
        return String::from("0");
    }
    if value < 0.0 {
        return format!("-{}", js_number(-value));
    }
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').expect("exponential form");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i64;
    let n = exponent.parse::<i64>().expect("decimal exponent") + 1;
    if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let sign = if e < 0 { '-' } else { '+' };
        if k == 1 {
            format!("{digits}e{sign}{}", e.abs())
        } else {
            format!("{}.{}e{sign}{}", &digits[..1], &digits[1..], e.abs())
        }
    }
}
