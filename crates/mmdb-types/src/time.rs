//! RFC 3339 parsing and formatting without external dependencies.

use crate::{Result, TypeError};

pub const NANOS_PER_SEC: i64 = 1_000_000_000;

/// Days from civil date (proleptic Gregorian) to days since 1970-01-01.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Parse an RFC 3339 timestamp (`2026-12-22T10:00:00Z`,
/// `2026-12-22T10:00:00.123456789+05:30`, or a bare date) to nanoseconds.
pub fn parse_rfc3339(s: &str) -> Result<i64> {
    let err = || TypeError::Time(s.to_string());
    let b = s.as_bytes();
    if b.len() < 10 {
        return Err(err());
    }
    let num = |from: usize, to: usize| -> Result<i64> { s.get(from..to).ok_or_else(err)?.parse::<i64>().map_err(|_| err()) };
    let y = num(0, 4)?;
    let mo = num(5, 7)? as u32;
    let d = num(8, 10)? as u32;
    if b[4] != b'-' || b[7] != b'-' || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return Err(err());
    }
    let mut secs = days_from_civil(y, mo, d) * 86400;
    let mut nanos: i64 = 0;
    if b.len() > 10 {
        if b[10] != b'T' && b[10] != b't' && b[10] != b' ' {
            return Err(err());
        }
        if b.len() < 19 || b[13] != b':' || b[16] != b':' {
            return Err(err());
        }
        let h = num(11, 13)?;
        let mi = num(14, 16)?;
        let se = num(17, 19)?;
        if h > 23 || mi > 59 || se > 60 {
            return Err(err());
        }
        secs += h * 3600 + mi * 60 + se;
        let mut i = 19;
        if i < b.len() && b[i] == b'.' {
            i += 1;
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            let frac = &s[start..i];
            if frac.is_empty() || frac.len() > 9 {
                return Err(err());
            }
            let mut f: i64 = frac.parse().map_err(|_| err())?;
            for _ in frac.len()..9 {
                f *= 10;
            }
            nanos = f;
        }
        if i >= b.len() {
            return Err(err());
        }
        match b[i] {
            b'Z' | b'z' => {
                if i + 1 != b.len() {
                    return Err(err());
                }
            }
            b'+' | b'-' => {
                if i + 6 != b.len() || b[i + 3] != b':' {
                    return Err(err());
                }
                let oh = num(i + 1, i + 3)?;
                let om = num(i + 4, i + 6)?;
                let off = oh * 3600 + om * 60;
                if b[i] == b'+' {
                    secs -= off;
                } else {
                    secs += off;
                }
            }
            _ => return Err(err()),
        }
    }
    secs.checked_mul(NANOS_PER_SEC).and_then(|n| n.checked_add(nanos)).ok_or_else(err)
}

/// Format nanoseconds since epoch as RFC 3339 in UTC with as many
/// fractional digits as needed (0, 3, 6 or 9).
pub fn format_rfc3339(ns: i64) -> String {
    let secs = ns.div_euclid(NANOS_PER_SEC);
    let nanos = ns.rem_euclid(NANOS_PER_SEC);
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let (h, mi, s) = (sod / 3600, (sod % 3600) / 60, sod % 60);
    let mut out = format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", y, m, d, h, mi, s);
    if nanos != 0 {
        if nanos % 1_000_000 == 0 {
            out.push_str(&format!(".{:03}", nanos / 1_000_000));
        } else if nanos % 1_000 == 0 {
            out.push_str(&format!(".{:06}", nanos / 1_000));
        } else {
            out.push_str(&format!(".{:09}", nanos));
        }
    }
    out.push('Z');
    out
}

/// Parse a duration like `30m`, `1h30m`, `250ms`, `7d`, `2w`, `1.5h`.
pub fn parse_duration(s: &str) -> Result<i64> {
    let err = || TypeError::Time(format!("duration {s}"));
    let s = s.trim();
    if s.is_empty() {
        return Err(err());
    }
    let mut total: f64 = 0.0;
    let mut num = String::new();
    let mut unit = String::new();
    let mut any = false;
    let flush = |num: &mut String, unit: &mut String, total: &mut f64| -> Result<()> {
        if num.is_empty() {
            return Err(err());
        }
        let n: f64 = num.parse().map_err(|_| err())?;
        let mult: f64 = match unit.as_str() {
            "ns" => 1.0,
            "us" | "µs" => 1e3,
            "ms" => 1e6,
            "s" | "" => 1e9,
            "m" | "min" => 60e9,
            "h" => 3600e9,
            "d" => 86400e9,
            "w" => 7.0 * 86400e9,
            _ => return Err(err()),
        };
        *total += n * mult;
        num.clear();
        unit.clear();
        Ok(())
    };
    for c in s.chars() {
        if c.is_ascii_digit() || c == '.' {
            if !unit.is_empty() {
                flush(&mut num, &mut unit, &mut total)?;
            }
            num.push(c);
            any = true;
        } else if c.is_alphabetic() || c == 'µ' {
            unit.push(c);
        } else if c.is_whitespace() {
            continue;
        } else {
            return Err(err());
        }
    }
    if !any {
        return Err(err());
    }
    flush(&mut num, &mut unit, &mut total)?;
    Ok(total as i64)
}

pub fn format_duration(ns: i64) -> String {
    let abs = ns.unsigned_abs();
    let sign = if ns < 0 { "-" } else { "" };
    if abs.is_multiple_of(86_400_000_000_000) {
        format!("{sign}{}d", abs / 86_400_000_000_000)
    } else if abs.is_multiple_of(3_600_000_000_000) {
        format!("{sign}{}h", abs / 3_600_000_000_000)
    } else if abs.is_multiple_of(60_000_000_000) {
        format!("{sign}{}m", abs / 60_000_000_000)
    } else if abs.is_multiple_of(1_000_000_000) {
        format!("{sign}{}s", abs / 1_000_000_000)
    } else if abs.is_multiple_of(1_000_000) {
        format!("{sign}{}ms", abs / 1_000_000)
    } else {
        format!("{sign}{}ns", abs)
    }
}

/// Current wall-clock time in nanoseconds since the Unix epoch.
pub fn now_nanos() -> i64 {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    d.as_secs() as i64 * NANOS_PER_SEC + d.subsec_nanos() as i64
}

/// Floor a timestamp to a bucket of `size` nanoseconds.
pub fn bucket(ts: i64, size: i64) -> i64 {
    if size <= 0 {
        return ts;
    }
    ts.div_euclid(size) * size
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        for s in ["2026-12-22T10:00:00Z", "1970-01-01T00:00:00Z", "2000-02-29T23:59:59.123Z", "1969-12-31T23:59:59.999999999Z"] {
            let ns = parse_rfc3339(s).unwrap();
            assert_eq!(format_rfc3339(ns), s);
        }
        assert_eq!(parse_rfc3339("2026-12-22T15:30:00+05:30").unwrap(), parse_rfc3339("2026-12-22T10:00:00Z").unwrap());
        assert_eq!(parse_rfc3339("2026-12-22").unwrap(), parse_rfc3339("2026-12-22T00:00:00Z").unwrap());
    }
    #[test]
    fn durations() {
        assert_eq!(parse_duration("1h30m").unwrap(), 90 * 60 * NANOS_PER_SEC);
        assert_eq!(parse_duration("250ms").unwrap(), 250_000_000);
        assert_eq!(parse_duration("7d").unwrap(), 7 * 86400 * NANOS_PER_SEC);
        assert_eq!(format_duration(parse_duration("2w").unwrap()), "14d");
    }
}
