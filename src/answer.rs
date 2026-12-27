// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The questions and their answers as JSON with a versioned shape; the command line and MCP give the same.

use crate::config::{Config, SourceConfig};
use crate::error::{Error, Result};
use crate::source::Source;
use crml::{Book, Direction, Input, Kind, LeftOut, Person, Reason, Rules, time};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering;

/// The version of the JSON shapes. It changes when a field changes its meaning or goes away.
pub const VERSION: u32 = 1;

/// The most events without a time named in one answer; all are counted.
const UNPLACED_NAMED: usize = 20;

const NO_CONTACTS: &str = "people, person, orgs and duplicates come from mail and calendar (source kinds jmap and \
inventory); vcard and carddav address books do not feed them. Use books, card or plan (its suggestions are the possible duplicates).";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Sort {
    #[default]
    Last,
    Count,
    Name,
}

#[derive(Debug, Clone, Default, clap::Args)]
pub struct PeopleQuery {
    /// Only people without contact for this long (30d, 8w, 12m, 2y).
    #[arg(long)]
    pub quiet: Option<String>,
    /// Only people with at least this many mails and meetings.
    #[arg(long)]
    pub min: Option<usize>,
    /// Only people of this organisation (domain or name).
    #[arg(long)]
    pub org: Option<String>,
    /// Only people whose name, address or organisation holds this text.
    #[arg(long)]
    pub find: Option<String>,
    /// Instead: the addresses a rule keeps from being a person, each with the rule (--find applies).
    #[arg(long)]
    pub left_out: bool,
    #[arg(long, value_enum, default_value_t)]
    pub sort: Sort,
}

pub struct Crm {
    /// For the address books.
    pub config: Config,
    pub shelf: crate::books::Shelf,
    sources: Vec<Source>,
    pub rules: Rules,
    pub now: i64,
}

impl Crm {
    pub fn new(config: Config, now: i64) -> Result<Crm> {
        let rules = Rules::new(&config.rules).map_err(|e| Error(e.to_string()))?;
        let zone = config.zone.as_deref();
        let sources = config
            .source
            .iter()
            .filter_map(|s| Source::new(s, zone))
            .collect();
        Ok(Crm {
            config,
            shelf: Default::default(),
            sources,
            rules,
            now,
        })
    }

    /// A new question begins: each source may renew a refused token once again. A program that asks
    /// only one question has no need of it.
    pub fn begin(&self) {
        for source in &self.config.source {
            if let SourceConfig::Jmap {
                provider: Some(provider),
                ..
            } = source
            {
                provider.renewed.store(false, Ordering::Relaxed);
            }
        }
    }

    /// Every source as it is now. One that fails fails the answer: half the mail would give wrong dates.
    fn book(&mut self) -> Result<Book> {
        let mut input = Input::default();
        // Every source is asked, also after one has failed: only so does one that was signed out,
        // or signed in by another person, get to say it, and forget what it holds.
        let mut failed = Vec::new();
        for s in &mut self.sources {
            match s.read(self.now) {
                Ok(read) => input.extend(read.input),
                Err(e) => failed.push(e.0),
            }
        }
        if !failed.is_empty() {
            return Err(Error(failed.join("; ")));
        }
        Ok(Book::build(input, &self.rules, self.now))
    }

    /// An answer about contact also names the events that could not be given a time.
    fn said(&self, mut answer: Value) -> Value {
        let as_utc: usize = self.sources.iter().map(|s| s.read_as_utc(self.now)).sum();
        if as_utc > 0 {
            answer["floating_read_as_utc_total"] = json!(as_utc);
        }
        let all: Vec<_> = self.sources.iter().flat_map(Source::unplaced).collect();
        if !all.is_empty() {
            let named: Vec<Value> = all
                .iter()
                .take(UNPLACED_NAMED)
                .map(|u| json!({"event": u.pointer, "why": u.why, "title": u.title}))
                .collect();
            answer["not_placed_total"] = json!(all.len());
            // titles are text of others
            answer["from_events"] = json!({"not_placed": named});
        }
        answer
    }

    /// The answer about contact when no source has any: an empty table would say that nobody is there.
    fn no_contacts(&self) -> Option<Value> {
        self.sources.is_empty().then(
            || json!({"version": VERSION, "answer": "no_contact_sources", "note": NO_CONTACTS}),
        )
    }

    pub fn people(&mut self, q: &PeopleQuery) -> Result<Value> {
        if let Some(answer) = self.no_contacts() {
            return Ok(answer);
        }
        let before =
            match &q.quiet {
                Some(span) => Some(time::before(self.now, span).ok_or_else(|| {
                    Error("--quiet takes a span such as 30d, 8w, 12m or 2y".into())
                })?),
                None => None,
            };
        let book = self.book()?;
        if q.left_out {
            return Ok(self.said(left_out(&book, q.find.as_deref())));
        }
        let org_names = org_names(&book);
        let has = |text: &Option<String>, needle: &str| {
            text.as_deref()
                .is_some_and(|t| t.to_lowercase().contains(needle))
        };
        let mut people: Vec<&Person> = book
            .persons
            .iter()
            .filter(|p| before.is_none_or(|b| p.last.is_some_and(|l| l < b)))
            .filter(|p| q.min.is_none_or(|n| p.contacts() >= n))
            .filter(|p| {
                q.org.as_deref().is_none_or(|o| {
                    let o = o.to_lowercase();
                    has(&p.organisation, &o) || has(&org_name(p, &org_names), &o)
                })
            })
            .filter(|p| {
                q.find.as_deref().is_none_or(|f| {
                    let f = f.to_lowercase();
                    has(&p.name, &f)
                        || has(&p.organisation, &f)
                        || has(&org_name(p, &org_names), &f)
                        || p.addresses.iter().any(|a| a.address.contains(&f))
                })
            })
            .collect();
        let name_key = |p: &Person| {
            (
                p.name.is_none(),
                p.name
                    .clone()
                    .unwrap_or_else(|| p.id.clone())
                    .to_lowercase(),
            )
        };
        match q.sort {
            Sort::Last => people.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.id.cmp(&b.id))),
            Sort::Count => people.sort_by(|a, b| {
                b.contacts()
                    .cmp(&a.contacts())
                    .then_with(|| a.id.cmp(&b.id))
            }),
            Sort::Name => {
                people.sort_by(|a, b| name_key(a).cmp(&name_key(b)).then_with(|| a.id.cmp(&b.id)))
            }
        }
        let rows: Vec<Value> = people.iter().map(|p| self.row(p, &org_names)).collect();
        Ok(self.said(json!({"version": VERSION, "answer": "people", "people": rows})))
    }

    fn row(&self, p: &Person, org_names: &BTreeMap<String, String>) -> Value {
        json!({
            "id": p.id,
            "name": p.name,
            "address": p.addresses.first().map(|a| &a.address),
            "organisation": p.organisation,
            "organisation_name": org_name(p, org_names),
            "first": p.first.map(time::day),
            "last": p.last.map(time::day),
            "sent": p.sent,
            "received": p.received,
            "meetings": p.meetings,
            "quiet_days": p.last.map(|l| (self.now - l).max(0) / 86_400),
        })
    }

    /// Everything about one person; `who` is an address, or a part of a name or address.
    pub fn person(&mut self, who: &str, with_subjects: bool) -> Result<Value> {
        if let Some(answer) = self.no_contacts() {
            return Ok(answer);
        }
        let book = self.book()?;
        let org_names = org_names(&book);
        let needle = who.trim().to_lowercase();
        if needle.is_empty() {
            return Err(Error("name a person".into()));
        }
        let mut found: Vec<&Person> = book
            .persons
            .iter()
            .filter(|p| p.addresses.iter().any(|a| a.address == needle))
            .collect();
        if found.is_empty() {
            found = book
                .persons
                .iter()
                .filter(|p| {
                    p.name
                        .as_deref()
                        .is_some_and(|n| n.to_lowercase().contains(&needle))
                        || p.addresses.iter().any(|a| a.address.contains(&needle))
                })
                .collect();
        }
        let p = match found.as_slice() {
            [] => return Err(Error("no person matches".into())),
            [p] => *p,
            several => {
                let rows: Vec<Value> = several.iter().map(|p| self.row(p, &org_names)).collect();
                return Ok(
                    self.said(json!({"version": VERSION, "answer": "candidates", "people": rows}))
                );
            }
        };
        let subjects = if with_subjects {
            self.subjects(p)?
        } else {
            HashMap::new()
        };
        let mut person = self.row(p, &org_names);
        person["addresses"] = p
            .addresses
            .iter()
            .map(|a| {
                json!({"address": a.address, "sent": a.sent, "received": a.received,
                       "meetings": a.meetings, "last": a.last.map(time::day)})
            })
            .collect();
        person["phones"] = json!(p.phones);
        person["title"] = json!(p.title);
        person["cards"] = p
            .cards
            .iter()
            .map(|c| json!({"source": c.source, "id": c.id}))
            .collect();
        person["timeline"] = p
            .timeline
            .iter()
            .map(|i| {
                let mut entry = json!({
                    "date": i.when.map(time::day),
                    "kind": match i.kind { Kind::Mail => "mail", Kind::Meeting => "meeting" },
                    "direction": match i.direction {
                        Direction::Sent => "sent", Direction::Received => "received", Direction::Met => "met",
                    },
                    "source": i.pointer.source,
                    "id": i.pointer.id,
                    "message_id": i.pointer.message_id,
                    "with": i.who,
                });
                if let Some(s) = subjects.get(&(i.pointer.source.as_str(), i.pointer.id.as_str())) {
                    entry["subject"] = json!(s);
                }
                entry
            })
            .collect();
        Ok(self.said(json!({"version": VERSION, "answer": "person", "person": person})))
    }

    /// Read at the sources, now.
    fn subjects<'a>(&mut self, p: &'a Person) -> Result<HashMap<(&'a str, &'a str), String>> {
        let mut all = HashMap::new();
        for s in &mut self.sources {
            let (name, ids): (Vec<&'a str>, Vec<&'a str>) = p
                .timeline
                .iter()
                .filter(|i| i.pointer.source == s.name())
                .map(|i| (i.pointer.source.as_str(), i.pointer.id.as_str()))
                .unzip();
            if ids.is_empty() {
                continue;
            }
            let found = s.subjects(&ids)?;
            for id in ids {
                if let Some(subject) = found.get(id) {
                    all.insert((name[0], id), subject.clone());
                }
            }
        }
        Ok(all)
    }

    pub fn orgs(&mut self) -> Result<Value> {
        if let Some(answer) = self.no_contacts() {
            return Ok(answer);
        }
        let book = self.book()?;
        let by_id: HashMap<&str, &Person> =
            book.persons.iter().map(|p| (p.id.as_str(), p)).collect();
        let orgs: Vec<Value> = book
            .organisations
            .iter()
            .map(|o| {
                let people: Vec<Value> = o
                    .people
                    .iter()
                    .filter_map(|id| by_id.get(id.as_str()))
                    .map(|p| {
                        json!({"id": p.id, "name": p.name,
                               "address": p.addresses.first().map(|a| &a.address),
                               "last": p.last.map(time::day)})
                    })
                    .collect();
                json!({"domain": o.domain, "name": o.name, "people": people})
            })
            .collect();
        Ok(self.said(json!({"version": VERSION, "answer": "orgs", "organisations": orgs})))
    }

    pub fn duplicates(&mut self) -> Result<Value> {
        if let Some(answer) = self.no_contacts() {
            return Ok(answer);
        }
        let suggestions: Vec<Value> = self
            .book()?
            .suggestions
            .iter()
            .map(|s| json!({"name": s.name, "addresses": s.addresses, "reason": s.reason}))
            .collect();
        Ok(self
            .said(json!({"version": VERSION, "answer": "duplicates", "suggestions": suggestions})))
    }

    /// The address books beside the sources of contact: every configured source is tried and listed once,
    /// in the order of the configuration.
    fn check_books(&mut self, sources: &mut Vec<Value>) {
        let (books, failed) = self.shelf.check(&self.config);
        let mut all = std::mem::take(sources);
        for source in &self.config.source {
            let name = source.name();
            let at = all.iter().position(|s| s["name"] == name);
            let mut entry = match at {
                Some(at) => all.remove(at),
                None => match books.iter().find(|b| b.0 == name) {
                    Some((_, kind, cards, unreadable)) => json!({"name": name, "kind": kind,
                        "ok": true, "cards": cards, "unreadable": unreadable}),
                    None => json!({"name": name, "kind": crate::books::kind(source), "ok": true}),
                },
            };
            if let Some((_, why)) = failed.iter().find(|f| f.0 == name) {
                entry["ok"] = json!(false);
                entry["error"] = json!(why);
            }
            sources.push(entry);
        }
    }

    /// Tries every source and says what it can read. `ok` is false when one failed.
    pub fn check(&mut self) -> Value {
        let mut input = Input::default();
        let mut sources = Vec::new();
        for s in &mut self.sources {
            sources.push(match s.read(self.now) {
                Ok(read) => {
                    let entry = described(s, &read.input, &read.notes);
                    input.extend(read.input);
                    entry
                }
                Err(e) => {
                    json!({"name": s.name(), "kind": s.kind(), "ok": false, "error": e.to_string()})
                }
            });
        }
        self.check_books(&mut sources);
        let ok = sources.iter().all(|s| s["ok"] == true);
        let book = Book::build(input, &self.rules, self.now);
        self.said(
            json!({"version": VERSION, "answer": "check", "ok": ok, "sources": sources,
               "people": book.persons.len(), "left_out": kept_out_counts(&book),
               "sent_from_undeclared_addresses": book.undeclared_own}),
        )
    }
}

/// The name of a rule, as configurations and answers write it.
fn rule(reason: Reason) -> &'static str {
    match reason {
        Reason::List => "list",
        Reason::Role => "role",
        Reason::Relay => "relay",
        Reason::Pattern => "pattern",
        Reason::Mass => "mass",
    }
}

fn left_out(book: &Book, find: Option<&str>) -> Value {
    let find = find.map(str::to_lowercase);
    let rows: Vec<Value> = book
        .left_out
        .iter()
        .filter(|l| find.as_ref().is_none_or(|f| l.address.contains(f)))
        .map(|LeftOut { address, reason }| json!({"address": address, "reason": rule(*reason)}))
        .collect();
    json!({"version": VERSION, "answer": "left_out", "left_out": rows})
}

/// How many addresses each rule kept out, every rule named.
fn kept_out_counts(book: &Book) -> Value {
    [
        Reason::List,
        Reason::Role,
        Reason::Relay,
        Reason::Pattern,
        Reason::Mass,
    ]
    .into_iter()
    .map(|r| {
        let n = book.left_out.iter().filter(|l| l.reason == r).count();
        (rule(r).to_owned(), json!(n))
    })
    .collect::<serde_json::Map<_, _>>()
    .into()
}

fn described(s: &Source, input: &Input, notes: &[String]) -> Value {
    json!({
        "name": s.name(),
        "kind": s.kind(),
        "ok": true,
        "messages": input.messages.len(),
        "messages_sent": input.messages.iter().filter(|m| m.sent).count(),
        "events": input.events.len(),
        "cards": input.cards.len(),
        "notes": notes,
    })
}

fn org_names(book: &Book) -> BTreeMap<String, String> {
    book.organisations
        .iter()
        .filter_map(|o| Some((o.domain.clone(), o.name.clone()?)))
        .collect()
}

fn org_name(p: &Person, names: &BTreeMap<String, String>) -> Option<String> {
    p.organisation.as_ref().and_then(|d| names.get(d)).cloned()
}
