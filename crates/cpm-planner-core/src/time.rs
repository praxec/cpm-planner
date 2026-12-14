//! The instant type of every stored and emitted time.
//!
//! [`UtcDateTime`] is a UTC instant with nanosecond precision, backed by
//! [`jiff::Timestamp`]. Its text forms are byte-for-byte those of
//! `chrono::DateTime<Utc>`, which cpm-planner used until 0.8 (#168), so plan
//! stores, snapshots, evidence records and tool responses written before
//! the migration read back and print unchanged:
//!
//! - serde and [`Debug`](fmt::Debug): RFC 3339 with `Z`, e.g.
//!   `2026-03-02T09:00:00.500Z`;
//! - [`UtcDateTime::to_rfc3339`]: the same with `+00:00`;
//! - [`Display`](fmt::Display): `2026-03-02 09:00:00.500 UTC`.
//!
//! In all of them the seconds carry no fraction when it is zero, otherwise
//! exactly 3, 6 or 9 digits: the fewest of those that show it exactly.
//! Years outside 0..=9999 are written with a sign (`-0001`).
//!
//! Parsing ([`FromStr`] and serde) accepts what chrono's deserializer
//! accepted, with the same error messages: RFC 3339 with any offset
//! (normalized to UTC), plus chrono's relaxations (`t`/space separators,
//! unpadded fields, whitespace between fields, an offset without its colon,
//! `UTC`, a Unicode minus sign, more than 9 fraction digits, truncated). Two
//! inputs read differently, because a `jiff::Timestamp` cannot hold them:
//! a leap second (`23:59:60`) is the next second, the instant chrono stored
//! for it, and an instant outside jiff's range (about year -9999 to 9999) is
//! refused as out of range.

use core::fmt;
use core::ops::{Add, AddAssign, Sub, SubAssign};
use core::str::FromStr;

pub use jiff::SignedDuration;
use jiff::civil;
use jiff::tz::Offset;

/// A UTC instant whose text forms match `chrono::DateTime<Utc>`; see the
/// [module docs](self).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtcDateTime(jiff::Timestamp);

impl UtcDateTime {
    /// 1970-01-01T00:00:00Z.
    pub const UNIX_EPOCH: Self = Self(jiff::Timestamp::UNIX_EPOCH);

    /// The current system time.
    pub fn now() -> Self {
        Self(jiff::Timestamp::now())
    }

    /// The instant `micros` microseconds after the Unix epoch; `None`
    /// outside the supported range.
    pub fn from_timestamp_micros(micros: i64) -> Option<Self> {
        jiff::Timestamp::from_microsecond(micros).ok().map(Self)
    }

    /// Microseconds since the Unix epoch, rounding leftover nanoseconds
    /// toward negative infinity as chrono did (the stored `*_us` columns).
    pub fn timestamp_micros(self) -> i64 {
        // chrono floors; `as_microsecond` truncates toward zero, which
        // differs before 1970 when there are leftover nanoseconds.
        let micros = self.0.as_nanosecond().div_euclid(1_000);
        i64::try_from(micros).expect("INVARIANT: jiff's range fits in i64 microseconds")
    }

    /// The instant at a UTC calendar date and time; `None` when the date or
    /// time does not exist.
    pub fn from_ymd_hms(
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
    ) -> Option<Self> {
        let dt = civil::DateTime::new(
            i16::try_from(year).ok()?,
            i8::try_from(month).ok()?,
            i8::try_from(day).ok()?,
            i8::try_from(hour).ok()?,
            i8::try_from(minute).ok()?,
            i8::try_from(second).ok()?,
            0,
        )
        .ok()?;
        Offset::UTC.to_timestamp(dt).ok().map(Self)
    }

    /// The UTC calendar date and time of this instant.
    pub fn civil(self) -> civil::DateTime {
        Offset::UTC.to_datetime(self.0)
    }

    /// Days since the Monday of this instant's UTC week (Monday is 0).
    pub fn days_from_monday(self) -> u32 {
        u32::from(
            self.civil()
                .weekday()
                .to_monday_zero_offset()
                .unsigned_abs(),
        )
    }

    /// Whole seconds since UTC midnight.
    pub fn seconds_from_midnight(self) -> u32 {
        let dt = self.civil();
        let [h, m, s] = [dt.hour(), dt.minute(), dt.second()].map(|v| u32::from(v.unsigned_abs()));
        h * 3600 + m * 60 + s
    }

    /// Nanoseconds past the whole second.
    pub fn nanosecond(self) -> u32 {
        self.civil().subsec_nanosecond().unsigned_abs()
    }

    /// `self + duration`, or `None` outside the supported range.
    pub fn checked_add(self, duration: SignedDuration) -> Option<Self> {
        self.0.checked_add(duration).ok().map(Self)
    }

    /// `self - duration`, or `None` outside the supported range.
    pub fn checked_sub(self, duration: SignedDuration) -> Option<Self> {
        self.0.checked_sub(duration).ok().map(Self)
    }

    /// RFC 3339 with a `+00:00` offset, e.g. `2026-03-02T09:00:00.500+00:00`
    /// (chrono's `to_rfc3339`).
    pub fn to_rfc3339(self) -> String {
        Text::new(self, 'T', "+00:00").to_string()
    }

    /// `2026-03-02T09:00Z`: the date column of a markdown snapshot export
    /// (chrono's `%Y-%m-%dT%H:%MZ`).
    pub(crate) fn to_minute_text(self) -> String {
        let dt = self.civil();
        let mut out = String::new();
        // Writing to a String cannot fail.
        let _ = write_year(&mut out, dt.year());
        out.push_str(&format!(
            "-{:02}-{:02}T{:02}:{:02}Z",
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute()
        ));
        out
    }

    /// The underlying [`jiff::Timestamp`].
    pub fn as_jiff(self) -> jiff::Timestamp {
        self.0
    }
}

impl Default for UtcDateTime {
    /// The Unix epoch, like chrono's default.
    fn default() -> Self {
        Self::UNIX_EPOCH
    }
}

impl From<jiff::Timestamp> for UtcDateTime {
    fn from(timestamp: jiff::Timestamp) -> Self {
        Self(timestamp)
    }
}

impl From<UtcDateTime> for jiff::Timestamp {
    fn from(instant: UtcDateTime) -> Self {
        instant.0
    }
}

impl Add<SignedDuration> for UtcDateTime {
    type Output = Self;

    /// Panics outside the supported range; see [`UtcDateTime::checked_add`].
    fn add(self, rhs: SignedDuration) -> Self {
        Self(self.0 + rhs)
    }
}

impl AddAssign<SignedDuration> for UtcDateTime {
    fn add_assign(&mut self, rhs: SignedDuration) {
        *self = *self + rhs;
    }
}

impl Sub<SignedDuration> for UtcDateTime {
    type Output = Self;

    /// Panics outside the supported range; see [`UtcDateTime::checked_sub`].
    fn sub(self, rhs: SignedDuration) -> Self {
        Self(self.0 - rhs)
    }
}

impl SubAssign<SignedDuration> for UtcDateTime {
    fn sub_assign(&mut self, rhs: SignedDuration) {
        *self = *self - rhs;
    }
}

impl Sub for UtcDateTime {
    type Output = SignedDuration;

    fn sub(self, rhs: Self) -> SignedDuration {
        self.0.duration_since(rhs.0)
    }
}

// ── Text ────────────────────────────────────────────────────────────────────

/// One text form: date, `separator`, time, the fraction, `suffix`.
struct Text {
    dt: civil::DateTime,
    separator: char,
    suffix: &'static str,
}

impl Text {
    fn new(instant: UtcDateTime, separator: char, suffix: &'static str) -> Self {
        Self {
            dt: instant.civil(),
            separator,
            suffix,
        }
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let dt = self.dt;
        write_year(f, dt.year())?;
        write!(
            f,
            "-{:02}-{:02}{}{:02}:{:02}:{:02}",
            dt.month(),
            dt.day(),
            self.separator,
            dt.hour(),
            dt.minute(),
            dt.second()
        )?;
        match dt.subsec_nanosecond() {
            0 => {}
            nano if nano % 1_000_000 == 0 => write!(f, ".{:03}", nano / 1_000_000)?,
            nano if nano % 1_000 == 0 => write!(f, ".{:06}", nano / 1_000)?,
            nano => write!(f, ".{nano:09}")?,
        }
        f.write_str(self.suffix)
    }
}

/// chrono's year: four digits within 0..=9999, otherwise signed.
fn write_year(f: &mut impl fmt::Write, year: i16) -> fmt::Result {
    if (0..=9999).contains(&year) {
        write!(f, "{year:04}")
    } else {
        write!(f, "{year:+05}")
    }
}

impl fmt::Debug for UtcDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&Text::new(*self, 'T', "Z"), f)
    }
}

impl fmt::Display for UtcDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&Text::new(*self, ' ', " UTC"), f)
    }
}

impl serde::Serialize for UtcDateTime {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&Text::new(*self, 'T', "Z"))
    }
}

impl<'de> serde::Deserialize<'de> for UtcDateTime {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl serde::de::Visitor<'_> for Visitor {
            type Value = UtcDateTime;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an RFC 3339 formatted date and time string")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<UtcDateTime, E> {
                value.parse().map_err(E::custom)
            }
        }

        deserializer.deserialize_str(Visitor)
    }
}

// ── Parsing ─────────────────────────────────────────────────────────────────

/// Why a date and time did not parse; the messages are chrono's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// A field, the offset or the instant is out of range.
    OutOfRange,
    /// A character where the grammar allows none.
    Invalid,
    /// The input ended early.
    TooShort,
    /// Something follows the offset.
    TooLong,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OutOfRange => "input is out of range",
            Self::Invalid => "input contains invalid characters",
            Self::TooShort => "premature end of input",
            Self::TooLong => "trailing input",
        })
    }
}

impl std::error::Error for ParseError {}

type Scan<'a, T> = Result<(&'a str, T), ParseError>;

/// Between `min` and `max` ASCII digits.
fn number(s: &str, min: usize, max: usize) -> Scan<'_, i64> {
    let bytes = s.as_bytes();
    if bytes.len() < min {
        return Err(ParseError::TooShort);
    }
    let mut n = 0i64;
    for (i, c) in bytes.iter().take(max).copied().enumerate() {
        if !c.is_ascii_digit() {
            return if i < min {
                Err(ParseError::Invalid)
            } else {
                Ok((&s[i..], n))
            };
        }
        n = n
            .checked_mul(10)
            .and_then(|n| n.checked_add(i64::from(c - b'0')))
            .ok_or(ParseError::OutOfRange)?;
    }
    Ok((&s[max.min(bytes.len())..], n))
}

/// An unsigned field of at most `width` digits within `range`, after
/// optional whitespace.
fn field(s: &str, width: usize, range: core::ops::RangeInclusive<i64>) -> Scan<'_, i64> {
    let (s, v) = number(s.trim_start(), 1, width)?;
    if range.contains(&v) {
        Ok((s, v))
    } else {
        Err(ParseError::OutOfRange)
    }
}

/// Four digits, or any number of digits after a sign.
fn year(s: &str) -> Scan<'_, i32> {
    let s = s.trim_start();
    let (s, v) = if let Some(rest) = s.strip_prefix('-') {
        let (s, v) = number(rest, 1, usize::MAX)?;
        (s, 0i64.checked_sub(v).ok_or(ParseError::OutOfRange)?)
    } else if let Some(rest) = s.strip_prefix('+') {
        number(rest, 1, usize::MAX)?
    } else {
        number(s, 1, 4)?
    };
    Ok((s, i32::try_from(v).map_err(|_| ParseError::OutOfRange)?))
}

fn literal<'a>(s: &'a str, lit: &str) -> Result<&'a str, ParseError> {
    if s.len() < lit.len() {
        Err(ParseError::TooShort)
    } else {
        s.strip_prefix(lit).ok_or(ParseError::Invalid)
    }
}

/// `.` and 1 to 9 digits (more are read and dropped), as nanoseconds.
fn fraction(s: &str) -> Scan<'_, i32> {
    let Some(rest) = s.strip_prefix('.') else {
        return Ok((s, 0));
    };
    let (after, v) = number(rest, 1, 9)?;
    let consumed = rest.len() - after.len();
    let scale = 10i64.pow(9 - u32::try_from(consumed).map_err(|_| ParseError::OutOfRange)?);
    let nano = i32::try_from(v * scale).map_err(|_| ParseError::OutOfRange)?;
    Ok((after.trim_start_matches(|c: char| c.is_ascii_digit()), nano))
}

/// `Z`, or a sign, two hour digits, optional colons or spaces and two
/// minute digits, as seconds east of UTC.
fn offset(s: &str) -> Scan<'_, i32> {
    if let Some(b'Z' | b'z') = s.as_bytes().first() {
        return Ok((&s[1..], 0));
    }
    let mut chars = s.chars();
    let negative = match chars.next() {
        Some('+') => false,
        Some('-' | '\u{2212}') => true,
        Some(_) => return Err(ParseError::Invalid),
        None => return Err(ParseError::TooShort),
    };
    let s = chars.as_str();
    let digits = |s: &str| -> Result<(u8, u8), ParseError> {
        match s.as_bytes() {
            [a, b, ..] => Ok((*a, *b)),
            _ => Err(ParseError::TooShort),
        }
    };
    let hours = match digits(s)? {
        (h1 @ b'0'..=b'9', h2 @ b'0'..=b'9') => i32::from((h1 - b'0') * 10 + (h2 - b'0')),
        _ => return Err(ParseError::Invalid),
    };
    let s = s[2..].trim_start_matches(|c: char| c == ':' || c.is_whitespace());
    let minutes = match digits(s)? {
        (m1 @ b'0'..=b'5', m2 @ b'0'..=b'9') => i32::from((m1 - b'0') * 10 + (m2 - b'0')),
        (b'6'..=b'9', b'0'..=b'9') => return Err(ParseError::OutOfRange),
        _ => return Err(ParseError::Invalid),
    };
    let seconds = hours * 3600 + minutes * 60;
    Ok((&s[2..], if negative { -seconds } else { seconds }))
}

impl FromStr for UtcDateTime {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, ParseError> {
        let (s, year) = year(s)?;
        let s = literal(s.trim_start(), "-")?;
        let (s, month) = field(s, 2, 1..=12)?;
        let s = literal(s.trim_start(), "-")?;
        let (s, day) = field(s, 2, 1..=31)?;
        let s = match s.as_bytes().first() {
            Some(b't' | b'T' | b' ') => &s[1..],
            Some(_) => return Err(ParseError::Invalid),
            None => return Err(ParseError::TooShort),
        };
        let (s, hour) = field(s, 2, 0..=23)?;
        let s = literal(s.trim_start(), ":")?;
        let (s, minute) = field(s, 2, 0..=59)?;
        let s = literal(s.trim_start(), ":")?;
        let (s, second) = field(s, 2, 0..=60)?;
        let (s, nano) = fraction(s)?;
        let s = s.trim_start();
        let (s, offset_seconds) = if s.len() >= 3 && s.as_bytes()[..3].eq_ignore_ascii_case(b"UTC")
        {
            (&s[3..], 0)
        } else {
            offset(s)?
        };
        if !s.trim_start().is_empty() {
            return Err(ParseError::TooLong);
        }

        // chrono stored a leap second as the next second.
        let leap = second == 60;
        let narrow = |v: i64| i8::try_from(v).map_err(|_| ParseError::OutOfRange);
        let date = civil::Date::new(
            i16::try_from(year).map_err(|_| ParseError::OutOfRange)?,
            narrow(month)?,
            narrow(day)?,
        )
        .map_err(|_| ParseError::OutOfRange)?;
        let time = civil::Time::new(
            narrow(hour)?,
            narrow(minute)?,
            narrow(if leap { 59 } else { second })?,
            nano,
        )
        .map_err(|_| ParseError::OutOfRange)?;
        if offset_seconds.abs() >= 86_400 {
            return Err(ParseError::OutOfRange);
        }
        let instant = Offset::from_seconds(offset_seconds)
            .and_then(|o| o.to_timestamp(date.to_datetime(time)))
            .map_err(|_| ParseError::OutOfRange)?;
        let instant = if leap {
            instant
                .checked_add(SignedDuration::from_secs(1))
                .map_err(|_| ParseError::OutOfRange)?
        } else {
            instant
        };
        Ok(Self(instant))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> String {
        serde_json::to_string(&s.parse::<UtcDateTime>().expect("parses")).expect("serializes")
    }

    #[test]
    fn a_zero_fraction_is_omitted() {
        assert_eq!(text("2026-03-02T09:00:00.000Z"), "\"2026-03-02T09:00:00Z\"");
    }

    #[test]
    fn a_millisecond_fraction_has_three_digits() {
        assert_eq!(
            text("2026-03-02T09:00:00.5Z"),
            "\"2026-03-02T09:00:00.500Z\""
        );
    }

    #[test]
    fn a_microsecond_fraction_has_six_digits() {
        assert_eq!(
            text("2026-03-02T09:00:00.1234Z"),
            "\"2026-03-02T09:00:00.123400Z\""
        );
    }

    #[test]
    fn a_nanosecond_fraction_has_nine_digits() {
        assert_eq!(
            text("2026-03-02T09:00:00.000000001Z"),
            "\"2026-03-02T09:00:00.000000001Z\""
        );
    }

    #[test]
    fn an_offset_input_is_normalized_to_utc() {
        assert_eq!(
            text("2026-03-02T10:00:00+01:00"),
            "\"2026-03-02T09:00:00Z\""
        );
    }

    #[test]
    fn a_leap_second_is_the_next_second() {
        assert_eq!(text("2026-06-30T23:59:60Z"), "\"2026-07-01T00:00:00Z\"");
    }

    #[test]
    fn a_year_before_zero_is_signed() {
        assert_eq!(
            "0000-01-01T00:00:00+01:00"
                .parse::<UtcDateTime>()
                .expect("parses")
                .to_rfc3339(),
            "-0001-12-31T23:00:00+00:00"
        );
    }

    #[test]
    fn display_is_chrono_display() {
        let t: UtcDateTime = "2026-03-02T10:21:00.000001Z".parse().expect("parses");
        assert_eq!(t.to_string(), "2026-03-02 10:21:00.000001 UTC");
    }

    #[test]
    fn microseconds_round_trip() {
        let t = UtcDateTime::from_timestamp_micros(1_772_445_660_500_000).expect("in range");
        assert_eq!(t.timestamp_micros(), 1_772_445_660_500_000);
    }

    #[test]
    fn microseconds_floor_before_the_epoch() {
        let t: UtcDateTime = "1969-12-31T23:59:54.876543211Z".parse().expect("parses");
        assert_eq!(t.timestamp_micros(), -5_123_457);
    }

    #[test]
    fn serde_round_trips_the_fraction_cases_and_an_offset_input() {
        let inputs = [
            "2026-03-02T09:00:00Z",
            "2026-03-02T09:00:00.250Z",
            "2026-03-02T09:00:00.123456Z",
            "2026-03-02T09:00:00.123456789Z",
            "2026-03-02T10:00:00+01:00",
        ];
        let stable = inputs.iter().all(|input| {
            let first: UtcDateTime = serde_json::from_value(serde_json::json!(input)).unwrap();
            let text = serde_json::to_string(&first).unwrap();
            let again: UtcDateTime = serde_json::from_str(&text).unwrap();
            again == first && serde_json::to_string(&again).unwrap() == text
        });
        assert!(stable);
    }

    #[test]
    fn an_instant_beyond_jiff_range_is_out_of_range() {
        assert_eq!(
            "+10000-01-01T00:00:00Z".parse::<UtcDateTime>(),
            Err(ParseError::OutOfRange)
        );
    }
}
