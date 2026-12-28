// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Times as questions take them and answers give them, in the configured zone (else UTC).

use crate::error::{Error, Result};
use calz::jiff::civil::{Date, DateTime};
use calz::jiff::tz::TimeZone;
use calz::jiff::{Span, Timestamp, ZonedDateTime};

const FORMS: &str = "takes a day (2026-05-01), an instant (2026-05-01T14:00+02:00) or a span back from now \
(30d, 8w, 12m, 2y)";

#[derive(Clone)]
pub struct Clock {
    zone: TimeZone,
    /// As the configuration writes it; said once in an answer.
    pub name: String,
}

impl Clock {
    pub fn new(zone: Option<&str>) -> Clock {
        // the configuration refuses a zone that is not known
        match zone.and_then(|name| Some((calz::zone(name)?, name))) {
            Some((zone, name)) => Clock {
                zone,
                name: name.to_owned(),
            },
            None => Clock {
                zone: TimeZone::UTC,
                name: "UTC".into(),
            },
        }
    }

    fn zoned(&self, second: i64) -> ZonedDateTime {
        Timestamp::from_second(second)
            .unwrap_or_default()
            .to_zoned_datetime(self.zone.clone())
    }

    /// `2026-05-01T14:00+02:00`.
    pub fn time(&self, second: i64) -> String {
        self.zoned(second).strftime("%Y-%m-%dT%H:%M%:z").to_string()
    }

    pub fn date(&self, second: i64) -> Date {
        self.zoned(second).date()
    }

    fn midnight(&self, date: Date) -> Option<i64> {
        let start = date.to_zoned_datetime(self.zone.clone()).ok()?;
        Some(start.timestamp().as_second())
    }

    /// The first moment after `date`, keeping repeated late-evening hours on fallback days.
    fn day_end(&self, date: Date) -> Option<i64> {
        let next = date.tomorrow().ok()?.at(0, 0, 0, 0);
        let end = self.zone.to_ambiguous_zoned_datetime(next).later().ok()?;
        Some(end.timestamp().as_second())
    }

    /// Rounds a subsecond instant up so integer-second bounds exclude earlier fractions.
    fn ceil_second(ts: Timestamp) -> i64 {
        ts.as_second() + i64::from(ts.subsec_nanosecond() > 0)
    }

    /// A span back from `now` in the configured zone: `30d`, `8w`, `12m`, `2y`.
    pub fn back(&self, span: &str, now: i64) -> Option<i64> {
        let unit = span.chars().last()?;
        let digits = &span[..span.len() - unit.len_utf8()];
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n: i64 = digits.parse().ok().filter(|n| (1..=1000).contains(n))?;
        let span = match unit {
            'd' => Span::new().try_days(n),
            'w' => Span::new().try_weeks(n),
            'm' => Span::new().try_months(n),
            'y' => Span::new().try_years(n),
            _ => return None,
        }
        .ok()?;
        Some(
            self.zoned(now)
                .checked_sub(span)
                .ok()?
                .timestamp()
                .as_second(),
        )
    }

    /// `end` takes the day after a day, so that a day as `before` includes it.
    fn bound(&self, text: &str, now: i64, end: bool) -> Option<i64> {
        if let Some(back) = self.back(text, now) {
            return Some(back);
        }
        if !text.contains(['T', 't', ' ']) {
            let bytes = text.as_bytes();
            if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
                return None;
            }
            let date: Date = text.parse().ok()?;
            return if end {
                self.day_end(date)
            } else {
                self.midnight(date)
            };
        }
        if let Ok(instant) = text.parse::<Timestamp>() {
            return Some(Self::ceil_second(instant));
        }
        if let Ok(zoned) = text.parse::<ZonedDateTime>() {
            return Some(Self::ceil_second(zoned.timestamp()));
        }
        let local: DateTime = text.parse().ok()?;
        Some(Self::ceil_second(
            local.to_zoned_datetime(self.zone.clone()).ok()?.timestamp(),
        ))
    }

    /// The first moment that `after` keeps.
    pub fn after(&self, name: &str, text: &str, now: i64) -> Result<i64> {
        self.bound(text, now, false)
            .ok_or_else(|| Error(format!("`{name}` {FORMS}")))
    }

    /// The first moment that `before` no longer keeps.
    pub fn before(&self, name: &str, text: &str, now: i64) -> Result<i64> {
        self.bound(text, now, true)
            .ok_or_else(|| Error(format!("`{name}` {FORMS}")))
    }

    /// The last day of a span that starts today: `14d`, `8w`, `3m`, `1y`.
    pub fn ahead(&self, span: &str, now: i64) -> Result<Date> {
        let wrong = || Error("`upcoming` takes a span ahead such as 14d, 8w, 3m or 1y".into());
        let unit = span.chars().last().ok_or_else(wrong)?;
        let digits = &span[..span.len() - unit.len_utf8()];
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(wrong());
        }
        let n: i64 = digits
            .parse()
            .ok()
            .filter(|n| (0..=1000).contains(n))
            .ok_or_else(wrong)?;
        let span = match unit {
            'd' => Span::new().try_days(n),
            'w' => Span::new().try_weeks(n),
            'm' => Span::new().try_months(n),
            'y' => Span::new().try_years(n),
            _ => return Err(wrong()),
        }
        .map_err(|_| wrong())?;
        self.date(now).checked_add(span).map_err(|_| wrong())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> i64 {
        s.parse::<Timestamp>().unwrap().as_second()
    }

    #[test]
    fn compact_date_is_rejected() {
        let clock = Clock::new(Some("Europe/Zurich"));
        assert!(clock.after("after", "20260601", 0).is_err());
        assert!(clock.before("before", "20260601", 0).is_err());
        assert!(clock.after("after", "2026-06-01", 0).is_ok());
        assert!(clock.before("before", "2026-06-01", 0).is_ok());
    }

    #[test]
    fn before_day_includes_repeated_late_evening_in_st_johns() {
        let st_johns = Clock::new(Some("America/St_Johns"));
        let start = st_johns.after("after", "2009-10-31", 0).unwrap();
        let end = st_johns.before("before", "2009-10-31", 0).unwrap();
        let late_evening = ts("2009-11-01T03:00:00Z");
        assert!(
            late_evening >= start && late_evening < end,
            "start={start} late={late_evening} end={end}"
        );
        assert_eq!(end, ts("2009-11-01T03:30:00Z"));

        let sao_paulo = Clock::new(Some("America/Sao_Paulo"));
        assert_eq!(
            sao_paulo.after("after", "2018-11-04", 0).unwrap(),
            ts("2018-11-04T03:00:00Z")
        );
        assert_eq!(
            sao_paulo.before("before", "2018-11-03", 0).unwrap(),
            ts("2018-11-04T03:00:00Z")
        );
    }

    #[test]
    fn relative_span_respects_zone_and_dst() {
        let sao_paulo = Clock::new(Some("America/Sao_Paulo"));
        assert_eq!(
            sao_paulo
                .after("after", "7d", ts("2018-11-11T02:00:00Z"))
                .unwrap(),
            ts("2018-11-04T03:00:00Z")
        );

        let la = Clock::new(Some("America/Los_Angeles"));
        assert_eq!(
            la.after("after", "1m", ts("2026-03-01T02:00:00Z")).unwrap(),
            ts("2026-01-29T02:00:00Z")
        );

        let zurich = Clock::new(Some("Europe/Zurich"));
        let expected = ts("2026-12-01T10:00:01+01:00");
        assert_eq!(
            zurich
                .after("after", "2026-12-01T10:00:00.5+01:00", 0)
                .unwrap(),
            expected
        );
        assert_eq!(
            zurich
                .before("before", "2026-12-01T10:00:00.5+01:00", 0)
                .unwrap(),
            expected
        );
    }
}
