// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! A JMAP server, read through the shared client, always read only: mail headers (never a body), calendar
//! events and address book cards.

mod calendar;

pub use calendar::{Marks, Unplaced};

use crate::error::{Error, Result, error};
use crate::signin::Access;
use cmll::{AccountId, Call, Changes, Client, Secret, Value, capability, mail};
use crml::{Card, Event, Input, Mailbox, Message, Pointer, time};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// How many objects are held as JSON at a time.
const CHUNK: usize = 500;

/// Query pages may be larger than what one `get` holds; a server that allows less gives less.
const PAGE: usize = 5000;

/// A configured server and, once read, what it held. A later read asks only for what changed.
pub struct Jmap {
    name: String,
    url: String,
    access: Access,
    accounts: Vec<String>,
    /// The zone of times that have none.
    zone: Option<String>,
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
    unplaced: Vec<Unplaced>,
    /// Starts of the meetings without a zone, when none is configured.
    as_utc: Vec<i64>,
    marks: Marks,
}

struct Cards {
    state: String,
    cards: BTreeMap<String, Card>,
}

fn failed(e: cmll::Error) -> Error {
    Error(e.to_string())
}

/// `env:NAME` or `file:PATH`.
pub fn secret(reference: &str) -> Result<Secret> {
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
    pub fn new(
        name: &str,
        url: &str,
        access: Access,
        accounts: &[String],
        zone: Option<&str>,
    ) -> Jmap {
        Jmap {
            name: name.to_owned(),
            url: url.to_owned(),
            access,
            accounts: accounts.to_vec(),
            zone: zone.map(str::to_owned),
            live: None,
        }
    }

    /// The events of the last read that could not be given a time.
    pub fn unplaced(&self) -> impl Iterator<Item = &Unplaced> {
        let accounts = self.live.iter().flat_map(|l| &l.accounts);
        accounts
            .filter_map(|a| a.calendar.as_ref())
            .flat_map(|c| &c.unplaced)
    }

    pub fn marks(&self) -> impl Iterator<Item = &Marks> {
        let accounts = self.live.iter().flat_map(|l| &l.accounts);
        accounts
            .filter_map(|a| a.calendar.as_ref())
            .map(|c| &c.marks)
    }

    /// The meetings up to `now` of the last read whose time had no zone and was read as UTC.
    pub fn read_as_utc(&self, now: i64) -> usize {
        let accounts = self.live.iter().flat_map(|l| &l.accounts);
        accounts
            .filter_map(|a| a.calendar.as_ref())
            .flat_map(|c| &c.as_utc)
            .filter(|&&start| start <= now)
            .count()
    }

    /// Everything of the configured accounts as it is now, and what could not be read.
    /// A token the server ends while it is being read is renewed and the read done once more.
    pub fn read(&mut self, now: i64) -> Result<(Input, Vec<String>)> {
        match self.read_once(now) {
            Err(e) if self.access.renewed(&e)? => self.read_once(now),
            other => other,
        }
    }

    fn read_once(&mut self, now: i64) -> Result<(Input, Vec<String>)> {
        // after a failure nothing half updated is kept: the next read starts over
        let live = match self.live.take() {
            Some(mut live) => {
                // A client keeps the token it was made with: a sign-in makes a new one, and what
                // was read stays. It also ends the reading once the person has signed out.
                if self.access.is_session() {
                    live.client = self.access.client(&self.url)?;
                }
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

    fn full(&mut self, now: i64) -> Result<Live> {
        if self.accounts.is_empty() {
            return error("the source names no account");
        }
        let client = self.access.client(&self.url)?;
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
            let far_enough = now.saturating_add(calendar::YEAR) <= calendar.until;
            match next() {
                Since::Nothing if far_enough => {}
                Since::Changed(changes) if far_enough && changes.is_empty() => {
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
    /// A token the server ends meanwhile is renewed as in [`Jmap::read`].
    pub fn subjects(&mut self, ids: &[&str]) -> Result<HashMap<String, String>> {
        match self.subjects_once(ids) {
            Err(e) if self.access.renewed(&e)? => {
                let client = self.access.client(&self.url)?;
                if let Some(live) = &mut self.live {
                    live.client = client;
                }
                self.subjects_once(ids)
            }
            other => other,
        }
    }

    fn subjects_once(&self, ids: &[&str]) -> Result<HashMap<String, String>> {
        // the pointers asked for come from a read of this question, which left its client
        let Some(live) = &self.live else {
            return error("the source has not been read");
        };
        let client = &live.client;
        let mut wanted: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
        for pointer in ids {
            let mut parts = pointer.splitn(3, '/');
            if let (Some(kind), Some(account), Some(id)) =
                (parts.next(), parts.next(), parts.next())
            {
                // an occurrence carries the title of its series
                let id = id.split('/').next().unwrap_or(id).to_owned();
                let all = wanted.entry((kind, account)).or_default();
                if !all.contains(&id) {
                    all.push(id);
                }
            }
        }
        let mut titles = HashMap::new();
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
                    titles.insert(format!("{kind}/{account}/{id}"), text.to_owned());
                }
            }
        }
        let of = |pointer: &&str| {
            let stored = match pointer.match_indices('/').nth(2) {
                Some((at, _)) => &pointer[..at],
                None => pointer,
            };
            Some(((*pointer).to_owned(), titles.get(stored)?.clone()))
        };
        Ok(ids.iter().filter_map(of).collect())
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
