// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The questions and their answers as JSON with a versioned shape; the command line and MCP give the same.

use crate::books::CardLookup;
use crate::config::{Config, SourceConfig};
use crate::error::{Error, Result};
use crate::source::Source;
use crate::when::Clock;
use crml::{
    Book, Direction, Input, Interaction, Kind, LeftOut, Mailbox, Message, Person, Pointer, Reason,
    Rules,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::Ordering;

/// The version of the JSON shapes. It changes when a field changes its meaning or goes away.
pub const VERSION: u32 = 1;

/// The most events without a time named in one answer; all are counted.
const UNPLACED_NAMED: usize = 20;

const NO_CONTACTS: &str = "people, person, orgs and duplicates come from mail and calendar (source kinds jmap and \
inventory); vcard and carddav address books do not feed them. Use books, card or plan (its suggestions are the possible duplicates).";

/// Organisations and people shown in one answer unless asked for more.
pub const ROWS: usize = 50;
/// Timeline entries likewise.
const ENTRIES: usize = 20;
const ANSWER_WITHIN: i64 = 30 * 86_400;
/// The people named with an organisation; `people_total` says how many there are.
const ORG_PEOPLE: usize = 20;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Sort {
    #[default]
    Last,
    Count,
    Name,
    /// The newest acquaintance first.
    First,
    Sent,
    Received,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Include {
    /// Those the owner wrote to or met.
    #[default]
    Written,
    /// Senders nobody has written to.
    #[value(name = "received_only")]
    ReceivedOnly,
    All,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Only {
    #[default]
    Mail,
    Meeting,
}

/// The page of a list.
#[derive(Debug, Clone, Copy, Default, clap::Args)]
pub struct PageArgs {
    /// The most rows.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub limit: Option<u32>,
    /// Go on from this row.
    #[arg(long, default_value_t = 0)]
    pub offset: u32,
}

impl PageArgs {
    /// The rows of this page.
    pub fn of<'a, T>(&self, all: &'a [T], default: usize) -> &'a [T] {
        let start = (self.offset as usize).min(all.len());
        let limit = self.limit.map_or(default, |l| l as usize);
        &all[start..start.saturating_add(limit).min(all.len())]
    }

    /// `total`, and `next_offset` while there is more.
    pub fn told(&self, answer: &mut Value, shown: usize, total: usize) {
        answer["total"] = json!(total);
        answer["offset"] = json!(self.offset);
        let next = self.offset as usize + shown;
        if next < total {
            answer["next_offset"] = json!(next);
        }
    }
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
    /// Only people first met or written from this day, instant or span back on.
    #[arg(long)]
    pub first_after: Option<String>,
    /// Only people whose last contact is before this; a day counts itself.
    #[arg(long)]
    pub last_before: Option<String>,
    /// Count contacts from this day, instant or span back on; only who has one is listed.
    #[arg(long)]
    pub after: Option<String>,
    /// Count contacts up to this; a day counts itself.
    #[arg(long)]
    pub before: Option<String>,
    /// Instead: the addresses a rule keeps from being a person, each with the rule (--find applies).
    #[arg(long)]
    pub left_out: bool,
    #[arg(long, value_enum, default_value_t)]
    pub sort: Sort,
    #[arg(long, value_enum, default_value_t)]
    pub include: Include,
    #[command(flatten)]
    pub page: PageArgs,
}

#[derive(Debug, Clone, Default, clap::Args)]
pub struct PersonQuery {
    /// An address, a domain, a card id, or words of a name or address; several mean any of them.
    #[arg(required = true)]
    pub who: Vec<String>,
    /// Read the subjects at the source.
    #[arg(long)]
    pub subjects: bool,
    /// Timeline from this day, instant or span back on.
    #[arg(long)]
    pub after: Option<String>,
    /// Timeline up to this; a day counts itself.
    #[arg(long)]
    pub before: Option<String>,
    /// Only this kind in the timeline.
    #[arg(long, value_enum)]
    pub kind: Option<Only>,
    #[command(flatten)]
    pub page: PageArgs,
}

#[derive(Debug, Clone, Default, clap::Args)]
pub struct OrgQuery {
    /// Only organisations whose domain or name holds this text.
    #[arg(long)]
    pub find: Option<String>,
    /// Only organisations without contact for this long (30d, 8w, 12m, 2y).
    #[arg(long)]
    pub quiet: Option<String>,
    #[command(flatten)]
    pub page: PageArgs,
}

/// Whether and from when to when; either end may be open.
#[derive(Clone, Copy)]
struct Within(Option<i64>, Option<i64>);

impl Within {
    fn new(clock: &Clock, after: Option<&str>, before: Option<&str>, now: i64) -> Result<Within> {
        Ok(Within(
            after.map(|t| clock.after("after", t, now)).transpose()?,
            before.map(|t| clock.before("before", t, now)).transpose()?,
        ))
    }

    fn open(self) -> bool {
        self.0.is_none() && self.1.is_none()
    }

    /// What has no date is in no span.
    fn holds(self, when: Option<i64>) -> bool {
        self.open()
            || when.is_some_and(|w| self.0.is_none_or(|a| w >= a) && self.1.is_none_or(|b| w < b))
    }
}

/// What the answers need beside the book: how to write a time and what a pointer leaves out.
struct View {
    clock: Clock,
    all_day: HashSet<(String, String)>,
    lone: HashMap<(String, String), String>,
    /// JMAP sources with more than one account, where bare email IDs can collide across accounts.
    multi_account: HashSet<String>,
}

fn looks_like_uuid(s: &str) -> bool {
    let s = s
        .get(..9)
        .filter(|p| p.eq_ignore_ascii_case("urn:uuid:"))
        .map_or(s, |_| &s[9..]);
    let s = s
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .unwrap_or(s);
    match s.len() {
        32 => s.bytes().all(|b| b.is_ascii_hexdigit()),
        36 => s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        }),
        _ => false,
    }
}

impl View {
    fn is_all_day(&self, i: &Interaction) -> bool {
        // the set is empty for most: no key is built then
        !self.all_day.is_empty()
            && self
                .all_day
                .contains(&(i.pointer.source.clone(), i.pointer.id.clone()))
    }

    /// When it was, for comparing.
    fn instant(&self, i: &Interaction) -> Option<i64> {
        i.when
    }

    /// An all-day date stays a date in every zone; everything else is a time with its offset.
    fn written(&self, i: &Interaction) -> Option<String> {
        let when = i.when?;
        Some(if self.is_all_day(i) {
            self.clock.date(when).to_string()
        } else {
            self.clock.time(when)
        })
    }

    /// The time `second` of this person, written as the timeline entry it came from is.
    fn time_of(&self, p: &Person, second: Option<i64>) -> Option<String> {
        let second = second?;
        match p.timeline.iter().find(|i| i.when == Some(second)) {
            Some(i) => self.written(i),
            None => Some(self.clock.time(second)),
        }
    }

    /// The arguments with which `cmlc` or `calc` open what the pointer names.
    fn open(&self, source: &str, id: &str, uid: Option<&str>) -> Option<Value> {
        let mut parts = id.splitn(4, '/');
        let (first, account, own, occurrence) =
            (parts.next()?, parts.next(), parts.next(), parts.next());
        match (first, account, own) {
            ("event", Some(_), Some(_)) => {
                let uid = uid.filter(|u| !u.is_empty())?;
                let mut open = json!({"family": "cal", "kind": "event", "uid": uid});
                let lone = self.lone.get(&(source.to_owned(), id.to_owned()));
                if let Some(at) = occurrence
                    .or(lone.map(String::as_str))
                    .filter(|s| !s.is_empty())
                {
                    open["recurrence_id"] = json!(at);
                }
                Some(open)
            }
            ("email", Some(_), Some(own)) => {
                if self.multi_account.contains(source) || own.is_empty() || looks_like_uuid(own) {
                    return None;
                }
                Some(json!({"family": "cml", "kind": "message", "source": source, "id": own}))
            }
            // an inventory: its row number, which `cmlc` writes with an i
            (row, None, None) => Some(
                json!({"family": "cml", "kind": "message", "source": source, "id": format!("i{row}")}),
            ),
            _ => None,
        }
    }
}

/// A person with what is counted for the question asked.
struct Row<'a> {
    p: &'a Person,
    /// From the book of those never written to: its "sent" is what they sent.
    received_only: bool,
    sent: usize,
    received: usize,
    meetings: usize,
}

impl<'a> Row<'a> {
    fn new(p: &'a Person, received_only: bool, view: &View, within: Within) -> Row<'a> {
        let mut row = Row {
            p,
            received_only,
            sent: 0,
            received: 0,
            meetings: 0,
        };
        for i in p
            .timeline
            .iter()
            .filter(|i| !i.pointer.source.is_empty() && within.holds(view.instant(i)))
        {
            match i.direction {
                Direction::Sent => row.sent += 1,
                Direction::Received => row.received += 1,
                Direction::Met => row.meetings += 1,
            }
        }
        row
    }

    fn contacts(&self) -> usize {
        self.sent + self.received + self.meetings
    }

    fn latest(&self, direction: Direction) -> Option<&'a Interaction> {
        self.p
            .timeline
            .iter()
            .find(|i| !i.pointer.source.is_empty() && i.direction == direction && i.when.is_some())
    }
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
    fn input(&mut self) -> Result<Input> {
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
        Ok(input)
    }

    fn book(&mut self) -> Result<Book> {
        Ok(Book::build(self.input()?, &self.rules, self.now))
    }

    fn view(&self) -> View {
        let mut view = View {
            clock: Clock::new(self.config.zone.as_deref()),
            all_day: HashSet::new(),
            lone: HashMap::new(),
            multi_account: self
                .config
                .source
                .iter()
                .filter_map(|s| match s {
                    SourceConfig::Jmap { name, accounts, .. } if accounts.len() > 1 => {
                        Some(name.clone())
                    }
                    _ => None,
                })
                .collect(),
        };
        for s in &self.sources {
            for marks in s.marks() {
                let key = |id: &String| (s.name().to_owned(), id.clone());
                view.all_day.extend(marks.all_day.iter().map(key));
                view.lone
                    .extend(marks.lone.iter().map(|(id, at)| (key(id), at.clone())));
            }
        }
        view
    }

    /// An answer about contact also names the events that could not be given a time.
    fn said(&self, mut answer: Value) -> Value {
        let view = self.view();
        answer["zone"] = json!(view.clock.name);
        let as_utc: usize = self.sources.iter().map(|s| s.read_as_utc(self.now)).sum();
        if as_utc > 0 {
            answer["floating_read_as_utc_total"] = json!(as_utc);
        }
        let all: Vec<_> = self
            .sources
            .iter()
            .flat_map(|s| s.unplaced().into_iter().map(|u| (s.name(), u)))
            .collect();
        if !all.is_empty() {
            let named: Vec<Value> = all
                .iter()
                .take(UNPLACED_NAMED)
                .map(|(source, u)| {
                    let mut row = json!({"event": u.pointer, "why": u.why, "title": u.title});
                    if let Some(open) = view.open(source, &u.pointer, u.uid.as_deref()) {
                        row["open"] = open;
                    }
                    row
                })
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
        let clock = Clock::new(self.config.zone.as_deref());
        let now = self.now;
        if q.left_out
            && (q.quiet.is_some()
                || q.min.is_some()
                || q.org.is_some()
                || q.first_after.is_some()
                || q.last_before.is_some()
                || q.after.is_some()
                || q.before.is_some()
                || q.include != Include::Written
                || q.sort != Sort::Last)
        {
            return Err(Error(
                "`left_out` takes only `find`, `limit` and `offset`".into(),
            ));
        }
        let quiet =
            match &q.quiet {
                Some(span) => Some(clock.back(span, now).ok_or_else(|| {
                    Error("`quiet` takes a span such as 30d, 8w, 12m or 2y".into())
                })?),
                None => None,
            };
        let first_after = q
            .first_after
            .as_deref()
            .map(|t| clock.after("first_after", t, now))
            .transpose()?;
        let last_before = q
            .last_before
            .as_deref()
            .map(|t| clock.before("last_before", t, now))
            .transpose()?;
        let within = Within::new(&clock, q.after.as_deref(), q.before.as_deref(), now)?;
        let input = self.input()?;
        if q.left_out {
            let book = Book::build(input, &self.rules, now);
            return Ok(self.said(left_out(&book, q.find.as_deref(), q.page)));
        }
        let book = if q.include == Include::Written {
            Book::build(input, &self.rules, now)
        } else {
            // Seed received-only senders back into the real book so their sent mass mail still counts.
            let senders = Book::build(turned(&input, &self.rules), &self.rules, now);
            let base = Book::build(input.clone(), &self.rules, now);
            let known: HashSet<&str> = base
                .persons
                .iter()
                .flat_map(|p| p.addresses.iter().map(|a| a.address.as_str()))
                .collect();
            let extra: Vec<String> = senders
                .persons
                .iter()
                .filter(|p| {
                    !p.addresses
                        .iter()
                        .any(|a| known.contains(a.address.as_str()))
                })
                .filter_map(|p| p.addresses.first().map(|a| a.address.clone()))
                .collect();
            if extra.is_empty() {
                base
            } else {
                let mut seeded = input;
                for (i, addr) in extra.iter().enumerate() {
                    seeded.messages.push(Message {
                        pointer: Pointer {
                            source: String::new(),
                            id: format!("seed/{i}"),
                            message_id: None,
                        },
                        date: None,
                        from: Vec::new(),
                        recipients: vec![Mailbox::new(None, addr)],
                        sent: true,
                        list_id: None,
                        list_unsubscribe: false,
                        precedence: None,
                        auto_submitted: None,
                    });
                }
                Book::build(seeded, &self.rules, now)
            }
        };
        let view = self.view();
        let org_names = org_names(&book);
        let mut all: Vec<Row> = Vec::new();
        for p in &book.persons {
            // Only a seeded person can be unknown to the owner. Mail sent to many counts as written; being one
            // of many guests does not make a person known.
            let seeded = p.timeline.iter().any(|i| i.pointer.source.is_empty());
            let received_only = seeded
                && !p
                    .timeline
                    .iter()
                    .any(|i| !i.pointer.source.is_empty() && i.direction == Direction::Sent);
            if q.include == Include::ReceivedOnly && !received_only {
                continue;
            }
            all.push(Row::new(p, received_only, &view, within));
        }
        let has = |text: &Option<String>, needle: &str| {
            text.as_deref()
                .is_some_and(|t| t.to_lowercase().contains(needle))
        };
        all.retain(|row| {
            let p = row.p;
            (within.open() || row.contacts() > 0)
                && quiet.is_none_or(|b| p.last.is_some_and(|l| l < b))
                && first_after.is_none_or(|a| p.first.is_some_and(|f| f >= a))
                && last_before.is_none_or(|b| p.last.is_some_and(|l| l < b))
                && q.min.is_none_or(|n| row.contacts() >= n)
                && q.org.as_deref().is_none_or(|o| {
                    let o = o.to_lowercase();
                    has(&p.organisation, &o) || has(&org_name(p, &org_names), &o)
                })
                && q.find.as_deref().is_none_or(|f| {
                    let f = f.to_lowercase();
                    has(&p.name, &f)
                        || has(&p.organisation, &f)
                        || has(&org_name(p, &org_names), &f)
                        || p.addresses.iter().any(|a| a.address.contains(&f))
                })
        });
        let name_key = |p: &Person| {
            (
                p.name.is_none(),
                p.name
                    .clone()
                    .unwrap_or_else(|| p.id.clone())
                    .to_lowercase(),
            )
        };
        let by_id = |a: &Row, b: &Row| a.p.id.cmp(&b.p.id);
        all.sort_by(|a, b| {
            match q.sort {
                Sort::Last => b.p.last.cmp(&a.p.last),
                Sort::First => b.p.first.cmp(&a.p.first),
                Sort::Count => b.contacts().cmp(&a.contacts()),
                Sort::Sent => b.sent.cmp(&a.sent),
                Sort::Received => b.received.cmp(&a.received),
                Sort::Name => name_key(a.p).cmp(&name_key(b.p)),
            }
            .then_with(|| by_id(a, b))
        });
        let shown = q.page.of(&all, ROWS);
        let rows: Vec<Value> = shown
            .iter()
            .map(|row| {
                let mut value = self::row(&view, row, &org_names, now);
                if q.include != Include::Written {
                    value["written"] = json!(!row.received_only);
                }
                value
            })
            .collect();
        let mut answer = json!({"version": VERSION, "answer": "people", "people": rows});
        q.page.told(&mut answer, shown.len(), all.len());
        Ok(self.said(answer))
    }

    /// Those of the persons that the needles name: each needle on its own, any of them.
    fn named<'a>(&mut self, book: &'a Book, resolved: &[(String, CardLookup)]) -> Vec<&'a Person> {
        let several = resolved.len() > 1;
        let mut found: BTreeMap<&str, &Person> = BTreeMap::new();
        for (needle, lookup) in resolved {
            let here = match lookup {
                CardLookup::Missing => Vec::new(),
                CardLookup::Found { at, mail } => book
                    .persons
                    .iter()
                    .filter(|p| {
                        !mail.is_empty()
                            && p.addresses.iter().any(|a| mail.contains(&a.address))
                            && !self.shelf.belongs_to_other(&self.config, *at, p)
                    })
                    .collect(),
                CardLookup::NotId => {
                    let matching = |test: &dyn Fn(&Person) -> bool| -> Vec<&'a Person> {
                        book.persons.iter().filter(|p| test(p)).collect()
                    };
                    let mut here = matching(&|p| p.addresses.iter().any(|a| a.address == *needle));
                    let domain = !needle.contains(['@', ' ']) && needle.contains('.');
                    if here.is_empty() && domain {
                        let sub = format!(".{needle}");
                        here = matching(&|p| {
                            p.addresses.iter().any(|a| {
                                a.address
                                    .split_once('@')
                                    .is_some_and(|(_, d)| d == needle || d.ends_with(&sub))
                            })
                        });
                    }
                    // in a list only whole addresses and domains match by address, never a substring
                    let by_address = !several;
                    let by_name = !needle.contains('@') && !domain;
                    if here.is_empty() && (by_address || by_name) {
                        let words: Vec<&str> = needle
                            .split(|c: char| !c.is_alphanumeric())
                            .filter(|w| !w.is_empty())
                            .collect();
                        here = matching(&|p| {
                            (by_address
                                && p.addresses
                                    .iter()
                                    .any(|a| a.address.contains(needle.as_str())))
                                || (by_name
                                    && !words.is_empty()
                                    && p.name.as_deref().is_some_and(|n| {
                                        let n = n.to_lowercase();
                                        let name_words: Vec<&str> = n
                                            .split(|c: char| !c.is_alphanumeric())
                                            .filter(|w| !w.is_empty())
                                            .collect();
                                        words.iter().all(|w| name_words.contains(w))
                                    }))
                        });
                    }
                    here
                }
            };
            found.extend(here.into_iter().map(|p| (p.id.as_str(), p)));
        }
        found.into_values().collect()
    }

    /// One person, the tallies and a page of the timeline.
    pub fn person(&mut self, q: &PersonQuery) -> Result<Value> {
        if let Some(answer) = self.no_contacts() {
            return Ok(answer);
        }
        let clock = Clock::new(self.config.zone.as_deref());
        let within = Within::new(&clock, q.after.as_deref(), q.before.as_deref(), self.now)?;
        let raw_needles: Vec<&str> = q
            .who
            .iter()
            .map(|w| w.trim())
            .filter(|w| !w.is_empty())
            .collect();
        if raw_needles.is_empty() {
            return Err(Error("name a person in `who`".into()));
        }
        let mut resolved = Vec::with_capacity(raw_needles.len());
        let mut used_shelf = false;
        for raw in raw_needles {
            let lookup = self.shelf.card_lookup(&self.config, raw)?;
            used_shelf |= !matches!(lookup, CardLookup::NotId);
            resolved.push((raw.to_lowercase(), lookup));
        }
        let incomplete = used_shelf
            .then(|| self.shelf.incomplete().cloned())
            .flatten();
        let unread = if incomplete.is_some() {
            " (not everything was read: see books)"
        } else {
            ""
        };
        let any_matchable = resolved.iter().any(|(_, l)| {
            !matches!(l, CardLookup::Missing)
                && !matches!(l, CardLookup::Found { mail, .. } if mail.is_empty())
        });
        if !any_matchable {
            if resolved
                .iter()
                .all(|(_, l)| matches!(l, CardLookup::Found { .. }))
            {
                return Err(Error(format!(
                    "no person matches: this card has no mail address of its own{unread}"
                )));
            }
            return Err(Error(format!(
                "no person matches{unread}: only those the owner wrote to or met are people, received mail alone \
                 creates nobody. For others search the mail (cmlc `search` with `with`), or list them \
                 with `people` and include=received_only."
            )));
        }
        let input = self.input()?;
        let now = self.now;
        let ahead: Vec<_> = input
            .events
            .iter()
            .filter(|e| e.start.is_some_and(|s| s > now))
            .cloned()
            .collect();
        let cards = input.cards.clone();
        let book = Book::build(input, &self.rules, now);
        let view = self.view();
        let org_names = org_names(&book);
        let found = self.named(&book, &resolved);
        let p = match found.as_slice() {
            [] => {
                let rule = book
                    .left_out
                    .iter()
                    .find(|l| resolved.iter().any(|(n, _)| n == &l.address))
                    .map(|l| {
                        format!(
                            " That address is left out by the rule `{}`.",
                            rule(l.reason)
                        )
                    });
                return Err(Error(format!(
                    "no person matches{unread}: only those the owner wrote to or met are people, received mail alone \
                     creates nobody.{} For others search the mail (cmlc `search` with `with`), or list them \
                     with `people` and include=received_only.",
                    rule.unwrap_or_default()
                )));
            }
            [p] => *p,
            several => {
                let shown = q.page.of(several, ROWS);
                let rows: Vec<Value> = shown
                    .iter()
                    .map(|p| {
                        let row = Row::new(p, false, &view, Within(None, None));
                        self::row(&view, &row, &org_names, now)
                    })
                    .collect();
                let mut answer =
                    json!({"version": VERSION, "answer": "candidates", "people": rows});
                q.page.told(&mut answer, shown.len(), several.len());
                if let Some(gaps) = incomplete {
                    answer["incomplete"] = gaps;
                }
                return Ok(self.said(answer));
            }
        };
        let kind = q.kind.map(|k| match k {
            Only::Mail => Kind::Mail,
            Only::Meeting => Kind::Meeting,
        });
        let wanted: Vec<&Interaction> = p
            .timeline
            .iter()
            .filter(|i| kind.is_none_or(|k| i.kind == k) && within.holds(view.instant(i)))
            .collect();
        let shown = q.page.of(&wanted, ENTRIES);
        let subjects = if q.subjects {
            self.subjects(shown)?
        } else {
            HashMap::new()
        };
        let row = Row::new(p, false, &view, Within(None, None));
        let mut person = self::row(&view, &row, &org_names, now);
        person["addresses"] = p
            .addresses
            .iter()
            .map(|a| {
                let last = p
                    .timeline
                    .iter()
                    .find(|i| i.when == a.last && i.who.contains(&a.address))
                    .and_then(|i| view.written(i))
                    .or_else(|| view.time_of(p, a.last));
                json!({"address": a.address, "sent": a.sent, "received": a.received,
                       "meetings": a.meetings, "last": last})
            })
            .collect();
        person["phones"] = json!(p.phones);
        person["title"] = json!(p.title);
        person["cards"] = p
            .cards
            .iter()
            .map(|c| json!({"source": c.source, "id": c.id}))
            .collect();
        let last_met = p
            .timeline
            .iter()
            .find(|i| i.kind == Kind::Meeting && i.when.is_some());
        person["last_met"] = json!(last_met.and_then(|i| view.written(i)));
        person["next_met"] = json!(next_met(&view, p, ahead, cards, &self.rules, now));
        person["by_year"] = by_year(&view, p);
        person["timeline"] = shown
            .iter()
            .map(|i| {
                let mut entry = json!({
                    "date": view.written(i),
                    "kind": match i.kind { Kind::Mail => "mail", Kind::Meeting => "meeting" },
                    "direction": match i.direction {
                        Direction::Sent => "sent", Direction::Received => "received", Direction::Met => "met",
                    },
                    "source": i.pointer.source,
                    "id": i.pointer.id,
                    "message_id": i.pointer.message_id,
                    "with": i.who,
                });
                let uid = i.pointer.message_id.as_deref();
                if let Some(open) = view.open(&i.pointer.source, &i.pointer.id, uid) {
                    entry["open"] = open;
                }
                if let Some(s) = subjects.get(&(i.pointer.source.as_str(), i.pointer.id.as_str())) {
                    entry["subject"] = json!(s);
                }
                entry
            })
            .collect();
        let mut answer = json!({"version": VERSION, "answer": "person", "person": person});
        q.page.told(&mut answer, shown.len(), wanted.len());
        if let Some(gaps) = incomplete {
            answer["incomplete"] = gaps;
        }
        Ok(self.said(answer))
    }

    /// Coming dates of the address books.
    pub fn cards(&mut self, find: Option<&str>, upcoming: &str, page: PageArgs) -> Result<Value> {
        let clock = Clock::new(self.config.zone.as_deref());
        let until = clock.ahead(upcoming, self.now)?;
        self.shelf
            .anniversaries(&self.config, find, (clock.date(self.now), until), page)
    }

    /// Read at the sources, now.
    fn subjects<'a>(
        &mut self,
        shown: &[&'a Interaction],
    ) -> Result<HashMap<(&'a str, &'a str), String>> {
        let mut all = HashMap::new();
        for s in &mut self.sources {
            let (name, ids): (Vec<&'a str>, Vec<&'a str>) = shown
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

    pub fn orgs(&mut self, q: &OrgQuery) -> Result<Value> {
        if let Some(answer) = self.no_contacts() {
            return Ok(answer);
        }
        let clock = Clock::new(self.config.zone.as_deref());
        let quiet =
            match &q.quiet {
                Some(span) => Some(clock.back(span, self.now).ok_or_else(|| {
                    Error("`quiet` takes a span such as 30d, 8w, 12m or 2y".into())
                })?),
                None => None,
            };
        let book = self.book()?;
        let view = self.view();
        let by_id: HashMap<&str, &Person> =
            book.persons.iter().map(|p| (p.id.as_str(), p)).collect();
        let find = q.find.as_deref().map(str::to_lowercase);
        let all: Vec<_> = book
            .organisations
            .iter()
            .filter_map(|o| {
                let mut people: Vec<&Person> = o
                    .people
                    .iter()
                    .filter_map(|id| by_id.get(id.as_str()).copied())
                    .collect();
                people.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.id.cmp(&b.id)));
                let found = find.as_ref().is_none_or(|f| {
                    o.domain.contains(f)
                        || o.name
                            .as_ref()
                            .is_some_and(|n| n.to_lowercase().contains(f))
                });
                let last = people.first().and_then(|p| p.last);
                (found && quiet.is_none_or(|b| last.is_some_and(|l| l < b))).then_some((o, people))
            })
            .collect();
        let shown = q.page.of(&all, ROWS);
        let orgs: Vec<Value> = shown
            .iter()
            .map(|(o, people)| {
                let rows: Vec<Value> = people
                    .iter()
                    .take(ORG_PEOPLE)
                    .map(|p| {
                        json!({"id": p.id, "address_id": p.id, "name": p.name,
                               "address": p.addresses.first().map(|a| &a.address),
                               "last": view.time_of(p, p.last)})
                    })
                    .collect();
                json!({"domain": o.domain, "name": o.name.as_ref().unwrap_or(&o.domain),
                       "last": people.first().and_then(|p| view.time_of(p, p.last)),
                       "people_total": people.len(), "people": rows})
            })
            .collect();
        let mut answer = json!({"version": VERSION, "answer": "orgs", "organisations": orgs});
        q.page.told(&mut answer, shown.len(), all.len());
        Ok(self.said(answer))
    }

    pub fn duplicates(&mut self, page: PageArgs) -> Result<Value> {
        if let Some(answer) = self.no_contacts() {
            return Ok(answer);
        }
        let all = self.book()?.suggestions;
        let shown = page.of(&all, ROWS);
        let suggestions: Vec<Value> = shown
            .iter()
            .map(|s| json!({"name": s.name, "addresses": s.addresses, "reason": s.reason}))
            .collect();
        let mut answer =
            json!({"version": VERSION, "answer": "duplicates", "suggestions": suggestions});
        page.told(&mut answer, shown.len(), all.len());
        Ok(self.said(answer))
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

fn left_out(book: &Book, find: Option<&str>, page: PageArgs) -> Value {
    let find = find.map(str::to_lowercase);
    let all: Vec<&LeftOut> = book
        .left_out
        .iter()
        .filter(|l| find.as_ref().is_none_or(|f| l.address.contains(f)))
        .collect();
    let shown = page.of(&all, ROWS);
    let rows: Vec<Value> = shown
        .iter()
        .map(|l| json!({"address": l.address, "reason": rule(l.reason)}))
        .collect();
    let mut answer = json!({"version": VERSION, "answer": "left_out", "left_out": rows});
    page.told(&mut answer, shown.len(), all.len());
    answer
}

fn row(view: &View, row: &Row, org_names: &BTreeMap<String, String>, now: i64) -> Value {
    let p = row.p;
    json!({
        "id": p.id,
        "address_id": p.id,
        "name": p.name,
        "address": p.addresses.first().map(|a| &a.address),
        "organisation": p.organisation,
        "organisation_name": org_name(p, org_names),
        "first": p.timeline.iter().rev().find(|i| !i.pointer.source.is_empty() && i.when == p.first).and_then(|i| view.written(i)).or_else(|| p.first.map(|s| view.clock.time(s))),
        "last": p.timeline.iter().find(|i| !i.pointer.source.is_empty() && i.when == p.last).and_then(|i| view.written(i)).or_else(|| p.last.map(|s| view.clock.time(s))),
        "last_sent": row.latest(Direction::Sent).and_then(|i| view.written(i)),
        "last_received": row.latest(Direction::Received).and_then(|i| view.written(i)),
        "sent": row.sent,
        "received": row.received,
        "meetings": row.meetings,
        "quiet_days": p.last.map(|l| (now - l).max(0) / 86_400),
    })
}

/// The mail turned round, so that the rules judge senders as they judge those written to. What the owner
/// wrote and what is bulk makes nobody; its list ids still tell which addresses are lists.
fn turned(input: &Input, rules: &Rules) -> Input {
    let messages = input
        .messages
        .iter()
        .map(|m| {
            let by_owner = m.sent
                || m.from
                    .iter()
                    .any(|f| rules.is_own(&f.address.trim().to_lowercase()));
            Message {
                sent: true,
                recipients: if by_owner || m.is_bulk() {
                    Vec::new()
                } else {
                    m.from.clone()
                },
                ..m.clone()
            }
        })
        .collect();
    Input {
        messages,
        events: Vec::new(),
        cards: input.cards.clone(),
    }
}

/// The next meeting with this person, by the same rules as past ones: the book keeps nothing of the
/// future, so one is built from the coming events alone, as of a day far enough ahead.
fn next_met(
    view: &View,
    p: &Person,
    ahead: Vec<crml::Event>,
    cards: Vec<crml::Card>,
    rules: &Rules,
    now: i64,
) -> Option<String> {
    // Seed each known address so a future mass meeting still attaches to an already known person.
    let messages = p
        .addresses
        .iter()
        .enumerate()
        .map(|(i, a)| Message {
            pointer: Pointer {
                source: String::new(),
                id: format!("seed/{i}"),
                message_id: None,
            },
            date: Some(now),
            from: Vec::new(),
            recipients: vec![Mailbox::new(None, &a.address)],
            sent: true,
            list_id: None,
            list_unsubscribe: false,
            precedence: None,
            auto_submitted: None,
        })
        .collect();
    let input = Input {
        messages,
        events: ahead,
        cards,
    };
    let book = Book::build(input, rules, now.saturating_add(100 * 366 * 86_400));
    book.persons
        .iter()
        .filter(|other| {
            other
                .addresses
                .iter()
                .any(|a| p.addresses.iter().any(|own| own.address == a.address))
        })
        .flat_map(|other| &other.timeline)
        .filter(|i| i.kind == Kind::Meeting)
        .min_by_key(|i| i.when.unwrap_or(i64::MAX))
        .and_then(|i| view.written(i))
}

#[derive(Default)]
struct Year {
    sent: usize,
    received: usize,
    meetings: usize,
    mine: Vec<i64>,
    theirs: Vec<i64>,
}

/// Days, to one decimal.
fn median(mut all: Vec<i64>) -> Option<f64> {
    all.sort_unstable();
    let n = all.len();
    let middle = (*all.get(n / 2)? + all[(n - 1) / 2]) as f64 / 2.0;
    Some((middle / 8640.0).round() / 10.0)
}

/// Contacts by year, and how long an answer took: from the first mail of one side's turn to the next mail
/// of the other. The book knows no threads, so mail that comes later than [`ANSWER_WITHIN`] is taken for a
/// new matter and not for an answer.
fn by_year(view: &View, p: &Person) -> Value {
    let mut years: BTreeMap<i16, Year> = BTreeMap::new();
    let mut turn: Option<(Direction, i64)> = None;
    // oldest first
    for i in p.timeline.iter().rev() {
        let Some(when) = view.instant(i) else {
            continue;
        };
        let year = years.entry(view.clock.date(when).year()).or_default();
        match i.direction {
            Direction::Sent => year.sent += 1,
            Direction::Received => year.received += 1,
            Direction::Met => {
                year.meetings += 1;
                continue;
            }
        }
        match turn {
            Some((side, _)) if side == i.direction => continue,
            Some((_, began)) if when - began <= ANSWER_WITHIN => match i.direction {
                Direction::Sent => year.mine.push(when - began),
                _ => year.theirs.push(when - began),
            },
            _ => {}
        }
        turn = Some((i.direction, when));
    }
    years
        .into_iter()
        .map(|(year, y)| {
            json!({"year": year, "sent": y.sent, "received": y.received, "meetings": y.meetings,
                   "median_reply_days_mine": median(y.mine),
                   "median_reply_days_theirs": median(y.theirs)})
        })
        .collect()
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
