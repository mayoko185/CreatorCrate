//! What the application derives from the name a user gives a Project option:
//! its stable value ([`slug`], `slugify` of @sindresorhus/slugify with its
//! defaults) and whether two names are the same name ([`same_name`],
//! `localeCompare(..., 'en-US', { sensitivity: 'accent' })` being 0). Both
//! were always decided with JavaScript's libraries; values already stored
//! were, so the Core gives the same results from the same data ([`tables`]).
//!
//! **Value.** The name is composed (NFC), each character with a replacement
//! is written as that replacement, and what remains loses its diacritics.
//! Words are then told apart as `slugify` tells them, and everything that is
//! not a letter or a digit of ASCII separates them. Only the ASCII result
//! matters, so any other character becomes one that separates.
//!
//! **Same name.** Two names are the same if they differ only in case, in
//! forms Unicode calls compatible, or in characters a collation ignores.
//! Accents distinguish them.
//!
//! A name is at most 100 characters; both work on the few texts of one
//! catalogue.

pub mod pattern;
mod tables;
pub mod weblink;

use std::borrow::Cow;
use std::cmp::Ordering;

/// What a character without an ASCII form is written as: it separates words
/// and matches none of `slugify`'s patterns.
const OTHER: char = '*';

const HANGUL: std::ops::RangeInclusive<char> = '\u{ac00}'..='\u{d7a3}';
/// The first leading consonant and vowel, and the one before the first
/// trailing consonant, of the Hangul syllables.
const LEADING: u32 = 0x1100;
const VOWEL: u32 = 0x1161;
const TRAILING: u32 = 0x11a7;

fn ranged<T>(table: &'static [T], c: char, bounds: impl Fn(&T) -> (char, char)) -> Option<&'static T> {
    let found = table.binary_search_by(|entry| {
        let (from, to) = bounds(entry);
        if to < c {
            Ordering::Less
        } else if from > c {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    });
    found.ok().map(|at| &table[at])
}

fn mapped(table: &'static [(char, &'static str)], c: char) -> Option<&'static str> {
    table.binary_search_by_key(&c, |(from, _)| *from).ok().map(|at| table[at].1)
}

/// The rank of a combining mark's class; 0 for a character that starts a
/// sequence.
fn rank(c: char) -> u8 {
    ranged(&tables::MARKS, c, |(from, to, _)| (*from, *to)).map_or(0, |(_, _, rank)| *rank)
}

/// Appends the full decomposition of `c`, the compatible one if `compatible`.
fn decompose(c: char, compatible: bool, out: &mut Vec<char>) {
    if HANGUL.contains(&c) {
        let index = c as u32 - *HANGUL.start() as u32;
        let parts = [LEADING + index / 588, VOWEL + index % 588 / 28, TRAILING + index % 28];
        let used = if index % 28 == 0 { 2 } else { 3 };
        out.extend(parts[..used].iter().filter_map(|part| char::from_u32(*part)));
        return;
    }
    match tables::DECOMPOSITIONS.binary_search_by_key(&c, |(from, ..)| *from) {
        // A canonical decomposition may still hold a compatible character.
        Ok(at) if tables::DECOMPOSITIONS[at].1 => {
            for part in tables::DECOMPOSITIONS[at].2.chars() {
                match tables::DECOMPOSITIONS.binary_search_by_key(&part, |(from, ..)| *from) {
                    Ok(at) if compatible => out.extend(tables::DECOMPOSITIONS[at].2.chars()),
                    _ => out.push(part),
                }
            }
        }
        Ok(at) if compatible => out.extend(tables::DECOMPOSITIONS[at].2.chars()),
        _ => out.push(c),
    }
}

/// Puts every run of combining marks in its canonical order.
fn reorder(text: &mut [char]) {
    let mut start = 0;
    while start < text.len() {
        if rank(text[start]) == 0 {
            start += 1;
            continue;
        }
        let end = text[start..].iter().position(|c| rank(*c) == 0).map_or(text.len(), |length| start + length);
        text[start..end].sort_by_key(|c| rank(*c));
        start = end;
    }
}

fn compose(first: char, second: char) -> Option<char> {
    let (a, b) = (first as u32, second as u32);
    if (LEADING..LEADING + 19).contains(&a) && (VOWEL..VOWEL + 21).contains(&b) {
        return char::from_u32(*HANGUL.start() as u32 + ((a - LEADING) * 21 + (b - VOWEL)) * 28);
    }
    if HANGUL.contains(&first) && (a - *HANGUL.start() as u32) % 28 == 0 && (TRAILING + 1..TRAILING + 28).contains(&b) {
        return char::from_u32(a + b - TRAILING);
    }
    tables::COMPOSITIONS
        .binary_search_by_key(&(first, second), |(first, second, _)| (*first, *second))
        .ok()
        .map(|at| tables::COMPOSITIONS[at].2)
}

/// [`nfc`], one character after another.
fn composed(text: &str) -> Vec<char> {
    let mut decomposed = Vec::with_capacity(text.len());
    for c in text.chars() {
        decompose(c, false, &mut decomposed);
    }
    reorder(&mut decomposed);
    let mut out: Vec<char> = Vec::with_capacity(decomposed.len());
    let mut starter: Option<usize> = None;
    let mut last = 0;
    for c in decomposed {
        let class = rank(c);
        // A mark is kept from its starter only by one of its own or a higher
        // class before it, a starter by anything between the two.
        let blocked = |at: usize| out.len() > at + 1 && (class == 0 || last >= class);
        if let Some(at) = starter
            && !blocked(at)
            && let Some(both) = compose(out[at], c)
        {
            out[at] = both;
            continue;
        }
        if class == 0 {
            starter = Some(out.len());
        }
        last = class;
        out.push(c);
    }
    out
}

/// `text.normalize('NFC')`.
pub fn nfc(text: &str) -> Cow<'_, str> {
    if text.is_ascii() { Cow::Borrowed(text) } else { Cow::Owned(composed(text).into_iter().collect()) }
}

/// The name in ASCII, as the transliteration leaves it.
fn transliterated(name: &str) -> String {
    let composed = composed(name);
    let mut out = String::with_capacity(composed.len());
    let mut decomposed = Vec::new();
    let mut at = 0;
    while at < composed.len() {
        let rest = &composed[at..];
        let sequence = tables::SEQUENCES.iter().find(|(from, _)| {
            let mut wanted = from.chars();
            rest.iter().zip(&mut wanted).all(|(c, wanted)| *c == wanted) && wanted.next().is_none()
        });
        let (written, taken) = match sequence {
            Some((from, to)) if from.chars().count() <= rest.len() => (Some(*to), from.chars().count()),
            _ => (mapped(&tables::REPLACEMENTS, rest[0]), 1),
        };
        decomposed.clear();
        match written {
            Some(written) => written.chars().for_each(|c| decompose(c, false, &mut decomposed)),
            None => decompose(rest[0], false, &mut decomposed),
        }
        at += taken;
        for &c in &decomposed {
            if ranged(&tables::DIACRITICS, c, |(from, to)| (*from, *to)).is_some() {
                continue;
            }
            out.push(match c {
                c if c.is_ascii() => c,
                c if crate::persistence::category::management::js_trim(c.encode_utf8(&mut [0; 4])).is_empty() => ' ',
                _ => OTHER,
            });
        }
    }
    out
}

/// `text` with a space before every place where `parts` holds of the bytes
/// up to it and from it.
fn separated(text: &str, parts: impl Fn(&[u8], &[u8]) -> bool) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len() + 8);
    for (at, c) in text.char_indices() {
        if parts(&bytes[..at], &bytes[at..]) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// `slugify(name, { lowercase: true })`: lower-case words of ASCII letters
/// and digits, joined by single hyphens; empty if there is none.
pub fn slug(name: &str) -> String {
    let upper = |byte: Option<&u8>| byte.is_some_and(u8::is_ascii_uppercase);
    let lower = |byte: Option<&u8>| byte.is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let digit = |byte: Option<&u8>| byte.is_some_and(u8::is_ascii_digit);
    let last = |before: &[u8], back: usize| before.len().checked_sub(back).map(|at| before[at]);
    let text = transliterated(name);
    // The package's four patterns, one after another: a number after an
    // acronym, an acronym after a word, a capital after a word, and a
    // capitalized word after an acronym (but not the plural `s` of `APIs`).
    let text = separated(&text, |before, from| {
        digit(from.first()) && upper(last(before, 1).as_ref()) && upper(last(before, 2).as_ref())
    });
    let text = separated(&text, |before, from| lower(last(before, 1).as_ref()) && upper(from.first()) && upper(from.get(1)));
    let text = separated(&text, |before, from| lower(last(before, 1).as_ref()) && upper(from.first()));
    let text = separated(&text, |before, from| {
        upper(last(before, 1).as_ref()) && upper(from.first()) && lower(from.get(1)) && from.get(1) != Some(&b's')
    });
    let text = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut apart = false;
    for (at, byte) in bytes.iter().enumerate() {
        // `it's` and `don't` are one word.
        let contraction = *byte == b'\''
            && at > 0
            && bytes[at - 1].is_ascii_alphanumeric()
            && matches!(bytes.get(at + 1), Some(b't' | b's'))
            && bytes.get(at + 2).is_none_or(|b| matches!(b, b' ' | b'\t'..=b'\r'));
        if contraction {
            continue;
        }
        if byte.is_ascii_alphanumeric() {
            if apart && !out.is_empty() {
                out.push('-');
            }
            apart = false;
            out.push(char::from(*byte));
        } else {
            apart = true;
        }
    }
    out
}

/// What a name is compared by. Marks take their canonical order before the
/// compatible forms are written out, as the collation takes them.
fn name_key(name: &str) -> Vec<char> {
    let mut canonical = Vec::with_capacity(name.len());
    for c in name.chars() {
        decompose(c, false, &mut canonical);
    }
    reorder(&mut canonical);
    let mut key = Vec::with_capacity(canonical.len());
    let (mut compatible, mut written) = (Vec::new(), Vec::new());
    for c in canonical {
        written.clear();
        if tables::OWN.binary_search(&c).is_ok() {
            written.push(c);
        } else {
            compatible.clear();
            decompose(c, true, &mut compatible);
            for lowered in compatible.iter().flat_map(|c| c.to_lowercase()) {
                decompose(lowered, true, &mut written);
            }
        }
        for &c in &written {
            if ranged(&tables::IGNORED, c, |(from, to)| (*from, *to)).is_some() {
                continue;
            }
            match mapped(&tables::EQUAL, c) {
                Some(equal) => key.extend(equal.chars()),
                None => key.push(c),
            }
        }
    }
    key
}

/// Whether the two names differ at most in case, compatible forms and
/// ignored characters.
pub fn same_name(a: &str, b: &str) -> bool {
    name_key(a) == name_key(b)
}

#[cfg(test)]
mod tests;
