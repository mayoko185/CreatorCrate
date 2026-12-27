//! Whether a text is the absolute web address the application accepts as a
//! link (`isValidWebUrl`, src/util/url.js): trimmed, it begins with `http://`
//! or `https://` and something that is neither white space nor a slash, and a
//! browser parses it (the URL Standard's basic parser) to a host.
//!
//! Of a web address only its authority can fail to parse: what follows is
//! encoded, whatever it is. So the authority is found as the parser finds it,
//! then its port and its host are checked by the standard's rules, a domain,
//! an IPv4 and an IPv6 address each by its own.
//!
//! **Domains beyond ASCII** are mapped with the compatibility forms and case
//! mapping the Core has ([`super`]), without the standard's own table (IDNA).
//! What that table forbids and those rules do not know, such as a character
//! no Unicode version assigns, is accepted here. A link is only ever shown and
//! opened by a browser, which then refuses it itself.

use std::borrow::Cow;

use super::{decompose, rank, reorder};
use crate::persistence::category::management::js_trim;

/// Whether `text` is such an address. The empty text is no link, which is for
/// the caller to tell apart.
pub fn valid(text: &str) -> bool {
    let trimmed = js_trim(text);
    let scheme = |name: &str| trimmed.get(..name.len()).filter(|start| start.eq_ignore_ascii_case(name)).map(|_| &trimmed[name.len()..]);
    let Some(rest) = scheme("http://").or_else(|| scheme("https://")) else { return false };
    if rest.chars().next().is_none_or(|c| c == '/' || js_trim(c.encode_utf8(&mut [0; 4])).is_empty()) {
        return false;
    }
    // The parser takes no tabs and line breaks, and no control character or
    // space from the end.
    let written: String = rest.chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    let written = written.trim_end_matches(|c: char| c <= ' ');
    // Any number of either slash begins the authority.
    let authority = written.trim_start_matches(['/', '\\']);
    let end = authority.find(['/', '\\', '?', '#']).unwrap_or(authority.len());
    let (_, host_and_port) = authority[..end].rsplit_once('@').unwrap_or(("", &authority[..end]));
    let inside = host_and_port.rfind(']').unwrap_or(0);
    let (name, port) = match host_and_port[inside..].find(':') {
        Some(at) => (&host_and_port[..inside + at], Some(&host_and_port[inside + at + 1..])),
        None => (host_and_port, None),
    };
    port.is_none_or(valid_port) && host(name)
}

fn valid_port(port: &str) -> bool {
    let digits = port.trim_start_matches('0');
    port.bytes().all(|b| b.is_ascii_digit()) && digits.len() <= 5 && digits.parse::<u32>().unwrap_or(0) <= 65_535
}

fn host(name: &str) -> bool {
    if let Some(address) = name.strip_prefix('[') {
        return address.strip_suffix(']').is_some_and(ipv6);
    }
    let decoded = percent_decoded(name);
    let Some(domain) = ascii_form(&decoded) else { return false };
    if domain.is_empty() || domain.chars().any(forbidden) {
        return false;
    }
    if ends_in_a_number(&domain) { ipv4(&domain) } else { true }
}

/// The standard's forbidden domain code points.
fn forbidden(c: char) -> bool {
    c <= ' ' || c == '\u{7f}' || matches!(c, '#' | '/' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '^' | '|' | '%')
}

fn percent_decoded(name: &str) -> Cow<'_, str> {
    if !name.contains('%') {
        return Cow::Borrowed(name);
    }
    let bytes = name.as_bytes();
    let hex = |at: usize| bytes.get(at).and_then(|b| char::from(*b).to_digit(16));
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match (bytes[at], hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                at += 3;
            }
            (byte, ..) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

/// The domain as its labels are compared, or `None` for one no address can
/// have. A label beyond ASCII stands as it is: only whether it is one matters.
fn ascii_form(domain: &str) -> Option<String> {
    let mapped = if domain.is_ascii() { domain.to_ascii_lowercase() } else { compatible(domain)? };
    let sound = mapped.split('.').all(|label| match label.strip_prefix("xn--") {
        Some(encoded) => encoded.is_ascii() && encodes_beyond_ascii(encoded),
        None => label.chars().next().is_none_or(|first| rank(first) == 0),
    });
    sound.then_some(mapped)
}

fn compatible(domain: &str) -> Option<String> {
    let mut parts = Vec::with_capacity(domain.len());
    for c in domain.chars() {
        match c {
            // Ignored between letters: the soft hyphen, joiners and variation
            // selectors.
            '\u{ad}' | '\u{200b}' | '\u{2060}' | '\u{feff}' | '\u{fe00}'..='\u{fe0f}' => {}
            '\u{3002}' | '\u{ff0e}' | '\u{ff61}' => parts.push('.'),
            c => {
                let before = parts.len();
                decompose(c, true, &mut parts);
                let lowered: Vec<char> = parts.drain(before..).flat_map(char::to_lowercase).collect();
                parts.extend(lowered);
            }
        }
    }
    reorder(&mut parts);
    (!parts.iter().copied().any(unusable)).then(|| parts.into_iter().collect())
}

fn unusable(c: char) -> bool {
    !c.is_ascii()
        && (c.is_control()
            || c.is_whitespace()
            || matches!(u32::from(c), 0xe000..=0xf8ff | 0xf0000.. | 0xfdd0..=0xfdef | 0xfffd | 0x200e..=0x200f | 0x202a..=0x202e | 0x2066..=0x2069)
            || u32::from(c) & 0xfffe == 0xfffe)
}

/// Whether the mapping leaves `c` as it is, which a label already written in
/// Punycode must have gone through. One that only decomposes canonically into
/// several characters is composed again.
fn already_mapped(c: char) -> bool {
    let (mut canonical, mut compatible) = (Vec::new(), Vec::new());
    decompose(c, false, &mut canonical);
    decompose(c, true, &mut compatible);
    canonical == compatible && (canonical.len() > 1 || canonical == [c]) && c.to_lowercase().eq([c]) && !unusable(c)
}

/// Whether Punycode (RFC 3492) decodes `encoded` to a label that needed it.
fn encodes_beyond_ascii(encoded: &str) -> bool {
    let (basic, extended) = encoded.rsplit_once('-').unwrap_or(("", encoded));
    let basic = basic.len() as u32;
    let mut length = basic;
    let (mut n, mut i, mut bias) = (128u32, 0u32, 72u32);
    let digits = extended.as_bytes();
    if digits.is_empty() {
        return false;
    }
    let mut at = 0;
    let mut begins_with_mark = false;
    while at < digits.len() {
        let (start, mut weight, mut k) = (i, 1u32, 36u32);
        loop {
            let digit = match digits.get(at) {
                Some(b @ b'a'..=b'z') => u32::from(b - b'a'),
                Some(b @ b'0'..=b'9') => u32::from(b - b'0') + 26,
                _ => return false,
            };
            at += 1;
            let Some(next) = digit.checked_mul(weight).and_then(|more| i.checked_add(more)) else { return false };
            i = next;
            let threshold = k.saturating_sub(bias).clamp(1, 26);
            if digit < threshold {
                break;
            }
            let Some(next) = weight.checked_mul(36 - threshold) else { return false };
            weight = next;
            k += 36;
        }
        length += 1;
        // The bias for the next character.
        let mut delta = if length == basic + 1 { (i - start) / 700 } else { (i - start) / 2 };
        delta += delta / length;
        let mut steps = 0;
        while delta > 455 {
            delta /= 35;
            steps += 36;
        }
        bias = steps + 36 * delta / (delta + 38);
        let Some(next) = n.checked_add(i / length) else { return false };
        n = next;
        i %= length;
        // The first character is the one put before all others last.
        if char::from_u32(n).is_none_or(|c| c.is_ascii() || !already_mapped(c)) {
            return false;
        }
        begins_with_mark = if i == 0 { char::from_u32(n).is_some_and(|c| rank(c) != 0) } else { begins_with_mark };
        i += 1;
    }
    !begins_with_mark
}

/// A number of an IPv4 address: decimal, hexadecimal after `0x`, octal after
/// any other `0`. `None` if it is none.
fn number(part: &str) -> Option<u64> {
    let (digits, radix) = match part.strip_prefix("0x") {
        Some(rest) => (rest, 16),
        None if part.len() > 1 && part.starts_with('0') => (&part[1..], 8),
        None => (part, 10),
    };
    if part.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    // More digits than an address can have are too large, but for zeros.
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() { Some(0) } else { Some(u64::from_str_radix(digits, radix).unwrap_or(u64::MAX)) }
}

/// The domain's labels, without the empty one a final dot leaves.
fn labels(domain: &str) -> Vec<&str> {
    let mut labels: Vec<&str> = domain.split('.').collect();
    if labels.len() > 1 && labels.last() == Some(&"") {
        labels.pop();
    }
    labels
}

fn ends_in_a_number(domain: &str) -> bool {
    if domain == "." {
        return false;
    }
    labels(domain).last().is_some_and(|last| (!last.is_empty() && last.bytes().all(|b| b.is_ascii_digit())) || last.starts_with("0x") && number(last).is_some())
}

fn ipv4(domain: &str) -> bool {
    let parts = labels(domain);
    if parts.len() > 4 {
        return false;
    }
    let Some(numbers) = parts.iter().map(|part| number(part)).collect::<Option<Vec<u64>>>() else { return false };
    let Some((last, first)) = numbers.split_last() else { return false };
    first.iter().all(|number| *number <= 255) && *last < 256u64.pow(5 - numbers.len() as u32)
}

fn ipv6(address: &str) -> bool {
    let bytes = address.as_bytes();
    let at = |index: usize| bytes.get(index).copied();
    let (mut pieces, mut pointer, mut compressed) = (0, 0, false);
    if at(0) == Some(b':') {
        if at(1) != Some(b':') {
            return false;
        }
        (pieces, pointer, compressed) = (1, 2, true);
    }
    while let Some(byte) = at(pointer) {
        if pieces == 8 {
            return false;
        }
        if byte == b':' {
            if compressed {
                return false;
            }
            (pieces, pointer, compressed) = (pieces + 1, pointer + 1, true);
            continue;
        }
        let digits = bytes[pointer..].iter().take(4).take_while(|b| b.is_ascii_hexdigit()).count();
        pointer += digits;
        match at(pointer) {
            Some(b'.') if digits > 0 => {
                let embedded = &address[pointer - digits..];
                let numbers: Vec<&str> = embedded.split('.').collect();
                let sound = |part: &&str| {
                    !part.is_empty() && part.len() <= 3 && part.bytes().all(|b| b.is_ascii_digit()) && (part.len() == 1 || !part.starts_with('0')) && part.parse::<u16>().is_ok_and(|n| n <= 255)
                };
                if pieces > 6 || numbers.len() != 4 || !numbers.iter().all(sound) {
                    return false;
                }
                pieces += 2;
                break;
            }
            Some(b':') if digits > 0 => {
                pointer += 1;
                if at(pointer).is_none() {
                    return false;
                }
            }
            None if digits > 0 => {}
            _ => return false,
        }
        pieces += 1;
    }
    // A compression stands for at least one piece, counted once above.
    if compressed { pieces <= 8 } else { pieces == 8 }
}

#[cfg(test)]
mod tests;
