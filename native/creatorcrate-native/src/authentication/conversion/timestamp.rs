//! The instants historical session timestamps name, as the outgoing
//! implementation reads them (`new Date(text).getTime()`, which is
//! `Date.parse`), for the representations whose absolute instant is
//! determined by the text alone (NAA-WP4-R4):
//!
//! - the ECMAScript date-time string format: `YYYY`, `YYYY-MM` or
//!   `YYYY-MM-DD`, or a signed six-digit year in their place, optionally
//!   followed by `THH:mm`, `THH:mm:ss` or `THH:mm:ss.f` (one to nine
//!   fraction digits, of which the first three count, as V8 reads them)
//!   and then `Z` or `±HH:mm`; `T` and `Z` in either case. A date alone is
//!   UTC; `24:00` (with zero seconds and fraction) is the end of its day.
//!   A day of 29 to 31 beyond its month rolls over into the next month, as
//!   V8's fallback reads it (a date alone still as UTC);
//! - the form `Date.prototype.toUTCString` writes,
//!   `Www, DD Mmm YYYY HH:MM:SS GMT`, or with `UTC` (V8 does not check the
//!   weekday, and rolls a day of 29 to 31 over likewise);
//! - the form `Date.prototype.toString` writes,
//!   `Www Mmm DD YYYY HH:MM:SS GMT±HHMM`, optionally followed by a
//!   parenthesized zone name, which V8 ignores.
//!
//! A date with a time of day and no zone (and a date alone that is not the
//! ECMAScript format, such as `2027/01/02`, which V8's fallback reads as local
//! time) names local time in the outgoing process's zone, which the text does
//! not establish:
//! unrepresentable here, as is every other form, whatever `Date.parse` makes
//! of it. Nothing out of range of a JavaScript `Date` is an instant. A
//! canonical `toISOString` text is one representation among these, not a
//! requirement. The grammar is verified against `Date.parse` itself
//! (`tests::outgoing`).

/// The longest timestamp any accepted representation spells (a
/// `toString` zone name included); a longer stored value cannot be one, so
/// it is classified without being read.
pub(super) const LONGEST: u64 = 128;

/// The largest magnitude of a JavaScript `Date` (ECMAScript time values).
const MAX_TIME_MS: i64 = 8_640_000_000_000_000;
const DAY_MS: i64 = 86_400_000;

/// The instant `text` names in milliseconds since the epoch, or `None` when
/// it is not one of the accepted representations or names no valid instant.
pub(super) fn instant(text: &str) -> Option<i64> {
    if text.len() as u64 > LONGEST || !text.is_ascii() {
        return None;
    }
    let bytes = text.as_bytes();
    let ms = iso(bytes).or_else(|| utc_string(bytes)).or_else(|| date_string(bytes))?;
    (-MAX_TIME_MS..=MAX_TIME_MS).contains(&ms).then_some(ms)
}

/// A cursor over ASCII bytes.
struct Scan<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Scan<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    /// Exactly `count` decimal digits.
    fn digits(&mut self, count: usize) -> Option<i64> {
        let field = self.bytes.get(self.at..self.at + count)?;
        if !field.iter().all(u8::is_ascii_digit) {
            return None;
        }
        self.at += count;
        Some(field.iter().fold(0, |n, d| n * 10 + i64::from(d - b'0')))
    }

    fn done(&self) -> bool {
        self.at == self.bytes.len()
    }
}

fn leap(year: i64) -> bool {
    year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0)
}

fn month_days(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap(year) => 29,
        _ => 28,
    }
}

/// Days from 1970-01-01 to the proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The ECMAScript date-time string format.
fn iso(bytes: &[u8]) -> Option<i64> {
    let mut s = Scan { bytes, at: 0 };
    let year = match s.peek()? {
        sign @ (b'+' | b'-') => {
            s.at += 1;
            let value = s.digits(6)?;
            // The specification names -000000 invalid.
            if sign == b'-' && value == 0 {
                return None;
            }
            if sign == b'-' { -value } else { value }
        }
        _ => s.digits(4)?,
    };
    let (mut month, mut day) = (1, 1);
    if s.eat(b'-') {
        month = s.digits(2)?;
        if s.eat(b'-') {
            day = s.digits(2)?;
        }
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Linear in the day, so a rolled-over day lands in the next month.
    let mut ms = days_from_civil(year, month, day).checked_mul(DAY_MS)?;
    if s.done() {
        // A date alone is UTC.
        return Some(ms);
    }
    if !s.eat(b'T') && !s.eat(b't') {
        return None;
    }
    let hour = s.digits(2)?;
    if !s.eat(b':') {
        return None;
    }
    let minute = s.digits(2)?;
    let (mut second, mut milli, mut fraction_nonzero) = (0, 0, false);
    if s.eat(b':') {
        second = s.digits(2)?;
        if s.eat(b'.') {
            let start = s.at;
            while s.peek().is_some_and(|b| b.is_ascii_digit()) {
                s.at += 1;
            }
            let fraction = &bytes[start..s.at];
            if fraction.is_empty() || fraction.len() > 9 {
                return None;
            }
            milli = fraction.iter().chain(b"000".iter()).take(3).fold(0, |n, d| n * 10 + i64::from(d - b'0'));
            fraction_nonzero = fraction.iter().any(|d| *d != b'0');
        }
    }
    let end_of_day = hour == 24 && minute == 0 && second == 0 && !fraction_nonzero;
    if !(hour < 24 || end_of_day) || minute > 59 || second > 59 {
        return None;
    }
    ms += ((hour * 60 + minute) * 60 + second) * 1000 + milli;
    let offset = match s.peek() {
        Some(b'Z' | b'z') => {
            s.at += 1;
            0
        }
        Some(sign @ (b'+' | b'-')) => {
            s.at += 1;
            let hours = s.digits(2)?;
            if !s.eat(b':') {
                return None;
            }
            let minutes = s.digits(2)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let offset = (hours * 60 + minutes) * 60_000;
            if sign == b'+' { offset } else { -offset }
        }
        // Local time: the zone is not in the text.
        _ => return None,
    };
    if !s.done() {
        return None;
    }
    ms.checked_sub(offset)
}

const WEEKDAYS: [&[u8]; 7] = [b"Sun", b"Mon", b"Tue", b"Wed", b"Thu", b"Fri", b"Sat"];
const MONTHS: [&[u8]; 12] =
    [b"Jan", b"Feb", b"Mar", b"Apr", b"May", b"Jun", b"Jul", b"Aug", b"Sep", b"Oct", b"Nov", b"Dec"];

/// `Www, DD Mmm YYYY HH:MM:SS GMT`, as `toUTCString` writes a four-digit
/// year.
fn utc_string(bytes: &[u8]) -> Option<i64> {
    if bytes.len() != 29 || !WEEKDAYS.contains(&&bytes[0..3]) || &bytes[3..5] != b", " {
        return None;
    }
    let mut s = Scan { bytes, at: 5 };
    let day = s.digits(2)?;
    if !s.eat(b' ') {
        return None;
    }
    let month = MONTHS.iter().position(|name| *name == &bytes[s.at..s.at + 3])? as i64 + 1;
    s.at += 3;
    if !s.eat(b' ') {
        return None;
    }
    let year = s.digits(4)?;
    if !s.eat(b' ') {
        return None;
    }
    let hour = s.digits(2)?;
    let _ = s.eat(b':');
    let minute = s.digits(2)?;
    let _ = s.eat(b':');
    let second = s.digits(2)?;
    if !matches!(&bytes[s.at..], b" GMT" | b" UTC") || &bytes[19..20] != b":" || &bytes[22..23] != b":" {
        return None;
    }
    if !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    days_from_civil(year, month, day).checked_mul(DAY_MS)?.checked_add(((hour * 60 + minute) * 60 + second) * 1000)
}

/// `Www Mmm DD YYYY HH:MM:SS GMT±HHMM`, as `toString` writes a four-digit
/// year, optionally followed by ` (zone name)` without nested parentheses.
fn date_string(bytes: &[u8]) -> Option<i64> {
    if bytes.len() < 33 || !WEEKDAYS.contains(&&bytes[0..3]) || bytes[3] != b' ' {
        return None;
    }
    let month = MONTHS.iter().position(|name| *name == &bytes[4..7])? as i64 + 1;
    let mut s = Scan { bytes, at: 7 };
    if !s.eat(b' ') {
        return None;
    }
    let day = s.digits(2)?;
    if !s.eat(b' ') {
        return None;
    }
    let year = s.digits(4)?;
    if !s.eat(b' ') {
        return None;
    }
    let hour = s.digits(2)?;
    if !s.eat(b':') {
        return None;
    }
    let minute = s.digits(2)?;
    if !s.eat(b':') {
        return None;
    }
    let second = s.digits(2)?;
    if bytes.get(s.at..s.at + 4)? != b" GMT" {
        return None;
    }
    s.at += 4;
    let sign = match s.peek()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    s.at += 1;
    let (zone_hours, zone_minutes) = (s.digits(2)?, s.digits(2)?);
    if !s.done() {
        let rest = &bytes[s.at..];
        let name = rest.strip_prefix(b" (")?.strip_suffix(b")")?;
        if name.is_empty() || name.iter().any(|b| matches!(b, b'(' | b')')) {
            return None;
        }
    }
    if day < 1 || day > month_days(year, month) || hour > 23 || minute > 59 || second > 59 || zone_hours > 23 || zone_minutes > 59 {
        return None;
    }
    let local = days_from_civil(year, month, day).checked_mul(DAY_MS)?.checked_add(((hour * 60 + minute) * 60 + second) * 1000)?;
    local.checked_sub(sign * (zone_hours * 60 + zone_minutes) * 60_000)
}

#[cfg(test)]
mod tests {
    use super::instant;

    #[test]
    fn accepted_representations_name_their_instants() {
        let canonical = instant("2027-01-02T03:04:05.678Z").unwrap();
        assert_eq!(canonical, 1_798_859_045_678);
        for (text, expected) in [
            ("2027-01-02T03:04:05.678Z", canonical),
            ("2027-01-02T03:04:05.678+00:00", canonical),
            ("2027-01-02T04:04:05.678+01:00", canonical),
            ("2027-01-01T22:34:05.678-04:30", canonical),
            ("2027-01-02T03:04:05.6789Z", canonical),
            ("+002027-01-02T03:04:05.678Z", canonical),
            ("2027-01-02T03:04:05Z", canonical - 678),
            ("2027-01-02T03:04Z", canonical - 5678),
            ("2027-01-02", canonical - ((3 * 60 + 4) * 60 + 5) * 1000 - 678),
            ("2027-01-01T24:00:00.000Z", instant("2027-01-02").unwrap()),
            ("Sat, 02 Jan 2027 03:04:05 GMT", canonical - 678),
            ("Mon, 02 Jan 2027 03:04:05 GMT", canonical - 678),
            ("-000001-01-01T00:00:00.000Z", -62_198_755_200_000),
            ("2027-01-02t03:04:05.678z", canonical),
            ("2027-02-30T00:00:00.000Z", 1_803_945_600_000),
            ("2027-02-30", 1_803_945_600_000),
            ("Sat, 30 Feb 2027 03:04:05 GMT", 1_803_956_645_000),
            ("Sat, 02 Jan 2027 03:04:05 UTC", canonical - 678),
            ("Sat Jan 02 2027 03:04:05 GMT+0000 (Coordinated Universal Time)", canonical - 678),
            ("Sat Jan 02 2027 08:34:05 GMT+0530 (India Standard Time)", canonical - 678),
            ("Sat Jan 02 2027 03:04:05 GMT+0000", canonical - 678),
        ] {
            assert_eq!(instant(text), Some(expected), "{text}");
        }
    }

    #[test]
    fn other_texts_name_no_instant() {
        for text in [
            "",
            "yesterday",
            "2027-01-02T03:04:05.678",
            "2027-01-02T03:04:05",
            "2027-02-30T00:00:00.000",
            "2027/01/02",
            "2027-01-32T00:00:00.000Z",
            "2027-13-01T00:00:00.000Z",
            "2027-01-01T24:00:00.001Z",
            "2027-01-01T23:60:00.000Z",
            "2027-01-02T03:04:05.Z",
            "Sat Jan 02 2027 03:04:05 GMT+0000 (nested (zone))",
            "Sat Jan 02 2027 03:04:05",
            "2027-01-02T03:04:05.6789012345Z",
            "-000000-01-01T00:00:00.000Z",
            "+275760-09-13T00:00:00.001Z",
            " 2027-01-02T03:04:05.678Z",
            "Sat, 32 Feb 2027 03:04:05 GMT",
            "Sat, 02 Jan 2027 03:04:05 EST",
        ] {
            assert_eq!(instant(text), None, "{text:?}");
        }
        assert_eq!(instant(&"9".repeat(129)), None);
    }
}
