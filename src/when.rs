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

    /// An all-day date is held as midnight UTC; here it begins when that date begins in the zone.
    pub fn all_day(&self, second: i64) -> i64 {
        self.midnight(
            Timestamp::from_second(second)
                .unwrap_or_default()
                .to_zoned_datetime(TimeZone::UTC)
                .date(),
        )
        .unwrap_or(second)
    }

    /// `end` takes the day after a day, so that a day as `before` includes it.
    fn bound(&self, text: &str, now: i64, end: bool) -> Option<i64> {
        if let Some(back) = crml::time::before(now, text) {
            return Some(back);
        }
        if text.len() == 10 {
            let date: Date = text.parse().ok()?;
            return self.midnight(if end { date.tomorrow().ok()? } else { date });
        }
        if let Ok(instant) = text.parse::<Timestamp>() {
            return Some(instant.as_second());
        }
        if let Ok(zoned) = text.parse::<ZonedDateTime>() {
            return Some(zoned.timestamp().as_second());
        }
        let local: DateTime = text.parse().ok()?;
        Some(
            local
                .to_zoned_datetime(self.zone.clone())
                .ok()?
                .timestamp()
                .as_second(),
        )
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
        let n: i64 = span[..span.len() - unit.len_utf8()]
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
