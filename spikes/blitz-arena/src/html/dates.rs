//! HTML microsyntaxes for form controls: floating-point numbers and dates/times
//! (https://html.spec.whatwg.org/multipage/common-microsyntaxes.html), with the input types'
//! string <-> number conversions.

const DAY_MS: f64 = 86_400_000.0;

/// https://html.spec.whatwg.org/#valid-floating-point-number (the whole string), parsed.
pub fn parse_float(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = 0;
    if b.first() == Some(&b'-') {
        i = 1;
    }
    let digits = |i: &mut usize| {
        let st = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i > st
    };
    let int = digits(&mut i);
    let mut frac = false;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        frac = digits(&mut i);
        if !frac {
            return None;
        }
    }
    if !int && !frac {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
            i += 1;
        }
        if !digits(&mut i) {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    let v: f64 = s.parse().ok()?;
    v.is_finite().then_some(if v == 0.0 { 0.0 } else { v })
}

/// The best representation of the number as a floating-point number (ECMAScript ToString).
pub fn fmt_num(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e21 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

fn num(s: &str, len: std::ops::RangeInclusive<usize>) -> Option<i64> {
    (len.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten()
}

fn leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// "YYYY-MM" (year: 4+ digits, > 0).
pub fn parse_month(s: &str) -> Option<(i64, i64)> {
    let (y, m) = s.rsplit_once('-')?;
    let (y, m) = (num(y, 4..=9)?, num(m, 2..=2)?);
    (y > 0 && (1..=12).contains(&m)).then_some((y, m))
}

/// "YYYY-MM-DD".
pub fn parse_date(s: &str) -> Option<(i64, i64, i64)> {
    let (ym, d) = s.rsplit_once('-')?;
    let (y, m) = parse_month(ym)?;
    let d = num(d, 2..=2)?;
    (1..=days_in_month(y, m)).contains(&d).then_some((y, m, d))
}

/// Days since 1970-01-01 (proleptic Gregorian).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(crate) fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// ISO weekday, Monday = 1.
fn weekday(days: i64) -> i64 {
    (days + 3).rem_euclid(7) + 1
}

fn weeks_in_year(y: i64) -> i64 {
    let jan1 = weekday(days_from_civil(y, 1, 1));
    if jan1 == 4 || (jan1 == 3 && leap(y)) { 53 } else { 52 }
}

/// "YYYY-Www".
pub fn parse_week(s: &str) -> Option<(i64, i64)> {
    let (y, w) = s.split_once("-W")?;
    let (y, w) = (num(y, 4..=9)?, num(w, 2..=2)?);
    (y > 0 && w >= 1 && w <= weeks_in_year(y)).then_some((y, w))
}

/// Days since the epoch of the Monday of week `w` of year `y`.
fn week_start(y: i64, w: i64) -> i64 {
    let jan4 = days_from_civil(y, 1, 4);
    jan4 - (weekday(jan4) - 1) + (w - 1) * 7
}

/// "HH:MM[:SS[.f{1,3}]]" -> milliseconds since midnight.
pub fn parse_time(s: &str) -> Option<f64> {
    let mut parts = s.splitn(3, ':');
    let (h, m) = (num(parts.next()?, 2..=2)?, num(parts.next()?, 2..=2)?);
    if h > 23 || m > 59 {
        return None;
    }
    let mut ms = (h * 3600 + m * 60) as f64 * 1000.0;
    if let Some(sec) = parts.next() {
        let (si, frac) = match sec.split_once('.') {
            Some((a, f)) => (a, Some(f)),
            None => (sec, None),
        };
        let si = num(si, 2..=2)?;
        if si > 59 {
            return None;
        }
        ms += si as f64 * 1000.0;
        if let Some(f) = frac {
            let fv = num(f, 1..=3)?;
            ms += fv as f64 * 10f64.powi(3 - f.len() as i32);
        }
    }
    Some(ms)
}

/// A valid local date and time string ("T" or space) -> ((y, m, d), ms of day).
pub fn parse_local(s: &str) -> Option<((i64, i64, i64), f64)> {
    let i = s.find(['T', ' '])?;
    Some((parse_date(&s[..i])?, parse_time(&s[i + 1..])?))
}

/// The valid normalized local date and time string.
pub fn fmt_local((y, m, d): (i64, i64, i64), ms: f64) -> String {
    format!("{y:04}-{m:02}-{d:02}T{}", fmt_time(ms))
}

/// Shortest time string for milliseconds since midnight.
fn fmt_time(ms: f64) -> String {
    let ms = ms.round() as i64;
    let (h, m, s, f) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    let mut out = format!("{h:02}:{m:02}");
    if s != 0 || f != 0 {
        out += &format!(":{s:02}");
        if f != 0 {
            out += format!(".{f:03}").trim_end_matches('0');
        }
    }
    out
}

/// The type's "convert a string to a number" (valueAsNumber).
pub fn to_number(t: &str, v: &str) -> Option<f64> {
    match t {
        // A user-typed number may keep a leading '+' (sanitization only runs on set values).
        "number" | "range" => parse_float(v.strip_prefix('+').unwrap_or(v)),
        "date" => parse_date(v).map(|(y, m, d)| days_from_civil(y, m, d) as f64 * DAY_MS),
        "month" => parse_month(v).map(|(y, m)| ((y - 1970) * 12 + m - 1) as f64),
        "week" => parse_week(v).map(|(y, w)| week_start(y, w) as f64 * DAY_MS),
        "time" => parse_time(v),
        "datetime-local" => parse_local(v).map(|((y, m, d), ms)| days_from_civil(y, m, d) as f64 * DAY_MS + ms),
        _ => None,
    }
}

/// Months since 1970-01 of a time value (valueAsDate setter on a month input).
pub fn months_of_ms(ms: f64) -> f64 {
    let (y, m, _) = civil_from_days((ms / DAY_MS).floor() as i64);
    ((y - 1970) * 12 + m - 1) as f64
}

/// The type's "convert a number to a string" (valueAsNumber / valueAsDate setters).
pub fn from_number(t: &str, x: f64) -> String {
    let days = (x / DAY_MS).floor() as i64;
    let tod = x - days as f64 * DAY_MS;
    match t {
        "number" | "range" => fmt_num(x),
        "date" => {
            let (y, m, d) = civil_from_days(days);
            format!("{y:04}-{m:02}-{d:02}")
        }
        "month" => {
            let months = x.floor() as i64;
            let (y, m) = (1970 + months.div_euclid(12), months.rem_euclid(12) + 1);
            format!("{y:04}-{m:02}")
        }
        "week" => {
            // The week containing that day: ISO year of its Thursday.
            let thursday = days - (weekday(days) - 1) + 3;
            let (y, _, _) = civil_from_days(thursday);
            let w = (thursday - week_start(y, 1)) / 7 + 1;
            format!("{y:04}-W{w:02}")
        }
        "time" => fmt_time(x.rem_euclid(DAY_MS)),
        "datetime-local" => fmt_local(civil_from_days(days), tod),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microsyntaxes() {
        assert_eq!(parse_float("1.5e3"), Some(1500.0));
        assert_eq!(parse_float("+1"), None);
        assert_eq!(parse_float("1."), None);
        assert_eq!(parse_float(".5"), Some(0.5));
        assert_eq!(parse_date("2014-01-31"), Some((2014, 1, 31)));
        assert_eq!(parse_date("2014-02-29"), None);
        assert_eq!(parse_week("2015-W53"), Some((2015, 53)));
        assert_eq!(parse_week("2014-W53"), None);
        assert_eq!(fmt_local((2022, 4, 19), parse_time("12:34:56.010").unwrap()), "2022-04-19T12:34:56.01");
        assert_eq!(from_number("date", to_number("date", "1999-12-31").unwrap()), "1999-12-31");
        assert_eq!(from_number("week", to_number("week", "2016-W01").unwrap()), "2016-W01");
        assert_eq!(to_number("month", "1970-03"), Some(2.0));
        assert_eq!(fmt_num(0.1), "0.1");
        assert_eq!(fmt_num(50.0), "50");
    }
}
