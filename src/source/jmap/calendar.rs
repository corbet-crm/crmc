// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Calendar events of a server, with every past occurrence of the recurring ones.

use super::{CHUNK, Calendar, Jmap, all_ids, failed, state_of};
use crate::error::{Result, error};
use cmll::{AccountId, Call, Client, Value, capability};
use crml::{Event, Mailbox, Participant, time};
use serde_json::json;
use std::collections::{BTreeSet, HashMap, HashSet};

/// A server expands recurring events over a limited span only; 52 weeks is within it.
const WINDOW: i64 = 364 * 86_400;

impl Jmap {
    pub(super) fn calendar(
        &self,
        client: &Client,
        account: &AccountId,
        now: i64,
    ) -> Result<Calendar> {
        const PROPERTIES: [&str; 6] = [
            "id",
            "uid",
            "utcStart",
            "status",
            "participants",
            "organizerCalendarAddress",
        ];
        // asked apart: the server refuses the overrides together with `utcStart`
        const RULES: [&str; 3] = ["id", "recurrenceRule", "recurrenceOverrides"];
        let state = state_of(client, account, "CalendarEvent")?;
        let ids = all_ids(client, account, "CalendarEvent")?;
        let mut events = Vec::new();
        let mut recurring: HashMap<String, i64> = HashMap::new();
        for chunk in ids.chunks(CHUNK) {
            let got = client
                .get(account, "CalendarEvent", chunk, &PROPERTIES)
                .map_err(failed)?;
            let rules = client
                .get(account, "CalendarEvent", chunk, &RULES)
                .map_err(failed)?;
            let repeating: HashSet<&str> = rules
                .list
                .iter()
                .filter(|e| RULES[1..].iter().any(|k| !e[*k].is_null()))
                .filter_map(|e| e["id"].as_str())
                .collect();
            for event in &got.list {
                let repeats = event["id"]
                    .as_str()
                    .is_some_and(|id| repeating.contains(id));
                let start = event["utcStart"].as_str().and_then(time::parse);
                match (repeats, start, event["id"].as_str()) {
                    (true, Some(start), Some(id)) => {
                        recurring.insert(id.to_owned(), start);
                    }
                    _ => events.push(self.event(account, event)?),
                }
            }
        }
        // every past occurrence of the recurring ones, window by window
        let mut until = i64::MAX;
        if let Some(mut from) = recurring.values().map(|start| (*start).max(0)).min() {
            let mut instances: BTreeSet<String> = BTreeSet::new();
            while from <= now {
                until = from + WINDOW;
                instances.extend(self.expanded(client, account, from, until)?);
                from = until;
            }
            // a series that only starts later is looked at again from its start
            until = if until == i64::MAX { from } else { until };
            let instances: Vec<String> = instances.into_iter().collect();
            let mut properties = PROPERTIES.to_vec();
            properties.push("baseEventId");
            for chunk in instances.chunks(CHUNK) {
                let got = client
                    .get(account, "CalendarEvent", chunk, &properties)
                    .map_err(failed)?;
                for event in &got.list {
                    if event["baseEventId"]
                        .as_str()
                        .is_some_and(|b| recurring.contains_key(b))
                    {
                        events.push(self.event(account, event)?);
                    }
                }
            }
        }
        Ok(Calendar {
            state,
            until,
            events,
        })
    }

    fn expanded(
        &self,
        client: &Client,
        account: &AccountId,
        from: i64,
        until: i64,
    ) -> Result<Vec<String>> {
        let local = |t: i64| {
            let s = t.rem_euclid(86_400);
            format!(
                "{}T{:02}:{:02}:{:02}",
                time::day(t),
                s / 3600,
                s / 60 % 60,
                s % 60
            )
        };
        let mut all: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        loop {
            let call = Call::new(
                "CalendarEvent/query",
                json!({"accountId": account.as_str(), "expandRecurrences": true, "position": all.len(),
                       "filter": {"after": local(from), "before": local(until)}}),
                "0",
            );
            let mut answers = client
                .call(&[capability::CORE, capability::CALENDARS], &[call])
                .map_err(failed)?;
            let answer = answers.swap_remove(0).into_result().map_err(failed)?;
            let Some(ids) = answer["ids"].as_array() else {
                return error("the calendar answered a query without ids");
            };
            let before = all.len();
            all.extend(
                ids.iter()
                    .filter_map(Value::as_str)
                    .filter(|id| seen.insert((*id).to_owned()))
                    .map(str::to_owned),
            );
            if all.len() == before {
                return Ok(all);
            }
        }
    }

    fn event(&self, account: &AccountId, event: &Value) -> Result<Event> {
        let Some(id) = event["id"].as_str() else {
            return error("an event came without an id");
        };
        let mail = |v: &Value| -> Option<String> {
            let v = v.as_str()?;
            let at = v.get(..7).filter(|p| p.eq_ignore_ascii_case("mailto:"));
            at.map(|_| v[7..].to_owned())
        };
        let organizer = mail(&event["organizerCalendarAddress"]);
        let mut participants: Vec<Participant> = event["participants"]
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
            event["participants"]
                .as_object()
                .into_iter()
                .flatten()
                .any(|(_, p)| {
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
        Ok(Event {
            pointer: self.pointer("event", account, id, event["uid"].as_str()),
            start: event["utcStart"].as_str().and_then(time::parse),
            participants,
            cancelled: event["status"] == "cancelled",
        })
    }
}
