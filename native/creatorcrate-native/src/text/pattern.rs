//! Text patterns, written and matched as JavaScript's regular expressions are.
//!
//! What is redacted from the application's log was always decided by such
//! patterns, in what was stored and in what a page shows, so the Core decides
//! by the same ones: the same alternatives in the same order, greedy unless
//! said otherwise, with the same white space and the same ASCII-only word
//! characters and case.
//!
//! **Compiled when the Core is.** A [`Pattern`] is a constant: its program
//! lies in the executable, a mistake in it does not compile, and matching
//! compiles and allocates nothing.
//!
//! **Bounded.** A match goes back through a stack of fixed size, reserved with
//! its [`Matcher`], and takes at most [`STEPS`] steps. A text that would need
//! more is [`Exhausted`], which is no answer: whoever redacts takes it for a
//! match of everything.
//!
//! **What is written.** Literals, `\` escapes, sets with ranges, `\s`, `\S`,
//! `\w` and `\d`, `(...)`, `(?:...)`, `|`, `*`, `+`, `?`, `{m,n}` of a set,
//! `{0,n}` of a group, `*?` of a set, `^`, `$`, `\b`, `\1`, `(?=...)`,
//! `(?!...)`, and `(?<!...)` of one set. Nothing else compiles. A group that
//! is repeated has to take at least one character.

/// How far back a match can go. Every pattern here goes back at most twice for
/// each two characters it takes of a text as long as a page shows
/// (2,000 UTF-16 units), and a few times beside.
const FRAMES: usize = 2304;
/// The most steps of one match.
const STEPS: u32 = 20_000_000;
/// The bytes a [`Matcher`] holds.
pub const MATCHER_BYTES: u64 = (FRAMES * size_of::<Frame>()) as u64 + crate::specification::ALLOCATION_OVERHEAD;
/// A repeat without an upper bound.
const ENDLESS: u16 = u16::MAX;
/// Where the groups of a match begin and end: the whole match's own ends are
/// not among them.
const SLOTS: usize = 6;
const UNSET: u32 = u32::MAX;

/// JavaScript's white space beyond ASCII.
const fn wide_space(c: char) -> bool {
    matches!(
        c,
        '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

/// Whether `c` is white space to JavaScript.
pub const fn space(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ') || wide_space(c)
}

/// A set of characters: each of ASCII, and of the others the white space and
/// all the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Set {
    ascii: [u64; 2],
    spaces: bool,
    others: bool,
}

const NONE: Set = Set { ascii: [0; 2], spaces: false, others: false };
const EVERY: Set = Set { ascii: [u64::MAX; 2], spaces: true, others: true };

impl Set {
    const fn with(mut self, byte: u8) -> Set {
        assert!(byte < 128, "a pattern is written in ASCII");
        self.ascii[(byte >> 6) as usize] |= 1 << (byte & 63);
        self
    }

    const fn range(mut self, from: u8, to: u8) -> Set {
        assert!(from <= to, "a range ends after it begins");
        let mut byte = from;
        while byte <= to {
            self = self.with(byte);
            byte += 1;
        }
        self
    }

    const fn or(self, other: Set) -> Set {
        Set {
            ascii: [self.ascii[0] | other.ascii[0], self.ascii[1] | other.ascii[1]],
            spaces: self.spaces || other.spaces,
            others: self.others || other.others,
        }
    }

    const fn not(self) -> Set {
        Set { ascii: [!self.ascii[0], !self.ascii[1]], spaces: !self.spaces, others: !self.others }
    }

    /// With the other case of each letter it has.
    const fn folded(mut self) -> Set {
        let mut letter = 0;
        while letter < 26 {
            if self.has(b'a' + letter) || self.has(b'A' + letter) {
                self = self.with(b'a' + letter).with(b'A' + letter);
            }
            letter += 1;
        }
        self
    }

    const fn has(&self, byte: u8) -> bool {
        self.ascii[(byte >> 6) as usize & 1] & (1 << (byte & 63)) != 0
    }

    /// The bytes the character of `text` at `at` takes, if the set has it.
    #[inline]
    fn takes(&self, text: &str, at: usize) -> Option<usize> {
        let byte = *text.as_bytes().get(at)?;
        if byte < 128 {
            return self.has(byte).then_some(1);
        }
        let c = text[at..].chars().next()?;
        (if wide_space(c) { self.spaces } else { self.others }).then(|| c.len_utf8())
    }
}

const SPACE: Set = NONE.range(b'\t', b'\r').with(b' ').or(Set { ascii: [0; 2], spaces: true, others: false });
const DIGIT: Set = NONE.range(b'0', b'9');
const WORD: Set = DIGIT.range(b'a', b'z').range(b'A', b'Z').with(b'_');

/// One step of a program. A jump is relative to its own place.
#[derive(Clone, Copy, Debug)]
enum Op {
    One(Set),
    Repeat { set: Set, least: u16, most: u16, lazy: bool },
    /// Goes on at the first, and at the second once that failed.
    Split(i16, i16),
    Jump(i16),
    Start,
    End,
    Boundary,
    /// No character of the set comes right before.
    NotAfter(Set),
    /// Whether the program of the next `length` steps matches from here.
    Ahead { wanted: bool, length: u16 },
    Save(u8),
    /// The text of a group again.
    Same(u8),
    Accept,
}

struct Parser<const N: usize> {
    text: &'static [u8],
    at: usize,
    ops: [Op; N],
    length: usize,
    folded: bool,
    groups: u8,
}

impl<const N: usize> Parser<N> {
    const fn peek(&self) -> u8 {
        if self.at < self.text.len() { self.text[self.at] } else { 0 }
    }

    const fn next(&mut self) -> u8 {
        assert!(self.at < self.text.len(), "the pattern ends early");
        self.at += 1;
        self.text[self.at - 1]
    }

    const fn expect(&mut self, byte: u8) {
        assert!(self.next() == byte, "the pattern is not well formed");
    }

    const fn emit(&mut self, op: Op) {
        assert!(self.length < N, "the pattern needs a larger program");
        self.ops[self.length] = op;
        self.length += 1;
    }

    /// Puts `op` before what was written from `at` on, whose jumps all stay
    /// within it.
    const fn insert(&mut self, at: usize, op: Op) {
        self.emit(op);
        let mut to = self.length - 1;
        while to > at {
            self.ops[to] = self.ops[to - 1];
            to -= 1;
        }
        self.ops[at] = op;
    }

    const fn set(&self, set: Set) -> Set {
        if self.folded { set.folded() } else { set }
    }

    const fn alternatives(&mut self) {
        let start = self.length;
        self.sequence();
        if self.peek() == b'|' {
            self.at += 1;
            self.insert(start, Op::Split(1, (self.length - start + 2) as i16));
            let jump = self.length;
            self.emit(Op::Jump(0));
            self.alternatives();
            self.ops[jump] = Op::Jump((self.length - jump) as i16);
        }
    }

    const fn sequence(&mut self) {
        while self.at < self.text.len() && self.peek() != b'|' && self.peek() != b')' {
            self.term();
        }
    }

    const fn escaped(&mut self) -> Set {
        match self.next() {
            b's' => SPACE,
            b'S' => SPACE.not(),
            b'w' => WORD,
            b'd' => DIGIT,
            b'r' => NONE.with(b'\r'),
            b'n' => NONE.with(b'\n'),
            letter if letter.is_ascii_alphanumeric() => panic!("the pattern has an unknown escape"),
            byte => NONE.with(byte),
        }
    }

    /// A set in brackets, the first of which was read.
    const fn bracketed(&mut self) -> Set {
        let negated = self.peek() == b'^';
        if negated {
            self.at += 1;
        }
        let mut set = NONE;
        while self.peek() != b']' {
            let byte = self.next();
            if byte == b'\\' {
                set = set.or(self.escaped());
            } else if self.peek() == b'-' && self.at + 1 < self.text.len() && self.text[self.at + 1] != b']' {
                self.at += 1;
                let to = self.next();
                set = set.range(byte, to);
            } else {
                set = set.with(byte);
            }
        }
        self.at += 1;
        let set = self.set(set);
        if negated { set.not() } else { set }
    }

    const fn number(&mut self) -> u16 {
        let mut number = 0;
        assert!(self.peek().is_ascii_digit(), "a count is a number");
        while self.peek().is_ascii_digit() {
            number = number * 10 + (self.next() - b'0') as u16;
        }
        number
    }

    /// The counts after a term, if any.
    const fn counts(&mut self) -> Option<(u16, u16)> {
        let counts = match self.peek() {
            b'*' => (0, ENDLESS),
            b'+' => (1, ENDLESS),
            b'?' => (0, 1),
            b'{' => {
                self.at += 1;
                let least = self.number();
                let mut most = least;
                if self.peek() == b',' {
                    self.at += 1;
                    most = if self.peek() == b'}' { ENDLESS } else { self.number() };
                }
                assert!(self.peek() == b'}' && least <= most, "the pattern has no such count");
                (least, most)
            }
            _ => return None,
        };
        self.at += 1;
        Some(counts)
    }

    const fn term(&mut self) {
        let start = self.length;
        match self.next() {
            b'(' if self.peek() == b'?' => {
                self.at += 1;
                match self.next() {
                    b':' => {
                        self.alternatives();
                        self.expect(b')');
                    }
                    b'<' => {
                        self.expect(b'!');
                        let set = match self.next() {
                            b'[' => self.bracketed(),
                            b'\\' => self.escaped(),
                            byte => self.set(NONE.with(byte)),
                        };
                        self.expect(b')');
                        return self.emit(Op::NotAfter(set));
                    }
                    kind => {
                        assert!(kind == b'=' || kind == b'!', "the pattern has an unknown group");
                        self.emit(Op::Accept);
                        self.alternatives();
                        self.emit(Op::Accept);
                        self.expect(b')');
                        self.ops[start] = Op::Ahead { wanted: kind == b'=', length: (self.length - start - 1) as u16 };
                        return;
                    }
                }
            }
            b'(' => {
                let group = self.groups;
                self.groups += 1;
                assert!((group as usize) < SLOTS / 2, "the pattern has too many groups");
                self.emit(Op::Save(2 * group));
                self.alternatives();
                self.expect(b')');
                self.emit(Op::Save(2 * group + 1));
            }
            b'[' => {
                let set = self.bracketed();
                self.emit(Op::One(set));
            }
            b'\\' if self.peek() == b'b' => {
                self.at += 1;
                return self.emit(Op::Boundary);
            }
            b'\\' if self.peek().is_ascii_digit() => {
                let group = self.next() - b'0';
                assert!(group > 0 && group <= self.groups, "the pattern repeats a group it does not have");
                return self.emit(Op::Same(group - 1));
            }
            b'\\' => {
                let set = self.escaped();
                self.emit(Op::One(set));
            }
            b'^' => return self.emit(Op::Start),
            b'$' => return self.emit(Op::End),
            b'.' | b'*' | b'+' | b'?' | b'{' | b'}' | b']' => panic!("the pattern is not well formed"),
            byte => {
                let set = self.set(NONE.with(byte));
                self.emit(Op::One(set));
            }
        }
        let Some((least, most)) = self.counts() else { return };
        let body = self.length - start;
        if body == 1
            && let Op::One(set) = self.ops[start]
        {
            let lazy = self.peek() == b'?';
            if lazy {
                assert!(most == ENDLESS, "only an endless repeat is lazy");
                self.at += 1;
            }
            self.ops[start] = Op::Repeat { set, least, most, lazy };
            return;
        }
        match (least, most) {
            (0, ENDLESS) => {
                self.insert(start, Op::Split(1, (body + 2) as i16));
                self.emit(Op::Jump(-((body + 1) as i16)));
            }
            (1, ENDLESS) => self.emit(Op::Split(-(body as i16), 1)),
            (0, most) => {
                let ops = self.ops;
                self.length = start;
                let mut left = most as usize;
                while left > 0 {
                    self.emit(Op::Split(1, (left * (body + 1)) as i16));
                    let mut at = 0;
                    while at < body {
                        self.emit(ops[start + at]);
                        at += 1;
                    }
                    left -= 1;
                }
            }
            _ => panic!("the pattern repeats a group as none here is"),
        }
    }

    /// What a match from the step `at` on can begin with.
    const fn first(&self, at: usize) -> Set {
        match self.ops[at] {
            Op::One(set) => set,
            Op::Repeat { set, least: 0, .. } => set.or(self.first(at + 1)),
            Op::Repeat { set, .. } => set,
            Op::Split(a, b) => self.first(offset(at, a)).or(self.first(offset(at, b))),
            Op::Jump(by) => self.first(offset(at, by)),
            Op::Start | Op::End | Op::Boundary | Op::NotAfter(_) | Op::Save(_) => self.first(at + 1),
            Op::Ahead { length, .. } => self.first(at + 1 + length as usize),
            Op::Same(_) | Op::Accept => EVERY,
        }
    }
}

const fn offset(at: usize, by: i16) -> usize {
    (at as i64 + by as i64) as usize
}

/// A compiled pattern, of a program of at most `N` steps.
pub struct Pattern<const N: usize> {
    ops: [Op; N],
    /// What a match can begin with.
    first: Set,
    /// Whether it matches at the beginning of a text or not at all.
    anchored: bool,
}

impl<const N: usize> Pattern<N> {
    const fn compiled(text: &'static str, folded: bool) -> Pattern<N> {
        let mut parser = Parser { text: text.as_bytes(), at: 0, ops: [Op::Accept; N], length: 0, folded, groups: 0 };
        parser.alternatives();
        assert!(parser.at == parser.text.len(), "the pattern closes a group it does not open");
        parser.emit(Op::Accept);
        Pattern { first: parser.first(0), anchored: matches!(parser.ops[0], Op::Start), ops: parser.ops }
    }

    /// The pattern `text`.
    pub const fn new(text: &'static str) -> Pattern<N> {
        Pattern::compiled(text, false)
    }

    /// The pattern `text`, whatever the case (`i`).
    pub const fn caseless(text: &'static str) -> Pattern<N> {
        Pattern::compiled(text, true)
    }
}

/// Where a match can go back to.
#[derive(Clone, Copy)]
enum Frame {
    Branch { step: u16, at: u32 },
    /// A repeat that may give back a character, down to `least`.
    Fewer { step: u16, at: u32, least: u32 },
    /// A lazy repeat that may take one more.
    More { step: u16, at: u32 },
    Saved { slot: u8, value: u32 },
}

/// A text needs more than a match may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exhausted;

/// One match: its span and its groups.
#[derive(Clone, Copy, Debug)]
pub struct Found {
    pub start: usize,
    pub end: usize,
    slots: [u32; SLOTS],
}

impl Found {
    /// The text of the group `number`, from 1; nothing if it took no part.
    pub fn group<'t>(&self, text: &'t str, number: usize) -> &'t str {
        match self.slots[2 * number - 2..2 * number] {
            [start, end] if start != UNSET && end != UNSET => &text[start as usize..end as usize],
            _ => "",
        }
    }
}

/// What matching holds.
pub struct Matcher {
    stack: Vec<Frame>,
    slots: [u32; SLOTS],
    steps: u32,
}

impl Matcher {
    /// A matcher, its stack reserved; `None` where that cannot be allocated.
    pub fn new() -> Option<Matcher> {
        let mut stack = Vec::new();
        stack.try_reserve_exact(FRAMES).ok()?;
        Some(Matcher { stack, slots: [UNSET; SLOTS], steps: 0 })
    }

    fn push(&mut self, frame: Frame) -> Result<(), Exhausted> {
        if self.stack.len() == FRAMES {
            return Err(Exhausted);
        }
        self.stack.push(frame);
        Ok(())
    }

    /// Where the program `ops`, from its beginning, ends in `text` from `at`.
    fn run(&mut self, ops: &[Op], text: &str, at: usize) -> Result<Option<usize>, Exhausted> {
        let floor = self.stack.len();
        let ended = self.attempt(ops, text, at, floor);
        self.stack.truncate(floor);
        ended
    }

    fn attempt(&mut self, ops: &[Op], text: &str, mut at: usize, floor: usize) -> Result<Option<usize>, Exhausted> {
        let bytes = text.as_bytes();
        let word = |at: usize| bytes.get(at).is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_');
        let mut step = 0;
        loop {
            self.steps += 1;
            if self.steps > STEPS {
                return Err(Exhausted);
            }
            let holds = match ops[step] {
                Op::One(set) => match set.takes(text, at) {
                    Some(taken) => {
                        at += taken;
                        true
                    }
                    None => false,
                },
                Op::Repeat { set, least, most, lazy } => {
                    let (mut count, mut fewest) = (0u16, at);
                    let wanted = if lazy { least } else { most };
                    while count < wanted
                        && let Some(taken) = set.takes(text, at)
                    {
                        at += taken;
                        // A count that is not limited stops at its largest.
                        count = if most == ENDLESS { (count + 1).min(ENDLESS - 1) } else { count + 1 };
                        if count <= least {
                            fewest = at;
                        }
                    }
                    if count >= least {
                        if lazy {
                            self.push(Frame::More { step: step as u16, at: at as u32 })?;
                        } else if at > fewest {
                            self.push(Frame::Fewer { step: step as u16 + 1, at: at as u32, least: fewest as u32 })?;
                        }
                        true
                    } else {
                        false
                    }
                }
                Op::Split(first, second) => {
                    self.push(Frame::Branch { step: offset(step, second) as u16, at: at as u32 })?;
                    step = offset(step, first);
                    continue;
                }
                Op::Jump(by) => {
                    step = offset(step, by);
                    continue;
                }
                Op::Start => at == 0,
                Op::End => at == bytes.len(),
                Op::Boundary => (at > 0 && word(at - 1)) != word(at),
                Op::NotAfter(set) => text[..at].chars().next_back().is_none_or(|c| set.takes(text, at - c.len_utf8()).is_none()),
                Op::Ahead { wanted, length } => {
                    let body = &ops[step + 1..=step + length as usize];
                    let holds = self.run(body, text, at)?.is_some() == wanted;
                    if holds {
                        step += length as usize;
                    }
                    holds
                }
                Op::Save(slot) => {
                    let value = std::mem::replace(&mut self.slots[slot as usize], at as u32);
                    self.push(Frame::Saved { slot, value })?;
                    true
                }
                Op::Same(group) => {
                    let [start, end] = [self.slots[2 * group as usize], self.slots[2 * group as usize + 1]];
                    let again = if start == UNSET || end == UNSET { &[][..] } else { &bytes[start as usize..end as usize] };
                    let holds = bytes[at..].starts_with(again);
                    if holds {
                        at += again.len();
                    }
                    holds
                }
                Op::Accept => return Ok(Some(at)),
            };
            if holds {
                step += 1;
                continue;
            }
            loop {
                if self.stack.len() == floor {
                    return Ok(None);
                }
                match self.stack.pop() {
                    None => return Ok(None),
                    Some(Frame::Saved { slot, value }) => self.slots[slot as usize] = value,
                    Some(Frame::Branch { step: other, at: there }) => {
                        (step, at) = (other as usize, there as usize);
                        break;
                    }
                    Some(Frame::Fewer { step: after, at: there, least }) => {
                        at = there as usize - text[..there as usize].chars().next_back().map_or(0, char::len_utf8);
                        step = after as usize;
                        if at > least as usize {
                            self.push(Frame::Fewer { step: after, at: at as u32, least })?;
                        }
                        break;
                    }
                    Some(Frame::More { step: repeat, at: there }) => {
                        let Op::Repeat { set, .. } = ops[repeat as usize] else { return Ok(None) };
                        let Some(taken) = set.takes(text, there as usize) else { continue };
                        at = there as usize + taken;
                        self.push(Frame::More { step: repeat, at: at as u32 })?;
                        step = repeat as usize + 1;
                        break;
                    }
                }
            }
        }
    }

    fn found<const N: usize>(&mut self, pattern: &Pattern<N>, text: &str, from: usize) -> Result<Option<Found>, Exhausted> {
        let bytes = text.as_bytes();
        let mut start = from;
        loop {
            if pattern.anchored && start > 0 {
                return Ok(None);
            }
            // To the next character a match can begin with, or the end.
            while start < bytes.len() && pattern.first.takes(text, start).is_none() {
                if pattern.anchored {
                    return Ok(None);
                }
                start += text[start..].chars().next().map_or(1, char::len_utf8);
            }
            self.slots = [UNSET; SLOTS];
            if let Some(end) = self.run(&pattern.ops, text, start)? {
                return Ok(Some(Found { start, end, slots: self.slots }));
            }
            if start >= bytes.len() {
                return Ok(None);
            }
            start += text[start..].chars().next().map_or(1, char::len_utf8);
        }
    }

    /// The first match of `pattern` in `text` at or after `from`.
    pub fn find<const N: usize>(&mut self, pattern: &Pattern<N>, text: &str, from: usize) -> Result<Option<Found>, Exhausted> {
        self.steps = 0;
        self.found(pattern, text, from)
    }

    /// Whether `text` has a match of `pattern`; one that cannot be told has.
    pub fn matches<const N: usize>(&mut self, pattern: &Pattern<N>, text: &str) -> bool {
        self.find(pattern, text, 0).map_or(true, |found| found.is_some())
    }

    /// Writes `text` to `out` with every match of `pattern` as `with` writes
    /// it; `out` is left empty and `false` told where there is none.
    pub fn replace<const N: usize>(
        &mut self,
        pattern: &Pattern<N>,
        text: &str,
        out: &mut String,
        mut with: impl FnMut(&mut Matcher, &Found, &mut String) -> Result<(), Exhausted>,
    ) -> Result<bool, Exhausted> {
        out.clear();
        let mut from = 0;
        while let Some(found) = self.find(pattern, text, from)? {
            out.push_str(&text[from..found.start]);
            with(self, &found, out)?;
            from = found.end;
        }
        if from == 0 {
            return Ok(false);
        }
        out.push_str(&text[from..]);
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
