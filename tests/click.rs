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
                "placed-occ",
                "2026-12-12T10:00:00",
                json!({"uid": "ev-placed", "recurrenceId": "2026-12-12T09:00:00"}),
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
    let placed_occ = timeline
        .iter()
        .find(|i| i["id"] == "event/a/placed-occ")
        .unwrap();
    assert_eq!(
        placed_occ["open"],
        json!({"family": "cal", "kind": "event", "uid": "ev-placed", "recurrence_id": "2026-12-12T09:00:00"}),
        "{placed_occ}"
    );
    let unplaced = &p["from_events"]["not_placed"][0];
    assert_eq!(
        unplaced["open"],
        json!({"family": "cal", "kind": "event", "uid": "ev-bad"}),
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

#[test]
fn havana_before_and_st_johns_after_boundaries() {
    let havana = Server::with("havana-bound", "America/Havana", |object| match object {
        "Email" => vec![mail(
            "m-hav",
            "2020-11-01T04:30:00Z",
            ME,
            "havana@firm.example",
        )],
        _ => Vec::new(),
    });
    let res = havana.get("people", json!({"before": "2020-10-31"}));
    assert!(
        !each(&res["people"], "address").contains(&"havana@firm.example"),
        "{res}"
    );

    let st_johns = Server::with("stjohns-bound", "America/St_Johns", |object| match object {
        "Email" => vec![mail(
            "m-stj",
            "2009-11-01T03:00:00Z",
            ME,
            "stjohns@firm.example",
        )],
        _ => Vec::new(),
    });
    let res = st_johns.get("people", json!({"after": "2009-11-01"}));
    assert!(
        !each(&res["people"], "address").contains(&"stjohns@firm.example"),
        "{res}"
    );
}

#[test]
fn next_met_keeps_upcoming_large_meeting_for_known_person() {
    let server = Server::with("next-met-large", "Europe/Zurich", |object| match object {
        "Email" => vec![
            mail("m-large", "2026-10-01T09:00:00Z", ME, "large@firm.example"),
            mail("m-none", "2026-10-02T09:00:00Z", ME, "none@firm.example"),
        ],
        "CalendarEvent" => {
            let mut participants = serde_json::Map::new();
            participants.insert(
                "o".into(),
                json!({"calendarAddress": format!("mailto:{ME}"), "roles": {"owner": true},
                       "participationStatus": "accepted"}),
            );
            participants.insert(
                "large".into(),
                json!({"calendarAddress": "mailto:large@firm.example",
                       "participationStatus": "accepted"}),
            );
            for i in 1..=20 {
                participants.insert(
                    format!("g{i}"),
                    json!({"calendarAddress": format!("mailto:g{i}@firm.example"),
                           "participationStatus": "accepted"}),
                );
            }
            let mut cancelled_participants = participants.clone();
            cancelled_participants.insert(
                "none".into(),
                json!({"calendarAddress": "mailto:none@firm.example",
                       "participationStatus": "accepted"}),
            );
            vec![
                json!({
                    "id": "large-next", "uid": "ev-large-next", "title": "All Hands",
                    "start": "2027-01-10T10:00:00", "timeZone": "Europe/Zurich", "duration": "PT1H",
                    "organizerCalendarAddress": format!("mailto:{ME}"),
                    "participants": participants,
                }),
                json!({
                    "id": "large-cancelled", "uid": "ev-large-cancelled", "title": "Cancelled",
                    "status": "cancelled",
                    "start": "2027-01-08T10:00:00", "timeZone": "Europe/Zurich", "duration": "PT1H",
                    "organizerCalendarAddress": format!("mailto:{ME}"),
                    "participants": cancelled_participants,
                }),
            ]
        }
        _ => Vec::new(),
    });
    let large = server.get("person", json!({"who": "large@firm.example"}));
    assert_eq!(
        large["person"]["next_met"], "2027-01-10T10:00+01:00",
        "{large}"
    );
    let none = server.get("person", json!({"who": "none@firm.example"}));
    assert!(none["person"]["next_met"].is_null(), "{none}");
}

#[test]
fn detached_occurrence_replaces_series_occurrence() {
    let server = Server::with("detached-replace", "Europe/Zurich", |object| match object {
        "CalendarEvent" => vec![event(
            "weekly-moved",
            "2026-12-29T14:00:00",
            json!({"uid": "ev-weekly", "recurrenceId": "2026-12-28T14:00:00"}),
        )],
        _ => Vec::new(),
    });
    let anna = server.get("person", json!({"who": ANNA}));
    assert_eq!(
        anna["person"]["next_met"], "2026-12-29T14:00+01:00",
        "{anna}"
    );
}

#[test]
fn quoted_name_matches_whole_words_only() {
    let server = Server::with("whole-words", "Europe/Zurich", |object| match object {
        "Email" => vec![json!({
            "id": "m-lt", "mailboxIds": {"s": true}, "messageId": ["m-lt@example.org"],
            "receivedAt": "2026-10-01T09:00:00Z",
            "from": [{"email": ME}],
            "to": [{"name": "Leena Tanner", "email": "lt@firm.example"}],
            "subject": "hello"
        })],
        _ => Vec::new(),
    });
    let refused = server.refused("person", json!({"who": "Ann Lee"}));
    assert!(refused.contains("no person matches"), "{refused}");
    let found = server.get("person", json!({"who": "Leena Tanner"}));
    assert_eq!(found["person"]["address"], "lt@firm.example", "{found}");
    let flipped = server.get("person", json!({"who": "Tanner, Leena"}));
    assert_eq!(flipped["person"]["address"], "lt@firm.example", "{flipped}");
}

#[test]
fn received_only_keeps_different_senders_with_same_message_id() {
    let server = Server::with(
        "recv-only-dup-mid",
        "Europe/Zurich",
        |object| match object {
            "Email" => vec![
                json!({
                    "id": "m-may", "mailboxIds": {"i": true}, "messageId": ["shared@dup.example"],
                    "receivedAt": "2026-05-10T10:00:00Z",
                    "from": [{"email": "may@a.example"}],
                    "to": [{"email": ME}],
                    "subject": "may"
                }),
                json!({
                    "id": "m-july", "mailboxIds": {"i": true}, "messageId": ["shared@dup.example"],
                    "receivedAt": "2026-07-10T10:00:00Z",
                    "from": [{"email": "july@b.example"}],
                    "to": [{"email": ME}],
                    "subject": "july"
                }),
                json!({
                    "id": "m-july-copy", "mailboxIds": {"i": true}, "messageId": ["shared@dup.example"],
                    "receivedAt": "2026-07-10T10:00:00Z",
                    "from": [{"email": "july@b.example"}],
                    "to": [{"email": ME}],
                    "subject": "july copy"
                }),
            ],
            _ => Vec::new(),
        },
    );
    let res = server.get(
        "people",
        json!({"include": "received_only", "after": "2026-06-01"}),
    );
    let addrs = each(&res["people"], "address");
    assert!(addrs.contains(&"july@b.example"), "{res}");
    assert!(!addrs.contains(&"may@a.example"), "{res}");
    let july = res["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["address"] == "july@b.example")
        .unwrap();
    assert_eq!(july["received"], 1, "{res}");
}

#[test]
fn multi_account_jmap_omits_ambiguous_mail_open() {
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
            let mail_cap = json!({"urn:ietf:params:jmap:mail": {}});
            let body = if path == "/.well-known/jmap" {
                json!({
                    "capabilities": {"urn:ietf:params:jmap:core": {}, "urn:ietf:params:jmap:mail": {}},
                    "accounts": {
                        "a": {"name": "a@example.org", "isPersonal": true, "isReadOnly": false, "accountCapabilities": mail_cap},
                        "b": {"name": "b@example.org", "isPersonal": true, "isReadOnly": false, "accountCapabilities": mail_cap}
                    },
                    "apiUrl": format!("{base}/api/"), "downloadUrl": format!("{base}/dl/"),
                    "uploadUrl": format!("{base}/up/"), "state": "s"
                })
            } else {
                let request: Value = serde_json::from_slice(&sent).unwrap();
                let answers: Vec<Value> = request["methodCalls"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| {
                        let name = c[0].as_str().unwrap();
                        let args = &c[1];
                        let acct = args["accountId"].as_str().unwrap_or("a");
                        let (object, what) = name.split_once('/').unwrap();
                        let all = match object {
                            "Mailbox" => vec![
                                json!({"id": "s", "name": "Sent", "role": "sent"}),
                                json!({"id": "i", "name": "Inbox", "role": "inbox"}),
                            ],
                            "Email" if acct == "a" => vec![json!({
                                "id": "m1", "mailboxIds": {"s": true}, "messageId": ["a-m1@example.org"],
                                "receivedAt": "2026-12-01T09:00:00Z", "from": [{"email": "a@example.org"}],
                                "to": [{"email": ANNA}], "subject": "from a"
                            })],
                            "Email" => vec![json!({
                                "id": "m1", "mailboxIds": {"s": true}, "messageId": ["b-m1@example.org"],
                                "receivedAt": "2026-12-02T09:00:00Z", "from": [{"email": "b@example.org"}],
                                "to": [{"email": ANNA}], "subject": "from b"
                            })],
                            _ => Vec::new(),
                        };
                        let first = args["position"].as_u64().unwrap_or(0) == 0 && args["anchor"].is_null();
                        let list: Vec<Value> = match what {
                            "get" => match args["ids"].as_array() {
                                Some(ids) => all.iter().filter(|o| ids.contains(&o["id"])).cloned().collect(),
                                None => all.clone(),
                            },
                            _ => Vec::new(),
                        };
                        let ids: Vec<Value> = match what {
                            "query" if first => all.iter().map(|o| o["id"].clone()).collect(),
                            _ => Vec::new(),
                        };
                        json!([name, {
                            "accountId": acct, "state": "s", "queryState": "s", "oldState": "s", "newState": "s",
                            "list": list, "ids": ids, "notFound": [], "created": [], "updated": [], "destroyed": [],
                            "position": args["position"].as_u64().unwrap_or(0), "total": all.len(),
                            "hasMoreChanges": false, "canCalculateChanges": false
                        }, c[2]])
                    })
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
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("multi-acct-open-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let config = format!(
        "zone = \"Europe/Zurich\"\n[rules]\nown = [\"a@example.org\", \"b@example.org\"]\n\
         [[source]]\nname = \"live\"\nkind = \"jmap\"\nurl = \"{url}\"\n\
         user = \"a@example.org\"\npassword = \"env:PATH\"\n\
         accounts = [\"a@example.org\", \"b@example.org\"]\n"
    );
    std::fs::write(dir.join("crmc.toml"), config).unwrap();
    let server = Server(dir);
    let p = server.get("person", json!({"who": ANNA, "kind": "mail"}));
    let timeline = p["person"]["timeline"].as_array().unwrap();
    let a_entry = timeline.iter().find(|i| i["id"] == "email/a/m1").unwrap();
    let b_entry = timeline.iter().find(|i| i["id"] == "email/b/m1").unwrap();
    assert!(a_entry.get("open").is_none(), "{a_entry}");
    assert!(b_entry.get("open").is_none(), "{b_entry}");
}

#[test]
fn uuid_jmap_email_id_omits_open() {
    let uuid_id = "12345678-1234-4123-8123-123456789abc";
    let server = Server::with(
        "uuid-email-open",
        "Europe/Zurich",
        move |object| match object {
            "Email" => vec![mail(uuid_id, "2026-12-10T09:00:00Z", ME, ANNA)],
            _ => Vec::new(),
        },
    );
    let p = server.get("person", json!({"who": ANNA, "kind": "mail"}));
    let timeline = p["person"]["timeline"].as_array().unwrap();
    let uuid_entry = timeline
        .iter()
        .find(|i| i["id"] == format!("email/a/{uuid_id}"))
        .unwrap();
    assert!(uuid_entry.get("open").is_none(), "{uuid_entry}");
    let normal_entry = timeline.iter().find(|i| i["id"] == "email/a/m6").unwrap();
    assert_eq!(
        normal_entry["open"],
        json!({"family": "cml", "kind": "message", "source": "live", "id": "m6"}),
        "{normal_entry}"
    );
}

#[test]
fn unplaced_detached_event_omits_recurrence_id_in_check() {
    let server = Server::with("check-ev-bad", "Europe/Zurich", |object| match object {
        "CalendarEvent" => vec![event(
            "bad-occ",
            "2026-03-09T10:00:00",
            json!({"uid": "ev-bad", "timeZone": "Mars/Olympus", "recurrenceId": "2026-03-09T10:00:00"}),
        )],
        _ => Vec::new(),
    });
    let check = server.get("check", json!({}));
    let unplaced = &check["from_events"]["not_placed"][0];
    assert_eq!(
        unplaced["open"],
        json!({"family": "cal", "kind": "event", "uid": "ev-bad"}),
        "{unplaced}"
    );
}

#[test]
fn meeting_open_text_distinguishes_uid_with_space_from_recurrence_id() {
    let server = Server::with(
        "meeting-open-quote",
        "Europe/Zurich",
        |object| match object {
            "CalendarEvent" => vec![
                event(
                    "space-uid",
                    "2026-06-01T09:00:00",
                    json!({"uid": "brief 2026-06-01T09:00:00"}),
                ),
                event(
                    "real-occ",
                    "2026-06-01T09:00:00",
                    json!({"uid": "brief", "recurrenceId": "2026-06-01T09:00:00"}),
                ),
            ],
            _ => Vec::new(),
        },
    );
    let out = Command::new(env!("CARGO_BIN_EXE_crmc"))
        .args([
            "--config",
            "crmc.toml",
            "--now",
            "2026-12-27",
            "person",
            ANNA,
            "--kind",
            "meeting",
            "--limit",
            "50",
        ])
        .current_dir(&server.0)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains(r#"cal "brief 2026-06-01T09:00:00""#),
        "{text}"
    );
    assert!(
        text.contains(r#"cal "brief" "2026-06-01T09:00:00""#),
        "{text}"
    );
}

#[test]
fn open_entries_accepted_by_sister_tools() {
    let calc_bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../calc/target/debug/calc");
    let cmlc_bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../cmlc/target/debug/cmlc");
    if !calc_bin.is_file() || !cmlc_bin.is_file() {
        eprintln!("skipped: sister binaries not present");
        return;
    }
    let uuid_id = "12345678-1234-4123-8123-123456789abc";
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
                json!({
                    "capabilities": capabilities,
                    "primaryAccounts": {
                        "urn:ietf:params:jmap:mail": "a",
                        "urn:ietf:params:jmap:calendars": "a",
                        "urn:ietf:params:jmap:contacts": "a"
                    },
                    "accounts": {"a": {"name": ME, "isPersonal": true, "isReadOnly": false,
                        "accountCapabilities": has}},
                    "apiUrl": format!("{base}/api/"), "downloadUrl": format!("{base}/dl/"),
                    "uploadUrl": format!("{base}/up/"), "state": "s"
                })
            } else {
                let request: Value = serde_json::from_slice(&sent).unwrap();
                let answers: Vec<Value> = request["methodCalls"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| {
                        let name = c[0].as_str().unwrap();
                        let args = &c[1];
                        let (object, what) = name.split_once('/').unwrap();
                        let all = match object {
                            "Mailbox" => vec![
                                json!({"id": "s", "name": "Sent", "role": "sent"}),
                                json!({"id": "i", "name": "Inbox", "role": "inbox"}),
                            ],
                            "Calendar" => vec![json!({
                                "id": "cal1", "name": "Main", "isSubscribed": true, "isVisible": true,
                                "includeInAvailability": "all", "timeZone": "Europe/Zurich"
                            })],
                            "Email" => {
                                let mut m = mail("m6", "2026-12-01T09:00:00Z", ME, ANNA);
                                m["threadId"] = json!("t6");
                                m["size"] = json!(12);
                                m["bodyValues"] = json!({"b": {"value": "hello"}});
                                m["textBody"] = json!([{"partId": "b", "type": "text/plain"}]);
                                let mut u = mail(uuid_id, "2026-12-02T09:00:00Z", ME, ANNA);
                                u["threadId"] = json!("tu");
                                u["size"] = json!(12);
                                u["bodyValues"] = json!({"b": {"value": "uuid"}});
                                u["textBody"] = json!([{"partId": "b", "type": "text/plain"}]);
                                vec![m, u]
                            }
                            "CalendarEvent" => {
                                let mut past = event("past", "2026-04-01T10:00:00", json!({}));
                                past["calendarIds"] = json!({"cal1": true});
                                let mut weekly = event(
                                    "weekly",
                                    "2026-11-02T14:00:00",
                                    json!({"recurrenceRule": {"frequency": "weekly", "count": 10}}),
                                );
                                weekly["calendarIds"] = json!({"cal1": true});
                                let mut moved = event(
                                    "weekly-moved",
                                    "2026-12-29T14:00:00",
                                    json!({"uid": "ev-weekly", "recurrenceId": "2026-12-28T14:00:00"}),
                                );
                                moved["calendarIds"] = json!({"cal1": true});
                                let mut bad = event(
                                    "bad-occ",
                                    "2026-03-09T10:00:00",
                                    json!({"uid": "ev-bad", "timeZone": "Mars/Olympus", "recurrenceId": "2026-03-09T10:00:00"}),
                                );
                                bad["calendarIds"] = json!({"cal1": true});
                                vec![past, weekly, moved, bad]
                            }
                            _ => Vec::new(),
                        };
                        let first = args["position"].as_u64().unwrap_or(0) == 0 && args["anchor"].is_null();
                        let list: Vec<Value> = match what {
                            "get" => match args["ids"].as_array() {
                                Some(ids) => all.iter().filter(|o| ids.contains(&o["id"])).cloned().collect(),
                                None => all.clone(),
                            },
                            _ => Vec::new(),
                        };
                        let ids: Vec<Value> = match what {
                            "query" if first => all.iter().map(|o| o["id"].clone()).collect(),
                            _ => Vec::new(),
                        };
                        json!([name, {
                            "accountId": "a", "state": "s", "queryState": "s", "oldState": "s", "newState": "s",
                            "list": list, "ids": ids, "notFound": [], "created": [], "updated": [], "destroyed": [],
                            "position": args["position"].as_u64().unwrap_or(0), "total": all.len(),
                            "hasMoreChanges": false, "canCalculateChanges": false
                        }, c[2]])
                    })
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
    let dir =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("sister-open-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("crmc.toml"),
        format!(
            "zone = \"Europe/Zurich\"\n[rules]\nown = [\"{ME}\"]\n\
             [[source]]\nname = \"live\"\nkind = \"jmap\"\nurl = \"{url}\"\n\
             user = \"{ME}\"\npassword = \"env:PATH\"\naccounts = [\"{ME}\"]\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("cmlc.toml"),
        format!(
            "zone = \"Europe/Zurich\"\n[[source]]\nname = \"live\"\nkind = \"jmap\"\n\
             url = \"{url}\"\nuser = \"{ME}\"\npassword = \"env:PATH\"\naccount = \"{ME}\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("calc.toml"),
        format!(
            "zone = \"Europe/Zurich\"\n[[source]]\nurl = \"{url}\"\n\
             user = \"{ME}\"\npassword = \"env:PATH\"\naccounts = [\"{ME}\"]\n"
        ),
    )
    .unwrap();
    let server = Server(dir);
    let person = server.get("person", json!({"who": ANNA, "limit": 50}));
    let check = server.get("check", json!({}));
    let mut opens = Vec::new();
    for entry in person["person"]["timeline"].as_array().unwrap() {
        if let Some(open) = entry.get("open") {
            opens.push(open.clone());
        }
    }
    for entry in check["from_events"]["not_placed"].as_array().unwrap() {
        if let Some(open) = entry.get("open") {
            opens.push(open.clone());
        }
    }
    assert!(!opens.is_empty(), "expected open entries");

    let call_sister = |bin: &Path, config: &str, tool: &str, args: &Value| -> Value {
        let mut child = Command::new(bin)
            .args(["--config", config, "mcp"])
            .current_dir(&server.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                         "params": {"name": tool, "arguments": args}});
        writeln!(child.stdin.take().unwrap(), "{req}").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    for open in &opens {
        let (bin, config, tool) = match open["family"].as_str() {
            Some("cml") => (cmlc_bin.as_path(), "cmlc.toml", "show"),
            Some("cal") => (calc_bin.as_path(), "calc.toml", "event"),
            other => panic!("unexpected family {other:?} in {open}"),
        };
        let reply = call_sister(bin, config, tool, open);
        assert_eq!(
            reply["result"]["isError"], false,
            "sister {tool} rejected {open}: {reply}"
        );
    }
}

#[test]
fn person_card_id_does_not_leak_other_card_sharing_address() {
    let vcard = |uid: &str, name: &str, extra: &str| {
        format!("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{uid}\r\nFN:{name}\r\n{extra}\r\nEND:VCARD\r\n")
    };
    let setup = |name: &str, ann_extra: &str| -> Server {
        let url = fake_with(|object| match object {
            "Email" => vec![
                mail("m-bob", "2026-12-05T09:00:00Z", ME, "bob@firm.example"),
                mail(
                    "m-shared",
                    "2026-12-06T09:00:00Z",
                    ME,
                    "shared@firm.example",
                ),
                mail("m-ann", "2026-12-07T09:00:00Z", ME, "ann@firm.example"),
            ],
            "ContactCard" => vec![card(
                "bob-card",
                "Bob Private",
                &["bob@firm.example", "shared@firm.example"],
                json!({"kind": "birth", "date": {"month": 8, "day": 1}}),
            )],
            _ => Vec::new(),
        });
        let dir =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ann.vcf"),
            vcard("ann-uid", "Ann Example", ann_extra),
        )
        .unwrap();
        let config = format!(
            "zone = \"Europe/Zurich\"\n[rules]\nown = [\"{ME}\"]\n\
             [[source]]\nname = \"live\"\nkind = \"jmap\"\nurl = \"{url}\"\n\
             user = \"{ME}\"\npassword = \"env:PATH\"\naccounts = [\"{ME}\"]\n\
             [[source]]\nname = \"vcf\"\nkind = \"vcard\"\npath = \"ann.vcf\"\n"
        );
        std::fs::write(dir.join("crmc.toml"), config).unwrap();
        Server(dir)
    };

    let shared_only = setup("card-leak-only", "EMAIL:shared@firm.example");
    let cards = shared_only.get("card", json!({"who": "shared@firm.example"}));
    assert_eq!(cards["total"], 2, "{cards}");
    let ann_id = shared_only.get("card", json!({"who": "Ann Example"}))["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let bob_id = shared_only.get("card", json!({"who": "Bob Private"}))["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(ann_id, bob_id);
    let refused = shared_only.refused("person", json!({"who": ann_id}));
    assert!(refused.contains("no person matches"), "{refused}");
    let bob = shared_only.get("person", json!({"who": bob_id}));
    let bob_addrs = each(&bob["person"]["addresses"], "address");
    assert!(bob_addrs.contains(&"bob@firm.example"), "{bob}");

    let with_own = setup(
        "card-leak-own",
        "EMAIL:shared@firm.example\r\nEMAIL:ann@firm.example",
    );
    let cards = with_own.get("card", json!({"who": "shared@firm.example"}));
    assert_eq!(cards["total"], 2, "{cards}");
    let ann_id = with_own.get("card", json!({"who": "Ann Example"}))["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ann = with_own.get("person", json!({"who": ann_id}));
    let ann_addrs = each(&ann["person"]["addresses"], "address");
    assert!(ann_addrs.contains(&"ann@firm.example"), "{ann}");
    assert!(!ann_addrs.contains(&"bob@firm.example"), "{ann}");
}

/// The book was cut before Bob's card: Ann's id must still not show the person who has it.
#[test]
fn person_card_id_does_not_leak_a_card_that_the_cap_left_out() {
    let url = fake_with(|object| match object {
        "Email" => vec![
            mail("m-bob", "2026-12-05T09:00:00Z", ME, "bob@firm.example"),
            mail(
                "m-shared",
                "2026-12-06T09:00:00Z",
                ME,
                "shared@firm.example",
            ),
        ],
        "ContactCard" => {
            let birth = json!({"kind": "birth", "date": {"month": 8, "day": 1}});
            vec![
                card("a-card", "Zoe Other", &["zoe@firm.example"], birth.clone()),
                card(
                    "bob-card",
                    "Bob Private",
                    &["bob@firm.example", "shared@firm.example"],
                    birth,
                ),
            ]
        }
        _ => Vec::new(),
    });
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("card-leak-capped-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("ann.vcf"),
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:ann-uid\r\nFN:Ann Example\r\nEMAIL:shared@firm.example\r\nEND:VCARD\r\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("crmc.toml"),
        format!(
            "zone = \"Europe/Zurich\"\n[rules]\nown = [\"{ME}\"]\n\
             [[source]]\nname = \"live\"\nkind = \"jmap\"\nurl = \"{url}\"\n\
             user = \"{ME}\"\npassword = \"env:PATH\"\naccounts = [\"{ME}\"]\nmax_cards = 1\n\
             [[source]]\nname = \"vcf\"\nkind = \"vcard\"\npath = \"ann.vcf\"\n"
        ),
    )
    .unwrap();
    let server = Server(dir);
    let ann = server.get("card", json!({"who": "Ann Example"}));
    let refused = server.refused("person", json!({"who": ann["card_id"]}));
    assert!(refused.contains("no person matches"), "{refused}");
    assert!(refused.contains("not everything was read"), "{refused}");
}

/// Being one of many guests makes nobody known, also when they have written.
#[test]
fn a_sender_met_only_in_a_large_meeting_stays_received_only() {
    const WRITER: &str = "writer@firm.example";
    let server = Server::with(
        "large-meeting-sender",
        "Europe/Zurich",
        |object| match object {
            "Email" => vec![mail("m-in", "2026-10-01T09:00:00Z", WRITER, ME)],
            "CalendarEvent" => {
                let mut guests = json!({"o": {"calendarAddress": format!("mailto:{ME}"),
                    "roles": {"owner": true}, "participationStatus": "accepted"},
                    "w": {"calendarAddress": format!("mailto:{WRITER}"),
                    "participationStatus": "accepted"}});
                for i in 1..=21 {
                    guests[format!("g{i}")] = json!({"participationStatus": "accepted",
                        "calendarAddress": format!("mailto:g{i}@firm.example")});
                }
                vec![event(
                    "all-hands",
                    "2026-11-02T14:00:00",
                    json!({"participants": guests}),
                )]
            }
            _ => Vec::new(),
        },
    );
    let only = server.get(
        "people",
        json!({"include": "received_only", "find": WRITER}),
    );
    assert_eq!(only["total"], 1, "{only}");
    let all = server.get("people", json!({"include": "all", "find": WRITER}));
    assert_eq!(all["people"][0]["written"], false, "{all}");
}

#[test]
fn person_by_card_ids_reports_incomplete_when_capped() {
    let url = fake_with(|object| match object {
        "Email" => vec![
            mail("m-ann", "2026-12-05T09:00:00Z", ME, "ann@firm.example"),
            mail("m-bob", "2026-12-06T09:00:00Z", ME, "bob@firm.example"),
        ],
        _ => Vec::new(),
    });
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("card-id-capped-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cards = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:ann-u\r\nFN:Ann Example\r\nEMAIL:ann@firm.example\r\nEND:VCARD\r\n\
                 BEGIN:VCARD\r\nVERSION:4.0\r\nUID:bob-u\r\nFN:Bob Example\r\nEMAIL:bob@firm.example\r\nEND:VCARD\r\n";
    std::fs::write(dir.join("book.vcf"), cards).unwrap();
    let base_config = format!(
        "zone = \"Europe/Zurich\"\n[rules]\nown = [\"{ME}\"]\n\
         [[source]]\nname = \"live\"\nkind = \"jmap\"\nurl = \"{url}\"\n\
         user = \"{ME}\"\npassword = \"env:PATH\"\naccounts = [\"{ME}\"]\n\
         [[source]]\nname = \"vcf\"\nkind = \"vcard\"\npath = \"book.vcf\"\n"
    );
    std::fs::write(dir.join("crmc.toml"), &base_config).unwrap();
    let server = Server(dir);
    let ann_id = server.get("card", json!({"who": "ann@firm.example"}))["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let bob_id = server.get("card", json!({"who": "bob@firm.example"}))["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    std::fs::write(
        server.0.join("crmc.toml"),
        format!("{base_config}max_cards = 1\n"),
    )
    .unwrap();
    let answer = server.get("person", json!({"who": [ann_id, bob_id]}));
    assert_eq!(answer["answer"], "person", "{answer}");
    assert_eq!(answer["person"]["address"], "ann@firm.example", "{answer}");
    assert_eq!(
        answer["incomplete"]["caps_reached"][0]["cap"], "max_cards",
        "{answer}"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_crmc"))
        .args([
            "--config",
            "crmc.toml",
            "--now",
            "2026-12-27",
            "person",
            &ann_id,
            &bob_id,
        ])
        .current_dir(&server.0)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("incomplete"), "{text}");
    assert!(text.contains("max_cards"), "{text}");
}

#[test]
fn person_phone_only_card_id_does_not_read_mailboxes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mail_calls = Arc::new(AtomicUsize::new(0));
    let seen = mail_calls.clone();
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
                    .map(|c| {
                        let name = c[0].as_str().unwrap();
                        if name.starts_with("Mailbox/") || name.starts_with("Email/") {
                            seen.fetch_add(1, Ordering::SeqCst);
                        }
                        json!([name, method(name, &c[1], |_| Vec::new()), c[2]])
                    })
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
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("phone-only-skip-mail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("book.vcf"),
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:phone-u\r\nFN:Phone Only\r\nTEL:+41 44 000 00 11\r\nEND:VCARD\r\n",
    )
    .unwrap();
    let config = format!(
        "zone = \"Europe/Zurich\"\n[rules]\nown = [\"{ME}\"]\n\
         [[source]]\nname = \"live\"\nkind = \"jmap\"\nurl = \"{url}\"\n\
         user = \"{ME}\"\npassword = \"env:PATH\"\naccounts = [\"{ME}\"]\n\
         [[source]]\nname = \"vcf\"\nkind = \"vcard\"\npath = \"book.vcf\"\n"
    );
    std::fs::write(dir.join("crmc.toml"), config).unwrap();
    let server = Server(dir);
    let phone_id = server.get("card", json!({"who": "Phone Only"}))["card_id"]
        .as_str()
        .unwrap()
        .to_owned();
    mail_calls.store(0, Ordering::SeqCst);
    let refused = server.refused("person", json!({"who": phone_id}));
    assert!(refused.contains("no person matches"), "{refused}");
    assert_eq!(mail_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn cards_find_matches_component_only_name() {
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
            let has = json!({"urn:ietf:params:jmap:contacts": {}});
            let body = if path == "/.well-known/jmap" {
                json!({"capabilities": {"urn:ietf:params:jmap:core": {}, "urn:ietf:params:jmap:contacts": {}},
                    "accounts": {"a": {"name": ME, "isPersonal": true, "isReadOnly": false,
                        "accountCapabilities": has}},
                    "apiUrl": format!("{base}/api/"), "downloadUrl": format!("{base}/dl/"),
                    "uploadUrl": format!("{base}/up/"), "state": "s"})
            } else {
                let request: Value = serde_json::from_slice(&sent).unwrap();
                let card_obj = json!({
                    "@type": "Card", "version": "1.0", "id": "anna-comp", "uid": "urn:anna-comp",
                    "name": {"components": [
                        {"kind": "given", "value": "Anna"},
                        {"kind": "surname", "value": "Keller"}
                    ]},
                    "emails": {"e0": {"address": ANNA}},
                    "anniversaries": {"a": {"kind": "birth", "date": {"year": 1980, "month": 1, "day": 5}}}
                });
                let answers: Vec<Value> = request["methodCalls"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| {
                        let name = c[0].as_str().unwrap();
                        let args = &c[1];
                        let (_, what) = name.split_once('/').unwrap();
                        let first =
                            args["position"].as_u64().unwrap_or(0) == 0 && args["anchor"].is_null();
                        let list = if what == "get" {
                            vec![card_obj.clone()]
                        } else {
                            Vec::new()
                        };
                        let ids = if what == "query" && first {
                            vec![json!("anna-comp")]
                        } else {
                            Vec::new()
                        };
                        json!([name, {
                            "accountId": "a", "state": "s", "queryState": "s", "oldState": "s", "newState": "s",
                            "list": list, "ids": ids, "notFound": [], "created": [], "updated": [], "destroyed": [],
                            "position": args["position"].as_u64().unwrap_or(0), "total": 1,
                            "hasMoreChanges": false, "canCalculateChanges": false
                        }, c[2]])
                    })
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
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("comp-name-find-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let config = format!(
        "zone = \"Europe/Zurich\"\n[[source]]\nname = \"live\"\nkind = \"jmap\"\nurl = \"{url}\"\n\
         user = \"{ME}\"\npassword = \"env:PATH\"\naccounts = [\"{ME}\"]\n"
    );
    std::fs::write(dir.join("crmc.toml"), config).unwrap();
    let server = Server(dir);
    let all = server.get("cards", json!({"upcoming": "1y"}));
    assert_eq!(each(&all["from_cards"], "name"), ["Anna Keller"], "{all}");
    let found = server.get("cards", json!({"find": "Anna Keller", "upcoming": "1y"}));
    assert_eq!(found["total"], 1, "{found}");
    assert_eq!(
        each(&found["from_cards"], "name"),
        ["Anna Keller"],
        "{found}"
    );
    let one = server.get("card", json!({"who": "Anna Keller"}));
    assert_eq!(one["answer"], "card", "{one}");
}

#[test]
fn people_include_all_counts_sent_mass_mail_for_replier() {
    let server = Server::with(
        "mass-mail-replier",
        "Europe/Zurich",
        |object| match object {
            "Email" => {
                let mut to: Vec<Value> = (1..=20)
                    .map(|i| json!({"email": format!("r{i}@firm.example")}))
                    .collect();
                to.push(json!({"email": "replier@firm.example"}));
                vec![
                    json!({
                        "id": "m-mass", "mailboxIds": {"s": true}, "messageId": ["m-mass@example.org"],
                        "receivedAt": "2026-11-01T10:00:00Z", "from": [{"email": ME}],
                        "to": to, "subject": "Mass"
                    }),
                    mail(
                        "m-reply",
                        "2026-11-02T10:00:00Z",
                        "replier@firm.example",
                        ME,
                    ),
                ]
            }
            _ => Vec::new(),
        },
    );
    let all = server.get("people", json!({"include": "all"}));
    let replier = all["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["address"] == "replier@firm.example")
        .unwrap_or_else(|| panic!("missing replier in {all}"));
    assert_eq!(replier["written"], true, "{replier}");
    assert_eq!(replier["sent"], 1, "{replier}");
    assert_eq!(replier["received"], 1, "{replier}");
    assert_eq!(replier["last_sent"], "2026-11-01T11:00+01:00", "{replier}");
    let recv = server.get("people", json!({"include": "received_only"}));
    let addrs = each(&recv["people"], "address");
    assert!(!addrs.contains(&"replier@firm.example"), "{recv}");
    assert!(addrs.contains(&"stranger@news.example"), "{recv}");
}

#[test]
fn multi_account_person_terminal_keeps_source_and_message_pointer() {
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
            let mail_cap = json!({"urn:ietf:params:jmap:mail": {}});
            let body = if path == "/.well-known/jmap" {
                json!({
                    "capabilities": {"urn:ietf:params:jmap:core": {}, "urn:ietf:params:jmap:mail": {}},
                    "accounts": {
                        "a": {"name": "a@example.org", "isPersonal": true, "isReadOnly": false, "accountCapabilities": mail_cap},
                        "b": {"name": "b@example.org", "isPersonal": true, "isReadOnly": false, "accountCapabilities": mail_cap}
                    },
                    "apiUrl": format!("{base}/api/"), "downloadUrl": format!("{base}/dl/"),
                    "uploadUrl": format!("{base}/up/"), "state": "s"
                })
            } else {
                let request: Value = serde_json::from_slice(&sent).unwrap();
                let answers: Vec<Value> = request["methodCalls"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| {
                        let name = c[0].as_str().unwrap();
                        let args = &c[1];
                        let acct = args["accountId"].as_str().unwrap_or("a");
                        let (object, what) = name.split_once('/').unwrap();
                        let all = match object {
                            "Mailbox" => vec![
                                json!({"id": "s", "name": "Sent", "role": "sent"}),
                                json!({"id": "i", "name": "Inbox", "role": "inbox"}),
                            ],
                            "Email" if acct == "a" => vec![json!({
                                "id": "m1", "mailboxIds": {"s": true}, "messageId": ["a-m1@example.org"],
                                "receivedAt": "2026-12-01T09:00:00Z", "from": [{"email": "a@example.org"}],
                                "to": [{"email": ANNA}], "subject": "from a"
                            })],
                            "Email" => vec![json!({
                                "id": "m1", "mailboxIds": {"s": true}, "messageId": ["b-m1@example.org"],
                                "receivedAt": "2026-12-02T09:00:00Z", "from": [{"email": "b@example.org"}],
                                "to": [{"email": ANNA}], "subject": "from b"
                            })],
                            _ => Vec::new(),
                        };
                        let first =
                            args["position"].as_u64().unwrap_or(0) == 0 && args["anchor"].is_null();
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
                        json!([name, {
                            "accountId": acct, "state": "s", "queryState": "s", "oldState": "s", "newState": "s",
                            "list": list, "ids": ids, "notFound": [], "created": [], "updated": [], "destroyed": [],
                            "position": args["position"].as_u64().unwrap_or(0), "total": all.len(),
                            "hasMoreChanges": false, "canCalculateChanges": false
                        }, c[2]])
                    })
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
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("multi-acct-text-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let config = format!(
        "zone = \"Europe/Zurich\"\n[rules]\nown = [\"a@example.org\", \"b@example.org\"]\n\
         [[source]]\nname = \"live\"\nkind = \"jmap\"\nurl = \"{url}\"\n\
         user = \"a@example.org\"\npassword = \"env:PATH\"\n\
         accounts = [\"a@example.org\", \"b@example.org\"]\n"
    );
    std::fs::write(dir.join("crmc.toml"), config).unwrap();
    let server = Server(dir);
    let out = Command::new(env!("CARGO_BIN_EXE_crmc"))
        .args([
            "--config",
            "crmc.toml",
            "--now",
            "2026-12-27",
            "person",
            ANNA,
            "--kind",
            "mail",
        ])
        .current_dir(&server.0)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("live:email/a/m1"), "{text}");
    assert!(text.contains("live:email/b/m1"), "{text}");
}

#[test]
fn detached_occurrence_with_empty_recurrence_overrides_replaces_series() {
    let server = Server::with(
        "detached-empty-overrides",
        "Europe/Zurich",
        |object| match object {
            "CalendarEvent" => vec![
                event(
                    "weekly-past-moved",
                    "2026-12-22T14:00:00",
                    json!({"uid": "ev-weekly", "recurrenceId": "2026-12-21T14:00:00",
                           "recurrenceOverrides": {}}),
                ),
                event(
                    "weekly-next-moved",
                    "2026-12-29T14:00:00",
                    json!({"uid": "ev-weekly", "recurrenceId": "2026-12-28T14:00:00",
                           "recurrenceOverrides": {}}),
                ),
            ],
            _ => Vec::new(),
        },
    );
    let anna = server.get("person", json!({"who": ANNA, "limit": 50}));
    assert_eq!(
        anna["person"]["next_met"], "2026-12-29T14:00+01:00",
        "{anna}"
    );
    assert_eq!(
        anna["person"]["last_met"], "2026-12-22T14:00+01:00",
        "{anna}"
    );
    let dates = each(&anna["person"]["timeline"], "date");
    assert!(!dates.contains(&"2026-12-21T14:00+01:00"), "{anna}");
}
