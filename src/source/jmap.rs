// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! A JMAP server, read through the shared client, always read only: mail headers (never a body), calendar
//! events and address book cards.

use crate::error::{Error, Result, error};
use cmll::{AccountId, Call, Client, Login, Secret, Value, capability, mail};
use crml::{Card, Event, Input, Mailbox, Message, Participant, Pointer, time};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};

/// How many objects are held as JSON at a time.
const CHUNK: usize = 500;
/// A server expands recurring events over a limited span only; 52 weeks is within it.
const WINDOW: i64 = 364 * 86_400;

pub struct Jmap<'a> {
    pub name: &'a str,
    pub url: &'a str,
    pub user: &'a str,
    pub password: &'a str,
    pub accounts: &'a [String],
}

fn failed(e: cmll::Error) -> Error {
    Error(e.to_string())
}

/// `env:NAME` or `file:PATH`.
fn secret(reference: &str) -> Result<Secret> {
    let value = match reference.split_once(':') {
        Some(("env", name)) => std::env::var(name).ok(),
        Some(("file", path)) => std::fs::read_to_string(path).ok(),
        _ => None,
    };
    let value = value.unwrap_or_default();
    let value = value.trim_end_matches(['\r', '\n']);
    if value.is_empty() {
        return error("the password cannot be read from where the configuration says");
    }
    Ok(Secret::new(value))
}

impl Jmap<'_> {
    fn connect(&self) -> Result<Client> {
        let login = Login::basic(self.url, self.user, secret(self.password)?);
        Ok(Client::connect(&login).map_err(failed)?.read_only())
    }

    /// Every configured account with what it offers.
    fn accounts(&self, client: &Client) -> Result<Vec<(AccountId, Vec<String>)>> {
        self.accounts
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let id = client
                    .account(name)
                    .map_err(|e| Error(format!("account {} of the list: {e}", i + 1)))?;
                let offers = client
                    .accounts()
                    .iter()
                    .find(|a| a.id == id)
                    .map(|a| a.capabilities.clone())
                    .unwrap_or_default();
                Ok((id, offers))
            })
            .collect()
    }

    /// Everything of the configured accounts, and what could not be read.
    pub fn read(&self, now: i64) -> Result<(Input, Vec<String>)> {
        if self.accounts.is_empty() {
            return error("the source names no account");
        }
        let client = self.connect()?;
        let mut input = Input::default();
        let mut notes = Vec::new();
        for (i, (account, offers)) in self.accounts(&client)?.iter().enumerate() {
            let offered = |c: &str| offers.iter().any(|o| o == c);
            let mut absent =
                |what: &str| notes.push(format!("account {}: no {what} to read", i + 1));
            if offered(capability::MAIL) {
                self.mail(&client, account, &mut input)?;
            } else {
                absent("mail");
            }
            if offered(capability::CALENDARS) {
                self.events(&client, account, now, &mut input)?;
            } else {
                absent("calendar");
            }
            if offered(capability::CONTACTS) {
                self.cards(&client, account, &mut input)?;
            } else {
                absent("address book");
            }
        }
        Ok((input, notes))
    }

    fn pointer(
        &self,
        kind: &str,
        account: &AccountId,
        id: &str,
        message_id: Option<&str>,
    ) -> Pointer {
        Pointer {
            source: self.name.to_owned(),
            id: format!("{kind}/{}/{id}", account.as_str()),
            message_id: message_id.map(str::to_owned),
        }
    }

    fn mail(&self, client: &Client, account: &AccountId, input: &mut Input) -> Result<()> {
        let folders = mail::folders(client, account).map_err(failed)?;
        let role = |role: &str| -> HashSet<&str> {
            folders
                .list
                .iter()
                .filter(|f| f.role.as_deref() == Some(role))
                .map(|f| f.id.as_str())
                .collect()
        };
        let (sent, drafts, junk) = (role("sent"), role("drafts"), role("junk"));
        let ids = client
            .ids(account, "Email", Value::Null, Value::Null)
            .map_err(failed)?;
        const PROPERTIES: [&str; 12] = [
            "id",
            "mailboxIds",
            "keywords",
            "messageId",
            "from",
            "to",
            "cc",
            "bcc",
            "receivedAt",
            "header:List-Id:asRaw",
            "header:List-Unsubscribe:asRaw",
            "header:Precedence:asText",
        ];
        const AUTO: &str = "header:Auto-Submitted:asText";
        let mut properties = PROPERTIES.to_vec();
        properties.push(AUTO);
        for chunk in ids.chunks(CHUNK) {
            let got = client
                .get(account, "Email", chunk, &properties)
                .map_err(failed)?;
            for email in &got.list {
                let within = |set: &HashSet<&str>| {
                    email["mailboxIds"]
                        .as_object()
                        .is_some_and(|m| m.keys().any(|k| set.contains(k.as_str())))
                };
                // drafts were never sent; junk is no contact
                if email["keywords"]["$draft"] == true || within(&drafts) || within(&junk) {
                    continue;
                }
                let Some(id) = email["id"].as_str() else {
                    return error("a message came without an id");
                };
                let boxes = |key: &str| {
                    email[key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|a| {
                            Some(Mailbox::new(a["name"].as_str(), a["email"].as_str()?))
                        })
                        .collect::<Vec<_>>()
                };
                let text = |key: &str| email[key].as_str().map(|v| v.trim().to_owned());
                let mut recipients = boxes("to");
                recipients.extend(boxes("cc"));
                recipients.extend(boxes("bcc"));
                input.messages.push(Message {
                    pointer: self.pointer("email", account, id, email["messageId"][0].as_str()),
                    date: email["receivedAt"].as_str().and_then(time::parse),
                    from: boxes("from"),
                    recipients,
                    sent: within(&sent),
                    list_id: !email["header:List-Id:asRaw"].is_null(),
                    list_unsubscribe: !email["header:List-Unsubscribe:asRaw"].is_null(),
                    precedence: text("header:Precedence:asText"),
                    auto_submitted: text(AUTO),
                });
            }
        }
        Ok(())
    }

    fn events(
        &self,
        client: &Client,
        account: &AccountId,
        now: i64,
        input: &mut Input,
    ) -> Result<()> {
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
        let ids = client
            .ids(account, "CalendarEvent", Value::Null, Value::Null)
            .map_err(failed)?;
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
                    _ => input.events.push(self.event(account, event)?),
                }
            }
        }
        // every past occurrence of the recurring ones, window by window
        let Some(mut from) = recurring.values().map(|start| (*start).max(0)).min() else {
            return Ok(());
        };
        let mut instances: BTreeMap<String, ()> = BTreeMap::new();
        while from <= now {
            let until = from + WINDOW;
            for id in self.expanded(client, account, from, until)? {
                instances.insert(id, ());
            }
            from = until;
        }
        let instances: Vec<String> = instances.into_keys().collect();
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
                    input.events.push(self.event(account, event)?);
                }
            }
        }
        Ok(())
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
        let mut participants: Vec<Participant> = event["participants"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(_, p)| {
                let address = mail(&p["calendarAddress"])
                    .or_else(|| mail(&p["sendTo"]["imip"]))
                    .or_else(|| p["email"].as_str().map(str::to_owned))?;
                Some(Participant {
                    mailbox: Mailbox {
                        name: p["name"].as_str().map(str::to_owned),
                        address,
                    },
                    declined: p["participationStatus"] == "declined",
                })
            })
            .collect();
        let organizer = mail(&event["organizerCalendarAddress"]);
        if let Some(address) = organizer
            && !participants.is_empty()
            && !participants
                .iter()
                .any(|p| p.mailbox.address.eq_ignore_ascii_case(&address))
        {
            participants.push(Participant {
                mailbox: Mailbox {
                    name: None,
                    address,
                },
                declined: false,
            });
        }
        Ok(Event {
            pointer: self.pointer("event", account, id, event["uid"].as_str()),
            start: event["utcStart"].as_str().and_then(time::parse),
            participants,
            cancelled: event["status"] == "cancelled",
        })
    }

    fn cards(&self, client: &Client, account: &AccountId, input: &mut Input) -> Result<()> {
        let ids = client
            .ids(account, "ContactCard", Value::Null, Value::Null)
            .map_err(failed)?;
        for chunk in ids.chunks(CHUNK) {
            let got = client
                .get(account, "ContactCard", chunk, &[])
                .map_err(failed)?;
            for card in &got.list {
                let Some(id) = card["id"].as_str() else {
                    return error("a card came without an id");
                };
                // the entries of a map, in the order of their keys
                let each = |key: &str, field: &str| -> Vec<String> {
                    let map: BTreeMap<&String, &Value> =
                        card[key].as_object().into_iter().flatten().collect();
                    map.values()
                        .filter_map(|v| v[field].as_str())
                        .map(str::to_owned)
                        .collect()
                };
                input.cards.push(Card {
                    pointer: self.pointer("card", account, id, card["uid"].as_str()),
                    individual: card["kind"].as_str().is_none_or(|k| k == "individual"),
                    name: card_name(&card["name"]),
                    emails: each("emails", "address"),
                    phones: each("phones", "number"),
                    organisation: each("organizations", "name").into_iter().next(),
                    title: each("titles", "name").into_iter().next(),
                });
            }
        }
        Ok(())
    }

    /// Subjects and event titles by the id in the pointers.
    pub fn subjects(&self, ids: &[&str]) -> Result<HashMap<String, String>> {
        let client = self.connect()?;
        let mut wanted: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
        for pointer in ids {
            let mut parts = pointer.splitn(3, '/');
            if let (Some(kind), Some(account), Some(id)) =
                (parts.next(), parts.next(), parts.next())
            {
                wanted
                    .entry((kind, account))
                    .or_default()
                    .push(id.to_owned());
            }
        }
        let mut all = HashMap::new();
        for ((kind, account), ids) in wanted {
            let (object, property) = match kind {
                "email" => ("Email", "subject"),
                "event" => ("CalendarEvent", "title"),
                _ => continue,
            };
            let got = client
                .get(&AccountId::new(account), object, &ids, &["id", property])
                .map_err(failed)?;
            for item in &got.list {
                if let (Some(id), Some(text)) = (item["id"].as_str(), item[property].as_str()) {
                    all.insert(format!("{kind}/{account}/{id}"), text.to_owned());
                }
            }
        }
        Ok(all)
    }
}

/// `full`, else the components in their order.
fn card_name(name: &Value) -> Option<String> {
    if let Some(full) = name["full"].as_str() {
        return Some(full.to_owned());
    }
    let parts: Vec<&str> = name["components"]
        .as_array()?
        .iter()
        .filter(|c| c["kind"] != "separator")
        .filter_map(|c| c["value"].as_str())
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}
