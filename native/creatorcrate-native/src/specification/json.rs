//! Decoding a delivered specification's JSON text without a generic tree.
//!
//! Decoding is two passes over the delivered bytes:
//!
//! 1. **Syntax** ([`validate`]): the whole text through `serde_json`'s own
//!    deserializer, visiting every value with `deserialize_any` exactly as a
//!    `serde_json::Value` parse does, keys and the values of unknown or
//!    superseded members included, so the same text is accepted and the same
//!    error, with the same position, is reported: UTF-8, escapes, number
//!    range, nesting depth and trailing input alike. Nothing that grows with
//!    the text is kept; only the deserializer's own scratch buffer holds an
//!    escaped string while it is decoded. Skipping (`IgnoredAny`) would not
//!    check what this pass checks.
//! 2. **Location** ([`Node`]): spans of the text the first pass accepted,
//!    found by a plain structural scan that relies on that acceptance. A
//!    member is located by its decoded key, and an object's last member of a
//!    name is the one that counts, as in a parsed `serde_json::Map`; earlier
//!    ones are never decoded, so their type does not matter. Leaves are
//!    decoded by `serde_json` itself, from their own span, so a string,
//!    number or literal means exactly what it means in a parsed tree.
//!
//! The typed request is built from the located spans; a small part of it
//! may be read through a value that holds only the members its existing
//! validation reads ([`Node::pruned`]). An opaque registration context is
//! written straight from its span as the canonical compact text
//! `serde_json::Value::to_string` writes for it ([`canonical`]).

use std::borrow::Cow;
use std::cell::Cell;
use std::fmt;
use std::io;

use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

/// How many values a scan visits between two looks at its stop.
const STOP_INTERVAL: u32 = 4096;

/// Why the text was not accepted.
#[derive(Debug)]
pub enum Invalid {
    /// What a `serde_json::Value` parse of the text reports.
    Syntax(serde_json::Error),
    /// A stop was observed during the scan.
    Stopped,
    /// The text is longer than the 32-bit offsets the canonical builder
    /// keeps; no limit the engine accepts comes near it.
    TooLong,
}

/// Accepts exactly the text `serde_json::from_slice::<Value>` accepts,
/// reporting the same error, and allocates nothing beyond the deserializer's
/// scratch buffer. `stopped` is consulted every [`STOP_INTERVAL`] values.
pub fn validate(bytes: &[u8], stopped: &dyn Fn() -> bool) -> Result<(), Invalid> {
    if u32::try_from(bytes.len()).is_err() {
        return Err(Invalid::TooLong);
    }
    let ticks = Cell::new(0);
    let halted = Cell::new(false);
    let check = Check {
        stopped,
        ticks: &ticks,
        halted: &halted,
    };
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let checked = check.deserialize(&mut deserializer).and_then(|()| deserializer.end());
    match checked {
        Ok(()) => Ok(()),
        Err(_) if halted.get() => Err(Invalid::Stopped),
        Err(error) => Err(Invalid::Syntax(error)),
    }
}

#[derive(Clone, Copy)]
struct Check<'s> {
    stopped: &'s dyn Fn() -> bool,
    ticks: &'s Cell<u32>,
    halted: &'s Cell<bool>,
}

impl Check<'_> {
    fn tick<E: de::Error>(&self) -> Result<(), E> {
        let ticks = self.ticks.get().wrapping_add(1);
        self.ticks.set(ticks);
        if ticks % STOP_INTERVAL == 0 && (self.stopped)() {
            self.halted.set(true);
            return Err(E::custom("stopped"));
        }
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for Check<'_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Check<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(self)?.is_some() {
            self.tick()?;
        }
        Ok(())
    }

    // Keys through the deserializer's key path, as a parsed map's keys are.
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while map.next_key_seed(self)?.is_some() {
            map.next_value_seed(self)?;
            self.tick()?;
        }
        Ok(())
    }
}

fn whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

fn skip_whitespace(text: &[u8], mut at: usize) -> usize {
    while at < text.len() && whitespace(text[at]) {
        at += 1;
    }
    at
}

/// The end of the string token starting at `at` (its opening quote).
fn string_end(text: &[u8], at: usize) -> usize {
    let mut at = at + 1;
    while at < text.len() {
        match text[at] {
            b'\\' => at += 2,
            b'"' => return at + 1,
            _ => at += 1,
        }
    }
    text.len()
}

/// The end of the value starting at `at`, in accepted text.
fn value_end(text: &[u8], at: usize) -> usize {
    match text.get(at) {
        Some(b'"') => string_end(text, at),
        Some(b'{' | b'[') => {
            let mut depth = 0usize;
            let mut at = at;
            while at < text.len() {
                match text[at] {
                    b'"' => {
                        at = string_end(text, at);
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return at + 1;
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
            text.len()
        }
        _ => {
            let mut at = at;
            while at < text.len() && !matches!(text[at], b',' | b'}' | b']') && !whitespace(text[at]) {
                at += 1;
            }
            at
        }
    }
}

/// One value of accepted text: its span, without surrounding whitespace.
#[derive(Clone, Copy, Debug)]
pub struct Node<'a> {
    text: &'a [u8],
    start: usize,
    end: usize,
}

/// One member of an object: its key's string token and its value.
#[derive(Clone, Copy, Debug)]
pub struct Member<'a> {
    pub key: Node<'a>,
    pub value: Node<'a>,
}

/// What [`Node::pruned`] keeps of a value: a leaf whole, or of an object only
/// the named members, each kept as its own shape.
pub enum Shape {
    Leaf,
    Object(&'static [(&'static str, Shape)]),
}

impl<'a> Node<'a> {
    /// The one value of `text`, which [`validate`] accepted.
    pub fn root(text: &'a [u8]) -> Node<'a> {
        Node::at(text, skip_whitespace(text, 0))
    }

    fn at(text: &'a [u8], start: usize) -> Node<'a> {
        Node {
            text,
            start,
            end: value_end(text, start),
        }
    }

    pub fn raw(&self) -> &'a [u8] {
        &self.text[self.start..self.end]
    }

    /// The bytes of the text this value spans.
    pub fn len(&self) -> usize {
        self.end - self.start
    }

    fn first(&self) -> u8 {
        self.text.get(self.start).copied().unwrap_or(0)
    }

    pub fn is_object(&self) -> bool {
        self.first() == b'{'
    }

    pub fn is_array(&self) -> bool {
        self.first() == b'['
    }

    pub fn is_string(&self) -> bool {
        self.first() == b'"'
    }

    /// The members of an object in text order; none of any other value.
    pub fn members(self) -> Members<'a> {
        Members {
            text: self.text,
            at: if self.is_object() { self.start + 1 } else { self.end },
            end: self.end,
        }
    }

    /// The elements of an array in order; none of any other value.
    pub fn elements(self) -> Elements<'a> {
        Elements {
            text: self.text,
            at: if self.is_array() { self.start + 1 } else { self.end },
            end: self.end,
        }
    }

    /// The decoded text of a string; `None` for any other value.
    pub fn text(&self) -> Option<Cow<'a, str>> {
        if !self.is_string() {
            return None;
        }
        let raw = self.raw();
        let inner = &raw[1..raw.len() - 1];
        if !inner.contains(&b'\\') {
            // Without an escape the accepted token's bytes are its text.
            if let Ok(text) = std::str::from_utf8(inner) {
                return Some(Cow::Borrowed(text));
            }
        }
        serde_json::from_slice::<String>(raw).ok().map(Cow::Owned)
    }

    /// The decoded string, owned with exactly its length.
    pub fn string(&self) -> Option<String> {
        self.text().map(Cow::into_owned)
    }

    /// The value of a leaf as a parsed tree holds it. A container stands in
    /// as an empty one of its kind, which every leaf reading treats as it
    /// treats the container itself (not a string, number, boolean or null).
    pub fn value(&self) -> Value {
        match self.first() {
            b'{' => Value::Object(Map::new()),
            b'[' => Value::Array(Vec::new()),
            _ => serde_json::from_slice(self.raw()).unwrap_or(Value::Null),
        }
    }

    /// The last member of each of `names`, as a parsed object holds it;
    /// nothing of a value that is not an object.
    pub fn fields<const N: usize>(self, names: [&str; N]) -> [Option<Node<'a>>; N] {
        let mut found = [None; N];
        for member in self.members() {
            let Some(key) = member.key.text() else {
                continue;
            };
            if let Some(index) = names.iter().position(|name| *name == key) {
                found[index] = Some(member.value);
            }
        }
        found
    }

    /// A parsed tree of this value that holds only what `shape` names: of an
    /// object, the last member of each named key, itself pruned; a leaf as
    /// [`Node::value`] reads it. A value that is not the object a shape
    /// expects is kept as a leaf. Code that reads only the named members
    /// reads them exactly as in the whole tree.
    pub fn pruned(self, shape: &Shape) -> Value {
        let Shape::Object(fields) = shape else {
            return self.value();
        };
        if !self.is_object() {
            return self.value();
        }
        let mut last: Vec<Option<Node<'a>>> = vec![None; fields.len()];
        for member in self.members() {
            let Some(key) = member.key.text() else {
                continue;
            };
            if let Some(index) = fields.iter().position(|(name, _)| *name == key) {
                last[index] = Some(member.value);
            }
        }
        let mut object = Map::new();
        for ((name, shape), node) in fields.iter().zip(last) {
            if let Some(node) = node {
                object.insert((*name).to_owned(), node.pruned(shape));
            }
        }
        Value::Object(object)
    }
}

pub struct Members<'a> {
    text: &'a [u8],
    at: usize,
    end: usize,
}

impl<'a> Iterator for Members<'a> {
    type Item = Member<'a>;

    fn next(&mut self) -> Option<Member<'a>> {
        let at = skip_whitespace(self.text, self.at);
        if at + 1 >= self.end || self.text[at] != b'"' {
            self.at = self.end;
            return None;
        }
        let key = Node {
            text: self.text,
            start: at,
            end: string_end(self.text, at),
        };
        // The colon after the key.
        let at = skip_whitespace(self.text, key.end) + 1;
        let value = Node::at(self.text, skip_whitespace(self.text, at));
        let at = skip_whitespace(self.text, value.end);
        self.at = if self.text.get(at) == Some(&b',') { at + 1 } else { at };
        Some(Member { key, value })
    }
}

pub struct Elements<'a> {
    text: &'a [u8],
    at: usize,
    end: usize,
}

impl<'a> Iterator for Elements<'a> {
    type Item = Node<'a>;

    fn next(&mut self) -> Option<Node<'a>> {
        let at = skip_whitespace(self.text, self.at);
        if at + 1 >= self.end || self.text[at] == b']' {
            self.at = self.end;
            return None;
        }
        let element = Node::at(self.text, at);
        let at = skip_whitespace(self.text, element.end);
        self.at = if self.text.get(at) == Some(&b',') { at + 1 } else { at };
        Some(element)
    }
}

/// Why a canonical text was not built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Halt {
    /// It is longer than the limit.
    Exceeds,
    Stopped,
    /// Its storage or an index could not be allocated.
    Unallocated,
}

/// Writes `object`, an object of accepted text, as the canonical compact
/// text `serde_json::Value::to_string` writes for its parsed tree, if that is
/// at most `limit` bytes: every object's members ordered by key, each key
/// once with its last member's value, no whitespace, and every leaf as the
/// tree writes it. Nothing of a superseded member is decoded.
///
/// What it holds besides the text it returns is bounded by the members of
/// the objects it is inside of at once: one 8-byte entry per member of each,
/// sorted in place. It measures the text first and then writes it into
/// storage of exactly that size, so the text is never reallocated.
pub fn canonical(object: Node<'_>, limit: usize, stopped: &dyn Fn() -> bool) -> Result<Box<str>, Halt> {
    let builder = Builder {
        text: object.text,
        stopped,
        ticks: Cell::new(0),
    };
    let mut count = Count { len: 0, limit };
    builder.emit(object, &mut count)?;
    let mut out = Vec::new();
    out.try_reserve_exact(count.len).map_err(|_| Halt::Unallocated)?;
    builder.emit(object, &mut Fill { out: &mut out })?;
    // Copied from accepted text or written by `serde_json`: UTF-8.
    let text = String::from_utf8(out).map_err(|_| Halt::Unallocated)?;
    Ok(text.into_boxed_str())
}

trait Sink {
    fn put(&mut self, bytes: &[u8]) -> Result<(), Halt>;
}

struct Count {
    len: usize,
    limit: usize,
}

impl Sink for Count {
    fn put(&mut self, bytes: &[u8]) -> Result<(), Halt> {
        self.len = self.len.saturating_add(bytes.len());
        if self.len > self.limit {
            return Err(Halt::Exceeds);
        }
        Ok(())
    }
}

/// Writes into storage the measuring pass sized exactly.
struct Fill<'o> {
    out: &'o mut Vec<u8>,
}

impl Sink for Fill<'_> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), Halt> {
        if self.out.capacity() - self.out.len() < bytes.len() {
            return Err(Halt::Unallocated);
        }
        self.out.extend_from_slice(bytes);
        Ok(())
    }
}

/// `serde_json`'s writer onto a sink, keeping why it halted.
struct Writer<'s, S: Sink> {
    sink: &'s mut S,
    halted: Option<Halt>,
}

impl<S: Sink> io::Write for Writer<'_, S> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self.sink.put(bytes) {
            Ok(()) => Ok(bytes.len()),
            Err(halt) => {
                self.halted = Some(halt);
                Err(io::Error::other("halted"))
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Builder<'a, 's> {
    text: &'a [u8],
    stopped: &'s dyn Fn() -> bool,
    ticks: Cell<u32>,
}

impl<'a> Builder<'a, '_> {
    fn tick(&self) -> Result<(), Halt> {
        let ticks = self.ticks.get().wrapping_add(1);
        self.ticks.set(ticks);
        if ticks % STOP_INTERVAL == 0 && (self.stopped)() {
            return Err(Halt::Stopped);
        }
        Ok(())
    }

    fn emit<S: Sink>(&self, node: Node<'a>, sink: &mut S) -> Result<(), Halt> {
        match node.first() {
            b'{' => self.object(node, sink),
            b'[' => {
                sink.put(b"[")?;
                for (index, element) in node.elements().enumerate() {
                    self.tick()?;
                    if index > 0 {
                        sink.put(b",")?;
                    }
                    self.emit(element, sink)?;
                }
                sink.put(b"]")
            }
            b'"' => self.string(node, sink),
            // Literals are written as they are accepted.
            b't' | b'f' | b'n' => sink.put(node.raw()),
            _ => self.serialize(sink, &node.value()),
        }
    }

    /// A string token without an escape holds no character the tree's
    /// writer escapes, so it is written as it is; any other is decoded and
    /// written by `serde_json`.
    fn string<S: Sink>(&self, node: Node<'a>, sink: &mut S) -> Result<(), Halt> {
        if !node.raw().contains(&b'\\') {
            return sink.put(node.raw());
        }
        let text = node.text().ok_or(Halt::Unallocated)?;
        self.serialize(sink, &*text)
    }

    fn serialize<S: Sink, T: serde::Serialize + ?Sized>(&self, sink: &mut S, value: &T) -> Result<(), Halt> {
        let mut writer = Writer { sink, halted: None };
        match serde_json::to_writer(&mut writer, value) {
            Ok(()) => Ok(()),
            Err(_) => Err(writer.halted.unwrap_or(Halt::Unallocated)),
        }
    }

    fn key(&self, start: u32) -> Cow<'a, str> {
        let start = start as usize;
        Node {
            text: self.text,
            start,
            end: string_end(self.text, start),
        }
        .text()
        .unwrap_or(Cow::Borrowed(""))
    }

    fn object<S: Sink>(&self, node: Node<'a>, sink: &mut S) -> Result<(), Halt> {
        let mut count = 0usize;
        for _ in node.members() {
            self.tick()?;
            count += 1;
        }
        // Each member's key and value by their offsets; ordered by key, and
        // by position among equal keys, so the last of a run is the member
        // a parsed map keeps.
        let mut members: Vec<(u32, u32)> = Vec::new();
        members.try_reserve_exact(count).map_err(|_| Halt::Unallocated)?;
        for member in node.members() {
            self.tick()?;
            // `validate` refused text beyond 32-bit offsets.
            members.push((member.key.start as u32, member.value.start as u32));
        }
        members.sort_unstable_by(|a, b| self.key(a.0).cmp(&self.key(b.0)).then(a.0.cmp(&b.0)));
        sink.put(b"{")?;
        let mut index = 0;
        let mut first = true;
        while index < members.len() {
            self.tick()?;
            let key = self.key(members[index].0);
            let mut last = index;
            while last + 1 < members.len() && self.key(members[last + 1].0) == key {
                last += 1;
            }
            if !first {
                sink.put(b",")?;
            }
            first = false;
            let (key_start, value_start) = members[last];
            self.string(Node { text: self.text, start: key_start as usize, end: string_end(self.text, key_start as usize) }, sink)?;
            sink.put(b":")?;
            self.emit(Node::at(self.text, value_start as usize), sink)?;
            index = last + 1;
        }
        sink.put(b"}")
    }
}

#[cfg(test)]
mod tests;
