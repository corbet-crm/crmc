// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Calendar events of a server, with every past occurrence of the recurring ones. The stored events are
//! read and recurrence is expanded here, by the family's library (`calz`): a server leaves out a long series
//! without saying so, and reads a time without a zone as UTC.

use super::{CHUNK, Calendar, Jmap, all_ids, failed, state_of};
use crate::error::{Result, error};
use calz::jiff::Timestamp;
use calz::jiff::civil::DateTime;
use calz::jiff::tz::TimeZone;
use cmll::{AccountId, Client, Value};
use crml::{Event, Mailbox, Participant};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Minimum horizon kept ahead of `now` so yearly series stay reachable for `next_met`.
pub(super) const YEAR: i64 = 366 * 86_400;
/// Recurring events are expanded this far past now, so that a server that keeps running need not read the
/// calendar again for every question.
const AHEAD: i64 = 400 * 86_400;
/// The first and last moment looked at (years 5 and 9000).
const FIRST: i64 = -62_000_000_000;
const LAST: i64 = 221_800_000_000;

/// What the pointer of an event does not say, by that pointer's id.
#[derive(Default)]
pub struct Marks {
    pub all_day: BTreeSet<String>,
    /// The recurrence id of an occurrence stored on its own.
    pub lone: BTreeMap<String, String>,
}

/// An event that cannot be given a time: it is named, never left out in silence.
#[derive(Clone, Debug)]
pub struct Unplaced {
    /// The source's id of it, as in the pointers.
    pub pointer: String,
    /// Our words.
    pub why: &'static str,
    /// The event's own title.
    pub title: String,
    pub uid: Option<String>,
}

fn is_recurring(event: &Value) -> bool {
    ["recurrenceRule", "recurrenceRules", "recurrenceOverrides"]
        .iter()
        .any(|k| match &event[*k] {
            Value::Null => false,
            Value::Array(a) => !a.is_empty(),
            Value::Object(o) => !o.is_empty(),
            _ => true,
        })
}

fn lone_occurrence(event: &Value) -> Option<&str> {
    let recurring = is_recurring(event);
    event["recurrenceId"]
        .as_str()
        .filter(|s| !recurring && !s.is_empty())
}

fn placeable(event: &Value) -> bool {
    event["start"]
        .as_str()
        .is_some_and(|s| s.parse::<DateTime>().is_ok())
        && event["timeZone"]
            .as_str()
            .is_none_or(|z| calz::zone(z).is_some())
}

fn local_id(series: &Value, lone: &Value) -> Option<DateTime> {
    let at: DateTime = lone["recurrenceId"].as_str()?.parse().ok()?;
    let zone = |v: &Value| v.as_str().and_then(calz::zone);
    match (
        zone(&lone["recurrenceIdTimeZone"]),
        zone(&series["timeZone"]),
    ) {
        (Some(own), Some(of)) => Some(
            at.to_zoned_datetime(own)
                .ok()?
                .with_time_zone(of)
                .datetime(),
        ),
        _ => Some(at),
    }
}

impl Jmap {
    pub(super) fn calendar(
        &self,
        client: &Client,
        account: &AccountId,
        now: i64,
    ) -> Result<Calendar> {
        const PROPERTIES: [&str; 15] = [
            "id",
            "uid",
            "title",
            "status",
            "participants",
            "organizerCalendarAddress",
            "start",
            "timeZone",
            "duration",
            "showWithoutTime",
            "recurrenceRule",
            "recurrenceRules",
            "recurrenceOverrides",
            "recurrenceId",
            "recurrenceIdTimeZone",
        ];
        let state = state_of(client, account, "CalendarEvent")?;
        let ids = all_ids(client, account, "CalendarEvent")?;
        let until = now + AHEAD;
        let at =
            |second: i64| Timestamp::from_second(second.clamp(FIRST, LAST)).unwrap_or_default();
        let floating = self
            .zone
            .as_deref()
            .and_then(calz::zone)
            .unwrap_or(TimeZone::UTC);
        let mut stored_events = Vec::new();
        for chunk in ids.chunks(CHUNK) {
            let got = client
                .get(account, "CalendarEvent", chunk, &PROPERTIES)
                .map_err(failed)?;
            for stored in got.list {
                if stored["id"].as_str().is_none() || !stored.is_object() {
                    return error("an event came without an id");
                }
                stored_events.push(stored);
            }
        }
        let mut lones_by_uid: HashMap<&str, Vec<&Value>> = HashMap::new();
        for stored in &stored_events {
            if lone_occurrence(stored).is_some()
                && placeable(stored)
                && let Some(uid) = stored["uid"].as_str().filter(|s| !s.is_empty())
            {
                lones_by_uid.entry(uid).or_default().push(stored);
            }
        }
        let mut events = Vec::new();
        let mut unplaced = Vec::new();
        let mut as_utc = Vec::new();
        let mut marks = Marks::default();
        for stored in &stored_events {
            let id = stored["id"].as_str().expect("checked above");
            let members = stored.as_object().expect("checked above");
            let replaced: BTreeSet<String> = if lone_occurrence(stored).is_none() {
                stored["uid"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .and_then(|uid| lones_by_uid.get(uid))
                    .into_iter()
                    .flatten()
                    .filter_map(|lone| {
                        local_id(stored, lone)
                            .map(|dt| dt.strftime("%Y-%m-%dT%H:%M:%S").to_string())
                    })
                    .collect()
            } else {
                BTreeSet::new()
            };
            let repeats = is_recurring(stored);
            // a single event counts whenever it is; a series has no end of its own
            let to = if repeats { until } else { LAST };
            let expanded = calz::expand(members, (at(FIRST), at(to)), &floating);
            if let Some(why) = expanded.unplaced {
                unplaced.push(Unplaced {
                    pointer: self.pointer("event", account, id, None).id,
                    why: why.what(),
                    title: stored["title"].as_str().unwrap_or_default().to_owned(),
                    uid: stored["uid"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                });
            }
            for one in expanded.occurrences {
                if one
                    .recurrence_id
                    .as_deref()
                    .is_some_and(|r| replaced.contains(r))
                {
                    continue;
                }
                let member = |name: &str| {
                    one.event
                        .get(name)
                        .map_or(Value::Null, std::borrow::Cow::into_owned)
                };
                // every occurrence is a thing of its own, found again by the series' id
                let own = match &one.recurrence_id {
                    Some(at) => format!("{id}/{at}"),
                    None => id.to_owned(),
                };
                let pointer = self.pointer("event", account, &own, stored["uid"].as_str());
                if one.all_day {
                    marks.all_day.insert(pointer.id.clone());
                }
                // an occurrence stored on its own, without its series, names which one it is
                if one.recurrence_id.is_none()
                    && let Some(at) = stored["recurrenceId"].as_str().filter(|s| !s.is_empty())
                {
                    marks.lone.insert(pointer.id.clone(), at.to_owned());
                }
                // a date without a time is that date in the configured zone (else UTC)
                let start = if one.all_day {
                    let zone = one.zone.as_deref().and_then(calz::zone);
                    let zone = zone.unwrap_or_else(|| floating.clone());
                    let date = one.start.to_zoned_datetime(zone).date();
                    date.to_zoned_datetime(floating.clone())
                        .map_or(one.start, |midnight| midnight.timestamp())
                } else {
                    one.start
                };
                let event = event(pointer, start.as_second(), member);
                if self.zone.is_none()
                    && one.floating()
                    && !one.all_day
                    && !event.participants.is_empty()
                {
                    as_utc.push(start.as_second());
                }
                events.push(event);
            }
        }
        Ok(Calendar {
            state,
            until,
            events,
            unplaced,
            as_utc,
            marks,
        })
    }
}

fn event(pointer: crml::Pointer, start: i64, member: impl Fn(&str) -> Value) -> Event {
    let mail = |v: &Value| -> Option<String> {
        let v = v.as_str()?;
        let at = v.get(..7).filter(|p| p.eq_ignore_ascii_case("mailto:"));
        at.map(|_| v[7..].to_owned())
    };
    let organizer = mail(&member("organizerCalendarAddress"));
    let all = member("participants");
    let mut participants: Vec<Participant> = all
        .as_object()
        .into_iter()
        .flatten()
        // rooms, things and groups are no people
        .filter(|(_, p)| {
            !["location", "resource", "group"]
                .iter()
                .any(|kind| p["kind"] == *kind)
        })
        .filter_map(|(_, p)| {
            let address = mail(&p["calendarAddress"])
                .or_else(|| mail(&p["sendTo"]["imip"]))
                .or_else(|| p["email"].as_str().map(str::to_owned))?;
            let address_of = address.clone();
            Some(Participant {
                mailbox: Mailbox {
                    name: p["name"].as_str().map(str::to_owned),
                    address,
                },
                declined: p["participationStatus"] == "declined",
                // the organiser has no invitation to answer
                unanswered: p["roles"]["owner"] != true
                    && !organizer
                        .as_deref()
                        .is_some_and(|o| o.eq_ignore_ascii_case(&address_of))
                    && p["participationStatus"]
                        .as_str()
                        .map_or(organizer.is_some(), |s| s != "accepted" && s != "tentative"),
            })
        })
        .collect();
    // not when the organiser is a room or a group among the participants
    let named_apart = |address: &str| {
        all.as_object().into_iter().flatten().any(|(_, p)| {
            mail(&p["calendarAddress"]).is_some_and(|a| a.eq_ignore_ascii_case(address))
        })
    };
    if let Some(address) = organizer
        && !named_apart(&address)
        && !participants.is_empty()
    {
        participants.push(Participant {
            mailbox: Mailbox {
                name: None,
                address,
            },
            declined: false,
            unanswered: false,
        });
    }
    Event {
        pointer,
        start: Some(start),
        participants,
        cancelled: member("status") == "cancelled",
    }
}
