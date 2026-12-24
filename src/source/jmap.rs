// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! A JMAP server, read through the shared client, always read only: mail headers (never a body), calendar
//! events and address book cards.

use crate::error::{Error, Result, error};
use cmll::{AccountId, Call, Changes, Client, Login, Secret, Value, capability, mail};
use crml::{Card, Event, Input, Mailbox, Message, Participant, Pointer, time};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// How many objects are held as JSON at a time.
const CHUNK: usize = 500;
/// A server expands recurring events over a limited span only; 52 weeks is within it.
const WINDOW: i64 = 364 * 86_400;

/// Query pages may be larger than what one `get` holds; a server that allows less gives less.
const PAGE: usize = 5000;

/// A configured server and, once read, what it held. A later read asks only for what changed.
pub struct Jmap {
    name: String,
    url: String,
    user: String,
    password: String,
    accounts: Vec<String>,
    live: Option<Live>,
}

struct Live {
    client: Client,
    accounts: Vec<Account>,
    notes: Vec<String>,
}

struct Account {
    id: AccountId,
    mail: Option<Mail>,
    calendar: Option<Calendar>,
    book: Option<Cards>,
}

/// The folders whose messages are treated apart.
#[derive(PartialEq, Eq)]
struct Roles {
    /// The state of the folders.
    state: String,
    sent: BTreeSet<String>,
    /// Drafts were never sent; junk and trash are no contact.
    left_out: BTreeSet<String>,
}

struct Mail {
    state: String,
    roles: Roles,
    /// By id, only what counts.
    messages: BTreeMap<String, Message>,
}

struct Calendar {
    state: String,
    /// Recurring events are expanded up to here.
    until: i64,
    events: Vec<Event>,
}

struct Cards {
    state: String,
    cards: BTreeMap<String, Card>,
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

/// The state of an object type now; taken before reading, so that nothing that changes meanwhile is lost.
fn state_of(client: &Client, account: &AccountId, object: &str) -> Result<String> {
    Ok(client
        .get(account, object, &[], &["id"])
        .map_err(failed)?
        .state)
}

fn all_ids(client: &Client, account: &AccountId, object: &str) -> Result<Vec<String>> {
    client
        .ids_paged(account, object, Value::Null, Value::Null, PAGE, &mut |_| {
            Ok(())
        })
        .map_err(failed)
}

/// What happened to one object type since the state given.
enum Since {
    Nothing,
    Changed(Changes),
    /// The server cannot say: read it again.
    Unknown,
}

trait Empty {
    fn is_empty(&self) -> bool;
}

impl Empty for Changes {
    fn is_empty(&self) -> bool {
        self.created.is_empty() && self.updated.is_empty() && self.destroyed.is_empty()
    }
}

/// One request asks every object type whether anything changed.
fn changes(client: &Client, account: &AccountId, asked: &[(&str, &str)]) -> Result<Vec<Since>> {
    let calls: Vec<Call> = asked
        .iter()
        .enumerate()
        .map(|(i, (object, since))| {
            let args = json!({"accountId": account.as_str(), "sinceState": since});
            Call::new(format!("{object}/changes"), args, i.to_string())
        })
        .collect();
    let using = [
        capability::CORE,
        capability::MAIL,
        capability::CALENDARS,
        capability::CONTACTS,
    ];
    let offered: Vec<&str> = using
        .into_iter()
        .filter(|u| client.capabilities().iter().any(|c| c == u))
        .collect();
    let answers = client.call(&offered, &calls).map_err(failed)?;
    asked
        .iter()
        .enumerate()
        .map(|(i, (object, since))| {
            let id = i.to_string();
            let Some(answer) = answers.iter().find(|a| a.id() == id) else {
                return error("the server left a question for changes unanswered");
            };
            let Ok(answer) = answer.result() else {
                return Ok(Since::Unknown);
            };
            let quiet = answer["newState"].as_str() == Some(since)
                && answer["hasMoreChanges"] == false
                && ["created", "updated", "destroyed"]
                    .iter()
                    .all(|k| answer[*k].as_array().is_some_and(Vec::is_empty));
            if quiet {
                return Ok(Since::Nothing);
            }
            match client.changes(account, object, since) {
                Ok(changes) => Ok(Since::Changed(changes)),
                Err(cmll::Error::Method(_)) => Ok(Since::Unknown),
                Err(e) => Err(failed(e)),
            }
        })
        .collect()
}

impl Jmap {
    pub fn new(name: &str, url: &str, user: &str, password: &str, accounts: &[String]) -> Jmap {
        Jmap {
            name: name.to_owned(),
            url: url.to_owned(),
            user: user.to_owned(),
            password: password.to_owned(),
            accounts: accounts.to_vec(),
            live: None,
        }
    }

    fn connect(&self) -> Result<Client> {
        let login = Login::basic(&self.url, &self.user, secret(&self.password)?);
        Ok(Client::connect(&login).map_err(failed)?.read_only())
    }

    /// Everything of the configured accounts as it is now, and what could not be read.
    pub fn read(&mut self, now: i64) -> Result<(Input, Vec<String>)> {
        // after a failure nothing half updated is kept: the next read starts over
        let live = match self.live.take() {
            Some(mut live) => {
                for account in &mut live.accounts {
                    self.refresh(&live.client, account, now)?;
                }
                live
            }
            None => self.full(now)?,
        };
        let mut input = Input::default();
        for account in &live.accounts {
            if let Some(mail) = &account.mail {
                input.messages.extend(mail.messages.values().cloned());
            }
            if let Some(calendar) = &account.calendar {
                input.events.extend(calendar.events.iter().cloned());
            }
            if let Some(book) = &account.book {
                input.cards.extend(book.cards.values().cloned());
            }
        }
        let notes = live.notes.clone();
        self.live = Some(live);
        Ok((input, notes))
    }

    fn full(&self, now: i64) -> Result<Live> {
        if self.accounts.is_empty() {
            return error("the source names no account");
        }
        let client = self.connect()?;
        let mut accounts = Vec::new();
        let mut notes = Vec::new();
        for (i, name) in self.accounts.iter().enumerate() {
            let id = client
                .account(name)
                .map_err(|e| Error(format!("account {} of the list: {e}", i + 1)))?;
            let offers = client
                .accounts()
                .iter()
                .find(|a| a.id == id)
                .map(|a| a.capabilities.clone())
                .unwrap_or_default();
            let mut offered = |c: &str, what: &str| {
                let there = offers.iter().any(|o| o == c);
                if !there {
                    notes.push(format!("account {}: no {what} to read", i + 1));
                }
                there
            };
            let mail = offered(capability::MAIL, "mail")
                .then(|| self.mail(&client, &id))
                .transpose()?;
            let calendar = offered(capability::CALENDARS, "calendar")
                .then(|| self.calendar(&client, &id, now))
                .transpose()?;
            let book = offered(capability::CONTACTS, "address book")
                .then(|| self.book(&client, &id))
                .transpose()?;
            accounts.push(Account {
                id,
                mail,
                calendar,
                book,
            });
        }
        Ok(Live {
            client,
            accounts,
            notes,
        })
    }

    fn refresh(&self, client: &Client, account: &mut Account, now: i64) -> Result<()> {
        let id = account.id.clone();
        let mut asked: Vec<(&str, &str)> = Vec::new();
        if let Some(mail) = &account.mail {
            asked.push(("Mailbox", &mail.roles.state));
            asked.push(("Email", &mail.state));
        }
        if let Some(calendar) = &account.calendar {
            asked.push(("CalendarEvent", &calendar.state));
        }
        if let Some(book) = &account.book {
            asked.push(("ContactCard", &book.state));
        }
        if asked.is_empty() {
            return Ok(());
        }
        let mut since = changes(client, &id, &asked)?.into_iter();
        let mut next = || since.next().unwrap_or(Since::Unknown);
        if let Some(mail) = &mut account.mail {
            let (folders, emails) = (next(), next());
            // counts change with every message; only other roles change what a message means
            let mut again = false;
            if !matches!(folders, Since::Nothing) {
                let roles = roles(client, &id)?;
                again = roles.sent != mail.roles.sent || roles.left_out != mail.roles.left_out;
                mail.roles = roles;
            }
            match emails {
                Since::Nothing if !again => {}
                Since::Changed(changes) if !again => {
                    for gone in &changes.destroyed {
                        mail.messages.remove(gone);
                    }
                    let mut touched = changes.created;
                    touched.extend(changes.updated);
                    // moved or marked: it may count now and not before, or the other way round
                    for one in &touched {
                        mail.messages.remove(one);
                    }
                    self.messages(client, &id, &touched, &mail.roles, &mut mail.messages)?;
                    mail.state = changes.new_state;
                }
                _ => *mail = self.mail(client, &id)?,
            }
        }
        if let Some(calendar) = &mut account.calendar {
            match next() {
                Since::Nothing if now < calendar.until => {}
                Since::Changed(changes) if now < calendar.until && changes.is_empty() => {
                    calendar.state = changes.new_state;
                }
                // one change can alter many occurrences: the calendar is read again as a whole
                _ => *calendar = self.calendar(client, &id, now)?,
            }
        }
        if let Some(book) = &mut account.book {
            match next() {
                Since::Nothing => {}
                Since::Changed(changes) => {
                    for gone in &changes.destroyed {
                        book.cards.remove(gone);
                    }
                    let mut touched = changes.created;
                    touched.extend(changes.updated);
                    for one in &touched {
                        book.cards.remove(one);
                    }
                    self.cards(client, &id, &touched, &mut book.cards)?;
                    book.state = changes.new_state;
                }
                Since::Unknown => *book = self.book(client, &id)?,
            }
        }
        Ok(())
    }

    fn pointer(
        &self,
        kind: &str,
        account: &AccountId,
        id: &str,
        message_id: Option<&str>,
    ) -> Pointer {
        Pointer {
            source: self.name.clone(),
            id: format!("{kind}/{}/{id}", account.as_str()),
            message_id: message_id.map(str::to_owned),
        }
    }

    fn mail(&self, client: &Client, account: &AccountId) -> Result<Mail> {
        let state = state_of(client, account, "Email")?;
        let roles = roles(client, account)?;
        let ids = all_ids(client, account, "Email")?;
        let mut messages = BTreeMap::new();
        self.messages(client, account, &ids, &roles, &mut messages)?;
        Ok(Mail {
            state,
            roles,
            messages,
        })
    }

    /// Reads the named messages and keeps those that count.
    fn messages(
        &self,
        client: &Client,
        account: &AccountId,
        ids: &[String],
        roles: &Roles,
        into: &mut BTreeMap<String, Message>,
    ) -> Result<()> {
        const AUTO: &str = "header:Auto-Submitted:asText";
        const PROPERTIES: [&str; 13] = [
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
            AUTO,
        ];
        for chunk in ids.chunks(CHUNK) {
            let got = client
                .get(account, "Email", chunk, &PROPERTIES)
                .map_err(failed)?;
            for email in &got.list {
                let within = |set: &BTreeSet<String>| {
                    email["mailboxIds"]
                        .as_object()
                        .is_some_and(|m| m.keys().any(|k| set.contains(k)))
                };
                if email["keywords"]["$draft"] == true || within(&roles.left_out) {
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
                let message = Message {
                    pointer: self.pointer("email", account, id, email["messageId"][0].as_str()),
                    date: email["receivedAt"].as_str().and_then(time::parse),
                    from: boxes("from"),
                    recipients,
                    sent: within(&roles.sent),
                    list_id: text("header:List-Id:asRaw"),
                    list_unsubscribe: !email["header:List-Unsubscribe:asRaw"].is_null(),
                    precedence: text("header:Precedence:asText"),
                    auto_submitted: text(AUTO),
                };
                into.insert(id.to_owned(), message);
            }
        }
        Ok(())
    }

    fn calendar(&self, client: &Client, account: &AccountId, now: i64) -> Result<Calendar> {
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

    fn book(&self, client: &Client, account: &AccountId) -> Result<Cards> {
        let state = state_of(client, account, "ContactCard")?;
        let ids = all_ids(client, account, "ContactCard")?;
        let mut cards = BTreeMap::new();
        self.cards(client, account, &ids, &mut cards)?;
        Ok(Cards { state, cards })
    }

    fn cards(
        &self,
        client: &Client,
        account: &AccountId,
        ids: &[String],
        into: &mut BTreeMap<String, Card>,
    ) -> Result<()> {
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
                let card = Card {
                    pointer: self.pointer("card", account, id, card["uid"].as_str()),
                    individual: card["kind"].as_str().is_none_or(|k| k == "individual"),
                    name: card_name(&card["name"]),
                    emails: each("emails", "address"),
                    phones: each("phones", "number"),
                    organisation: each("organizations", "name").into_iter().next(),
                    title: each("titles", "name").into_iter().next(),
                };
                into.insert(id.to_owned(), card);
            }
        }
        Ok(())
    }

    /// Subjects and event titles by the id in the pointers.
    pub fn subjects(&self, ids: &[&str]) -> Result<HashMap<String, String>> {
        let fresh;
        let client = match &self.live {
            Some(live) => &live.client,
            None => {
                fresh = self.connect()?;
                &fresh
            }
        };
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

fn roles(client: &Client, account: &AccountId) -> Result<Roles> {
    let folders = mail::folders(client, account).map_err(failed)?;
    let of = |roles: &[&str]| -> BTreeSet<String> {
        folders
            .list
            .iter()
            .filter(|f| f.role.as_deref().is_some_and(|r| roles.contains(&r)))
            .map(|f| f.id.clone())
            .collect()
    };
    Ok(Roles {
        sent: of(&["sent"]),
        left_out: of(&["drafts", "junk", "trash"]),
        state: folders.state,
    })
}
