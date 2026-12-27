// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The sign-in in place of a password, against a made-up identity provider and mail server, both
//! one listener on the loopback address. What `cmll` itself guards is tested there.

use crate::Dir;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct State {
    /// How often a token was taken back.
    revoked: u32,
    /// Counts the tokens given: the newest access and refresh token carry this number.
    serial: u32,
    /// The access token the mail server takes; empty when it has ended it.
    accepted: String,
    /// The provider no longer renews.
    ended: bool,
    /// How often the token endpoint was asked.
    asked: u32,
    /// How often a sign-in was started at the device endpoint.
    started: u32,
    /// The person the provider names: `ONE` when empty.
    person: &'static str,
    /// The person the accepted token was given for.
    holder: &'static str,
    /// How long a token holds, in seconds; an hour when 0.
    lifetime: u32,
    /// The mail server refuses every token.
    refuses: bool,
    /// How often the mail server refused one.
    rejected: u32,
    /// The token ends at the moment subjects are asked for.
    ends_at_subjects: bool,
    /// The mail server refuses every request for subjects, and nothing else.
    refuses_subjects: bool,
    /// Every read of mail gives a message of its own, so that two sources have one each.
    distinct: bool,
    mails: u32,
    /// The mail server fails at everything.
    down: bool,
}

/// ID tokens of two made-up people: `{"sub":"a"}` and `{"sub":"b"}`.
const ONE: &str = "x.eyJzdWIiOiJhIn0.x";
const OTHER: &str = "x.eyJzdWIiOiJiIn0.x";

/// What one method answers: the account of the person holds one card and one sent message, with
/// names and texts of its own. A password (no holder) finds an empty account.
fn method(holder: &str, name: &str, args: &Value) -> Value {
    let (who, address) = match holder {
        ONE => ("Ann Example", "ann@example.org"),
        OTHER => ("Bo Example", "bo@example.org"),
        _ => ("", ""),
    };
    let held = !who.is_empty();
    let asked = args["ids"].as_array().is_none_or(|ids| !ids.is_empty());
    let first = args["position"].as_u64().unwrap_or(0) == 0 && args["anchor"].is_null();
    let list = match name {
        "Mailbox/get" if asked => vec![json!({"id": "s", "name": "Sent", "role": "sent"})],
        "Email/get" if asked && held => vec![json!({"id": "m", "mailboxIds": {"s": true},
            "to": [{"name": who, "email": address}], "receivedAt": "2025-01-01T00:00:00Z",
            "messageId": [format!("m-{address}")], "subject": format!("to {who}")})],
        "ContactCard/get" if asked && held => vec![json!({"@type": "Card", "version": "1.0",
            "id": "c", "uid": format!("urn:{address}"), "name": {"full": who},
            "emails": {"e": {"address": address}}})],
        _ => Vec::new(),
    };
    let ids: &[&str] = match name {
        "Email/query" if held && first => &["m"],
        "ContactCard/query" if held && first => &["c"],
        _ => &[],
    };
    let state = format!("s-{address}");
    json!({"accountId": "a", "state": state, "queryState": state, "oldState": state,
        "newState": state, "list": list, "ids": ids, "notFound": [], "created": [],
        "updated": [], "destroyed": [], "position": args["position"].as_u64().unwrap_or(0),
        "total": ids.len(), "hasMoreChanges": false, "canCalculateChanges": false})
}

struct Fake {
    url: String,
    state: Arc<Mutex<State>>,
}

fn answer(state: &mut State, base: &str, path: &str, auth: &str, sent: &[u8]) -> (u16, Value) {
    match path {
        "/.well-known/openid-configuration" => (
            200,
            json!({"issuer": base, "device_authorization_endpoint": format!("{base}/device"),
                   "token_endpoint": format!("{base}/token"),
                   "revocation_endpoint": format!("{base}/revoke")}),
        ),
        "/device" => {
            state.started += 1;
            (
                200,
                json!({"device_code": "d", "user_code": "ABCD-EFGH",
                       "verification_uri": format!("{base}/verify"), "expires_in": 60, "interval": 1}),
            )
        }
        "/token" => {
            state.asked += 1;
            if state.ended {
                return (400, json!({"error": "invalid_grant"}));
            }
            state.serial += 1;
            state.accepted = format!("access-{}", state.serial);
            state.holder = if state.person.is_empty() {
                ONE
            } else {
                state.person
            };
            (
                200,
                json!({"access_token": state.accepted, "token_type": "Bearer",
                       "id_token": state.holder,
                       "expires_in": if state.lifetime == 0 { 3600 } else { state.lifetime },
                       "refresh_token": format!("refresh-{}", state.serial)}),
            )
        }
        "/revoke" => {
            state.revoked += 1;
            (200, json!({}))
        }
        _ => {
            let bearer = !state.accepted.is_empty() && auth == format!("Bearer {}", state.accepted);
            let basic = auth.starts_with("Basic ");
            if state.down {
                return (500, json!({}));
            }
            if (state.refuses || !bearer) && !basic {
                state.rejected += 1;
                return (401, json!({}));
            }
            let holder = if basic { "" } else { state.holder };
            if path == "/.well-known/jmap" {
                let session = json!({
                    "capabilities": {"urn:ietf:params:jmap:core": {}, "urn:ietf:params:jmap:mail": {},
                        "urn:ietf:params:jmap:contacts": {}},
                    "accounts": {"a": {"name": "someone@example.org", "isPersonal": true,
                        "isReadOnly": false,
                        "accountCapabilities": {"urn:ietf:params:jmap:mail": {},
                            "urn:ietf:params:jmap:contacts": {}}}},
                    "apiUrl": format!("{base}/api/"), "downloadUrl": format!("{base}/dl/"),
                    "uploadUrl": format!("{base}/up/"), "state": "s"});
                return (200, session);
            }
            let mut calls = serde_json::from_slice::<Value>(sent).unwrap();
            let calls = calls["methodCalls"].take();
            let calls = calls.as_array().unwrap();
            let subjects = |call: &Value| {
                call[1]["properties"]
                    .as_array()
                    .is_some_and(|p| p.iter().any(|p| p == "subject"))
            };
            if state.refuses_subjects && calls.iter().any(subjects) {
                state.rejected += 1;
                return (401, json!({}));
            }
            if state.ends_at_subjects && calls.iter().any(subjects) {
                state.ends_at_subjects = false;
                state.accepted.clear();
                state.rejected += 1;
                return (401, json!({}));
            }
            let answers: Vec<Value> = calls
                .iter()
                .map(|call| {
                    let name = call[0].as_str().unwrap();
                    let mut answer = method(holder, name, &call[1]);
                    if state.distinct && name == "Email/get" {
                        for mail in answer["list"].as_array_mut().unwrap() {
                            state.mails += 1;
                            mail["messageId"] = json!([format!("m-{}", state.mails)]);
                        }
                    }
                    json!([name, answer, call[2]])
                })
                .collect();
            (
                200,
                json!({"methodResponses": answers, "sessionState": "s"}),
            )
        }
    }
}

impl Fake {
    fn start() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let (shared, base) = (state.clone(), url.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut read = BufReader::new(&stream);
                let (mut path, mut auth, mut length) = (String::new(), String::new(), 0);
                loop {
                    let mut line = String::new();
                    if read.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if path.is_empty() {
                        path = line.split(' ').nth(1).unwrap_or_default().to_owned();
                    } else if let Some((name, value)) = line.split_once(':') {
                        match name.to_ascii_lowercase().as_str() {
                            "authorization" => auth = value.trim().to_owned(),
                            "content-length" => length = value.trim().parse().unwrap(),
                            _ => {}
                        }
                    }
                }
                let mut sent = vec![0; length];
                let _ = read.read_exact(&mut sent);
                let (status, body) =
                    answer(&mut shared.lock().unwrap(), &base, &path, &auth, &sent);
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Fake { url, state }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

/// The head of the configuration and its one source.
fn configure(dir: &Path, url: &str, how: &str) {
    let config = format!(
        "[[source]]\nkind = \"jmap\"\nname = \"live\"\nurl = \"{url}\"\naccounts = [\"someone@example.org\"]\n{how}\n"
    );
    std::fs::write(dir.join("crmc.toml"), config).unwrap();
}

fn provider(url: &str) -> String {
    format!("issuer = \"{url}\"\nclient = \"a-client\"\nsession = \"state/session.json\"")
}

fn crmc(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_crmc"));
    command.arg("--config").arg(dir.join("crmc.toml"));
    command
}

fn advice(dir: &Path) -> String {
    let config = dir.join("crmc.toml");
    format!(
        "run `crmc sign-in --config {} --source=live`",
        config.display()
    )
}

fn run(dir: &Path, command: &str) -> (bool, String) {
    let out = crmc(dir).arg(command).output().unwrap();
    let said = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8(said).unwrap())
}

struct Mcp(Child, ChildStdin, BufReader<ChildStdout>);

impl Mcp {
    fn start(dir: &Path) -> Mcp {
        let mut child = crmc(dir)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        Mcp(child, stdin, BufReader::new(stdout))
    }

    /// Whether the question failed, and what was said.
    fn ask(&mut self, tool: &str) -> (bool, String) {
        self.ask_with(tool, json!({}))
    }

    fn ask_with(&mut self, tool: &str, arguments: Value) -> (bool, String) {
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": tool, "arguments": arguments}});
        writeln!(self.1, "{call}").unwrap();
        let mut line = String::new();
        self.2.read_line(&mut line).unwrap();
        let result = serde_json::from_str::<Value>(&line).unwrap()["result"].take();
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        (result["isError"] == true, text)
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_person_signs_in_and_a_running_server_keeps_up() {
    let fake = Fake::start();
    let dir = Dir::new("signin");
    configure(&dir.0, &fake.url, &provider(&fake.url));
    let mut server = Mcp::start(&dir.0);

    for tool in ["books", "people"] {
        let (failed, said) = server.ask(tool);
        assert!(failed && said.contains(&advice(&dir.0)), "{said}");
    }
    let asked = {
        let state = fake.state();
        (state.started, state.asked)
    };
    assert_eq!(asked, (0, 0), "nothing starts a sign-in by itself");

    let (ok, said) = run(&dir.0, "sign-in");
    assert!(
        ok && said.contains("ABCD-EFGH") && said.contains("/verify"),
        "{said}"
    );
    let (ok, said) = run(&dir.0, "books");
    assert!(ok, "{said}");

    // The books (what stays of them) and the people: the two ways a server is read.
    for tool in ["books", "people"] {
        assert!(!server.ask(tool).0);
        // The token ends while the server runs: renewed once, and the question answered.
        let before = fake.state().asked;
        fake.state().accepted.clear();
        let (failed, said) = server.ask(tool);
        assert!(!failed, "{said}");
        assert_eq!(fake.state().asked, before + 1, "{tool}");
    }

    // The sign-in itself ends.
    fake.state().accepted.clear();
    fake.state().ended = true;
    let (failed, said) = server.ask("people");
    assert!(failed && said.contains(&advice(&dir.0)), "{said}");
    assert!(
        !said.contains("refresh-") && !said.contains("access-"),
        "{said}"
    );

    // A new one is taken up by the same server; `sign-out` stops it at once.
    fake.state().ended = false;
    assert!(run(&dir.0, "sign-in").0);
    assert!(!server.ask("people").0);
    assert!(!server.ask("books").0);
    assert!(run(&dir.0, "sign-out").0);
    for tool in ["people", "books"] {
        let (failed, said) = server.ask(tool);
        assert!(failed && said.contains(&advice(&dir.0)), "{said}");
    }
    // the two `sign-in` commands above, and never the server
    assert_eq!(fake.state().started, 2);
}

#[test]
fn the_advised_command_signs_in_from_anywhere() {
    let fake = Fake::start();
    let dir = Dir::new("advice of 'mine' $HOME");
    configure(&dir.0, &fake.url, &provider(&fake.url));
    let config = dir.0.join("crmc.toml");
    let renamed = std::fs::read_to_string(&config)
        .unwrap()
        .replace("\"live\"", "\"-my 'live' mail; false\"");
    std::fs::write(&config, renamed).unwrap();
    // named from the folder it is in, followed from another one
    let out = Command::new(env!("CARGO_BIN_EXE_crmc"))
        .current_dir(&dir.0)
        .args(["--config", "crmc.toml", "books"])
        .output()
        .unwrap();
    let said = String::from_utf8(out.stderr).unwrap();
    let command = said.split('`').find(|part| part.starts_with("crmc "));
    let command = command.unwrap_or_else(|| panic!("no command: {said}"));
    let programs = Path::new(env!("CARGO_BIN_EXE_crmc")).parent().unwrap();
    let out = Command::new("/bin/sh")
        .args(["-c", command])
        .current_dir("/")
        .env("PATH", programs)
        .output()
        .unwrap();
    assert!(out.status.success(), "{command}: {out:?}");
    assert!(dir.0.join("state/session.json").exists());
}

#[test]
fn a_proposal_that_needs_a_sign_in_leaves_no_file_behind() {
    let fake = Fake::start();
    let dir = Dir::new("plan-signin");
    configure(&dir.0, &fake.url, &provider(&fake.url));
    let file = dir.0.join("plan.json");
    let plan = || {
        let out = crmc(&dir.0).args(["plan", "--out"]).arg(&file).output();
        let out = out.unwrap();
        (out.status.success(), String::from_utf8(out.stderr).unwrap())
    };
    let (ok, said) = plan();
    assert!(!ok && said.contains(&advice(&dir.0)), "{said}");
    assert!(!file.exists(), "it would be in the way of the next try");
    assert!(run(&dir.0, "sign-in").0);
    let (ok, said) = plan();
    assert!(ok, "{said}");
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(written.contains("Ann Example"), "{written}");
    // and never over a file that is there
    std::fs::write(&file, "kept").unwrap();
    let (ok, said) = plan();
    assert!(!ok && said.contains("could not be written"), "{said}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "kept");
}

#[test]
fn a_session_serves_only_its_own_server_and_passwords_stay() {
    let (fake, other) = (Fake::start(), Fake::start());
    let dir = Dir::new("signin-server");
    configure(&dir.0, &fake.url, &provider(&fake.url));
    assert!(run(&dir.0, "sign-in").0);
    configure(&dir.0, &other.url, &provider(&fake.url));
    let (ok, said) = run(&dir.0, "books");
    assert!(!ok && said.contains("another server"), "{said}");

    std::fs::write(dir.0.join("password"), "pw\n").unwrap();
    let password = "user = \"someone@example.org\"\npassword = \"file:password\"";
    configure(&dir.0, &other.url, password);
    let (ok, said) = run(&dir.0, "books");
    assert!(ok, "{said}");
    configure(
        &dir.0,
        &other.url,
        &format!("{password}\n{}", provider(&fake.url)),
    );
    let (ok, said) = run(&dir.0, "books");
    assert!(!ok && said.contains("not both"), "{said}");
}

#[test]
fn sign_out_leaves_the_session_of_another_client() {
    let fake = Fake::start();
    let dir = Dir::new("not-mine");
    configure(&dir.0, &fake.url, &provider(&fake.url));
    assert!(run(&dir.0, "sign-in").0);
    let other = provider(&fake.url).replace("a-client", "another-client");
    configure(&dir.0, &fake.url, &other);
    let (ok, said) = run(&dir.0, "sign-out");
    assert!(!ok && said.contains("left as it is"), "{said}");
    assert!(dir.0.join("state/session.json").exists());
    assert_eq!(fake.state().revoked, 0);
}

/// A signed-in MCP server that has answered for the first person, so that it holds what it read.
fn holding(name: &str) -> (Fake, Dir, Mcp) {
    let fake = Fake::start();
    let dir = Dir::new(name);
    configure(&dir.0, &fake.url, &provider(&fake.url));
    assert!(run(&dir.0, "sign-in").0);
    let mut server = Mcp::start(&dir.0);
    // the joined cards first: what is held of them must not outlive the person either
    let (failed, said) = server.ask_with("card", json!({"who": "ann@example.org"}));
    assert!(!failed && said.contains("Ann Example"), "{said}");
    for tool in ["books", "people"] {
        let (failed, said) = server.ask(tool);
        assert!(!failed, "{said}");
    }
    let (_, said) = server.ask("people");
    assert!(said.contains("ann@example.org"), "{said}");
    (fake, dir, server)
}

/// Every way to what is held: an error each, with nothing of the first person. `card` is asked
/// first: the other questions would read anew and so hide cards that stayed joined.
fn nothing_of_the_first(server: &mut Mcp) {
    for (tool, arguments) in [
        ("card", json!({"who": "ann@example.org"})),
        ("people", json!({})),
        (
            "person",
            json!({"who": "ann@example.org", "subjects": true}),
        ),
        ("books", json!({})),
        ("suggestions", json!({})),
    ] {
        let (failed, said) = server.ask_with(tool, arguments);
        assert!(
            failed && !said.contains("Ann Example") && !said.contains("ann@"),
            "{tool}: {said}"
        );
    }
}

/// The second person is answered with their own account and nothing of the first.
fn the_second(server: &mut Mcp) {
    for (tool, arguments) in [
        ("card", json!({"who": "bo@example.org"})),
        ("people", json!({})),
        ("person", json!({"who": "bo@example.org", "subjects": true})),
    ] {
        let (failed, said) = server.ask_with(tool, arguments);
        assert!(
            !failed && said.contains("bo@") && !said.contains("Ann") && !said.contains("ann@"),
            "{tool}: {said}"
        );
    }
}

#[test]
fn nothing_held_is_answered_once_another_person_has_signed_in() {
    let (fake, dir, mut server) = holding("replaced");
    fake.state().person = OTHER;
    assert!(run(&dir.0, "sign-in").0);
    nothing_of_the_first(&mut server);

    let (fake, dir, mut server) = holding("signed-out-between");
    assert!(run(&dir.0, "sign-out").0);
    nothing_of_the_first(&mut server);
    fake.state().person = OTHER;
    assert!(run(&dir.0, "sign-in").0);
    the_second(&mut server);

    let (fake, _dir, mut server) = holding("ended-between");
    fake.state().accepted.clear();
    fake.state().ended = true;
    nothing_of_the_first(&mut server);
}

#[test]
fn a_later_source_is_asked_when_an_earlier_one_fails() {
    let (fake, other) = (Fake::start(), Fake::start());
    let dir = Dir::new("later-source");
    std::fs::write(dir.0.join("password"), "pw\n").unwrap();
    let config = format!(
        "[[source]]\nkind = \"jmap\"\nname = \"first\"\nurl = \"{}\"\naccounts = [\"someone@example.org\"]\nuser = \"someone@example.org\"\npassword = \"file:password\"\n\
         [[source]]\nkind = \"jmap\"\nname = \"live\"\nurl = \"{}\"\naccounts = [\"someone@example.org\"]\n{}\n",
        other.url,
        fake.url,
        provider(&fake.url)
    );
    std::fs::write(dir.0.join("crmc.toml"), config).unwrap();
    let out = crmc(&dir.0)
        .args(["sign-in", "--source", "live"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let mut server = Mcp::start(&dir.0);
    let (failed, said) = server.ask("people");
    assert!(!failed && said.contains("ann@example.org"), "{said}");

    other.state().down = true;
    assert!(run(&dir.0, "sign-out").0);
    let (failed, said) = server.ask("people");
    assert!(
        failed && said.contains(&advice(&dir.0)) && !said.contains("ann@"),
        "{said}"
    );
    // it was asked, so it has forgotten the ended session and takes up the next one
    other.state().down = false;
    fake.state().person = OTHER;
    let out = crmc(&dir.0)
        .args(["sign-in", "--source", "live"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let (failed, said) = server.ask("people");
    assert!(
        !failed && said.contains("bo@") && !said.contains("ann@"),
        "{said}"
    );
}

#[test]
fn a_refused_token_is_renewed_once_for_a_question() {
    let (fake, _dir, mut server) = holding("renewed-once");
    fake.state().refuses = true;
    // each question anew gets its one renewal
    for (tool, arguments) in [
        ("people", json!({})),
        ("books", json!({})),
        ("card", json!({"who": "ann@example.org"})),
        ("check", json!({})),
        ("check", json!({})),
    ] {
        let before = fake.state().asked;
        let (_, said) = server.ask_with(tool, arguments);
        assert!(said.contains("401"), "{tool}: {said}");
        assert_eq!(fake.state().asked, before + 1, "{tool}");
    }
    // tokens this short are renewed for every use: a refusal adds one renewal, and what it gave is
    // what is used
    fake.state().refuses = false;
    fake.state().lifetime = 30;
    fake.state().accepted.clear();
    assert!(!server.ask("people").0);
    fake.state().refuses = true;
    for tool in ["people", "books"] {
        let before = fake.state().asked;
        assert!(server.ask(tool).0);
        assert_eq!(fake.state().asked, before + 2, "{tool}");
    }
}

#[test]
fn a_session_ended_at_a_renewal_is_forgotten() {
    for tool in ["people", "books"] {
        let (fake, dir, mut server) = holding(&format!("ended-{tool}"));
        fake.state().accepted.clear();
        fake.state().ended = true;
        let (failed, said) = server.ask(tool);
        assert!(failed && said.contains(&advice(&dir.0)), "{said}");
        fake.state().ended = false;
        fake.state().person = OTHER;
        assert!(run(&dir.0, "sign-in").0);
        let (failed, said) = server.ask(tool);
        assert!(!failed, "{said}");
    }
}

#[test]
fn a_token_refused_for_the_subjects_is_renewed_once() {
    let (fake, _dir, mut server) = holding("subjects");
    let subjects = json!({"who": "ann@example.org", "subjects": true});
    fake.state().ends_at_subjects = true;
    let before = fake.state().asked;
    let (failed, said) = server.ask_with("person", subjects.clone());
    assert!(!failed && said.contains("to Ann Example"), "{said}");
    assert_eq!(fake.state().asked, before + 1);
    // refused again with the new token: one renewal, then the error
    fake.state().refuses_subjects = true;
    let before = fake.state().asked;
    let (failed, said) = server.ask_with("person", subjects);
    assert!(failed && said.contains("401"), "{said}");
    assert_eq!(fake.state().asked, before + 1);
}

#[test]
fn books_are_asked_with_the_login_of_this_question() {
    let (fake, dir, mut server) = holding("stale-client");
    // another program has renewed meanwhile
    fake.state().accepted.clear();
    assert!(run(&dir.0, "books").0);
    fake.state().rejected = 0;
    let (failed, said) = server.ask("books");
    assert!(!failed, "{said}");
    assert_eq!(fake.state().rejected, 0, "no client with an old token");
}

#[test]
fn two_sources_of_one_session_file_renew_once_in_a_question() {
    let fake = Fake::start();
    fake.state().distinct = true;
    let dir = Dir::new("one-session");
    let source = |name: &str| {
        format!(
            "[[source]]\nkind = \"jmap\"\nname = \"{name}\"\nurl = \"{}\"\naccounts = [\"someone@example.org\"]\n{}\n",
            fake.url,
            provider(&fake.url)
        )
    };
    let config = source("one") + &source("two");
    std::fs::write(dir.0.join("crmc.toml"), config).unwrap();
    let out = crmc(&dir.0).args(["sign-in", "--source=one"]).output();
    assert!(out.unwrap().status.success());
    let mut server = Mcp::start(&dir.0);
    assert!(!server.ask("people").0);

    // the token ends between what the first source reads and its subjects: the second takes the
    // token the first has renewed
    fake.state().ends_at_subjects = true;
    let before = fake.state().asked;
    let subjects = json!({"who": "ann@example.org", "subjects": true});
    let (failed, said) = server.ask_with("person", subjects);
    assert!(!failed, "{said}");
    assert_eq!(said.matches("to Ann Example").count(), 2, "{said}");
    assert_eq!(fake.state().asked, before + 1);

    // and where every token is refused, one renewal serves both
    fake.state().refuses = true;
    for tool in ["people", "books", "check"] {
        let before = fake.state().asked;
        let (_, said) = server.ask(tool);
        assert!(said.contains("401"), "{tool}: {said}");
        assert_eq!(fake.state().asked, before + 1, "{tool}");
    }
}
