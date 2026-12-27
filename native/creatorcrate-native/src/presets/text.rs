//! JSON text exactly as the application's JavaScript reads and writes it.
//!
//! Stored preset settings, and the identity a keyed creation is fingerprinted
//! by, are texts `JSON.stringify` wrote. Two things `serde_json` treats
//! differently matter here: a string may hold an unpaired surrogate, which
//! JavaScript keeps as an escape and a Rust string cannot hold, and numbers
//! are written in ECMAScript's own form (`1e+21`, `0.000001`, `90`). So a text
//! is accepted by the grammar alone ([`accepts`]), located by the plain
//! structural scan of [`Node`], and its strings and numbers are read from
//! their tokens ([`Text`], [`number`]) and written again from what they mean.

use std::fmt::{self, Write};

use crate::specification::json::Node;

/// The deepest nesting accepted. The application refuses a deeper submission
/// before it is admitted (`processing-preset-creation-operations.js`).
pub const DEPTH: usize = 64;

/// The scan of one text by the JSON grammar.
struct Scan<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Scan<'_> {
    fn space(&mut self) {
        while matches!(self.bytes.get(self.at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn take(&mut self, byte: u8) -> bool {
        let taken = self.bytes.get(self.at) == Some(&byte);
        self.at += usize::from(taken);
        taken
    }

    fn literal(&mut self, literal: &[u8]) -> bool {
        let taken = self.bytes[self.at..].starts_with(literal);
        self.at += if taken { literal.len() } else { 0 };
        taken
    }

    fn digits(&mut self) -> bool {
        let start = self.at;
        while matches!(self.bytes.get(self.at), Some(b'0'..=b'9')) {
            self.at += 1;
        }
        self.at > start
    }

    fn number(&mut self) -> bool {
        self.take(b'-');
        if !self.take(b'0') && !self.digits() {
            return false;
        }
        if self.take(b'.') && !self.digits() {
            return false;
        }
        if self.take(b'e') || self.take(b'E') {
            let _ = self.take(b'+') || self.take(b'-');
            return self.digits();
        }
        true
    }

    fn string(&mut self) -> bool {
        if !self.take(b'"') {
            return false;
        }
        loop {
            match self.bytes.get(self.at) {
                None | Some(0..=0x1f) => return false,
                Some(b'"') => {
                    self.at += 1;
                    return true;
                }
                Some(b'\\') => {
                    self.at += 1;
                    match self.bytes.get(self.at) {
                        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => self.at += 1,
                        Some(b'u') => {
                            let digits = self.bytes.get(self.at + 1..self.at + 5);
                            if !digits.is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit)) {
                                return false;
                            }
                            self.at += 5;
                        }
                        _ => return false,
                    }
                }
                Some(_) => self.at += 1,
            }
        }
    }

    fn value(&mut self, depth: usize) -> bool {
        self.space();
        let accepted = match self.bytes.get(self.at) {
            Some(b'{') => self.items(depth, b'}', |scan| {
                scan.space();
                let keyed = scan.string();
                scan.space();
                keyed && scan.take(b':')
            }),
            Some(b'[') => self.items(depth, b']', |_| true),
            Some(b'"') => self.string(),
            Some(b't') => self.literal(b"true"),
            Some(b'f') => self.literal(b"false"),
            Some(b'n') => self.literal(b"null"),
            _ => self.number(),
        };
        self.space();
        accepted
    }

    /// An object's or an array's items, each a value after its `lead`.
    fn items(&mut self, depth: usize, close: u8, lead: impl Fn(&mut Self) -> bool) -> bool {
        if depth == 0 {
            return false;
        }
        self.at += 1;
        self.space();
        if self.take(close) {
            return true;
        }
        loop {
            if !lead(self) || !self.value(depth - 1) {
                return false;
            }
            if self.take(close) {
                return true;
            }
            if !self.take(b',') {
                return false;
            }
        }
    }
}

/// The one value `text` is, if it is JSON nested no deeper than [`DEPTH`].
pub fn accepts(text: &str) -> Option<Node<'_>> {
    let mut scan = Scan { bytes: text.as_bytes(), at: 0 };
    (scan.value(DEPTH) && scan.at == text.len()).then(|| Node::root(text.as_bytes()))
}

/// A string of an accepted text: what its token holds between its quotes.
#[derive(Clone, Copy, Debug)]
pub struct Text<'a>(&'a str);

impl<'a> Text<'a> {
    pub fn of(node: Node<'a>) -> Option<Text<'a>> {
        let token = node.is_string().then(|| std::str::from_utf8(node.raw()).ok()).flatten()?;
        Some(Text(token.strip_prefix('"')?.strip_suffix('"')?))
    }

    /// Its UTF-16 code units, unpaired surrogates included.
    pub fn units(self) -> Units<'a> {
        Units { chars: self.0.chars(), low: None }
    }

    pub fn is(self, text: &str) -> bool {
        self.units().eq(text.encode_utf16())
    }

    /// Which of `choices` it is.
    pub fn among(self, choices: &[&'static str]) -> Option<&'static str> {
        choices.iter().find(|choice| self.is(choice)).copied()
    }

    /// The string as SQLite is given it: U+FFFD for an unpaired surrogate.
    pub fn decoded(self) -> String {
        char::decode_utf16(self.units()).map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
    }

    /// Its token as `JSON.stringify` writes it.
    pub fn write(self, out: &mut dyn Write) -> fmt::Result {
        out.write_char('"')?;
        for unit in char::decode_utf16(self.units()) {
            match unit {
                Ok('"') => out.write_str("\\\"")?,
                Ok('\\') => out.write_str("\\\\")?,
                Ok('\u{8}') => out.write_str("\\b")?,
                Ok('\u{c}') => out.write_str("\\f")?,
                Ok('\n') => out.write_str("\\n")?,
                Ok('\r') => out.write_str("\\r")?,
                Ok('\t') => out.write_str("\\t")?,
                Ok(c) if c < ' ' => write!(out, "\\u{:04x}", u32::from(c))?,
                Ok(c) => out.write_char(c)?,
                Err(unpaired) => write!(out, "\\u{:04x}", unpaired.unpaired_surrogate())?,
            }
        }
        out.write_char('"')
    }
}

/// The code units of a [`Text`].
pub struct Units<'a> {
    chars: std::str::Chars<'a>,
    /// The second half of a character outside the basic plane.
    low: Option<u16>,
}

impl Iterator for Units<'_> {
    type Item = u16;

    fn next(&mut self) -> Option<u16> {
        if let Some(low) = self.low.take() {
            return Some(low);
        }
        let first = self.chars.next()?;
        if first != '\\' {
            let mut units = [0; 2];
            let encoded = first.encode_utf16(&mut units);
            self.low = encoded.get(1).copied();
            return encoded.first().copied();
        }
        Some(match self.chars.next()? {
            'b' => 0x08,
            'f' => 0x0c,
            'n' => 0x0a,
            'r' => 0x0d,
            't' => 0x09,
            'u' => {
                let mut unit = 0;
                for _ in 0..4 {
                    unit = unit << 4 | u16::try_from(self.chars.next()?.to_digit(16)?).ok()?;
                }
                unit
            }
            other => u16::try_from(u32::from(other)).ok()?,
        })
    }
}

/// The number a token is, as `JSON.parse` rounds it: infinite beyond the
/// largest double. `None` for any other value.
pub fn number(node: Node<'_>) -> Option<f64> {
    let token = std::str::from_utf8(node.raw()).ok()?;
    matches!(token.as_bytes().first(), Some(b'-' | b'0'..=b'9')).then(|| token.parse().ok()).flatten()
}

/// `value` as `JSON.stringify` writes a number (ECMAScript's
/// `Number::toString`): its shortest digits that read back as it, in decimal
/// notation from 1e-6 up to 1e21. Of two that are as short and as close, both
/// ECMAScript and `serde_json`'s formatting take the even one, which the
/// standard library's does not.
pub fn write_number(value: f64, out: &mut dyn Write) -> fmt::Result {
    if !value.is_finite() {
        return out.write_str("null");
    }
    if value == 0.0 {
        return out.write_char('0');
    }
    let shortest = serde_json::Value::from(value.abs()).to_string();
    let (mantissa, exponent) = shortest.split_once('e').unwrap_or((&shortest, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let leading = digits.len() - digits.trim_start_matches('0').len();
    let digits = digits[leading..].trim_end_matches('0');
    // Where the decimal point is among those digits.
    let place = i32::try_from(whole.len()).unwrap_or(0) - i32::try_from(leading).unwrap_or(0);
    let point = place + exponent.parse::<i32>().unwrap_or(0);
    if value < 0.0 {
        out.write_char('-')?;
    }
    let count = i32::try_from(digits.len()).unwrap_or(i32::MAX);
    let zeros = |out: &mut dyn Write, zeros: i32| (0..zeros).try_for_each(|_| out.write_char('0'));
    match point {
        1..=21 if point >= count => {
            out.write_str(digits)?;
            zeros(out, point - count)
        }
        1..=21 => {
            let (whole, fraction) = digits.split_at(usize::try_from(point).unwrap_or(0));
            write!(out, "{whole}.{fraction}")
        }
        -5..=0 => {
            out.write_str("0.")?;
            zeros(out, -point)?;
            out.write_str(digits)
        }
        _ => {
            let (first, rest) = digits.split_at(1);
            out.write_str(first)?;
            if !rest.is_empty() {
                write!(out, ".{rest}")?;
            }
            write!(out, "e{:+}", point - 1)
        }
    }
}

fn ordering(a: Node<'_>, b: Node<'_>) -> std::cmp::Ordering {
    match (Text::of(a), Text::of(b)) {
        (Some(a), Some(b)) => a.units().cmp(b.units()),
        _ => std::cmp::Ordering::Equal,
    }
}

/// `node` compact, every object's members in the order of their names' code
/// units and only the last of a name (the application's `stableJson`).
pub fn write_sorted(node: Node<'_>, out: &mut dyn Write) -> fmt::Result {
    if node.is_object() {
        let mut members: Vec<_> = node.members().collect();
        members.sort_by(|a, b| ordering(a.key, b.key));
        out.write_char('{')?;
        let mut first = true;
        for (at, member) in members.iter().enumerate() {
            if members.get(at + 1).is_some_and(|next| ordering(member.key, next.key).is_eq()) {
                continue;
            }
            write_member(member.key, member.value, &mut first, out, write_sorted)?;
        }
        return out.write_char('}');
    }
    write_items(node, out, write_sorted)
}

type Written = fn(Node<'_>, &mut dyn Write) -> fmt::Result;

fn write_member(key: Node<'_>, value: Node<'_>, first: &mut bool, out: &mut dyn Write, written: Written) -> fmt::Result {
    if !std::mem::take(first) {
        out.write_char(',')?;
    }
    Text::of(key).ok_or(fmt::Error)?.write(out)?;
    out.write_char(':')?;
    written(value, out)
}

/// Every value but an object, an array's elements as `written` writes them.
fn write_items(node: Node<'_>, out: &mut dyn Write, written: Written) -> fmt::Result {
    if node.is_array() {
        out.write_char('[')?;
        for (at, element) in node.elements().enumerate() {
            if at > 0 {
                out.write_char(',')?;
            }
            written(element, out)?;
        }
        return out.write_char(']');
    }
    if let Some(text) = Text::of(node) {
        return text.write(out);
    }
    match number(node) {
        Some(value) => write_number(value, out),
        None => out.write_str(std::str::from_utf8(node.raw()).map_err(|_| fmt::Error)?),
    }
}

/// As [`write_sorted`], for a value whose members are already in that order,
/// without anything allocated for sorting; fails for any other.
fn write_ascending(node: Node<'_>, out: &mut dyn Write) -> fmt::Result {
    if !node.is_object() {
        return write_items(node, out, write_ascending);
    }
    out.write_char('{')?;
    let (mut first, mut previous) = (true, None);
    for member in node.members() {
        if previous.is_some_and(|previous| !ordering(previous, member.key).is_lt()) {
            return Err(fmt::Error);
        }
        previous = Some(member.key);
        write_member(member.key, member.value, &mut first, out, write_ascending)?;
    }
    out.write_char('}')
}

/// What is left of a text after what was written to it, while that is what
/// the text begins with.
struct Same<'a>(&'a str);

impl Write for Same<'_> {
    fn write_str(&mut self, written: &str) -> fmt::Result {
        self.0 = self.0.strip_prefix(written).ok_or(fmt::Error)?;
        Ok(())
    }
}

/// The value `text` is, if `text` is exactly how [`write_sorted`] writes it.
pub fn canonical(text: &str) -> Option<Node<'_>> {
    let node = accepts(text)?;
    let mut rest = Same(text);
    (write_ascending(node, &mut rest).is_ok() && rest.0.is_empty()).then_some(node)
}

/// Whether any object within `node` has a member `named` accepts the name of.
pub fn any_member(node: Node<'_>, named: &dyn Fn(Text<'_>) -> bool) -> bool {
    node.members().any(|member| Text::of(member.key).is_some_and(named) || any_member(member.value, named))
        || node.elements().any(|element| any_member(element, named))
}

#[cfg(test)]
mod tests;
