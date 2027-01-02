//! The shared typed cursor of a complete owned result (D3-DEC05, D3-DEC14;
//! schema 1): every fact the result holds, delivered in ordered pages of
//! typed segments, each page one frame, encoded straight into the reply's
//! bounded frame storage (`encode`), never as a whole result first.
//!
//! **Segments.** A result is the ordered sequence of its typed segments,
//! each a JSON array `[member, indices, kind, ...]`: the member's name
//! within its enclosing object, the indices of the collection elements that
//! enclose it, outermost first, and its kind with its value:
//!
//! - `"o"`, variant name or `null`: an object (or one variant of a typed
//!   choice) begins; `"z"`: it ends. A member a variant does not have is
//!   absent: no segment names it.
//! - `"a"`, count: a collection of that many elements begins; `"y"`: it
//!   ends. An empty collection is `"a"` with `"0"`, then `"y"`.
//! - `"n"`: the member is present and has no value (`null`).
//! - `"b"`, boolean; `"u"`, an unsigned and `"i"`, a signed integer, each a
//!   canonical decimal string (full width: never rounded); `"k"`, a stable
//!   name; `"h"`, a SHA-256 digest in lowercase hexadecimal.
//! - `"s"`, text: a complete text, the empty text included.
//! - `"t"`, offset, total, text: one part of a text too long for the room a
//!   page has left, from UTF-8 source byte `offset` of `total`, never
//!   splitting a scalar; the next part follows at its end. A text is whole
//!   once a part reaches `total`.
//!
//! The root object holds `state`, the job's terminal state; `failure`, the
//! job's compact failure or `null`; and `payload`, `null` for a result that
//! is its terminal state alone, else the `cleaned` or `interrupted` result
//! with every member its Rust type holds, in declaration order. The end of
//! the result is the page whose `complete` is `true`.
//!
//! **Pages.** A page holds at most [`CONTENT_BYTES`] of encoded segments,
//! JSON escaping counted exactly as written, inside an envelope of at most
//! [`ENVELOPE_BYTES`], so every page is within the 65 536-byte frame
//! payload. Its `start` and `next` cursors are positions in the result
//! ([`Position`]); a page ends before the first segment that does not fit,
//! or inside a text, and a page with nothing written yet always takes at
//! least one scalar of the text it starts, so a field of any length is
//! delivered in finitely many pages.
//!
//! **Traversal.** A position addresses the next segment directly: element
//! indices are followed into the result's own collections, so a page
//! resumes without visiting anything before it, and a complete traversal is
//! linear in what it delivers. The cursor keeps its next position and the
//! last page's start and sequence only: that page can be delivered again,
//! identically, or the traversal restarted from the beginning; no history
//! of pages is kept.

#[cfg(all(test, target_os = "linux"))]
pub(super) mod tests;

use std::io::{self, Write};

use super::encode::{self, Backing};
use super::{MAX_MESSAGE_BYTES, owners};
use crate::jobs::{ResultId, ResultReader};
#[cfg(target_os = "linux")]
use crate::{
    durable::resumable::UnrecordedOutcome,
    generated::cleanup::{Cleaned, End, Rounds},
    generated::registration::{Ineligible, Settlement, Shortfall},
    generated::result::Generated,
    generated::{CreateOutcome, OutputResult},
    jobs::{CleanupAction, Disposition, IssueRefused, JobState, Need, Unrecorded},
    persistence::generated::Authority,
    persistence::records::ItemOutcome,
    recovery::legacy::{ReconciliationRequest, Relinquished},
    recovery::{Condition, Presence},
};

/// The schema of the segments.
pub const SCHEMA: u64 = 1;
/// The encoded segment content one page holds at most.
pub const CONTENT_BYTES: usize = 61_440;
/// The page envelope and continuation allowance.
pub const ENVELOPE_BYTES: usize = 4_096;
const _: () = assert!(CONTENT_BYTES + ENVELOPE_BYTES == MAX_MESSAGE_BYTES);
/// The smallest content budget a page may be encoded with: room for the
/// largest fixed part of any segment and a scalar of its text.
pub const MIN_CONTENT_BYTES: usize = 1_024;
/// The nesting a position addresses: a condition's reconciliation request's
/// item's paths are the deepest segments.
pub const DEPTH: usize = 8;
/// A text part shorter than this is not started on a page that already
/// holds segments: the next page takes it whole or in a long part.
const MIN_PART_BYTES: usize = 256;

/// A position in a result: the index of each enclosing level, outermost
/// first, and the UTF-8 byte offset into the text it names. Written as eight
/// dot-separated canonical decimals, a colon and the offset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    path: [u32; DEPTH],
    offset: u64,
}

/// The longest written position.
const POSITION_BYTES: usize = DEPTH * 10 + (DEPTH - 1) + 1 + 20;

impl Position {
    pub const BEGIN: Position = Position {
        path: [0; DEPTH],
        offset: 0,
    };

    pub fn parse(text: &str) -> Option<Position> {
        let (path, offset) = text.split_once(':')?;
        let mut position = Position {
            path: [0; DEPTH],
            offset: owners::parse_decimal(offset)?,
        };
        let mut parts = path.split('.');
        for level in &mut position.path {
            *level = u32::try_from(owners::parse_decimal(parts.next()?)?).ok()?;
        }
        parts.next().is_none().then_some(position)
    }

    fn put<S: Sink>(&self, sink: &mut S) -> io::Result<()> {
        for (level, index) in self.path.iter().enumerate() {
            if level > 0 {
                sink.put(b".")?;
            }
            put_decimal(sink, u64::from(*index))?;
        }
        sink.put(b":")?;
        put_decimal(sink, self.offset)
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        let mut count = Vec::new();
        self.put(&mut count).unwrap();
        String::from_utf8(count).unwrap()
    }
}

/// The delivery cursor of one retained result: its one reader, the
/// sequence of the next page, where that page starts (`None` once the last
/// page was delivered), and the last page's sequence and start, for its
/// exact repeat. Owned by the result's retained-result descriptor.
pub struct Cursor {
    reader: ResultReader,
    sequence: u64,
    next: Option<Position>,
    previous: Option<(u64, Position)>,
}

impl Cursor {
    pub fn new(reader: ResultReader) -> Cursor {
        Cursor {
            reader,
            sequence: 0,
            next: Some(Position::BEGIN),
            previous: None,
        }
    }

    pub fn result(&self) -> ResultId {
        self.reader.id()
    }

    /// Whether every page of the result was asked for.
    pub fn complete(&self) -> bool {
        self.next.is_none()
    }

    /// The sequence and start of the page `request` asks for, and whether
    /// it advances the cursor (a repeat does not).
    fn plan(&self, request: Request) -> Result<(u64, Position, bool), PageRefused> {
        match request {
            Request::First if self.previous.is_none() => Ok((self.sequence, Position::BEGIN, true)),
            Request::First => Err(PageRefused::CursorRequired),
            Request::Restart => Ok((self.sequence, Position::BEGIN, true)),
            Request::From(start) if self.next == Some(start) => Ok((self.sequence, start, true)),
            Request::From(start) => match self.previous {
                Some((sequence, previous)) if previous == start => Ok((sequence, start, false)),
                _ => Err(PageRefused::CursorMismatch),
            },
        }
    }
}

/// Which page a request asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// The first page, before any page was delivered.
    First,
    /// The page starting at this position: the next one, or the last one
    /// again.
    From(Position),
    /// The first page again, explicitly: the traversal starts over.
    Restart,
}

/// Why no page was encoded; the cursor is unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageRefused {
    /// A page was delivered already: the request must name a start.
    CursorRequired,
    /// The start is neither the next page's nor the last page's.
    CursorMismatch,
    /// The result holds a payload this schema does not represent.
    Unrepresentable,
    /// The page could not be encoded within its frame.
    Encoding,
}

/// What a page request names in its reply.
pub struct Header {
    pub id: u64,
    pub job_id: u64,
    pub result: ResultId,
}

/// What a delivered page held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delivered {
    pub sequence: u64,
    pub segments: usize,
    pub complete: bool,
}

/// Where encoded bytes go: the reply's frame storage, or a count of what
/// writing would add, so a segment's exact length is known before it is
/// written.
trait Sink {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()>;
}

impl Sink for Backing {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.write_all(bytes)
    }
}

struct Count(usize);

impl Sink for Count {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0 += bytes.len();
        Ok(())
    }
}

#[cfg(test)]
impl Sink for Vec<u8> {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.extend_from_slice(bytes);
        Ok(())
    }
}

fn put_decimal<S: Sink>(sink: &mut S, mut value: u64) -> io::Result<()> {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    sink.put(&digits[at..])
}

/// What one scalar occupies once escaped as JSON text: quotes, reverse
/// solidi and the named controls two bytes, other controls six (`\u00XX`),
/// everything else its UTF-8 bytes, written unescaped.
fn escaped_len(scalar: char) -> usize {
    match scalar {
        '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => 2,
        scalar if (scalar as u32) < 0x20 => 6,
        scalar => scalar.len_utf8(),
    }
}

fn put_escaped<S: Sink>(sink: &mut S, text: &str) -> io::Result<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = text.as_bytes();
    let mut plain = 0;
    for (at, scalar) in text.char_indices() {
        let short: &[u8] = match scalar {
            '"' => b"\\\"",
            '\\' => b"\\\\",
            '\u{8}' => b"\\b",
            '\u{c}' => b"\\f",
            '\n' => b"\\n",
            '\r' => b"\\r",
            '\t' => b"\\t",
            scalar if (scalar as u32) < 0x20 => {
                sink.put(&bytes[plain..at])?;
                let code = scalar as usize;
                sink.put(&[b'\\', b'u', b'0', b'0', HEX[code >> 4], HEX[code & 15]])?;
                plain = at + 1;
                continue;
            }
            _ => continue,
        };
        sink.put(&bytes[plain..at])?;
        sink.put(short)?;
        plain = at + 1;
    }
    sink.put(&bytes[plain..])
}

/// The end of the longest part of `text` from `from` whose escaped form
/// fits `room` bytes, at a scalar boundary, and that escaped length.
fn fitting(text: &str, from: usize, room: usize) -> (usize, usize) {
    let mut used = 0;
    let mut end = from;
    for scalar in text[from..].chars() {
        let len = escaped_len(scalar);
        if used + len > room {
            break;
        }
        used += len;
        end += scalar.len_utf8();
    }
    (end, used)
}

/// One segment's value.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum Leaf<'v> {
    Null,
    Bool(bool),
    Unsigned(u64),
    Signed(i64),
    Keyword(&'v str),
    Digest(&'v [u8; 32]),
    Open(Option<&'static str>),
    Close,
    ArrayStart(usize),
    ArrayEnd,
}

impl Leaf<'_> {
    fn kind(&self) -> u8 {
        match self {
            Leaf::Null => b'n',
            Leaf::Bool(_) => b'b',
            Leaf::Unsigned(_) => b'u',
            Leaf::Signed(_) => b'i',
            Leaf::Keyword(_) => b'k',
            Leaf::Digest(_) => b'h',
            Leaf::Open(_) => b'o',
            Leaf::Close => b'z',
            Leaf::ArrayStart(_) => b'a',
            Leaf::ArrayEnd => b'y',
        }
    }
}

fn put_head<S: Sink>(sink: &mut S, comma: bool, member: &str, indices: &[u32], kind: u8) -> io::Result<()> {
    if comma {
        sink.put(b",")?;
    }
    sink.put(b"[\"")?;
    put_escaped(sink, member)?;
    sink.put(b"\",[")?;
    for (at, index) in indices.iter().enumerate() {
        if at > 0 {
            sink.put(b",")?;
        }
        put_decimal(sink, u64::from(*index))?;
    }
    sink.put(b"],\"")?;
    sink.put(&[kind, b'"'])
}

fn put_leaf<S: Sink>(sink: &mut S, comma: bool, member: &str, indices: &[u32], leaf: &Leaf<'_>) -> io::Result<()> {
    put_head(sink, comma, member, indices, leaf.kind())?;
    match leaf {
        Leaf::Null | Leaf::Close | Leaf::ArrayEnd => {}
        Leaf::Bool(value) => sink.put(if *value { b",true" } else { b",false" })?,
        Leaf::Unsigned(value) => {
            sink.put(b",\"")?;
            put_decimal(sink, *value)?;
            sink.put(b"\"")?;
        }
        Leaf::Signed(value) => {
            sink.put(b",\"")?;
            if *value < 0 {
                sink.put(b"-")?;
            }
            put_decimal(sink, value.unsigned_abs())?;
            sink.put(b"\"")?;
        }
        Leaf::Keyword(name) => {
            sink.put(b",\"")?;
            put_escaped(sink, name)?;
            sink.put(b"\"")?;
        }
        Leaf::Digest(digest) => {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let mut hex = [0u8; 64];
            for (at, byte) in digest.iter().enumerate() {
                hex[2 * at] = HEX[usize::from(byte >> 4)];
                hex[2 * at + 1] = HEX[usize::from(byte & 15)];
            }
            sink.put(b",\"")?;
            sink.put(&hex)?;
            sink.put(b"\"")?;
        }
        Leaf::Open(None) => sink.put(b",null")?,
        Leaf::Open(Some(variant)) => {
            sink.put(b",\"")?;
            put_escaped(sink, variant)?;
            sink.put(b"\"")?;
        }
        Leaf::ArrayStart(count) => {
            sink.put(b",\"")?;
            put_decimal(sink, *count as u64)?;
            sink.put(b"\"")?;
        }
    }
    sink.put(b"]")
}

/// A complete text: `[member, indices, "s", text]`.
fn put_text<S: Sink>(sink: &mut S, comma: bool, member: &str, indices: &[u32], text: &str) -> io::Result<()> {
    put_head(sink, comma, member, indices, b's')?;
    sink.put(b",\"")?;
    put_escaped(sink, text)?;
    sink.put(b"\"]")
}

/// One part of a text: `[member, indices, "t", offset, total, part]`.
fn put_part<S: Sink>(
    sink: &mut S,
    comma: bool,
    member: &str,
    indices: &[u32],
    (offset, total): (usize, usize),
    part: &str,
) -> io::Result<()> {
    put_head(sink, comma, member, indices, b't')?;
    sink.put(b",\"")?;
    put_decimal(sink, offset as u64)?;
    sink.put(b"\",\"")?;
    put_decimal(sink, total as u64)?;
    sink.put(b"\",\"")?;
    put_escaped(sink, part)?;
    sink.put(b"\"]")
}

/// Why a page's walk stopped before the end of the result.
enum Stop {
    /// The page is full; [`Walk::stop`] is where the next one starts.
    Full,
    Failed(io::Error),
}

type Flow = Result<(), Stop>;

/// One page's walk over the result: from its start position, writing each
/// segment that fits its remaining room.
struct Walk<'b> {
    out: &'b mut Backing,
    room: usize,
    written: usize,
    start: Position,
    /// Set while the walk descends to its start; a level then begins at the
    /// start's index rather than at its first child.
    resuming: bool,
    path: [u32; DEPTH],
    depth: usize,
    indices: [u32; DEPTH],
    nested: usize,
    stop: Option<Position>,
    /// The children each level visited: the work of a page.
    #[cfg(test)]
    visits: u64,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Walk<'_> {
    fn failed(why: &str) -> Stop {
        Stop::Failed(io::Error::other(why.to_owned()))
    }

    /// The page is full before the current segment, or at `offset` inside
    /// its text.
    fn full(&mut self, offset: usize) -> Stop {
        let mut path = [0; DEPTH];
        path[..self.depth].copy_from_slice(&self.path[..self.depth]);
        self.stop = Some(Position {
            path,
            offset: offset as u64,
        });
        Stop::Full
    }

    /// Visits the `count` children of the current level in order, from the
    /// start's index while resuming.
    fn each(&mut self, count: usize, mut child: impl FnMut(&mut Self, usize) -> Flow) -> Flow {
        let level = self.depth;
        if level >= DEPTH {
            return Err(Self::failed("the result nests deeper than its cursor addresses"));
        }
        let first = if self.resuming { self.start.path[level] as usize } else { 0 };
        for index in first..count {
            self.path[level] =
                u32::try_from(index).map_err(|_| Self::failed("a collection exceeds the cursor's indices"))?;
            self.depth = level + 1;
            #[cfg(test)]
            {
                self.visits += 1;
            }
            let flow = child(self, index);
            self.depth = level;
            flow?;
            self.resuming = false;
        }
        self.resuming = false;
        Ok(())
    }

    fn leaf(&mut self, member: &'static str, leaf: Leaf<'_>) -> Flow {
        let comma = self.written > 0;
        let indices = self.indices;
        let indices = &indices[..self.nested];
        let mut count = Count(0);
        put_leaf(&mut count, comma, member, indices, &leaf).map_err(Stop::Failed)?;
        if count.0 > self.room {
            if self.written == 0 {
                return Err(Self::failed("a segment exceeds an empty page"));
            }
            return Err(self.full(0));
        }
        put_leaf(self.out, comma, member, indices, &leaf).map_err(Stop::Failed)?;
        self.room -= count.0;
        self.written += 1;
        Ok(())
    }

    fn text(&mut self, member: &'static str, text: &str) -> Flow {
        let from = if self.resuming { self.start.offset as usize } else { 0 };
        if from > text.len() || !text.is_char_boundary(from) {
            return Err(Self::failed("a text offset is not a scalar boundary of its text"));
        }
        let comma = self.written > 0;
        let indices = self.indices;
        let indices = &indices[..self.nested];
        if from == 0 {
            let mut fixed = Count(0);
            put_text(&mut fixed, comma, member, indices, "").map_err(Stop::Failed)?;
            if fixed.0 <= self.room {
                let (end, used) = fitting(text, 0, self.room - fixed.0);
                if end == text.len() {
                    put_text(self.out, comma, member, indices, text).map_err(Stop::Failed)?;
                    self.room -= fixed.0 + used;
                    self.written += 1;
                    return Ok(());
                }
            }
        }
        let mut fixed = Count(0);
        put_part(&mut fixed, comma, member, indices, (from, text.len()), "").map_err(Stop::Failed)?;
        let room = self.room.saturating_sub(fixed.0);
        let (end, used) = fitting(text, from, room);
        let short = end < text.len() && used < MIN_PART_BYTES;
        if self.written > 0 && (end == from || short) {
            return Err(self.full(from));
        }
        if end == from {
            return Err(Self::failed("an empty page has no room for one scalar"));
        }
        put_part(self.out, comma, member, indices, (from, text.len()), &text[from..end]).map_err(Stop::Failed)?;
        self.room -= fixed.0 + used;
        self.written += 1;
        if end < text.len() {
            return Err(self.full(end));
        }
        Ok(())
    }

    fn optional_text(&mut self, member: &'static str, text: Option<&str>) -> Flow {
        match text {
            Some(text) => self.text(member, text),
            None => self.leaf(member, Leaf::Null),
        }
    }

    fn unsigned(&mut self, member: &'static str, value: u64) -> Flow {
        self.leaf(member, Leaf::Unsigned(value))
    }

    fn boolean(&mut self, member: &'static str, value: bool) -> Flow {
        self.leaf(member, Leaf::Bool(value))
    }

    fn keyword(&mut self, member: &'static str, name: &str) -> Flow {
        self.leaf(member, Leaf::Keyword(name))
    }

    fn optional_keyword(&mut self, member: &'static str, name: Option<&str>) -> Flow {
        match name {
            Some(name) => self.keyword(member, name),
            None => self.leaf(member, Leaf::Null),
        }
    }

    /// An object of `members` members, or one variant of a typed choice.
    fn object(
        &mut self,
        member: &'static str,
        variant: Option<&'static str>,
        members: usize,
        mut each: impl FnMut(&mut Self, usize) -> Flow,
    ) -> Flow {
        self.each(members + 2, |walk, at| {
            if at == 0 {
                walk.leaf(member, Leaf::Open(variant))
            } else if at == members + 1 {
                walk.leaf(member, Leaf::Close)
            } else {
                each(walk, at - 1)
            }
        })
    }

    /// A collection of `count` elements, each enclosed by its index.
    fn array(&mut self, member: &'static str, count: usize, mut element: impl FnMut(&mut Self, usize) -> Flow) -> Flow {
        self.each(count + 2, |walk, at| {
            if at == 0 {
                walk.leaf(member, Leaf::ArrayStart(count))
            } else if at == count + 1 {
                walk.leaf(member, Leaf::ArrayEnd)
            } else {
                if walk.nested >= DEPTH {
                    return Err(Self::failed("the result nests deeper than its cursor addresses"));
                }
                walk.indices[walk.nested] = u32::try_from(at - 1)
                    .map_err(|_| Self::failed("a collection exceeds the cursor's indices"))?;
                walk.nested += 1;
                let flow = element(walk, at - 1);
                walk.nested -= 1;
                flow
            }
        })
    }
}

const PAGE_TYPE: &str = r#"{"type":"result_page","id":"#;
const PAGE_JOB: &str = r#","job_id":"#;
const PAGE_SESSION: &str = r#","result":{"session":""#;
const PAGE_RESULT_JOB: &str = r#"","job":""#;
const PAGE_SCHEMA: &str = r#""},"schema":1,"sequence":""#;
const PAGE_START: &str = r#"","start":""#;
const PAGE_SEGMENTS: &str = r#"","segments":["#;
const PAGE_NEXT: &str = r#"],"next":"#;
const PAGE_COMPLETE: &str = r#","complete":"#;
/// The largest envelope: identifiers at their limits (exchange and job
/// identifiers within 2^53, result identity and sequence at 20 digits), the
/// longest positions and `false`.
pub const MAX_ENVELOPE_BYTES: usize = PAGE_TYPE.len()
    + 16
    + PAGE_JOB.len()
    + 16
    + PAGE_SESSION.len()
    + 20
    + PAGE_RESULT_JOB.len()
    + 20
    + PAGE_SCHEMA.len()
    + 20
    + PAGE_START.len()
    + POSITION_BYTES
    + PAGE_SEGMENTS.len()
    + PAGE_NEXT.len()
    + 2
    + POSITION_BYTES
    + PAGE_COMPLETE.len()
    + "false}".len();
const _: () = assert!(MAX_ENVELOPE_BYTES <= ENVELOPE_BYTES);
const _: () = assert!(SCHEMA == 1, "the envelope writes schema 1");

/// Encodes the page `request` asks for into `backing`, as one complete
/// frame, within `content` bytes of segments ([`MIN_CONTENT_BYTES`] to
/// [`CONTENT_BYTES`]; production uses the latter). A forward page advances
/// the cursor; a repeat leaves it as it was. Refused, the cursor unchanged
/// and `backing` holding no frame, for a start the cursor does not hold or a
/// payload of no represented type.
#[cfg(target_os = "linux")]
pub fn page(
    backing: &mut Backing,
    header: &Header,
    cursor: &mut Cursor,
    request: Request,
    content: usize,
) -> Result<Delivered, PageRefused> {
    let content = content.clamp(MIN_CONTENT_BYTES, CONTENT_BYTES);
    let (sequence, start, forward) = cursor.plan(request)?;
    let payload = match cursor.reader.payload() {
        None => None,
        Some(payload) => Some(payload.downcast_ref::<Generated>().ok_or(PageRefused::Unrepresentable)?),
    };
    let encoded = (|| -> io::Result<(Option<Position>, usize)> {
        encode::open(backing)?;
        backing.put(PAGE_TYPE.as_bytes())?;
        put_decimal(backing, header.id)?;
        backing.put(PAGE_JOB.as_bytes())?;
        put_decimal(backing, header.job_id)?;
        backing.put(PAGE_SESSION.as_bytes())?;
        put_decimal(backing, header.result.session)?;
        backing.put(PAGE_RESULT_JOB.as_bytes())?;
        put_decimal(backing, header.result.job)?;
        backing.put(PAGE_SCHEMA.as_bytes())?;
        put_decimal(backing, sequence)?;
        backing.put(PAGE_START.as_bytes())?;
        start.put(backing)?;
        backing.put(PAGE_SEGMENTS.as_bytes())?;
        let mut walk = Walk {
            out: &mut *backing,
            room: content,
            written: 0,
            start,
            resuming: true,
            path: [0; DEPTH],
            depth: 0,
            indices: [0; DEPTH],
            nested: 0,
            stop: None,
            #[cfg(test)]
            visits: 0,
        };
        let next = match result(&mut walk, cursor.reader.state(), payload) {
            Ok(()) => None,
            Err(Stop::Full) => Some(
                walk.stop
                    .ok_or_else(|| io::Error::other("a full page without the position of the next"))?,
            ),
            Err(Stop::Failed(error)) => return Err(error),
        };
        #[cfg(test)]
        tests::visited(walk.visits);
        let segments = walk.written;
        backing.put(PAGE_NEXT.as_bytes())?;
        match &next {
            Some(next) => {
                backing.put(b"\"")?;
                next.put(backing)?;
                backing.put(b"\"")?;
            }
            None => backing.put(b"null")?,
        }
        backing.put(PAGE_COMPLETE.as_bytes())?;
        backing.put(if next.is_none() { b"true}" } else { b"false}" })?;
        encode::close(backing)?;
        Ok((next, segments))
    })();
    let (next, segments) = encoded.map_err(|_| PageRefused::Encoding)?;
    if forward {
        cursor.previous = Some((sequence, start));
        cursor.next = next;
        cursor.sequence += 1;
    }
    Ok(Delivered {
        sequence,
        segments,
        complete: next.is_none(),
    })
}

/// The result: the job's terminal state, its compact failure and the
/// payload its last step installed, if any.
#[cfg(target_os = "linux")]
fn result(walk: &mut Walk<'_>, state: &JobState, payload: Option<&Generated>) -> Flow {
    walk.each(3, |walk, at| match at {
        0 => walk.keyword("state", state.name()),
        1 => match state {
            JobState::Failed(failure) => walk.text("failure", failure),
            JobState::Queued | JobState::Running | JobState::Succeeded | JobState::Cancelled => {
                walk.leaf("failure", Leaf::Null)
            }
        },
        _ => match payload {
            None => walk.leaf("payload", Leaf::Null),
            Some(Generated::Cleaned(cleaned)) => self::cleaned(walk, cleaned),
            Some(Generated::Interrupted(outcome)) => interrupted(walk, outcome),
        },
    })
}

#[cfg(target_os = "linux")]
fn cleaned(walk: &mut Walk<'_>, cleaned: &Cleaned) -> Flow {
    // Every member named, so a member added to the type cannot be left out.
    let Cleaned {
        kind,
        operation,
        registration,
        outputs,
        end,
        issued,
        replayed,
        conditions,
        more,
        observed,
        submitted,
        rounds,
        // Delivered by a category creation's own outcome
        // (`category::creation`): a generated output is never compensated,
        // and a result's settlement is its `end`.
        compensation: _,
        phase: _,
        structure: _,
    } = cleaned;
    walk.object("payload", Some("cleaned"), 12, |walk, at| match at {
        0 => walk.keyword("kind", kind.label),
        1 => walk.text("operation", operation.as_str()),
        2 => settlement(walk, "registration", registration),
        3 => match outputs {
            Some(outputs) => output_list(walk, outputs),
            None => walk.leaf("outputs", Leaf::Null),
        },
        4 => self::end(walk, end),
        5 => walk.unsigned("issued", *issued as u64),
        6 => walk.unsigned("replayed", *replayed as u64),
        7 => walk.array("conditions", conditions.len(), |walk, index| condition(walk, &conditions[index])),
        8 => walk.unsigned("more", *more as u64),
        9 => walk.boolean("observed", *observed),
        10 => walk.boolean("submitted", *submitted),
        _ => {
            let Rounds { delivered, committed } = rounds;
            walk.object("rounds", None, 2, |walk, at| match at {
                0 => walk.unsigned("delivered", *delivered as u64),
                _ => walk.unsigned("committed", *committed as u64),
            })
        }
    })
}

#[cfg(target_os = "linux")]
fn interrupted(walk: &mut Walk<'_>, outcome: &CreateOutcome) -> Flow {
    let CreateOutcome {
        kind,
        operation_id,
        outputs,
        registered,
        refusal,
        phase,
        failure,
        unrecorded,
    } = outcome;
    walk.object("payload", Some("interrupted"), 8, |walk, at| match at {
        0 => walk.keyword("kind", kind.label),
        1 => walk.text("operation", operation_id),
        2 => output_list(walk, outputs),
        3 => match registered {
            Some(registered) => walk.boolean("registered", *registered),
            None => walk.leaf("registered", Leaf::Null),
        },
        4 => walk.optional_text("refusal", refusal.as_deref()),
        5 => walk.optional_keyword("phase", phase.map(|phase| phase.as_str())),
        6 => walk.optional_text("failure", failure.as_deref()),
        _ => match unrecorded {
            Some(unrecorded) => unrecorded_outcome(walk, unrecorded),
            None => walk.leaf("unrecorded", Leaf::Null),
        },
    })
}

#[cfg(target_os = "linux")]
fn output_list(walk: &mut Walk<'_>, outputs: &[OutputResult]) -> Flow {
    walk.array("outputs", outputs.len(), |walk, index| {
        let OutputResult {
            path,
            state,
            size_bytes,
            sha256,
            reason,
            detail,
        } = &outputs[index];
        walk.object("outputs", None, 6, |walk, at| match at {
            0 => walk.text("path", path),
            1 => walk.keyword("state", state.name()),
            2 => walk.unsigned("size_bytes", *size_bytes),
            3 => match sha256 {
                Some(digest) => walk.leaf("sha256", Leaf::Digest(digest)),
                None => walk.leaf("sha256", Leaf::Null),
            },
            4 => walk.optional_keyword("reason", reason.map(|reason| reason.name())),
            _ => walk.optional_text("detail", detail.as_deref()),
        })
    })
}

#[cfg(target_os = "linux")]
fn unrecorded_outcome(walk: &mut Walk<'_>, unrecorded: &UnrecordedOutcome) -> Flow {
    let UnrecordedOutcome {
        operation,
        first,
        outcomes,
        recording,
    } = unrecorded;
    walk.object("unrecorded", None, 4, |walk, at| match at {
        0 => walk.text("operation", operation),
        1 => walk.unsigned("first", *first as u64),
        2 => walk.array("outcomes", outcomes.len(), |walk, index| item_outcome(walk, "outcomes", &outcomes[index])),
        _ => self::recording(walk, recording),
    })
}

#[cfg(target_os = "linux")]
fn item_outcome(walk: &mut Walk<'_>, member: &'static str, outcome: &ItemOutcome) -> Flow {
    let ItemOutcome {
        state,
        stage_name,
        stage_length,
        retained_slot,
        retained_kind,
        pending,
        detail,
    } = outcome;
    walk.object(member, None, 7, |walk, at| match at {
        0 => walk.keyword("state", state.as_str()),
        1 => walk.optional_text("stage_name", stage_name.as_deref()),
        2 => match stage_length {
            Some(length) => walk.unsigned("stage_length", *length),
            None => walk.leaf("stage_length", Leaf::Null),
        },
        3 => walk.optional_text("retained_slot", retained_slot.as_deref()),
        4 => walk.optional_keyword("retained_kind", retained_kind.map(|kind| kind.as_str())),
        5 => walk.boolean("pending", *pending),
        _ => walk.optional_text("detail", detail.as_deref()),
    })
}

/// The database settlement of a write that did not commit.
#[cfg(target_os = "linux")]
fn recording(walk: &mut Walk<'_>, recording: &Unrecorded) -> Flow {
    let Unrecorded {
        disposition,
        unresolved,
        failure,
        earlier,
        uncertain,
        detail,
    } = recording;
    walk.object("recording", None, 6, |walk, at| match at {
        0 => match disposition {
            Disposition::NotApplied(failure) => walk.object("disposition", Some("not_applied"), 1, |walk, _| {
                walk.optional_keyword("failure", failure.map(|failure| failure.name()))
            }),
            Disposition::Committed | Disposition::Uncertain | Disposition::Unauthorized => {
                walk.object("disposition", Some(disposition.name()), 0, |_, _| Ok(()))
            }
        },
        1 => walk.keyword("unresolved", unresolved.name()),
        2 => walk.optional_keyword("failure", failure.map(|failure| failure.name())),
        3 => walk.optional_keyword("earlier", earlier.map(|failure| failure.name())),
        4 => walk.boolean("uncertain", *uncertain),
        _ => walk.text("detail", detail),
    })
}

#[cfg(target_os = "linux")]
fn need(walk: &mut Walk<'_>, member: &'static str, need: &Need) -> Flow {
    let Need { count, bytes } = need;
    walk.object(member, None, 2, |walk, at| match at {
        0 => walk.unsigned("count", *count as u64),
        _ => walk.unsigned("bytes", *bytes),
    })
}

#[cfg(target_os = "linux")]
fn shortfall(walk: &mut Walk<'_>, shortfall: &Shortfall) -> Flow {
    let Shortfall { resource, needed, held } = shortfall;
    walk.object("shortfall", None, 3, |walk, at| match at {
        0 => walk.keyword("resource", resource.name()),
        1 => need(walk, "needed", needed),
        _ => need(walk, "held", held),
    })
}

#[cfg(target_os = "linux")]
fn settlement(walk: &mut Walk<'_>, member: &'static str, settlement: &Settlement) -> Flow {
    let failure = |failure: &Option<crate::persistence::Failure>| failure.map(|failure| failure.name());
    match settlement {
        Settlement::NotRequired => walk.object(member, Some("not_required"), 0, |_, _| Ok(())),
        Settlement::Committed { reply, replayed } => walk.object(member, Some("committed"), 2, |walk, at| match at {
            0 => walk.text("reply", reply),
            _ => walk.boolean("replayed", *replayed),
        }),
        Settlement::Refused { reason, replayed } => walk.object(member, Some("refused"), 2, |walk, at| match at {
            0 => walk.text("reason", reason),
            _ => walk.boolean("replayed", *replayed),
        }),
        Settlement::Unconfirmed => walk.object(member, Some("unconfirmed"), 0, |_, _| Ok(())),
        Settlement::Unresolved { failure: class, detail } => {
            walk.object(member, Some("unresolved"), 2, |walk, at| match at {
                0 => walk.optional_keyword("failure", failure(class)),
                _ => walk.text("detail", detail),
            })
        }
        Settlement::Uncertain {
            failure: class,
            shared,
            detail,
        } => walk.object(member, Some("uncertain"), 3, |walk, at| match at {
            0 => walk.optional_keyword("failure", failure(class)),
            1 => walk.boolean("shared", *shared),
            _ => walk.text("detail", detail),
        }),
        Settlement::Persistent {
            failure: class,
            shared,
            detail,
        } => walk.object(member, Some("persistent"), 3, |walk, at| match at {
            0 => walk.optional_keyword("failure", failure(class)),
            1 => walk.boolean("shared", *shared),
            _ => walk.text("detail", detail),
        }),
        Settlement::Unauthorized { authority, detail } => {
            walk.object(member, Some("unauthorized"), 2, |walk, at| match at {
                0 => walk.keyword(
                    "authority",
                    match authority {
                        Authority::Generation => "generation",
                        Authority::Operation => "operation",
                    },
                ),
                _ => walk.text("detail", detail),
            })
        }
        Settlement::Contradicted(detail) => {
            walk.object(member, Some("contradicted"), 1, |walk, _| walk.text("detail", detail))
        }
        Settlement::Ineligible(why) => walk.object(member, Some("ineligible"), 1, |walk, _| match why {
            Ineligible::NoRound => walk.object("ineligible", Some("no_round"), 0, |_, _| Ok(())),
            Ineligible::Closed => walk.object("ineligible", Some("closed"), 0, |_, _| Ok(())),
            Ineligible::Removal => walk.object("ineligible", Some("removal"), 0, |_, _| Ok(())),
            Ineligible::Missing => walk.object("ineligible", Some("missing"), 0, |_, _| Ok(())),
            Ineligible::WrongKind { label } => {
                walk.object("ineligible", Some("wrong_kind"), 1, |walk, _| walk.text("label", label))
            }
        }),
        Settlement::Unreserved(short) => {
            walk.object(member, Some("unreserved"), 1, |walk, _| shortfall(walk, short))
        }
    }
}

#[cfg(target_os = "linux")]
fn action_name(action: CleanupAction) -> &'static str {
    match action {
        CleanupAction::Restore => "restore",
        CleanupAction::Dispose => "dispose",
        CleanupAction::RemoveCandidate => "remove_candidate",
        CleanupAction::RemoveSlot => "remove_slot",
        CleanupAction::RemoveDirectory => "remove_directory",
        CleanupAction::ClearPreparation => "clear_preparation",
        CleanupAction::Compensate => "compensate",
    }
}

#[cfg(target_os = "linux")]
fn refusal_name(refused: IssueRefused) -> &'static str {
    match refused {
        IssueRefused::Retiring => "retiring",
        IssueRefused::NotOwned => "not_owned",
        IssueRefused::Unrecordable => "unrecordable",
    }
}

#[cfg(target_os = "linux")]
fn end(walk: &mut Walk<'_>, end: &End) -> Flow {
    let name = end.name();
    match end {
        End::Settled { outcome, replayed } => walk.object("end", Some(name), 2, |walk, at| match at {
            0 => walk.keyword("outcome", outcome),
            _ => walk.boolean("replayed", *replayed),
        }),
        End::AlreadySettled(outcome) => {
            walk.object("end", Some(name), 1, |walk, _| walk.optional_text("outcome", outcome.as_deref()))
        }
        End::Unresolved | End::Stopped | End::Acted => walk.object("end", Some(name), 0, |_, _| Ok(())),
        End::Unavailable(detail) | End::Withheld(detail) => {
            walk.object("end", Some(name), 1, |walk, _| walk.text("detail", detail))
        }
        End::Unreserved(short) => walk.object("end", Some(name), 1, |walk, _| shortfall(walk, short)),
        End::NotIssued {
            action,
            refused,
            recording,
        } => walk.object("end", Some(name), 3, |walk, at| match at {
            0 => walk.keyword("action", action_name(*action)),
            1 => walk.keyword("refused", refusal_name(*refused)),
            _ => match recording {
                Some(recording) => self::recording(walk, recording),
                None => walk.leaf("recording", Leaf::Null),
            },
        }),
        End::PlanUnrecorded(recording) => {
            walk.object("end", Some(name), 1, |walk, _| self::recording(walk, recording))
        }
        End::Unrecorded {
            action,
            ordinal,
            outcome,
            directory,
            recording,
        } => walk.object("end", Some(name), 5, |walk, at| match at {
            0 => walk.keyword("action", action_name(*action)),
            1 => match ordinal {
                Some(ordinal) => walk.unsigned("ordinal", u64::from(*ordinal)),
                None => walk.leaf("ordinal", Leaf::Null),
            },
            2 => match outcome {
                Some(outcome) => item_outcome(walk, "outcome", outcome),
                None => walk.leaf("outcome", Leaf::Null),
            },
            3 => walk.optional_keyword("directory", *directory),
            _ => self::recording(walk, recording),
        }),
    }
}

/// A condition with an item's ordinal and one text.
#[cfg(target_os = "linux")]
fn located(walk: &mut Walk<'_>, variant: &'static str, ordinal: u32, member: &'static str, text: &str) -> Flow {
    walk.object("conditions", Some(variant), 2, |walk, at| match at {
        0 => walk.unsigned("ordinal", u64::from(ordinal)),
        _ => walk.text(member, text),
    })
}

/// The members of a variant that has none.
#[cfg(target_os = "linux")]
fn none(_: &mut Walk<'_>, _: usize) -> Flow {
    Ok(())
}

#[cfg(target_os = "linux")]
fn condition(walk: &mut Walk<'_>, condition: &Condition) -> Flow {
    const MEMBER: &str = "conditions";
    match condition {
        Condition::Unavailable(detail) => walk.object(MEMBER, Some("unavailable"), 1, |walk, _| walk.text("detail", detail)),
        Condition::UnadoptedDirectory => walk.object(MEMBER, Some("unadopted_directory"), 0, none),
        Condition::RegistrationDue(request) => walk.object(MEMBER, Some("registration_due"), 1, |walk, _| {
            let crate::persistence::registration::RegistrationRequest {
                operation_id,
                generation,
                round,
                permit_token,
            } = request;
            walk.object("request", None, 4, |walk, at| match at {
                0 => walk.text("operation_id", operation_id.as_str()),
                1 => walk.text("generation", generation),
                2 => walk.unsigned("round", u64::from(*round)),
                _ => walk.text("permit_token", permit_token),
            })
        }),
        Condition::RegistrationRefused { round } => {
            walk.object(MEMBER, Some("registration_refused"), 1, |walk, _| walk.unsigned("round", u64::from(*round)))
        }
        Condition::RegistrationUnresolved {
            round,
            failure,
            recoverable,
            uncertain,
            detail,
        } => walk.object(MEMBER, Some("registration_unresolved"), 5, |walk, at| match at {
            0 => walk.unsigned("round", u64::from(*round)),
            1 => walk.keyword("failure", failure),
            2 => walk.boolean("recoverable", *recoverable),
            3 => walk.boolean("uncertain", *uncertain),
            _ => walk.text("detail", detail),
        }),
        Condition::Uncertain { ordinal, path } => located(walk, "uncertain", *ordinal, "path", path),
        Condition::Retained { ordinal, path } => located(walk, "retained", *ordinal, "path", path),
        Condition::RestorationRefused { ordinal, path, error } => {
            walk.object(MEMBER, Some("restoration_refused"), 3, |walk, at| match at {
                0 => walk.unsigned("ordinal", u64::from(*ordinal)),
                1 => walk.text("path", path),
                _ => walk.text("error", error),
            })
        }
        Condition::KeptStage { ordinal, path } => located(walk, "kept_stage", *ordinal, "path", path),
        Condition::CompensationDue { ordinal, path } => located(walk, "compensation_due", *ordinal, "path", path),
        Condition::CandidateDue { ordinal, stage } => located(walk, "candidate_due", *ordinal, "stage", stage),
        Condition::PrivateDataMissing => walk.object(MEMBER, Some("private_data_missing"), 0, none),
        Condition::OtherGeneration(presence) => walk.object(MEMBER, Some("other_generation"), 1, |walk, _| match presence {
            Presence::Present => walk.object("presence", Some("present"), 0, |_, _| Ok(())),
            Presence::Absent => walk.object("presence", Some("absent"), 0, |_, _| Ok(())),
            Presence::Unobservable(detail) => {
                walk.object("presence", Some("unobservable"), 1, |walk, _| walk.text("detail", detail))
            }
        }),
        Condition::Residue(detail) => walk.object(MEMBER, Some("residue"), 1, |walk, _| walk.text("detail", detail)),
        Condition::Refused(detail) => walk.object(MEMBER, Some("refused"), 1, |walk, _| walk.text("detail", detail)),
        Condition::ReconciliationDue(request) => {
            walk.object(MEMBER, Some("reconciliation_due"), 1, |walk, _| reconciliation(walk, request))
        }
        Condition::AcceptanceRequired => walk.object(MEMBER, Some("acceptance_required"), 0, none),
        Condition::Unauthorized { ordinal, path } => located(walk, "unauthorized", *ordinal, "path", path),
        Condition::Archived => walk.object(MEMBER, Some("archived"), 0, none),
        Condition::InProgress { job } => walk.object(MEMBER, Some("in_progress"), 1, |walk, _| walk.unsigned("job", *job)),
        Condition::DatabaseFailure {
            failure,
            recoverable,
            detail,
        } => walk.object(MEMBER, Some("database_failure"), 3, |walk, at| match at {
            0 => walk.keyword("failure", failure),
            1 => walk.boolean("recoverable", *recoverable),
            _ => walk.text("detail", detail),
        }),
        Condition::Deferred { detail, never } => walk.object(MEMBER, Some("deferred"), 2, |walk, at| match at {
            0 => walk.text("detail", detail),
            _ => walk.boolean("never", *never),
        }),
    }
}

#[cfg(target_os = "linux")]
fn reconciliation(walk: &mut Walk<'_>, request: &ReconciliationRequest) -> Flow {
    let ReconciliationRequest {
        operation_id,
        project_id,
        root_label,
        generation,
        items,
        acceptance,
        accepted,
    } = request;
    walk.object("request", None, 7, |walk, at| match at {
        0 => walk.text("operation_id", operation_id.as_str()),
        1 => match project_id {
            Some(project) => walk.leaf("project_id", Leaf::Signed(*project)),
            None => walk.leaf("project_id", Leaf::Null),
        },
        2 => walk.text("root_label", root_label),
        3 => walk.text("generation", generation),
        4 => walk.array("items", items.len(), |walk, index| {
            let crate::recovery::legacy::RequestedItem { ordinal, state, paths } = &items[index];
            walk.object("items", None, 3, |walk, at| match at {
                0 => walk.unsigned("ordinal", u64::from(*ordinal)),
                1 => walk.keyword("state", state.as_str()),
                _ => walk.array("paths", paths.len(), |walk, path| walk.text("paths", &paths[path])),
            })
        }),
        5 => walk.boolean("acceptance", *acceptance),
        _ => walk.array("accepted", accepted.len(), |walk, index| {
            let (variant, ordinal, member, text) = match &accepted[index] {
                Relinquished::KeptStage { ordinal, stage } => ("kept_stage", ordinal, "stage", stage),
                Relinquished::Unauthorized { ordinal, path } => ("unauthorized", ordinal, "path", path),
                Relinquished::Uncertain { ordinal, path } => ("uncertain", ordinal, "path", path),
                Relinquished::Unreconciled { ordinal, path } => ("unreconciled", ordinal, "path", path),
            };
            walk.object("accepted", Some(variant), 2, |walk, at| match at {
                0 => walk.unsigned("ordinal", u64::from(*ordinal)),
                _ => walk.text(member, text),
            })
        }),
    })
}
