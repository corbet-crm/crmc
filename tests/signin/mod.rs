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
    /// Counts the tokens given: the newest access and refresh token carry this number.
    serial: u32,
    /// The access token the mail server takes; empty when it has ended it.
    accepted: String,
    /// The provider no longer renews.
    ended: bool,
    /// How often the token endpoint was asked.
    asked: u32,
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
        "/device" => (
            200,
            json!({"device_code": "d", "user_code": "ABCD-EFGH",
                   "verification_uri": format!("{base}/verify"), "expires_in": 60, "interval": 1}),
        ),
        "/token" => {
            state.asked += 1;
            if state.ended {
                return (400, json!({"error": "invalid_grant"}));
            }
            state.serial += 1;
            state.accepted = format!("access-{}", state.serial);
            (
                200,
                json!({"access_token": state.accepted, "token_type": "Bearer", "expires_in": 3600,
                       "refresh_token": format!("refresh-{}", state.serial)}),
            )
        }
        "/revoke" => (200, json!({})),
        _ => {
            let bearer = !state.accepted.is_empty() && auth == format!("Bearer {}", state.accepted);
            if !bearer && !auth.starts_with("Basic ") {
                return (401, json!({}));
            }
            if path == "/.well-known/jmap" {
                let session = json!({
                    "capabilities": {"urn:ietf:params:jmap:core": {}, "urn:ietf:params:jmap:contacts": {}},
                    "accounts": {"a": {"name": "someone@example.org", "isPersonal": true,
                        "isReadOnly": false,
                        "accountCapabilities": {"urn:ietf:params:jmap:contacts": {}}}},
                    "apiUrl": format!("{base}/api/"), "downloadUrl": format!("{base}/dl/"),
                    "uploadUrl": format!("{base}/up/"), "state": "s"});
                return (200, session);
            }
            let mut calls = serde_json::from_slice::<Value>(sent).unwrap();
            let answers: Vec<Value> = calls["methodCalls"]
                .take()
                .as_array()
                .unwrap()
                .iter()
                .map(|call| {
                    let name = call[0].as_str().unwrap();
                    json!([name, {"accountId": "a", "state": "s", "queryState": "s", "oldState": "s",
                        "newState": "s", "list": [], "ids": [], "notFound": [], "created": [],
                        "updated": [], "destroyed": [], "position": 0, "total": 0,
                        "hasMoreChanges": false, "canCalculateChanges": false}, call[2]])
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
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": tool, "arguments": {}}});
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
        assert!(failed && said.contains("run `crmc sign-in`"), "{said}");
    }
    assert_eq!(fake.state().asked, 0, "nothing starts a sign-in by itself");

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
    assert!(failed && said.contains("run `crmc sign-in`"), "{said}");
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
        assert!(failed && said.contains("run `crmc sign-in`"), "{said}");
    }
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
