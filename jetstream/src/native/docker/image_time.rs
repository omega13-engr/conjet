use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context};

use super::archive::{image_timestamp, ImageTimestamp};
use super::Rejected;

const SECOND: i128 = 1_000_000_000;

pub(super) fn from_system_time(time: SystemTime) -> ImageTimestamp {
    let nanos = match time.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    };
    from_nanos(nanos).expect("a host timestamp fits in signed Unix seconds")
}

fn from_nanos(nanos: i128) -> anyhow::Result<ImageTimestamp> {
    Ok((
        nanos.div_euclid(SECOND).try_into()?,
        nanos.rem_euclid(SECOND) as u32,
    ))
}

pub(super) fn until(values: &[String]) -> Result<Option<ImageTimestamp>, Rejected> {
    let now = from_system_time(SystemTime::now());
    let mut bound: Option<ImageTimestamp> = None;
    for value in values {
        let cutoff = parse_cutoff(value, now)
            .map_err(|_| Rejected::bad(format!("invalid value for 'until' filter: {value}")))?;
        bound = Some(bound.map_or(cutoff, |prior| prior.min(cutoff)));
    }
    Ok(bound)
}

fn parse_cutoff(value: &str, now: ImageTimestamp) -> anyhow::Result<ImageTimestamp> {
    if let Ok(duration) = relative_duration(value) {
        return from_nanos(i128::from(now.0) * SECOND + i128::from(now.1) - i128::from(duration));
    }
    if !value.contains('-') {
        let (seconds, fraction) = value.split_once('.').unwrap_or((value, ""));
        let seconds = seconds.parse::<i64>()?;
        ensure!(fraction.len() <= 20, "invalid Unix fractional seconds");
        let nanos = fractional(fraction, SECOND)?;
        return Ok((seconds, nanos.try_into()?));
    }

    let (date, suffix) = value
        .get(..10)
        .zip(value.get(10..))
        .context("invalid date")?;
    ensure!(
        date.as_bytes().get(4) == Some(&b'-') && date.as_bytes().get(7) == Some(&b'-'),
        "invalid date"
    );
    ensure!(date.is_ascii(), "invalid date");
    let year = date[..4].parse::<u32>()?;
    let month = date[5..7].parse::<u32>()?;
    let day = date[8..].parse::<u32>()?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + u32::from(leap),
        _ => 0,
    };
    ensure!((1..=days).contains(&day), "invalid date");
    let zone_start = suffix.find(['Z', '+', '-']).unwrap_or(suffix.len());
    let (clock, zone) = suffix.split_at(zone_start);
    let clock = match clock.len() {
        0 if clock.is_empty() => "T00:00:00".to_owned(),
        3 => format!("{clock}:00:00"),
        6 => format!("{clock}:00"),
        _ => clock.to_owned(),
    };
    let (seconds, nanos) = image_timestamp(&format!(
        "{date}{clock}{}",
        if zone.is_empty() { "Z" } else { zone }
    ))?;
    if !zone.is_empty() {
        return Ok((seconds, nanos));
    }

    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    ensure!(
        !unsafe { libc::localtime_r(&now.0, local.as_mut_ptr()) }.is_null(),
        "invalid daemon clock"
    );
    Ok((seconds - unsafe { local.assume_init() }.tm_gmtoff, nanos))
}

fn fractional(digits: &str, unit: i128) -> anyhow::Result<i128> {
    ensure!(
        digits.bytes().all(|byte| byte.is_ascii_digit()),
        "invalid fractional digits"
    );
    let precision = digits.len().min(18);
    if precision == 0 {
        return Ok(0);
    }
    Ok(digits[..precision].parse::<i128>()? * unit / 10_i128.pow(precision as u32))
}

fn relative_duration(value: &str) -> anyhow::Result<i64> {
    let (negative, mut remainder) = match value.as_bytes().first() {
        Some(b'-') => (true, &value[1..]),
        Some(b'+') => (false, &value[1..]),
        _ => (false, value),
    };
    if remainder == "0" && value != "0" {
        return Ok(0);
    }
    ensure!(!remainder.is_empty(), "missing duration");
    let mut nanos = 0_i128;
    while !remainder.is_empty() {
        let end = remainder
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .context("missing duration unit")?;
        let (number, rest) = remainder.split_at(end);
        let unit_end = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let (name, rest) = rest.split_at(unit_end);
        let unit = match name {
            "ns" => 1,
            "us" | "µs" | "μs" => 1_000,
            "ms" => 1_000_000,
            "s" => SECOND,
            "m" => 60 * SECOND,
            "h" => 3600 * SECOND,
            _ => anyhow::bail!("invalid duration unit"),
        };
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        ensure!(
            !whole.is_empty() || !fraction.is_empty(),
            "missing duration number"
        );
        let whole = if whole.is_empty() {
            0
        } else {
            i128::from(whole.parse::<u64>()?)
        };
        nanos += whole * unit + fractional(fraction, unit)?;
        ensure!(
            nanos <= i128::from(i64::MAX) + i128::from(negative),
            "duration is out of range"
        );
        remainder = rest;
    }
    Ok(if negative {
        (-nanos).try_into()?
    } else {
        nanos.try_into()?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutoffs_keep_nanoseconds_for_unix_calendar_and_duration_forms() {
        let now = (100_000, 900_000_000);
        assert_eq!(
            parse_cutoff("20.1234567891", now).unwrap(),
            (20, 123_456_789)
        );
        assert_eq!(
            parse_cutoff("1970-01-01T01:00:20.7+01:00", now).unwrap(),
            (20, 700_000_000)
        );
        assert_eq!(parse_cutoff("1970-01-01T01+01:00", now).unwrap(), (0, 0));
        assert_eq!(parse_cutoff("1970-01-01Z", now).unwrap(), (0, 0));
        assert_eq!(
            parse_cutoff("1m2s.3ms", now).unwrap(),
            (99_938, 899_700_000)
        );
        assert_eq!(parse_cutoff("-1h", now).unwrap(), (103_600, 900_000_000));
        assert_eq!(parse_cutoff("-0", now).unwrap(), now);
        assert!(parse_cutoff("2days", now).is_err());
        assert!(parse_cutoff("1.2.3", now).is_err());
        assert_eq!(
            relative_duration("9223372036854775807ns").unwrap(),
            i64::MAX
        );
        assert!(parse_cutoff("9223372036854775808ns", now).is_err());
        assert!(parse_cutoff("2001-02-29Z", now).is_err());
    }
}
