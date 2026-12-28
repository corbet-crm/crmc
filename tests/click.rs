// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! What makes the query tools fit each other, through the MCP server over a made-up server on loopback.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ME: &str = "me@example.org";
const ANNA: &str = "anna@firm.example";

fn mail(id: &str, at: &str, from: &str, to: &str) -> Value {
    let folder = if from == ME { "s" } else { "i" };
    json!({"id": id, "mailboxIds": {folder: true}, "messageId": [format!("{id}@example.org")],
           "receivedAt": at, "from": [{"email": from}], "to": [{"email": to}],
           "subject": format!("subject of {id}")})
}

fn event(id: &str, start: &str, more: Value) -> Value {
    let mut e = json!({"id": id, "uid": format!("ev-{id}"), "title": id, "start": start,
        "timeZone": "Europe/Zurich", "duration": "PT1H",
        "organizerCalendarAddress": format!("mailto:{ME}"),
        "participants": {
            "o": {"calendarAddress": format!("mailto:{ME}"), "roles": {"owner": true},
                  "participationStatus": "accepted"},
            "g": {"calendarAddress": format!("mailto:{ANNA}"), "participationStatus": "accepted"}}});
    for (k, v) in more.as_object().unwrap() {
        e[k.as_str()] = v.clone();
    }
    e
}

fn card(id: &str, name: &str, emails: &[&str], date: Value) -> Value {
    let emails: serde_json::Map<String, Value> = emails
        .iter()
        .enumerate()
        .map(|(i, a)| (format!("e{i}"), json!({"address": a})))
        .collect();
    json!({"@type": "Card", "version": "1.0", "id": id, "uid": format!("urn:{id}"),
           "name": {"full": name}, "emails": emails, "anniversaries": {"a": date}})
}

fn held(object: &str) -> Vec<Value> {
    let anna_home = "anna@home.example";
    match object {
        "Mailbox" => vec![
            json!({"id": "s", "name": "Sent", "role": "sent"}),
            json!({"id": "i", "name": "Inbox", "role": "inbox"}),
        ],
        "Email" => vec![
            mail("m1", "2025-03-10T09:00:00Z", ME, ANNA),
            mail("m2", "2025-03-12T09:00:00Z", ANNA, ME),
            mail("m3", "2025-03-13T09:00:00Z", ME, ANNA),
            // the first of June in Zurich
            mail("m4", "2026-05-31T22:30:00Z", ANNA, ME),
            mail("m5", "2026-06-04T22:30:00Z", ME, ANNA),
            mail("m6", "2026-12-01T09:00:00Z", ME, anna_home),
            mail("m7", "2026-12-01T09:00:00Z", "stranger@news.example", ME),
            mail("m8", "2026-12-20T09:00:00Z", ME, "carl@carl.example"),
            mail("m9", "2026-12-20T10:00:00Z", ME, "info@firm.example"),
        ],
        "CalendarEvent" => vec![
            event("past", "2026-04-01T10:00:00", json!({})),
            event(
                "weekly",
                "2026-11-02T14:00:00",
                json!({"recurrenceRule": {"frequency": "weekly", "count": 10}}),
            ),
        ],
        "ContactCard" => vec![
            card(
                "anna",
                "Anna Keller",
                &[ANNA, anna_home],
                json!({"kind": "birth", "date": {"year": 1980, "month": 1, "day": 5}}),
            ),
            card(
                "carl",
                "Carl Example",
                &["carl@carl.example"],
                json!({"kind": "wedding", "date": {"month": 6, "day": 30}}),
            ),
        ],
        _ => Vec::new(),
    }
}

fn method(name: &str, args: &Value, extra: impl Fn(&str) -> Vec<Value>) -> Value {
    let (object, what) = name.split_once('/').unwrap();
    let mut all = held(object);
    all.extend(extra(object));
    let first = args["position"].as_u64().unwrap_or(0) == 0 && args["anchor"].is_null();
    let list: Vec<Value> = match what {
        "get" => match args["ids"].as_array() {
            Some(ids) => all
                .iter()
                .filter(|o| ids.contains(&o["id"]))
                .cloned()
                .collect(),
            None => all.clone(),
        },
        _ => Vec::new(),
    };
    let ids: Vec<Value> = match what {
        "query" if first => all.iter().map(|o| o["id"].clone()).collect(),
        _ => Vec::new(),
    };
    json!({"accountId": "a", "state": "s", "queryState": "s", "oldState": "s", "newState": "s",
           "list": list, "ids": ids, "notFound": [], "created": [], "updated": [], "destroyed": [],
           "position": args["position"].as_u64().unwrap_or(0), "total": all.len(),
           "hasMoreChanges": false, "canCalculateChanges": false})
}

fn fake_with(extra: impl Fn(&str) -> Vec<Value> + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let base = url.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut read = BufReader::new(&stream);
            let (mut path, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                if read.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if path.is_empty() {
                    path = line.split(' ').nth(1).unwrap_or_default().to_owned();
                } else if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut sent = vec![0; length];
            let _ = read.read_exact(&mut sent);
            let has = json!({"urn:ietf:params:jmap:mail": {}, "urn:ietf:params:jmap:calendars": {},
                "urn:ietf:params:jmap:contacts": {}});
            let body = if path == "/.well-known/jmap" {
                let mut capabilities = has.clone();
                capabilities["urn:ietf:params:jmap:core"] = json!({});
                json!({"capabilities": capabilities,
                    "accounts": {"a": {"name": ME, "isPersonal": true, "isReadOnly": false,
                        "accountCapabilities": has}},
                    "apiUrl": format!("{base}/api/"), "downloadUrl": format!("{base}/dl/"),
                    "uploadUrl": format!("{base}/up/"), "state": "s"})
            } else {
                let request: Value = serde_json::from_slice(&sent).unwrap();
                let answers: Vec<Value> = request["methodCalls"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| json!([c[0], method(c[0].as_str().unwrap(), &c[1], &extra), c[2]]))
                    .collect();
                json!({"methodResponses": answers, "sessionState": "s"})
            };
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 X\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

struct Server(PathBuf);

impl Server {
    fn new(name: &str) -> Server {
        Server::with(name, "Europe/Zurich", |_| Vec::new())
    }

    fn with(name: &str, zone: &str, extra: impl Fn(&str) -> Vec<Value> + Send + 'static) -> Server {
        let dir =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = format!(
            "zone = \"{zone}\"\n[rules]\nown = [\"{ME}\"]\n[[source]]\nname = \"live\"\n\
             kind = \"jmap\"\nurl = \"{}\"\nuser = \"{ME}\"\npassword = \"env:PATH\"\n\
             accounts = [\"{ME}\"]\n",
            fake_with(extra)
        );
        std::fs::write(dir.join("crmc.toml"), config).unwrap();
        Server(dir)
    }

    fn rpc(&self, message: Value) -> Value {
        let mut child = Command::new(env!("CARGO_BIN_EXE_crmc"))
            .args(["--config", "crmc.toml", "--now", "2026-12-27", "mcp"])
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{message}").unwrap();
        let out = child.wait_with_output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// The text of the tool's answer, and whether it is an error.
    fn ask(&self, tool: &str, arguments: Value) -> (bool, String) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_crmc"))
            .args(["--config", "crmc.toml", "--now", "2026-12-27", "mcp"])
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                             "params": {"name": tool, "arguments": arguments}});
        writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
        let out = child.wait_with_output().unwrap();
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
        (
            answer["result"]["isError"] == true,
            answer["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    }

    fn get(&self, tool: &str, arguments: Value) -> Value {
        let (failed, text) = self.ask(tool, arguments);
        assert!(!failed, "{tool}: {text}");
        serde_json::from_str(&text).unwrap()
    }

    fn refused(&self, tool: &str, arguments: Value) -> String {
        let (failed, text) = self.ask(tool, arguments);
        assert!(failed, "{tool}: {text}");
        text
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn each<'a>(list: &'a Value, key: &str) -> Vec<&'a str> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|v| v[key].as_str().unwrap_or_default())
        .collect()
}

#[test]
fn d_a_person_is_bounded_and_tallied() {
    let server = Server::new("click-d");
    let all = server.get("person", json!({"who": ANNA}));
    // six mails and nine meetings
    assert_eq!(
        (&all["total"], &all["next_offset"]),
        (&json!(15), &Value::Null)
    );
    let page = server.get("person", json!({"who": ANNA, "limit": 4, "offset": 2}));
    assert_eq!(page["person"]["timeline"].as_array().unwrap().len(), 4);
    assert_eq!(page["next_offset"], 6);
    let p = &page["person"];
    assert_eq!(p["last_sent"], "2026-12-01T10:00+01:00", "{p}");
    assert_eq!(p["last_received"], "2026-06-01T00:30+02:00", "{p}");
    assert_eq!(p["last_met"], "2026-12-21T14:00+01:00", "{p}");
    assert_eq!(p["next_met"], "2026-12-28T14:00+01:00", "{p}");
    assert_eq!(
        p["by_year"],
        json!([
            {"year": 2025, "sent": 2, "received": 1, "meetings": 0,
             "median_reply_days_mine": 1.0, "median_reply_days_theirs": 2.0},
            {"year": 2026, "sent": 2, "received": 1, "meetings": 9,
             "median_reply_days_mine": 4.0, "median_reply_days_theirs": null},
        ])
    );
    let mail = server.get(
        "person",
        json!({"who": ANNA, "kind": "mail", "after": "2026-01-01"}),
    );
    assert_eq!(mail["total"], 3, "{mail}");
}

#[test]
fn e_what_is_named_can_be_opened_in_the_other_tools() {
    let server = Server::new("click-e");
    let timeline = server.get("person", json!({"who": ANNA}))["person"]["timeline"].clone();
    let opens: Vec<&Value> = timeline
        .as_array()
        .unwrap()
        .iter()
        .map(|i| &i["open"])
        .collect();
    for open in [
        json!({"family": "cml", "kind": "message", "source": "live", "id": "m6"}),
        json!({"family": "cal", "kind": "event", "uid": "ev-weekly",
               "recurrence_id": "2026-12-21T14:00:00"}),
        json!({"family": "cal", "kind": "event", "uid": "ev-past"}),
    ] {
        assert!(opens.contains(&&open), "{open} in {timeline}");
    }
}

#[test]
fn f_people_and_orgs_are_asked_not_read_whole() {
    let server = Server::new("click-f");
    let new = server.get("people", json!({"first_after": "30d"}));
    assert_eq!(each(&new["people"], "address"), ["carl@carl.example"]);
    let most = server.get(
        "people",
        json!({"after": "2026-01-01", "sort": "sent", "limit": 1}),
    );
    assert_eq!(each(&most["people"], "name"), ["Anna Keller"]);
    assert_eq!(
        (&most["people"][0]["sent"], &most["total"]),
        (&json!(2), &json!(2))
    );
    let never = server.get("people", json!({"include": "received_only"}));
    assert_eq!(each(&never["people"], "address"), ["stranger@news.example"]);
    let one = &never["people"][0];
    assert_eq!(
        (&one["written"], &one["sent"], &one["received"]),
        (&json!(false), &json!(0), &json!(1))
    );
    assert_eq!(server.get("people", json!({"include": "all"}))["total"], 3);
    let old = server.get("people", json!({"last_before": "2026-12-01"}));
    assert_eq!(old["total"], 0, "{old}");
    let orgs = server.get("orgs", json!({"find": "firm"}));
    let firm = &orgs["organisations"][0];
    assert_eq!(
        (&orgs["total"], &firm["name"], &firm["people_total"]),
        (&json!(1), &json!("firm.example"), &json!(1))
    );
    assert_eq!(firm["last"], "2026-12-21T14:00+01:00");
    assert_eq!(server.get("orgs", json!({"quiet": "1y"}))["total"], 0);
}

#[test]
fn j_errors_say_what_to_do() {
    let server = Server::new("click-j");
    let found = server.get("person", json!({"who": "Keller, Anna"}));
    assert_eq!(found["person"]["name"], "Anna Keller");
    let none = server.refused("person", json!({"who": "stranger@news.example"}));
    assert!(
        none.contains("only those the owner wrote to or met"),
        "{none}"
    );
    assert!(none.contains("include=received_only"), "{none}");
    let role = server.refused("person", json!({"who": "info@firm.example"}));
    assert!(role.contains("`role`"), "{role}");
    let wrong = server.refused("orgs", json!({"quiett": "1y"}));
    assert!(wrong.contains("find, limit, offset, quiet"), "{wrong}");
}

#[test]
fn i_one_form_of_time() {
    let server = Server::new("click-i");
    let mail = |arguments: Value| {
        let mut all = json!({"who": ANNA, "kind": "mail"});
        for (k, v) in arguments.as_object().unwrap() {
            all[k.as_str()] = v.clone();
        }
        server.get("person", all)
    };
    // a day as `before` includes that day, in the configured zone
    let june = mail(json!({"after": "2026-05-31", "before": "2026-06-01"}));
    assert_eq!(june["zone"], "Europe/Zurich");
    assert_eq!(
        each(&june["person"]["timeline"], "date"),
        ["2026-06-01T00:30+02:00"]
    );
    assert_eq!(
        mail(json!({"after": "2026-05-31", "before": "2026-05-31"}))["total"],
        0
    );
    // what is given out is taken back, also with a zone name
    assert_eq!(mail(json!({"after": "2026-12-01T10:00+01:00"}))["total"], 1);
    let named = json!({"after": "2026-12-01T10:00+01:00[Europe/Zurich]"});
    assert_eq!(mail(named)["total"], 1);
    assert_eq!(mail(json!({"after": "4w"}))["total"], 1);
    let refused = server.refused("person", json!({"who": ANNA, "after": "May"}));
    assert!(refused.contains("`after` takes a day"), "{refused}");
}

#[test]
fn l_no_list_ends_without_saying_so() {
    let server = Server::new("click-l");
    for (tool, list, arguments, total) in [
        ("people", "people", json!({"include": "all"}), 3),
        ("orgs", "organisations", json!({}), 2),
    ] {
        let mut first = arguments.clone();
        first["limit"] = json!(total - 1);
        let one = server.get(tool, first.clone());
        assert_eq!(
            (&one["total"], &one["next_offset"]),
            (&json!(total), &json!(total - 1)),
            "{one}"
        );
        first["offset"] = json!(total - 1);
        let two = server.get(tool, first);
        assert_eq!(two[list].as_array().unwrap().len(), 1);
        assert!(two.get("next_offset").is_none(), "{two}");
    }
    let left = server.get("people", json!({"left_out": true, "offset": 1}));
    assert_eq!((&left["total"], &left["left_out"]), (&json!(1), &json!([])));
    assert_eq!(server.get("duplicates", json!({"limit": 1}))["total"], 0);
    let cards = server.get("card", json!({"who": ["carl.example", ANNA], "limit": 1}));
    assert_eq!(
        (&cards["total"], &cards["next_offset"]),
        (&json!(2), &json!(1)),
        "{cards}"
    );
}

#[test]
fn n_coming_dates_of_the_cards() {
    let server = Server::new("click-n");
    let soon = server.get("cards", json!({}));
    assert_eq!(soon["total"], 1, "{soon}");
    let anna = &soon["from_cards"][0];
    assert_eq!(anna["name"], "Anna Keller");
    assert_eq!(
        anna["anniversaries"],
        json!([{"kind": "birth", "next": "2027-01-05", "year": 1980, "years": 47}])
    );
    let year = server.get("cards", json!({"upcoming": "1y"}));
    assert_eq!(
        each(&year["from_cards"], "name"),
        ["Anna Keller", "Carl Example"]
    );
    let carl = server.get("cards", json!({"upcoming": "1y", "find": "carl"}));
    assert_eq!(carl["total"], 1);
}

/// Questions 1, 13 and 25 in a row: a birthday, that person's history, all the addresses, the next meeting.
#[test]
fn a_chain_of_questions() {
    let server = Server::new("click-chain");
    let soon = server.get("cards", json!({"upcoming": "2w"}));
    let card = soon["from_cards"][0]["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let history = server.get("person", json!({"who": card, "limit": 1}));
    let person = &history["person"];
    assert_eq!(person["name"], "Anna Keller");
    assert_eq!(person["last"], "2026-12-21T14:00+01:00");
    let addresses = each(&person["addresses"], "address");
    assert_eq!(addresses.len(), 2);
    let same = server.get("person", json!({"who": addresses, "limit": 1}));
    assert_eq!(same["person"]["address_id"], person["address_id"]);
    assert_eq!(person["timeline"][0]["open"]["family"], "cal");
    let before = server.get(
        "person",
        json!({"who": addresses, "kind": "mail", "before": person["last"], "limit": 1}),
    );
    assert_eq!(before["person"]["timeline"][0]["open"]["id"], "m6");
}

#[test]
fn zone_edge_all_day_and_floating_in_non_utc_zone() {
    let allday_person = "dana@day.example";
    let ny = Server::with(
        "zone-edge-ny",
        "America/New_York",
        move |object| match object {
            "Email" => vec![mail("m-ny", "2026-06-01T04:00:00Z", ME, allday_person)],
            "CalendarEvent" => vec![json!({
                "id": "allday-ny", "uid": "ev-allday-ny", "title": "All day",
                "start": "2026-06-01T00:00:00", "duration": "P1D", "showWithoutTime": true,
                "organizerCalendarAddress": format!("mailto:{ME}"),
                "participants": {
                    "o": {"calendarAddress": format!("mailto:{ME}"), "roles": {"owner": true},
                          "participationStatus": "accepted"},
                    "g": {"calendarAddress": format!("mailto:{allday_person}"),
                          "participationStatus": "accepted"}}
            })],
            _ => Vec::new(),
        },
    );
    let after = ny.get(
        "people",
        json!({"first_after": "2026-06-01", "find": allday_person}),
    );
    assert_eq!(after["total"], 1, "{after}");
    let row = &after["people"][0];
    assert_eq!(row["first"], "2026-06-01", "{row}");
    assert_eq!(row["last_sent"], "2026-06-01T00:00-04:00", "{row}");
    let before = ny.get(
        "people",
        json!({"last_before": "2026-05-31", "find": allday_person}),
    );
    assert_eq!(before["total"], 0, "{before}");

    let akl = Server::with("zone-edge-akl", "Pacific/Auckland", |object| match object {
        "CalendarEvent" => vec![json!({
            "id": "flt", "uid": "ev-flt", "title": "Floating",
            "start": "2025-03-01T00:30:00", "duration": "PT1H",
            "organizerCalendarAddress": format!("mailto:{ME}"),
            "participants": {
                "o": {"calendarAddress": format!("mailto:{ME}"), "roles": {"owner": true},
                      "participationStatus": "accepted"},
                "g": {"calendarAddress": "mailto:flt@day.example",
                      "participationStatus": "accepted"}}
        })],
        _ => Vec::new(),
    });
    let p = akl.get("person", json!({"who": "flt@day.example"}));
    assert_eq!(p["person"]["last"], "2025-03-01T00:30+13:00", "{p}");
}

#[test]
fn next_met_reaches_yearly_series_and_card_promoted_role_address() {
    let server = Server::with("next-met-edge", "Europe/Zurich", |object| match object {
        "CalendarEvent" => vec![
            json!({
                "id": "yearly", "uid": "ev-yearly", "title": "Annual",
                "start": "2025-12-26T10:00:00", "timeZone": "Europe/Zurich", "duration": "PT1H",
                "recurrenceRule": {"frequency": "yearly"},
                "organizerCalendarAddress": format!("mailto:{ME}"),
                "participants": {
                    "o": {"calendarAddress": format!("mailto:{ME}"), "roles": {"owner": true},
                          "participationStatus": "accepted"},
                    "g": {"calendarAddress": "mailto:year@firm.example",
                          "participationStatus": "accepted"}}
            }),
            json!({
                "id": "office-past", "uid": "ev-office-past", "title": "Past",
                "start": "2026-12-01T10:00:00", "timeZone": "Europe/Zurich", "duration": "PT1H",
                "organizerCalendarAddress": format!("mailto:{ME}"),
                "participants": {
                    "o": {"calendarAddress": format!("mailto:{ME}"), "roles": {"owner": true},
                          "participationStatus": "accepted"},
                    "g": {"calendarAddress": "mailto:office@firm.example",
                          "participationStatus": "accepted"}}
            }),
            json!({
                "id": "office-next", "uid": "ev-office-next", "title": "Next",
                "start": "2027-01-10T10:00:00", "timeZone": "Europe/Zurich", "duration": "PT1H",
                "organizerCalendarAddress": format!("mailto:{ME}"),
                "participants": {
                    "o": {"calendarAddress": format!("mailto:{ME}"), "roles": {"owner": true},
                          "participationStatus": "accepted"},
                    "g": {"calendarAddress": "mailto:office@firm.example",
                          "participationStatus": "accepted"}}
            }),
        ],
        "ContactCard" => vec![json!({
            "@type": "Card", "version": "1.0", "id": "office", "uid": "urn:office",
            "kind": "individual", "name": {"full": "Office Lead"},
            "emails": {"e0": {"address": "office@firm.example"}}
        })],
        _ => Vec::new(),
    });
    let yearly = server.get("person", json!({"who": "year@firm.example"}));
    assert_eq!(
        yearly["person"]["next_met"], "2027-12-26T10:00+01:00",
        "{yearly}"
    );

    let office = server.get("person", json!({"who": "office@firm.example"}));
    assert_eq!(
        office["person"]["next_met"], "2027-01-10T10:00+01:00",
        "{office}"
    );
}

#[test]
fn person_who_list_matches_names_and_subdomains_without_widening_addresses() {
    let server = Server::with("who-list", "Europe/Zurich", |object| match object {
        "Email" => vec![
            mail("m-sub", "2026-12-21T09:00:00Z", ME, "sub@dept.firm.example"),
            mail("m-abob", "2026-12-21T10:00:00Z", ME, "abob@firm.example"),
        ],
        _ => Vec::new(),
    });
    let mixed = server.get("person", json!({"who": [ANNA, "Carl Example"]}));
    assert_eq!(mixed["answer"], "candidates", "{mixed}");
    assert_eq!(mixed["total"], 2, "{mixed}");

    let names = server.get("person", json!({"who": ["Anna Keller", "Carl Example"]}));
    assert_eq!(names["answer"], "candidates", "{names}");
    assert_eq!(names["total"], 2, "{names}");

    let domains = server.get("person", json!({"who": ["firm.example", "carl.example"]}));
    let addrs = each(&domains["people"], "address");
    assert!(addrs.contains(&"sub@dept.firm.example"), "{domains}");
    assert!(addrs.contains(&ANNA), "{domains}");
    assert!(addrs.contains(&"carl@carl.example"), "{domains}");

    let exact = server.get("person", json!({"who": [ANNA, "bob@firm.example"]}));
    assert_eq!(exact["answer"], "person", "{exact}");
    assert_eq!(exact["person"]["address"], ANNA, "{exact}");
}

#[test]
fn open_omits_empty_ids_and_keeps_unplaced_recurrence_id() {
    let server = Server::with("open-edge", "Europe/Zurich", |object| match object {
        "CalendarEvent" => vec![
            event("empty-uid", "2026-12-10T10:00:00", json!({"uid": ""})),
            event(
                "empty-rid",
                "2026-12-11T10:00:00",
                json!({"uid": "ev-ok", "recurrenceId": ""}),
            ),
            event(
                "bad-occ",
                "2026-03-09T10:00:00",
                json!({"uid": "ev-bad", "timeZone": "Mars/Olympus", "recurrenceId": "2026-03-09T10:00:00"}),
            ),
        ],
        _ => Vec::new(),
    });
    let p = server.get("person", json!({"who": ANNA, "limit": 50}));
    let timeline = p["person"]["timeline"].as_array().unwrap();
    let empty_uid = timeline
        .iter()
        .find(|i| i["id"] == "event/a/empty-uid")
        .unwrap();
    assert!(empty_uid.get("open").is_none(), "{empty_uid}");
    let empty_rid = timeline
        .iter()
        .find(|i| i["id"] == "event/a/empty-rid")
        .unwrap();
    assert_eq!(
        empty_rid["open"],
        json!({"family": "cal", "kind": "event", "uid": "ev-ok"}),
        "{empty_rid}"
    );
    let unplaced = &p["from_events"]["not_placed"][0];
    assert_eq!(
        unplaced["open"],
        json!({"family": "cal", "kind": "event", "uid": "ev-bad", "recurrence_id": "2026-03-09T10:00:00"}),
        "{unplaced}"
    );
}

#[test]
fn incompatible_filters_and_limits_are_refused() {
    let server = Server::new("incompatible-args");
    let org = server.refused("people", json!({"left_out": true, "org": "firm.example"}));
    assert!(org.contains("left_out"), "{org}");
    let after = server.refused("people", json!({"left_out": true, "after": "2026-01-01"}));
    assert!(after.contains("left_out"), "{after}");
    let from = server.refused("card", json!({"who": ANNA, "from": 100}));
    assert!(from.contains("originals"), "{from}");
}

#[test]
fn mcp_descriptions_are_accurate_and_mark_event_ids_untrusted() {
    let server = Server::new("mcp-desc");
    let init = server.rpc(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}));
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("UID"), "{instructions}");
    assert!(instructions.contains("message ID"), "{instructions}");

    let list = server.rpc(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let find = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap();
    let person_desc = find("person")["description"].as_str().unwrap();
    assert!(
        !person_desc.contains("only if the owner is a participant who accepted"),
        "{person_desc}"
    );
    assert!(person_desc.contains("tentative"), "{person_desc}");
    assert!(person_desc.contains("UID"), "{person_desc}");
    assert!(person_desc.contains("recurrence ID"), "{person_desc}");
    assert!(person_desc.contains("within a year"), "{person_desc}");

    let people_desc = find("people")["description"].as_str().unwrap();
    assert!(people_desc.contains("after"), "{people_desc}");
    assert!(people_desc.contains("before"), "{people_desc}");
}
