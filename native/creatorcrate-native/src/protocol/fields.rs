//! The members of a request, read either from a `serde_json` object tree
//! (the compatibility decoding of ordinary requests) or decoded typed and
//! borrowed straight from the frame ([`Typed`]), so one set of validations
//! serves both and reports the same codes and messages.
//!
//! Typed decoding keeps only the members a request's validation reads; every
//! other member, however large or deeply nested, is validated as a tree
//! would be and skipped without building anything. Strings are borrowed
//! from the frame; only a string written with escapes is copied, bounded by
//! the frame, and that copy is cleared when dropped. As in an object tree,
//! the last of duplicated members wins.

use std::borrow::Cow;
use std::fmt;

use serde::Deserializer as _;
use serde::de::{self, Deserialize, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use zeroize::Zeroize;

/// A skipped value, still validated as completely as a tree would be:
/// `serde::de::IgnoredAny` skips string escapes without checking them, so a
/// lone surrogate in a skipped member would pass where the tree refuses it.
/// Nothing is kept; a string with escapes is decoded into the parser's own
/// scratch, bounded by the frame.
struct IgnoredAny;

impl<'de> Deserialize<'de> for IgnoredAny {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(SkipVisitor)
    }
}

struct SkipVisitor;

impl<'de> Visitor<'de> for SkipVisitor {
    type Value = IgnoredAny;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<IgnoredAny, E> {
        Ok(IgnoredAny)
    }

    fn visit_u64<E>(self, _: u64) -> Result<IgnoredAny, E> {
        Ok(IgnoredAny)
    }

    fn visit_i64<E>(self, _: i64) -> Result<IgnoredAny, E> {
        Ok(IgnoredAny)
    }

    fn visit_f64<E>(self, _: f64) -> Result<IgnoredAny, E> {
        Ok(IgnoredAny)
    }

    fn visit_str<E>(self, _: &str) -> Result<IgnoredAny, E> {
        Ok(IgnoredAny)
    }

    fn visit_unit<E>(self) -> Result<IgnoredAny, E> {
        Ok(IgnoredAny)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<IgnoredAny, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(IgnoredAny)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<IgnoredAny, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(IgnoredAny)
    }
}

/// One member of a request as its validation sees it.
pub enum Field<'a> {
    Absent,
    Text(&'a str),
    Bool(bool),
    Number(&'a Number),
    Object(&'a dyn Fields),
    /// `null` or an array.
    Other,
}

pub trait Fields {
    fn field(&self, name: &str) -> Field<'_>;

    /// The object tree of a compatibility-decoded request, which the
    /// requests that are only ever decoded that way read whole.
    fn tree(&self) -> Option<&Map<String, Value>> {
        None
    }
}

impl Fields for Map<String, Value> {
    fn field(&self, name: &str) -> Field<'_> {
        match self.get(name) {
            None => Field::Absent,
            Some(Value::String(text)) => Field::Text(text),
            Some(Value::Bool(value)) => Field::Bool(*value),
            Some(Value::Number(number)) => Field::Number(number),
            Some(Value::Object(object)) => Field::Object(object),
            Some(Value::Null | Value::Array(_)) => Field::Other,
        }
    }

    fn tree(&self) -> Option<&Map<String, Value>> {
        Some(self)
    }
}

impl dyn Fields + '_ {
    pub fn present(&self, name: &str) -> bool {
        !matches!(self.field(name), Field::Absent)
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        match self.field(name) {
            Field::Text(text) => Some(text),
            _ => None,
        }
    }

    /// A member written as a non-negative integer, without a fraction,
    /// exponent or sign, of at most `max`.
    pub fn integer(&self, name: &str, max: u64) -> Option<u64> {
        match self.field(name) {
            Field::Number(number) => number.as_u64().filter(|value| *value <= max),
            _ => None,
        }
    }
}

/// A string member: borrowed from the frame, or, when written with escapes,
/// an owned copy that is cleared when dropped. Any member may be read before
/// its request is validated, an authentication page's `data` included, so
/// an owned copy never outlives its decoding uncleared: on completion, on a
/// refusal, on a later member's parse failure or when a duplicate replaces
/// it. `serde_json`'s own scratch copy of the escaped string is not
/// reachable here and is not cleared.
#[derive(Debug)]
struct Text<'a>(Cow<'a, str>);

impl Text<'_> {
    fn clear(&mut self) {
        if let Cow::Owned(text) = &mut self.0 {
            text.zeroize();
        }
    }
}

impl Drop for Text<'_> {
    fn drop(&mut self) {
        #[cfg(test)]
        if matches!(self.0, Cow::Owned(_)) {
            tests::CLEARED.with(|cleared| cleared.set(cleared.get() + 1));
        }
        self.clear();
    }
}

/// A member value kept by typed decoding.
#[derive(Debug, Default)]
enum Loose<'a> {
    #[default]
    Absent,
    Text(Text<'a>),
    Bool(bool),
    Number(Number),
    Object(Box<Nested<'a>>),
    Other,
}

impl Loose<'_> {
    fn field(&self) -> Field<'_> {
        match self {
            Loose::Absent => Field::Absent,
            Loose::Text(text) => Field::Text(&text.0),
            Loose::Bool(value) => Field::Bool(*value),
            Loose::Number(number) => Field::Number(number),
            Loose::Object(nested) => Field::Object(&**nested),
            Loose::Other => Field::Other,
        }
    }
}

/// The members of a nested object any request reads
/// (`"specification": { "bytes", "paths" }`, `"progress": { "completed",
/// "total" }`, `"result": { "session", "job" }`, `"cursor": { "position",
/// "offset" }`); its scalars only,
/// everything else skipped.
#[derive(Debug, Default)]
struct Nested<'a> {
    members: [(&'static str, Scalar<'a>); 8],
}

const NESTED: [&str; 8] = ["bytes", "paths", "completed", "total", "session", "job", "position", "offset"];

impl Fields for Nested<'_> {
    fn field(&self, name: &str) -> Field<'_> {
        self.members
            .iter()
            .find(|(member, _)| *member == name)
            .map_or(Field::Absent, |(_, value)| value.field())
    }
}

/// A nested member: a scalar, or anything else, skipped.
#[derive(Debug, Default)]
struct Scalar<'a>(Loose<'a>);

impl Scalar<'_> {
    fn field(&self) -> Field<'_> {
        match &self.0 {
            // A nested object is reported as an object the validations
            // reject; its members are never read.
            Loose::Object(_) => Field::Other,
            other => other.field(),
        }
    }
}

struct LooseVisitor {
    nested: bool,
}

impl<'de> Visitor<'de> for LooseVisitor {
    type Value = Loose<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Loose<'de>, E> {
        Ok(Loose::Bool(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Loose<'de>, E> {
        Ok(Loose::Number(value.into()))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Loose<'de>, E> {
        Ok(Loose::Number(value.into()))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Loose<'de>, E> {
        Ok(Number::from_f64(value).map_or(Loose::Other, Loose::Number))
    }

    fn visit_borrowed_str<E>(self, value: &'de str) -> Result<Loose<'de>, E> {
        Ok(Loose::Text(Text(Cow::Borrowed(value))))
    }

    fn visit_str<E>(self, value: &str) -> Result<Loose<'de>, E> {
        Ok(Loose::Text(Text(Cow::Owned(value.to_owned()))))
    }

    fn visit_string<E>(self, value: String) -> Result<Loose<'de>, E> {
        Ok(Loose::Text(Text(Cow::Owned(value))))
    }

    fn visit_unit<E>(self) -> Result<Loose<'de>, E> {
        Ok(Loose::Other)
    }

    fn visit_none<E>(self) -> Result<Loose<'de>, E> {
        Ok(Loose::Other)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Loose<'de>, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Loose::Other)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Loose<'de>, A::Error> {
        if self.nested {
            // Deeper objects are never read: skipped whole.
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            return Ok(Loose::Object(Box::default()));
        }
        let mut nested = Nested {
            members: NESTED.map(|name| (name, Scalar::default())),
        };
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match nested.members.iter_mut().find(|(name, _)| *name == key) {
                Some((_, value)) => value.0 = map.next_value_seed(Seed { nested: true })?,
                None => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Loose::Object(Box::new(nested)))
    }
}

struct Seed {
    nested: bool,
}

impl<'de> de::DeserializeSeed<'de> for Seed {
    type Value = Loose<'de>;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Loose<'de>, D::Error> {
        deserializer.deserialize_any(LooseVisitor { nested: self.nested })
    }
}

/// The members any typed request reads.
const MEMBERS: [&str; 27] = [
    "type",
    "id",
    "owner",
    "job_id",
    "read_id",
    // An authentication request's classification (`super::classify`).
    "auth_id",
    "submission",
    "token",
    "offset",
    "data",
    "proceed",
    "specification",
    "operation_id",
    "round",
    "attempt",
    "progress",
    "outcome",
    "budget_ms",
    "payload",
    "result",
    "how",
    "start",
    "restart",
    // `report_read`: which section, and where in it.
    "section",
    "cursor",
    // A protected request's own authority (NAA-WP5-C).
    "authority",
    "authority_owner",
];

/// A request decoded typed and borrowed from its frame.
pub struct Typed<'a> {
    members: [Loose<'a>; MEMBERS.len()],
}

impl Fields for Typed<'_> {
    fn field(&self, name: &str) -> Field<'_> {
        MEMBERS
            .iter()
            .position(|member| *member == name)
            .map_or(Field::Absent, |index| self.members[index].field())
    }
}

/// Why a frame is not a request object.
pub enum NotObject {
    /// Valid JSON, but not an object.
    Shape,
    Invalid(serde_json::Error),
}

impl<'a> Typed<'a> {
    /// Decodes the object in `payload`, skipping every member no request
    /// reads.
    pub fn decode(payload: &'a [u8]) -> Result<Typed<'a>, NotObject> {
        let mut deserializer = serde_json::Deserializer::from_slice(payload);
        let decoded = deserializer
            .deserialize_any(TopVisitor)
            .map_err(NotObject::Invalid)?;
        deserializer.end().map_err(NotObject::Invalid)?;
        decoded.ok_or(NotObject::Shape)
    }
}

struct TopVisitor;

impl<'de> Visitor<'de> for TopVisitor {
    type Value = Option<Typed<'de>>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut typed = Typed {
            members: Default::default(),
        };
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match MEMBERS.iter().position(|member| *member == key) {
                Some(index) => typed.members[index] = map.next_value_seed(Seed { nested: false })?,
                None => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Some(typed))
    }
}

impl<'de> Deserialize<'de> for Loose<'de> {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(LooseVisitor { nested: false })
    }
}

/// The members of a request whose validation reads them whole (`keep`), as
/// object trees, and those whose presence alone it reads (`presence`), as
/// `null`; every other member is validated as a tree would be and skipped
/// without building anything. Last duplicate wins, as in a tree.
pub fn kept(payload: &[u8], keep: &[&str], presence: &[&str]) -> Result<Map<String, Value>, NotObject> {
    let mut deserializer = serde_json::Deserializer::from_slice(payload);
    let decoded = deserializer
        .deserialize_any(KeptVisitor { keep, presence })
        .map_err(NotObject::Invalid)?;
    deserializer.end().map_err(NotObject::Invalid)?;
    decoded.ok_or(NotObject::Shape)
}

struct KeptVisitor<'k> {
    keep: &'k [&'k str],
    presence: &'k [&'k str],
}

impl<'de> Visitor<'de> for KeptVisitor<'_> {
    type Value = Option<Map<String, Value>>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            if self.keep.contains(&&*key) {
                let value = map.next_value::<Value>()?;
                object.insert(key.into_owned(), value);
            } else if self.presence.contains(&&*key) {
                map.next_value::<IgnoredAny>()?;
                object.insert(key.into_owned(), Value::Null);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(Some(object))
    }
}

/// The `type` of a `hello` as its handshake reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelloType {
    /// Absent, or not a string.
    Missing,
    Hello,
    Other,
}

/// The capabilities a `hello` requests, as its handshake reads them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Requested {
    #[default]
    Absent,
    /// Not an array of at most `MAX_REQUESTED` strings.
    Invalid,
    /// Which of the capabilities this worker knows were named; unknown
    /// names are read and not kept.
    Names { jobs: bool, recovery: bool, correlated: bool, authentication: bool },
}

/// A `hello` decoded typed on the session's reader: only what the handshake
/// reads, kept as values, never as text or a tree. Every member, read or
/// skipped, is validated as completely as a tree would be; the capability
/// count is bounded while it is read. The only heap the decoding uses is the
/// parser's scratch for an escaped string, bounded by the frame.
#[derive(Debug)]
pub struct Hello {
    pub kind: HelloType,
    /// A non-negative integer `protocol`, written without fraction,
    /// exponent or sign.
    pub protocol: Option<u64>,
    pub capabilities: Requested,
}

impl Hello {
    pub const MAX_REQUESTED: usize = 16;

    pub fn decode(payload: &[u8]) -> Result<Hello, NotObject> {
        let mut deserializer = serde_json::Deserializer::from_slice(payload);
        let decoded = deserializer.deserialize_any(HelloVisitor).map_err(NotObject::Invalid)?;
        deserializer.end().map_err(NotObject::Invalid)?;
        decoded.ok_or(NotObject::Shape)
    }
}

/// A key or string value compared where the parser holds it, never kept.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Word {
    Type,
    Protocol,
    Capabilities,
    Hello,
    Jobs,
    Recovery,
    Correlated,
    Authentication,
    Other,
    /// A value that is not a string (validated and skipped).
    NotText,
}

impl Word {
    fn of(text: &str) -> Word {
        match text {
            "type" => Word::Type,
            "protocol" => Word::Protocol,
            "capabilities" => Word::Capabilities,
            "hello" => Word::Hello,
            super::JOBS_CAPABILITY => Word::Jobs,
            super::RECOVERY_CAPABILITY => Word::Recovery,
            super::CORRELATED_CAPABILITY => Word::Correlated,
            super::AUTHENTICATION_CAPABILITY => Word::Authentication,
            _ => Word::Other,
        }
    }
}

impl<'de> Deserialize<'de> for Word {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(WordVisitor)
    }
}

struct WordVisitor;

impl<'de> Visitor<'de> for WordVisitor {
    type Value = Word;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_str<E>(self, value: &str) -> Result<Word, E> {
        Ok(Word::of(value))
    }

    fn visit_bool<E>(self, _: bool) -> Result<Word, E> {
        Ok(Word::NotText)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Word, E> {
        Ok(Word::NotText)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Word, E> {
        Ok(Word::NotText)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Word, E> {
        Ok(Word::NotText)
    }

    fn visit_unit<E>(self) -> Result<Word, E> {
        Ok(Word::NotText)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Word, A::Error> {
        SkipVisitor.visit_seq(seq).map(|_| Word::NotText)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Word, A::Error> {
        SkipVisitor.visit_map(map).map(|_| Word::NotText)
    }
}

/// A member read as a non-negative integer, if it is one.
struct Unsigned(Option<u64>);

impl<'de> Deserialize<'de> for Unsigned {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(UnsignedVisitor)
    }
}

struct UnsignedVisitor;

impl<'de> Visitor<'de> for UnsignedVisitor {
    type Value = Unsigned;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_u64<E>(self, value: u64) -> Result<Unsigned, E> {
        Ok(Unsigned(Some(value)))
    }

    fn visit_i64<E>(self, _: i64) -> Result<Unsigned, E> {
        Ok(Unsigned(None))
    }

    fn visit_f64<E>(self, _: f64) -> Result<Unsigned, E> {
        Ok(Unsigned(None))
    }

    fn visit_bool<E>(self, _: bool) -> Result<Unsigned, E> {
        Ok(Unsigned(None))
    }

    fn visit_str<E>(self, _: &str) -> Result<Unsigned, E> {
        Ok(Unsigned(None))
    }

    fn visit_unit<E>(self) -> Result<Unsigned, E> {
        Ok(Unsigned(None))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Unsigned, A::Error> {
        SkipVisitor.visit_seq(seq).map(|_| Unsigned(None))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Unsigned, A::Error> {
        SkipVisitor.visit_map(map).map(|_| Unsigned(None))
    }
}

impl<'de> Deserialize<'de> for Requested {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(RequestedVisitor)
    }
}

struct RequestedVisitor;

impl<'de> Visitor<'de> for RequestedVisitor {
    type Value = Requested;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Requested, E> {
        Ok(Requested::Invalid)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Requested, E> {
        Ok(Requested::Invalid)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Requested, E> {
        Ok(Requested::Invalid)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Requested, E> {
        Ok(Requested::Invalid)
    }

    fn visit_str<E>(self, _: &str) -> Result<Requested, E> {
        Ok(Requested::Invalid)
    }

    fn visit_unit<E>(self) -> Result<Requested, E> {
        Ok(Requested::Invalid)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Requested, A::Error> {
        SkipVisitor.visit_map(map).map(|_| Requested::Invalid)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Requested, A::Error> {
        let (mut count, mut valid) = (0usize, true);
        let (mut jobs, mut recovery, mut correlated, mut authentication) = (false, false, false, false);
        // Read to the end whatever its length, so the array is validated as
        // a tree would be; nothing past the bound is kept.
        while let Some(word) = seq.next_element::<Word>()? {
            count = count.saturating_add(1);
            match word {
                Word::NotText => valid = false,
                _ if count > Hello::MAX_REQUESTED => valid = false,
                Word::Jobs => jobs = true,
                Word::Recovery => recovery = true,
                Word::Correlated => correlated = true,
                Word::Authentication => authentication = true,
                _ => {}
            }
        }
        Ok(if valid {
            Requested::Names {
                jobs,
                recovery,
                correlated,
                authentication,
            }
        } else {
            Requested::Invalid
        })
    }
}

struct HelloVisitor;

impl<'de> Visitor<'de> for HelloVisitor {
    type Value = Option<Hello>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        SkipVisitor.visit_seq(seq).map(|_| None)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut hello = Hello {
            kind: HelloType::Missing,
            protocol: None,
            capabilities: Requested::Absent,
        };
        while let Some(key) = map.next_key::<Word>()? {
            match key {
                Word::Type => {
                    hello.kind = match map.next_value::<Word>()? {
                        Word::Hello => HelloType::Hello,
                        Word::NotText => HelloType::Missing,
                        _ => HelloType::Other,
                    };
                }
                Word::Protocol => hello.protocol = map.next_value::<Unsigned>()?.0,
                Word::Capabilities => hello.capabilities = map.next_value::<Requested>()?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Some(hello))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn both(value: &Value, check: impl Fn(&dyn Fields)) {
        let bytes = serde_json::to_vec(value).unwrap();
        let Value::Object(tree) = value else { panic!("an object") };
        check(tree);
        let Ok(typed) = Typed::decode(&bytes) else { panic!("decodes") };
        check(&typed);
    }

    #[test]
    fn typed_and_tree_members_read_alike() {
        let request = json!({
            "type": "job_proceed",
            "id": 9007199254740991u64,
            "job_id": 3,
            "token": "t\u{e9}\"x",
            "offset": 1.0,
            "data": null,
            "proceed": true,
            "specification": { "bytes": 4, "paths": "2", "other": [1, 2, { "deep": [] }] },
            "progress": [1],
            "ignored": { "a": [[[[{}]]]] },
        });
        both(&request, |fields| {
            assert_eq!(fields.text("type"), Some("job_proceed"));
            assert_eq!(fields.integer("id", u64::MAX), Some(9007199254740991));
            assert_eq!(fields.integer("id", 10), None);
            assert_eq!(fields.integer("job_id", u64::MAX), Some(3));
            assert_eq!(fields.text("token"), Some("t\u{e9}\"x"));
            assert_eq!(fields.integer("offset", u64::MAX), None, "a float is no integer");
            assert!(matches!(fields.field("data"), Field::Other));
            assert!(matches!(fields.field("proceed"), Field::Bool(true)));
            assert!(matches!(fields.field("progress"), Field::Other));
            assert!(!fields.present("absent"));
            let Field::Object(specification) = fields.field("specification") else {
                panic!("an object")
            };
            assert_eq!(specification.integer("bytes", u64::MAX), Some(4));
            assert_eq!(specification.integer("paths", u64::MAX), None);
            assert!(!specification.present("missing"));
        });
    }

    thread_local! {
        /// The owned string copies dropped on this thread, each cleared.
        pub(super) static CLEARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn cleared() -> usize {
        CLEARED.with(std::cell::Cell::get)
    }

    #[test]
    fn an_escaped_string_is_an_owned_copy_cleared_in_place() {
        let bytes = br#"{"type":"auth_input","auth_id":1,"field":"password","offset":0,"data":"QUFB\/w=="}"#;
        let Ok(typed) = Typed::decode(bytes) else { panic!("decodes") };
        let at = |name: &str| MEMBERS.iter().position(|member| *member == name).expect("a member");
        assert!(matches!(&typed.members[at("data")], Loose::Text(Text(Cow::Owned(_)))), "escaped: copied");
        assert!(matches!(&typed.members[at("type")], Loose::Text(Text(Cow::Borrowed(_)))), "unescaped: borrowed");
        assert_eq!((&typed as &dyn Fields).text("data"), Some("QUFB/w=="), "conforming reading unchanged");
        let before = cleared();
        drop(typed);
        assert_eq!(cleared() - before, 1, "the copy is cleared when its request is dropped");

        let mut text = Text(Cow::Owned("correct horse battery staple".to_owned()));
        let Cow::Owned(owned) = &text.0 else { unreachable!() };
        let (address, capacity) = (owned.as_ptr(), owned.capacity());
        text.clear();
        let Cow::Owned(owned) = &text.0 else { unreachable!() };
        assert!(owned.is_empty() && owned.as_ptr() == address && owned.capacity() == capacity, "cleared in place");
        // SAFETY: `text` still owns this allocation (clearing keeps it), and
        // clearing has written every byte of it.
        let bytes = unsafe { std::slice::from_raw_parts(address, capacity) };
        assert!(bytes.iter().all(|byte| *byte == 0), "every byte of the copy is zero");
    }

    #[test]
    fn escaped_copies_are_cleared_when_replaced_or_when_decoding_fails() {
        let before = cleared();
        let replaced = br#"{"data":"A\/","type":"auth_input","data":"B\/"}"#;
        let Ok(typed) = Typed::decode(replaced) else { panic!("decodes") };
        assert_eq!(cleared() - before, 1, "the replaced duplicate is cleared at once");
        assert_eq!((&typed as &dyn Fields).text("data"), Some("B/"));
        drop(typed);
        assert_eq!(cleared() - before, 2);

        let before = cleared();
        let failing = br#"{"type":"auth_input","data":"QUFB\/w==","auth_id":1,"offset":"#;
        assert!(matches!(Typed::decode(failing), Err(NotObject::Invalid(_))));
        assert_eq!(cleared() - before, 1, "a copy made before a parse failure is cleared");
        let before = cleared();
        let lone = br#"{"data":"QUFB\/w==","token":"\ud800"}"#;
        assert!(matches!(Typed::decode(lone), Err(NotObject::Invalid(_))), "an unpaired escape is refused");
        assert_eq!(cleared() - before, 1);
    }

    #[test]
    fn the_last_duplicate_wins_as_in_a_tree() {
        let bytes = br#"{"type":"a","id":1,"id":2,"type":"b"}"#;
        let Value::Object(tree) = serde_json::from_slice::<Value>(bytes).unwrap() else {
            unreachable!()
        };
        let Ok(typed) = Typed::decode(bytes) else { panic!("decodes") };
        for fields in [&tree as &dyn Fields, &typed] {
            assert_eq!(fields.text("type"), Some("b"));
            assert_eq!(fields.integer("id", u64::MAX), Some(2));
        }
    }

    fn hello(text: &str) -> Hello {
        match Hello::decode(text.as_bytes()) {
            Ok(hello) => hello,
            Err(NotObject::Shape) => panic!("not an object: {text}"),
            Err(NotObject::Invalid(e)) => panic!("invalid: {e}: {text}"),
        }
    }

    #[test]
    fn a_hello_reads_only_what_its_handshake_reads_with_tree_semantics() {
        // The last duplicate wins, as in a tree; escapes decode as in a tree.
        let read = hello(
            r#"{"type":"x","protocol":1,"capabilities":["jobs"],"type":"hello","protocol":3,
                "capabilities":["correlated","other",""],"ignored":{"a":[[{"b":"é"}]],"c":null}}"#,
        );
        assert_eq!(read.kind, HelloType::Hello);
        assert_eq!(read.protocol, Some(3));
        assert_eq!(
            read.capabilities,
            Requested::Names {
                jobs: false,
                recovery: false,
                correlated: true,
                authentication: false
            }
        );
        let names = |count: usize| {
            let names: Vec<String> = (0..count).map(|n| format!("\"n{n}\"")).collect();
            hello(&format!(r#"{{"type":"hello","protocol":3,"capabilities":[{}]}}"#, names.join(","))).capabilities
        };
        assert!(matches!(names(Hello::MAX_REQUESTED), Requested::Names { .. }));
        assert_eq!(names(Hello::MAX_REQUESTED + 1), Requested::Invalid);
        assert_eq!(names(0), Requested::Names { jobs: false, recovery: false, correlated: false, authentication: false });
        for refused in [r#"[1]"#, r#"["jobs",null]"#, r#"[["jobs"]]"#, r#"{}"#, r#"null"#, r#""jobs""#, r#"3"#] {
            let text = format!(r#"{{"type":"hello","protocol":3,"capabilities":{refused}}}"#);
            assert_eq!(hello(&text).capabilities, Requested::Invalid, "{refused}");
        }
        assert_eq!(hello(r#"{"type":"hello"}"#).capabilities, Requested::Absent);
        for (protocol, read) in [("3", Some(3)), ("-3", None), ("3.0", None), ("3e0", None), ("\"3\"", None), ("[3]", None)] {
            assert_eq!(hello(&format!(r#"{{"type":"hello","protocol":{protocol}}}"#)).protocol, read, "{protocol}");
        }
        assert_eq!(hello(r#"{"protocol":3}"#).kind, HelloType::Missing);
        assert_eq!(hello(r#"{"type":{"hello":1}}"#).kind, HelloType::Missing);
        assert_eq!(hello(r#"{"type":"ping"}"#).kind, HelloType::Other);
        // Skipped members are validated as completely as a tree would be.
        for invalid in [
            r#"{"type":"hello","x":"\ud800"}"#,
            r#"{"type":"hello","x":["\q"]}"#,
            r#"{"type":"hello","capabilities":["a","\ud800"]}"#,
            r#"{"type":"hello","x":[1,]}"#,
            r#"{"type":"hello"} {}"#,
        ] {
            assert!(matches!(Hello::decode(invalid.as_bytes()), Err(NotObject::Invalid(_))), "{invalid}");
            assert!(serde_json::from_str::<Value>(invalid).is_err(), "a tree refuses it too: {invalid}");
        }
        assert!(matches!(Hello::decode(b"[1]"), Err(NotObject::Shape)));
    }

    /// The largest supported handshake frames decode without a tree: no
    /// heap at all without escapes, and with them only the parser's scratch,
    /// bounded by the frame; the tree of the same frame is reported beside.
    #[test]
    fn a_whole_frame_hello_decodes_without_a_tree() {
        const FRAME: usize = super::super::MAX_MESSAGE_BYTES;
        let chain = format!("{}0{}", r#"{"":"#.repeat(120), "}".repeat(120));
        let mut nested = r#"{"type":"hello","protocol":3,"capabilities":["correlated"],"junk":["#.to_owned();
        while nested.len() + chain.len() + 3 <= FRAME {
            nested.push_str(&chain);
            nested.push(',');
        }
        nested.push_str("0]}");
        assert!(nested.len() <= FRAME && nested.len() > FRAME - chain.len() - 3);
        let mut escaped = r#"{"type":"hello","protocol":3,"capabilities":["correlated"],"junk":""#.to_owned();
        while escaped.len() + 6 + 2 <= FRAME {
            escaped.push_str("\\u00e9");
        }
        escaped.push_str("\"}");
        for (shape, text, bound) in [("nested", &nested, 0), ("escaped", &escaped, FRAME as u64)] {
            let (decoded, peak, held) = crate::allocations::measure(|| Hello::decode(text.as_bytes()).map(|h| h.capabilities));
            assert!(matches!(decoded, Ok(Requested::Names { correlated: true, .. })), "{shape}");
            assert!(peak <= bound, "{shape}: {peak} bytes");
            assert_eq!(held, 0);
            let (tree, tree_peak, _) = crate::allocations::measure(|| serde_json::from_str::<Value>(text).map(drop));
            assert!(tree.is_ok());
            println!("handshake {shape}: {} frame bytes, typed peak {peak} bytes, tree peak {tree_peak} bytes", text.len());
        }
    }

    #[test]
    fn non_objects_and_invalid_json_are_told_apart() {
        assert!(matches!(Typed::decode(b"[1,2]"), Err(NotObject::Shape)));
        assert!(matches!(Typed::decode(b"\"x\""), Err(NotObject::Shape)));
        assert!(matches!(Typed::decode(b"{"), Err(NotObject::Invalid(_))));
        assert!(matches!(Typed::decode(b"{} {}"), Err(NotObject::Invalid(_))));
        assert!(matches!(Typed::decode(br#"{"a":"\ud800"}"#), Err(NotObject::Invalid(_))));
    }
}
