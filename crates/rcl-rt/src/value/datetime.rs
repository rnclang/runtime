//! The text form of a `datetime` and its parser (values.md, sections 6
//! and 10.1).
//!
//! An instant is a number of seconds since 1970-01-01T00:00:00Z and the
//! nanoseconds of its second. The calendar is the Gregorian calendar for all
//! years, and every day has 86,400 seconds.

/// The seconds of the first instant, `0001-01-01T00:00:00Z`.
pub const MIN_DATETIME_SECS: i64 = -62_135_596_800;
/// The seconds of the last instant, `9999-12-31T23:59:59.999999999Z`.
pub const MAX_DATETIME_SECS: i64 = 253_402_300_799;

const DAY: i64 = 86_400;

/// Whether `secs` and `nanos` give an instant in the range of `datetime`.
pub(super) fn datetime_in_range(secs: i64, nanos: u32) -> bool {
    (MIN_DATETIME_SECS..=MAX_DATETIME_SECS).contains(&secs) && nanos < 1_000_000_000
}

/// The text form of an instant: the time in UTC with `Z`, and a fraction of
/// the second with as few digits as it needs, or none when it is zero.
///
/// The instant must be in the range of `datetime`; another one gives a text
/// that `parse_datetime` does not read.
pub fn format_datetime(secs: i64, nanos: u32) -> String {
    let (year, month, day) = civil_from_days(secs.div_euclid(DAY));
    let time = secs.rem_euclid(DAY);
    let mut out = format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        time / 3600,
        time / 60 % 60,
        time % 60
    );
    if nanos != 0 {
        let fraction = format!("{nanos:09}");
        out.push('.');
        out.push_str(fraction.trim_end_matches('0'));
    }
    out.push('Z');
    out
}

/// Parses the text of `parse[datetime]`, the form of RFC 3339 that
/// values.md, section 6.1, gives:
///
/// ```text
/// YYYY-MM-DD "T" HH:MM:SS ("." 1 to 9 digits)? ("Z" | ("+" | "-") HH:MM)
/// ```
///
/// Gives the seconds and the nanoseconds of the instant. Returns `None` for
/// any other text, for a date that the calendar does not have, for a time
/// or an offset outside its range, and for an instant outside the range of
/// `datetime`.
pub fn parse_datetime(text: &str) -> Option<(i64, u32)> {
    let b = text.as_bytes();
    let year = number(b.get(0..4)?)?;
    let month = number(after(b, 4, b'-', 2)?)?;
    let day = number(after(b, 7, b'-', 2)?)?;
    let hour = number(after(b, 10, b'T', 2)?)?;
    let minute = number(after(b, 13, b':', 2)?)?;
    let second = number(after(b, 16, b':', 2)?)?;
    let mut at = 19;
    let mut nanos = 0;
    if b.get(at) == Some(&b'.') {
        at += 1;
        let len = b[at..].iter().take_while(|c| c.is_ascii_digit()).count();
        if !(1..=9).contains(&len) {
            return None;
        }
        nanos = number(&b[at..at + len])? * 10u32.pow(9 - len as u32);
        at += len;
    }
    let offset = match b.get(at) {
        Some(b'Z') => {
            at += 1;
            0
        }
        Some(&sign @ (b'+' | b'-')) => {
            let hours = number(b.get(at + 1..at + 3)?)?;
            let minutes = number(after(b, at + 3, b':', 2)?)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            at += 6;
            let offset = i64::from(hours * 3600 + minutes * 60);
            if sign == b'-' { -offset } else { offset }
        }
        _ => return None,
    };
    if at != b.len()
        || !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let secs = days_from_civil(i64::from(year), month, day) * DAY
        + i64::from(hour * 3600 + minute * 60 + second)
        - offset;
    datetime_in_range(secs, nanos).then_some((secs, nanos))
}

/// The `len` bytes after the separator `sep` at `at`.
fn after(b: &[u8], at: usize, sep: u8, len: usize) -> Option<&[u8]> {
    if b.get(at) != Some(&sep) {
        return None;
    }
    b.get(at + 1..at + 1 + len)
}

/// The number of a run of ASCII digits, or `None` if a byte is not a digit.
fn number(digits: &[u8]) -> Option<u32> {
    digits.iter().try_fold(0u32, |acc, &d| {
        d.is_ascii_digit().then(|| acc * 10 + u32::from(d - b'0'))
    })
}

fn is_leap(year: u32) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The number of days from 1970-01-01 to a date. The algorithm is
/// `days_from_civil` of Howard Hinnant: years start in March, so that the
/// leap day is the last day of a year.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month = i64::from(month);
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The date of a number of days from 1970-01-01: the inverse of
/// `days_from_civil`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    // The day is 1 to 31 and the month 1 to 12, so both fit.
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_and_dates_are_inverse() {
        let rows = [
            (1970, 1, 1, 0),
            (1969, 12, 31, -1),
            (2000, 2, 29, 11_016),
            (2000, 3, 1, 11_017),
            (1, 1, 1, MIN_DATETIME_SECS / DAY),
            (9999, 12, 31, MAX_DATETIME_SECS / DAY),
            (0, 3, 1, -719_468),
        ];
        for (year, month, day, days) in rows {
            assert_eq!(
                days_from_civil(year, month, day),
                days,
                "{year}-{month}-{day}"
            );
            assert_eq!(civil_from_days(days), (year, month, day), "{days}");
        }
        let first = MIN_DATETIME_SECS / DAY - 1;
        for days in first..=MAX_DATETIME_SECS / DAY + 1 {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days);
        }
    }
}
