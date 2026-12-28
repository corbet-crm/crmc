// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Times as questions take them and answers give them, in the configured zone (else UTC).

use crate::error::{Error, Result};
use calz::jiff::civil::{Date, DateTime};
use calz::jiff::tz::{AmbiguousOffset, TimeZone};
use calz::jiff::{SignedDuration, Span, Timestamp, ZonedDateTime};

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

    /// First instant of `date` in the configured zone, handling gaps and folds around midnight.
    fn day_start(&self, date: Date) -> Option<i64> {
        let dt = date.at(0, 0, 0, 0);
        let ts = match self.zone.to_ambiguous_timestamp(dt).offset() {
            AmbiguousOffset::Unambiguous { offset } => offset.to_timestamp(dt).ok()?,
            AmbiguousOffset::Gap { after, .. } => {
                let probe = after.to_timestamp(dt).ok()?;
                self.zone.following(probe).next()?.timestamp()
            }
            AmbiguousOffset::Fold { before, after } => {
                let first = before.to_timestamp(dt).ok()?;
                let later = after.to_timestamp(dt).ok()?;
                if later
                    .checked_sub(SignedDuration::from_nanos(1))
                    .ok()
                    .is_some_and(|t| t.to_zoned_datetime(self.zone.clone()).date() < date)
                {
                    later
                } else {
                    first
                }
            }
        };
        Some(ts.as_second())
    }

    fn midnight(&self, date: Date) -> Option<i64> {
        self.day_start(date)
    }

    /// The first moment of the day after `date`.
    fn day_end(&self, date: Date) -> Option<i64> {
        self.day_start(date.tomorrow().ok()?)
    }

    /// Parse `--now` as the start of a day in the configured zone, else as an instant.
    pub fn now(&self, text: &str) -> Result<i64> {
        let wrong = || Error("--now takes a day: YYYY-MM-DD".into());
        if !text.contains(['T', 't', ' ']) {
            let bytes = text.as_bytes();
            if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
                return Err(wrong());
            }
            let date: Date = text.parse().map_err(|_| wrong())?;
            return self.day_start(date).ok_or_else(wrong);
        }
        crml::time::parse(text).ok_or_else(wrong)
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
        let n: i64 = digits.parse().ok().filter(|&n| n >= 1)?;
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

    #[test]
    fn day_boundaries_in_havana_and_st_johns() {
        let havana = Clock::new(Some("America/Havana"));
        let havana_end = havana.before("before", "2020-10-31", 0).unwrap();
        assert_eq!(havana_end, ts("2020-11-01T04:00:00Z"));
        let nov1_0030_cdt = ts("2020-11-01T04:30:00Z");
        assert!(
            nov1_0030_cdt >= havana_end,
            "nov1_0030_cdt={nov1_0030_cdt} havana_end={havana_end}"
        );

        let st_johns = Clock::new(Some("America/St_Johns"));
        let st_johns_start = st_johns.after("after", "2009-11-01", 0).unwrap();
        assert_eq!(st_johns_start, ts("2009-11-01T03:30:00Z"));
        let oct31_2330_nst = ts("2009-11-01T03:00:00Z");
        assert!(
            oct31_2330_nst < st_johns_start,
            "oct31_2330_nst={oct31_2330_nst} st_johns_start={st_johns_start}"
        );

        let apia = Clock::new(Some("Pacific/Apia"));
        let expected = ts("2011-12-30T10:00:00Z");
        assert_eq!(apia.before("before", "2011-12-29", 0).unwrap(), expected);
        assert_eq!(apia.after("after", "2011-12-30", 0).unwrap(), expected);
        assert_eq!(apia.before("before", "2011-12-30", 0).unwrap(), expected);
        assert_eq!(apia.after("after", "2011-12-31", 0).unwrap(), expected);
    }

    #[test]
    fn large_day_span_is_accepted() {
        let zurich = Clock::new(Some("Europe/Zurich"));
        let now = ts("2026-12-27T00:00:00+01:00");
        assert_eq!(
            zurich.back("1095d", now),
            Some(ts("2023-12-28T00:00:00+01:00"))
        );
    }
}
