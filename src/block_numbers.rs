//! Numeric predicates for command blocks and history. Parse once per query, then compare
//! the reported values directly without formatting or rounding.

use std::ops::RangeInclusive;

pub(crate) const MINUTE_MS: u64 = 60_000;
pub(crate) const HOUR_MS: u64 = 60 * MINUTE_MS;
pub(crate) const DAY_MS: u64 = 24 * HOUR_MS;

/// Only an explicit `unknown` filter has no numeric range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NumberFilter(Option<RangeInclusive<i128>>);

impl NumberFilter {
    pub(crate) fn matches(&self, value: Option<i128>) -> bool {
        match (&self.0, value) {
            (Some(range), Some(n)) => range.contains(&n),
            (None, None) => true,
            _ => false,
        }
    }
}

fn parse(
    value: &str,
    bound: fn(&str) -> Option<i128>,
    min: i128,
    max: i128,
) -> Option<NumberFilter> {
    // Both input domains fit in i128 with room for strict comparisons even
    // at the endpoints. For instance, >u64::MAX is a valid empty filter.
    let range = if let Some((a, b)) = value.split_once("..") {
        let (a, b) = (bound(a)?, bound(b)?);
        if a > b {
            return None;
        }
        a..=b
    } else if let Some(v) = value.strip_prefix(">=") {
        bound(v)?..=max
    } else if let Some(v) = value.strip_prefix("<=") {
        min..=bound(v)?
    } else if let Some(v) = value.strip_prefix('>') {
        bound(v)? + 1..=max
    } else if let Some(v) = value.strip_prefix('<') {
        min..=bound(v)? - 1
    } else {
        let n = bound(value)?;
        n..=n
    };
    Some(NumberFilter(Some(range)))
}

fn unsigned(value: &str) -> Option<u64> {
    // Rust's integer parser also accepts a leading plus sign.
    if value.starts_with('+') {
        return None;
    }
    value.parse().ok()
}

fn milliseconds(value: &str, history: bool) -> Option<i128> {
    let unit = value.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let (n, unit) = value.split_at(unit);
    // Only history accepts days and Chinese units. Block durations retain
    // their original grammar, including exact fractional seconds.
    let ms = match (unit, history) {
        ("ms", _) | ("毫秒", true) => unsigned(n)?,
        ("s", _) | ("秒", true) => {
            let (seconds, fraction) = match n.split_once('.') {
                Some((whole, digits)) if (1..=3).contains(&digits.len()) => (
                    whole,
                    unsigned(digits)? * 10_u64.pow(3 - digits.len() as u32),
                ),
                Some(_) => return None,
                None => (n, 0),
            };
            unsigned(seconds)?
                .checked_mul(1000)?
                .checked_add(fraction)?
        }
        ("m", _) | ("分钟", true) => unsigned(n)?.checked_mul(MINUTE_MS)?,
        ("h", _) | ("小时", true) => unsigned(n)?.checked_mul(HOUR_MS)?,
        ("d" | "天", true) => unsigned(n)?.checked_mul(DAY_MS)?,
        _ => return None,
    };
    Some(ms.into())
}

pub(crate) fn parse_exit(value: &str) -> Result<NumberFilter, &'static str> {
    if value == "unknown" {
        return Ok(NumberFilter(None));
    }
    let code = |s: &str| {
        s.parse::<i32>()
            .ok()
            .filter(|_| !s.starts_with('+'))
            .map(i128::from)
    };
    parse(value, code, i32::MIN.into(), i32::MAX.into())
        .ok_or("Invalid exit filter. Try -1, >=1, 1..9 or unknown.")
}

pub(crate) fn parse_time(value: &str) -> Result<NumberFilter, &'static str> {
    if value == "unknown" {
        return Ok(NumberFilter(None));
    }
    parse(value, |s| milliseconds(s, false), 0, u64::MAX.into())
        .ok_or("Invalid time filter. Try 250ms, >=1.5s, 1m..2h or unknown.")
}

pub(crate) fn parse_age(value: &str) -> Result<NumberFilter, &'static str> {
    if value == "unknown" {
        return Ok(NumberFilter(None));
    }
    parse(value, |s| milliseconds(s, true), 0, u64::MAX.into())
        .ok_or("Invalid age filter. Try <24h, 1d..7d or unknown.")
}

fn unsigned_filter(value: &str) -> Option<NumberFilter> {
    parse(value, |s| unsigned(s).map(i128::from), 0, u64::MAX.into())
}

pub(crate) fn parse_id(value: &str) -> Result<NumberFilter, &'static str> {
    unsigned_filter(value).ok_or("Invalid ID filter. Try 0, >=10 or 3..7.")
}

pub(crate) fn parse_count(value: &str) -> Result<NumberFilter, &'static str> {
    unsigned_filter(value).ok_or("Invalid count filter. Try 1, >=3 or 2..4.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_comparisons_and_inclusive_ranges() {
        for (query, expected) in [
            ("-1", [false, true, false]),
            (">-1", [false, false, true]),
            (">=-1", [false, true, true]),
            ("<-1", [true, false, false]),
            ("<=-1", [true, true, false]),
            ("-2..-1", [true, true, false]),
            ("-1..-1", [false, true, false]),
        ] {
            let filter = parse_exit(query).unwrap();
            assert_eq!(
                [-2, -1, 0].map(|n| filter.matches(Some(n))),
                expected,
                "{query}"
            );
            assert!(!filter.matches(None));
        }
    }

    #[test]
    fn unknown_never_aliases_zero_or_a_numeric_comparison() {
        for filter in [parse_exit("unknown"), parse_time("unknown")] {
            let filter = filter.unwrap();
            assert!(filter.matches(None));
            assert!(!filter.matches(Some(0)));
        }
        for filter in [parse_id("0"), parse_exit("0"), parse_time(">=0ms")] {
            let filter = filter.unwrap();
            assert!(filter.matches(Some(0)));
            assert!(!filter.matches(None));
        }
        assert!(parse_id("unknown").is_err());
    }

    #[test]
    fn exact_milliseconds_and_mixed_units() {
        for (query, ms) in [
            ("0.001s", 1),
            ("0.01s", 10),
            ("1.2s", 1200),
            ("1.010s", 1010),
            ("15ms", 15),
            ("2m", 120_000),
            ("1h", 3_600_000),
        ] {
            assert_eq!(parse_time(query), parse_time(&format!("{ms}ms")));
            assert!(parse_time(query).unwrap().matches(Some(ms)));
        }
        let filter = parse_time("950ms..1.001s").unwrap();
        assert_eq!(
            [949, 950, 1001, 1002].map(|n| filter.matches(Some(n))),
            [false, true, true, false]
        );
        assert!(!parse_time("<1.001s").unwrap().matches(Some(1001)));
        assert!(parse_time("1m..60s").unwrap().matches(Some(60_000)));
    }

    #[test]
    fn history_age_extends_duration_units_without_changing_block_time() {
        for (query, expected) in [
            ("2毫秒", "2ms"),
            ("0.005秒", "5ms"),
            ("2分钟", "120s"),
            ("1小时", "60m"),
            ("1天", "24h"),
            ("7d", "168h"),
        ] {
            assert_eq!(parse_age(query), parse_time(expected), "{query}");
            assert!(parse_time(query).is_err(), "{query}");
        }
        let days = parse_age("1d..7天").unwrap();
        for (value, expected) in [
            (DAY_MS - 1, false),
            (DAY_MS, true),
            (7 * DAY_MS, true),
            (7 * DAY_MS + 1, false),
        ] {
            assert_eq!(days.matches(Some(value.into())), expected);
        }
        for query in [
            "1天..23h",
            "-1d",
            "+1h",
            "1.5d",
            "1d2h",
            "1",
            "1秒钟",
            "1.0001秒",
            "<unknown",
            "18446744073709551615天",
            "18446744073709551615d",
        ] {
            assert!(parse_age(query).is_err(), "{query}");
        }
        let max = u64::MAX / DAY_MS;
        assert!(parse_age(&format!("{max}d")).is_ok());
        assert!(parse_age(&format!("{}d", max + 1)).is_err());
    }

    #[test]
    fn endpoints_and_unit_conversion_do_not_wrap() {
        let max = i128::from(u64::MAX);
        let min = i128::from(i32::MIN);
        assert!(parse_exit("-2147483648..2147483647")
            .unwrap()
            .matches(Some(min)));
        assert!(!parse_exit("<-2147483648").unwrap().matches(Some(min)));
        assert!(parse_id("18446744073709551615").unwrap().matches(Some(max)));
        assert!(!parse_id(">18446744073709551615")
            .unwrap()
            .matches(Some(max)));
        assert!(parse_time("18446744073709551.615s")
            .unwrap()
            .matches(Some(max)));
        for query in ["-2147483649", "2147483648", "1..2147483648"] {
            assert!(parse_exit(query).is_err());
        }
        for query in ["-1", ">-1", "18446744073709551616"] {
            assert!(parse_id(query).is_err());
        }
        for query in [
            "18446744073709551616ms",
            "18446744073709551.616s",
            "18446744073709552s",
            "18446744073709551615m",
            "18446744073709551615h",
        ] {
            assert!(parse_time(query).is_err(), "{query}");
        }
    }

    #[test]
    fn reject_partial_malformed_and_reversed_expressions() {
        for query in [
            "",
            " ",
            "+1",
            " 1",
            "1 ",
            "1_0",
            "0x1",
            ">=",
            "==1",
            "<>1",
            "1.5",
            "1..",
            "..2",
            "2..1",
            "1..2..3",
            ">=1..2",
            "<unknown",
            "unknown..1",
        ] {
            assert!(parse_id(query).is_err(), "{query}");
            assert!(parse_exit(query).is_err(), "{query}");
            assert!(parse_time(query).is_err(), "{query}");
        }
        for query in [
            "ms",
            "-1ms",
            "+2s",
            "2",
            "1..2s",
            "1s..2",
            "2s..1999ms",
            "1.2ms",
            "1.5m",
            ".2s",
            "1.s",
            "1.0001s",
            "1.+1s",
            "1.1.1s",
            "1e2s",
        ] {
            assert!(parse_time(query).is_err(), "{query}");
        }
    }
}
