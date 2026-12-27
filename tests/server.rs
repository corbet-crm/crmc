// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The jmap source on a throwaway Stalwart server with made-up mail, events and cards. Loopback only, its
//! own data folder. Without the programs named in the environment the test says so and passes:
//!
//! * `CRMC_TEST_STALWART`: the Stalwart server
//! * `CRMC_TEST_STALWART_CLI`: the Stalwart command line tool (sets the server up)

use cmll::{AccountId, Client, Login, Secret, Set};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const ADMIN_PASSWORD: &str = "throwaway-admin-pw";
const PASSWORD: &str = "account-pw-0123456";
const OWNER: &str = "one@example.test";

fn tools() -> Option<(PathBuf, PathBuf)> {
    let get = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_file())
    };
    let found = get("CRMC_TEST_STALWART").zip(get("CRMC_TEST_STALWART_CLI"));
    if found.is_none() {
        eprintln!("skipped: set CRMC_TEST_STALWART and CRMC_TEST_STALWART_CLI to run it");
    }
    found
}

/// A port below the ephemeral range that nothing holds, never given twice in this test process.
fn next_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let base = 20_000 + (std::process::id() % 400) as u16 * 25;
    loop {
        let port = base + NEXT.fetch_add(1, Ordering::SeqCst);
        assert!(port < 32_000, "no free port");
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

struct Server {
    child: Child,
    dir: PathBuf,
    url: String,
    /// Requests that went through the proxy.
    requests: Arc<AtomicUsize>,
    /// While set, every state a client asks changes from is turned into one the server never gave.
    forget: Arc<AtomicBool>,
}

/// Passes connections on, counting requests: the server advertises this address, so everything goes here.
fn proxy(listen: TcpListener, to: u16, requests: Arc<AtomicUsize>, forget: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        for client in listen.incoming() {
            let Ok(mut client) = client else { return };
            let Ok(mut server) = TcpStream::connect(("127.0.0.1", to)) else {
                continue;
            };
            let (mut back_from, mut back_to) =
                (server.try_clone().unwrap(), client.try_clone().unwrap());
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut back_from, &mut back_to);
                let _ = back_to.shutdown(std::net::Shutdown::Write);
            });
            let (requests, forget) = (requests.clone(), forget.clone());
            std::thread::spawn(move || {
                let mut buffer = vec![0; 1 << 20];
                loop {
                    let n = match client.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let chunk = &mut buffer[..n];
                    let line = b"HTTP/1.1\r\n";
                    requests.fetch_add(
                        chunk.windows(line.len()).filter(|w| w == line).count(),
                        Ordering::SeqCst,
                    );
                    if forget.load(Ordering::SeqCst) {
                        unknown_states(chunk);
                    }
                    if server.write_all(chunk).is_err() {
                        break;
                    }
                }
                let _ = server.shutdown(std::net::Shutdown::Write);
            });
        }
    });
}

/// Overwrites the value of every `sinceState`, keeping the length of the request.
fn unknown_states(chunk: &mut [u8]) {
    let key = b"\"sinceState\":\"";
    let mut at = 0;
    while let Some(found) = chunk[at..].windows(key.len()).position(|w| w == key) {
        at += found + key.len();
        while at < chunk.len() && chunk[at] != b'"' {
            chunk[at] = b'!';
            at += 1;
        }
    }
}

/// Waits until this child answers on its port; a child that ended is a failure, not a slow start.
fn wait_for(child: &mut Child, port: u16, log: &Path) {
    let end = Instant::now() + Duration::from_secs(90);
    while Instant::now() < end && child.try_wait().unwrap().is_none() {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let tail = std::fs::read_to_string(log).unwrap_or_default();
    panic!(
        "the server did not come up: {}",
        &tail[tail.len().saturating_sub(1500)..]
    );
}

impl Server {
    fn start(stalwart: &Path, cli: &Path) -> Server {
        let (setup, port, front) = (next_port(), next_port(), next_port());
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("stalwart-{}-{port}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("server.log");
        let config = dir.join("config.json");
        std::fs::write(
            &config,
            json!({"@type": "Sqlite", "path": dir.join("db.sqlite")}).to_string(),
        )
        .unwrap();
        let spawn = |extra: &[(&str, String)]| -> Child {
            let out = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log)
                .unwrap();
            let mut cmd = Command::new(stalwart);
            cmd.arg(format!("--config={}", config.display()))
                .env("STALWART_RECOVERY_ADMIN", format!("admin:{ADMIN_PASSWORD}"))
                .env("HOME", &dir)
                .env("XDG_CACHE_HOME", dir.join("cache"))
                .env("XDG_CONFIG_HOME", dir.join("config"))
                .stdin(Stdio::null())
                .stdout(out.try_clone().unwrap())
                .stderr(out);
            for (k, v) in extra {
                cmd.env(k, v);
            }
            cmd.spawn().unwrap()
        };
        // the first start, in recovery mode, takes the settings before a listener exists
        let mut first = spawn(&[
            ("STALWART_RECOVERY_MODE", "true".into()),
            ("STALWART_RECOVERY_MODE_PORT", setup.to_string()),
        ]);
        wait_for(&mut first, setup, &log);
        let object = |object: &str, key: &str, value: Value| {
            json!({"@type": "create", "object": object, "value": {key: value}}).to_string() + "\n"
        };
        let plan = object("Domain", "dom", json!({"name": "example.test"}))
            + &object(
                "NetworkListener",
                "http1",
                json!({"name": "http", "protocol": "http",
                      "bind": {format!("127.0.0.1:{port}"): true}, "implicitTls": false}),
            )
            + &object(
                "Account",
                "one",
                json!({"@type": "User", "name": "one", "domainId": "#dom",
                      "credentials": {"0": {"@type": "Password", "secret": PASSWORD}}}),
            );
        std::fs::write(dir.join("plan.ndjson"), plan).unwrap();
        let out = Command::new(cli)
            .args(["apply", "--file"])
            .arg(dir.join("plan.ndjson"))
            .env("STALWART_URL", format!("http://127.0.0.1:{setup}"))
            .env("STALWART_USER", "admin")
            .env("STALWART_PASSWORD", ADMIN_PASSWORD)
            .env("HOME", &dir)
            .env("XDG_CACHE_HOME", dir.join("cache"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .output()
            .unwrap();
        first.kill().unwrap();
        first.wait().unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        let url = format!("http://127.0.0.1:{front}");
        let (requests, forget) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let listen = TcpListener::bind(("127.0.0.1", front)).unwrap();
        proxy(listen, port, requests.clone(), forget.clone());
        let mut child = spawn(&[("STALWART_PUBLIC_URL", url.clone())]);
        wait_for(&mut child, port, &log);
        Server {
            child,
            dir,
            url,
            requests,
            forget,
        }
    }

    fn owner(&self) -> Account {
        let login = Login::basic(&self.url, OWNER, Secret::new(PASSWORD));
        let client = Client::connect(&login).unwrap();
        let id = client.account(OWNER).unwrap();
        Account { client, id }
    }

    /// Writes `crmc.toml` and the password it names.
    fn configure(&self) {
        std::fs::write(self.dir.join("password"), format!("{PASSWORD}\n")).unwrap();
        let config = format!(
            "[rules]\nown = [\"{OWNER}\"]\n[[source]]\nname = \"server\"\nkind = \"jmap\"\nurl = \"{}\"\nuser = \"{OWNER}\"\npassword = \"file:password\"\naccounts = [\"{OWNER}\"]\n",
            self.url
        );
        std::fs::write(self.dir.join("crmc.toml"), config).unwrap();
    }

    fn crmc(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_crmc"));
        command
            .args(["--config", "crmc.toml", "--now", "2026-06-01"])
            .current_dir(&self.dir);
        command
    }

    fn run(&self, args: &[&str]) -> Value {
        let out = self.crmc().arg("--json").args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // kept after a failure, for its log
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

struct Account {
    client: Client,
    id: AccountId,
}

impl Account {
    fn create(&self, object: &str, items: Vec<Value>) {
        let mut change = Set::default();
        for (i, item) in items.into_iter().enumerate() {
            change.create.insert(format!("c{i:03}"), item);
        }
        let answer = self.client.set(&self.id, object, change).unwrap();
        assert!(answer.complete(), "{object}: {answer:?}");
    }

    fn first(&self, object: &str) -> String {
        self.client.get_all(&self.id, object, &["id"]).unwrap().list[0]["id"]
            .as_str()
            .unwrap()
            .into()
    }

    /// The state of everything crmc reads, and the number of objects.
    fn states(&self) -> Vec<(String, usize)> {
        [
            "Mailbox",
            "Email",
            "Calendar",
            "CalendarEvent",
            "AddressBook",
            "ContactCard",
        ]
        .iter()
        .map(|object| {
            let state = self
                .client
                .get(&self.id, object, &[], &["id"])
                .unwrap()
                .state;
            let count = self
                .client
                .ids(&self.id, object, Value::Null, Value::Null)
                .map_or(0, |i| i.len());
            (state, count)
        })
        .collect()
    }

    fn fill(&self) {
        let folders = cmll::mail::folders(&self.client, &self.id).unwrap();
        let folder = |role: &str| {
            folders
                .by_role(role)
                .unwrap_or_else(|| panic!("no {role} folder"))
                .id
                .clone()
        };
        let (inbox, sent, drafts, junk) = (
            folder("inbox"),
            folder("sent"),
            folder("drafts"),
            folder("junk"),
        );
        let person = |name: &str, email: &str| json!([{"name": name, "email": email}]);
        let owner = || person("The Owner", OWNER);
        let mail = |folder: &str, date: &str, from: Value, to: Value, subject: &str| {
            json!({"mailboxIds": {folder: true}, "receivedAt": date, "from": from, "to": to, "subject": subject,
                   "bodyValues": {"b": {"value": "made up"}}, "textBody": [{"partId": "b", "type": "text/plain"}]})
        };
        let ann = || person("Ann Example", "ann@roofing.example.com");
        let mut bulk = mail(&inbox, "2025-12-01T10:00:00Z", ann(), owner(), "Newsletter");
        bulk["header:List-Id:asText"] = json!("<news.roofing.example.com>");
        let mut draft = mail(
            &drafts,
            "2025-12-02T10:00:00Z",
            owner(),
            person("Dee", "dee@example.net"),
            "Unsent",
        );
        draft["keywords"] = json!({"$draft": true});
        self.create(
            "Email",
            vec![
                mail(
                    &sent,
                    "2024-02-01T10:00:00Z",
                    owner(),
                    ann(),
                    "Offer for the roof",
                ),
                mail(
                    &inbox,
                    "2024-02-03T10:00:00Z",
                    ann(),
                    owner(),
                    "Re: Offer for the roof",
                ),
                mail(
                    &inbox,
                    "2025-05-05T10:00:00Z",
                    person("Ann Example", "ann@example.org"),
                    owner(),
                    "From home",
                ),
                mail(
                    &inbox,
                    "2025-06-01T10:00:00Z",
                    person("Stranger", "stranger@example.net"),
                    owner(),
                    "Hello",
                ),
                mail(&junk, "2025-06-02T10:00:00Z", ann(), owner(), "Junk"),
                bulk,
                draft,
            ],
        );

        let calendar = self.first("Calendar");
        let event = |uid: &str, start: &str, title: &str, guest: &str, name: &str, answer: &str| {
            json!({"@type": "Event", "calendarIds": {calendar.clone(): true}, "uid": uid, "title": title,
                   "start": start, "timeZone": "Europe/Zurich", "duration": "PT1H",
                   "organizerCalendarAddress": format!("mailto:{OWNER}"),
                   "participants": {
                       "o": {"@type": "Participant", "calendarAddress": format!("mailto:{OWNER}"),
                             "roles": {"owner": true}, "participationStatus": "accepted"},
                       "g": {"@type": "Participant", "name": name, "calendarAddress": format!("mailto:{guest}"),
                             "roles": {"attendee": true}, "participationStatus": answer}}})
        };
        let mut weekly = event(
            "weekly@example.test",
            "2024-03-04T10:00:00",
            "Weekly",
            "bo@example.net",
            "Bo Berg",
            "accepted",
        );
        weekly["recurrenceRule"] =
            json!({"@type": "RecurrenceRule", "frequency": "weekly", "count": 120});
        let mut cancelled = event(
            "off@example.test",
            "2025-02-01T10:00:00",
            "Off",
            "cy@example.net",
            "Cy",
            "accepted",
        );
        cancelled["status"] = json!("cancelled");
        // a stranger's invitation the owner never answered
        let mut invitation = event(
            "asked@example.test",
            "2025-02-03T10:00:00",
            "Come along",
            OWNER,
            "The Owner",
            "needs-action",
        );
        invitation["organizerCalendarAddress"] = json!("mailto:fred@example.net");
        invitation["participants"]["o"] = json!({"@type": "Participant", "name": "Fred",
            "calendarAddress": "mailto:fred@example.net", "roles": {"owner": true}});
        // one that carries no answer of the owner at all
        let mut silent = invitation.clone();
        silent["uid"] = json!("silent@example.test");
        silent["start"] = json!("2025-02-05T10:00:00");
        silent["organizerCalendarAddress"] = json!("mailto:gil@example.net");
        silent["participants"] = json!({
            "o": {"@type": "Participant", "calendarAddress": format!("mailto:{OWNER}"), "roles": {"attendee": true}},
            "g": {"@type": "Participant", "name": "Gil", "calendarAddress": "mailto:gil@example.net",
                  "roles": {"owner": true}}});
        // a meeting of the owner with nothing but a room, a projector and a list
        let mut things = event(
            "room@example.test",
            "2025-02-04T10:00:00",
            "Alone",
            "room@example.net",
            "Blue Room",
            "accepted",
        );
        things["participants"]["g"]["kind"] = json!("location");
        for (key, kind) in [("p", "resource"), ("l", "group")] {
            things["participants"][key] = json!({"@type": "Participant", "name": kind, "kind": kind,
                "calendarAddress": format!("mailto:{key}@example.net"), "roles": {"attendee": true}});
        }
        self.create(
            "CalendarEvent",
            vec![
                weekly,
                cancelled,
                invitation,
                silent,
                things,
                event(
                    "no@example.test",
                    "2025-02-02T10:00:00",
                    "Declined",
                    "di@example.net",
                    "Di",
                    "declined",
                ),
                event(
                    "once@example.test",
                    "2025-03-01T10:00:00",
                    "Site visit",
                    "ann@roofing.example.com",
                    "Ann",
                    "accepted",
                ),
                event(
                    "later@example.test",
                    "2027-01-01T10:00:00",
                    "Planned",
                    "ed@example.net",
                    "Ed",
                    "accepted",
                ),
            ],
        );

        let book = self.first("AddressBook");
        self.create("ContactCard", vec![json!({
            "@type": "Card", "version": "1.0", "addressBookIds": {book: true}, "uid": "urn:uuid:00000000-0000-4000-8000-000000000001",
            "name": {"full": "Ann Example"},
            "emails": {"a": {"address": "ann@roofing.example.com"}, "b": {"address": "ann@example.org"}},
            "phones": {"a": {"number": "+41 00 000 00 00"}},
            "organizations": {"a": {"name": "Example Roofing"}}})]);
    }
}

#[test]
fn a_server_is_read_and_left_as_it_was() {
    let Some((stalwart, cli)) = tools() else {
        return;
    };
    let server = Server::start(&stalwart, &cli);
    let account = server.owner();
    account.fill();
    server.configure();
    let password = server.dir.join("password");
    let run = |args: &[&str]| server.run(args);
    let before = account.states();

    let check = run(&["check"]);
    assert_eq!(check["ok"], true, "{check}");
    // seven mails, without the draft and the junk
    assert_eq!(check["sources"][0]["messages"], 5, "{check}");
    assert_eq!(check["sources"][0]["cards"], 1);
    assert_eq!(check["left_out"]["list"], 0, "{check}");

    let people = run(&["people", "--sort", "name"]);
    let names: Vec<&str> = people["people"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Ann Example", "Bo Berg"], "{people}");
    let ann = &people["people"][0];
    assert_eq!(
        (&ann["sent"], &ann["received"], &ann["meetings"]),
        (&json!(1), &json!(2), &json!(1)),
        "{ann}"
    );
    assert_eq!(ann["organisation_name"], "Example Roofing");
    assert!(ann["last"].as_str().unwrap().starts_with("2025-05-05T"));
    // 120 weeks from March 2024, of which those up to the day asked about
    let bo = &people["people"][1];
    assert!(
        bo["first"].as_str().unwrap().starts_with("2024-03-04T"),
        "{bo}"
    );
    assert_eq!(bo["meetings"], 117, "{bo}");
    assert!(
        bo["last"].as_str().unwrap().starts_with("2026-05-25T"),
        "{bo}"
    );

    let person = run(&["person", "Ann Example", "--subjects"]);
    let subjects: Vec<&str> = person["person"]["timeline"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["subject"].as_str())
        .collect();
    assert_eq!(
        subjects,
        [
            "From home",
            "Site visit",
            "Re: Offer for the roof",
            "Offer for the roof"
        ]
    );
    assert_eq!(person["person"]["addresses"].as_array().unwrap().len(), 2);
    assert_eq!(person["person"]["phones"][0], "+41 00 000 00 00");
    let repeated = run(&["person", "bo@example.net", "--subjects"]);
    assert_eq!(repeated["person"]["timeline"][0]["subject"], "Weekly");
    let orgs = run(&["orgs"]);
    assert_eq!(orgs["organisations"][1]["domain"], "example.org", "{orgs}");
    assert_eq!(orgs["organisations"][1]["name"], "Example Roofing");
    run(&["duplicates"]);

    assert_eq!(account.states(), before, "reading changes nothing");

    std::fs::write(&password, "wrong-password\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_crmc"))
        .args(["--config", "crmc.toml", "people"])
        .current_dir(&server.dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        !error.contains("wrong-password") && !error.contains("example.test"),
        "{error}"
    );
}

/// A running `crmc mcp`.
struct Mcp {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    asked: u32,
}

impl Mcp {
    fn start(server: &Server) -> Mcp {
        let mut child = server
            .crmc()
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Mcp {
            child,
            input,
            output,
            asked: 0,
        }
    }

    fn ask(&mut self, tool: &str, arguments: Value) -> Value {
        self.asked += 1;
        let request = json!({"jsonrpc": "2.0", "id": self.asked, "method": "tools/call",
                             "params": {"name": tool, "arguments": arguments}});
        writeln!(self.input, "{request}").unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap();
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(answer["result"]["isError"], false, "{text}");
        serde_json::from_str(text).unwrap()
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The long-running answers and those of a fresh process.
fn same(mcp: &mut Mcp, server: &Server, after: &str) -> Value {
    let people = mcp.ask("people", json!({"sort": "name"}));
    assert_eq!(
        people,
        server.run(&["people", "--sort", "name"]),
        "after {after}"
    );
    for person in people["people"].as_array().unwrap() {
        let who = person["address"].as_str().unwrap();
        assert_eq!(
            mcp.ask("person", json!({"who": who, "subjects": true})),
            server.run(&["person", who, "--subjects"]),
            "after {after}"
        );
    }
    assert_eq!(
        mcp.ask("orgs", json!({})),
        server.run(&["orgs"]),
        "after {after}"
    );
    people
}

fn counts(people: &Value, name: &str) -> (u64, u64, u64) {
    let p = people["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == name);
    let n = |key: &str| p.map_or(0, |p| p[key].as_u64().unwrap());
    (n("sent"), n("received"), n("meetings"))
}

impl Account {
    fn ids(&self, object: &str) -> Vec<String> {
        self.client
            .ids(&self.id, object, Value::Null, Value::Null)
            .unwrap()
    }

    /// The id of the one object whose property is this.
    fn find(&self, object: &str, property: &str, value: &str) -> String {
        let got = self
            .client
            .get(&self.id, object, &self.ids(object), &["id", property])
            .unwrap();
        let mut found = got.list.iter().filter(|o| o[property] == value);
        let id = found.next().unwrap()["id"].as_str().unwrap().to_owned();
        assert!(found.next().is_none(), "two have {value}");
        id
    }

    fn update(&self, object: &str, id: &str, patch: Value) {
        let mut change = Set::default();
        change.update.insert(id.into(), patch);
        let answer = self.client.set(&self.id, object, change).unwrap();
        assert!(answer.complete(), "{object}: {answer:?}");
    }

    fn destroy(&self, object: &str, id: &str) {
        let mut change = Set::default();
        change.destroy.push(id.into());
        let answer = self.client.set(&self.id, object, change).unwrap();
        assert!(answer.complete(), "{object}: {answer:?}");
    }
}

#[test]
fn a_running_server_follows_the_changes() {
    let Some((stalwart, cli)) = tools() else {
        return;
    };
    let server = Server::start(&stalwart, &cli);
    let account = server.owner();
    account.fill();
    server.configure();
    let folders = cmll::mail::folders(&account.client, &account.id).unwrap();
    let folder = |role: &str| folders.by_role(role).unwrap().id.clone();
    let into = |role: &str| json!({"mailboxIds": {folder(role): true}});

    let mut mcp = Mcp::start(&server);
    let first = same(&mut mcp, &server, "the start");
    assert_eq!(counts(&first, "Ann Example"), (1, 2, 1));
    let unchanged = |mcp: &mut Mcp| {
        let before = server.requests.load(Ordering::SeqCst);
        mcp.ask("people", json!({}));
        server.requests.load(Ordering::SeqCst) - before
    };
    assert_eq!(
        unchanged(&mut mcp),
        1,
        "one request for an account where nothing changed"
    );

    let ann = json!({"name": "Ann Example", "email": "ann@roofing.example.com"});
    let owner = json!([{"name": "The Owner", "email": OWNER}]);
    account.create("Email", vec![json!({
        "mailboxIds": {folder("sent"): true}, "receivedAt": "2026-03-01T10:00:00Z", "from": owner,
        "to": [ann, {"name": "Gus", "email": "gus@example.net"}], "subject": "Added",
        "bodyValues": {"b": {"value": "made up"}}, "textBody": [{"partId": "b", "type": "text/plain"}]})]);
    let added = same(&mut mcp, &server, "a new message");
    assert_eq!(counts(&added, "Ann Example"), (2, 2, 1));
    assert_eq!(counts(&added, "Gus"), (1, 0, 0));
    assert_eq!(unchanged(&mut mcp), 1, "the change is taken in once");

    let reply = account.find("Email", "subject", "Re: Offer for the roof");
    let offer = account.find("Email", "subject", "Offer for the roof");
    account.update("Email", &reply, into("trash"));
    account.update("Email", &offer, into("junk"));
    let moved = same(&mut mcp, &server, "moves into trash and junk");
    assert_eq!(counts(&moved, "Ann Example"), (1, 1, 1));

    account.update("Email", &reply, into("inbox"));
    let junk = account.find("Email", "subject", "Junk");
    account.update("Email", &junk, into("inbox"));
    let back = same(&mut mcp, &server, "moves out again");
    assert_eq!(counts(&back, "Ann Example"), (1, 3, 1));

    account.destroy("Email", &account.find("Email", "subject", "Added"));
    let gone = same(&mut mcp, &server, "a deletion");
    assert_eq!(counts(&gone, "Gus"), (0, 0, 0));
    assert_eq!(counts(&gone, "Ann Example"), (0, 3, 1));
    // the sent offer comes back from junk
    account.update("Email", &offer, into("sent"));

    let card = account.first("ContactCard");
    account.update(
        "ContactCard",
        &card,
        json!({"name": {"full": "Ann Renamed"}}),
    );
    let renamed = same(&mut mcp, &server, "a changed card");
    assert_eq!(counts(&renamed, "Ann Renamed"), (1, 3, 1));

    let visit = account.find("CalendarEvent", "uid", "once@example.test");
    account.update("CalendarEvent", &visit, json!({"status": "cancelled"}));
    let cancelled = same(&mut mcp, &server, "a cancelled event");
    assert_eq!(counts(&cancelled, "Ann Renamed"), (1, 3, 0));

    account.destroy("ContactCard", &card);
    let weekly = account.find("CalendarEvent", "uid", "weekly@example.test");
    account.destroy("CalendarEvent", &weekly);
    let less = same(&mut mcp, &server, "a deleted card and series");
    assert_eq!(counts(&less, "Bo Berg"), (0, 0, 0));
    assert_eq!(unchanged(&mut mcp), 1);

    // a server that cannot say what changed: everything is read again
    account.update("Email", &reply, into("trash"));
    server.forget.store(true, Ordering::SeqCst);
    let before = server.requests.load(Ordering::SeqCst);
    let again = mcp.ask("people", json!({"sort": "name"}));
    server.forget.store(false, Ordering::SeqCst);
    let requests = server.requests.load(Ordering::SeqCst) - before;
    assert!(requests > 8, "read again as a whole: {requests} requests");
    assert_eq!(again, server.run(&["people", "--sort", "name"]));
}

/// `books`, `card` and `plan` over the two ways to a server's address books, which hold the same cards.
#[test]
fn address_books_are_read_by_jmap_and_carddav_and_joined() {
    let Some((stalwart, cli)) = tools() else {
        return;
    };
    let server = Server::start(&stalwart, &cli);
    let account = server.owner();
    let book = account.first("AddressBook");
    account.create("AddressBook", vec![json!({"name": "Second"})]);
    let other = account
        .ids("AddressBook")
        .into_iter()
        .find(|id| *id != book)
        .unwrap();
    let card = |book: &str, uid: &str, name: &str, mail: &str, phone: &str| {
        json!({"@type": "Card", "version": "1.0", "uid": uid, "addressBookIds": {book: true},
               "name": {"full": name}, "emails": {"e1": {"address": mail}},
               "phones": {"p1": {"number": phone}}})
    };
    account.create(
        "ContactCard",
        vec![
            card(
                &book,
                "urn:uuid:00000000-0000-4000-8000-000000000001",
                "Dana Example",
                "dana@example.net",
                "+41 44 000 00 01",
            ),
            card(
                &book,
                "plain-2",
                "Kim Muster",
                "kim@example.net",
                "+41 44 000 00 02",
            ),
            card(
                &other,
                "plain-3",
                "Kim Muster",
                "kim@example.net",
                "+41 44 000 00 03",
            ),
        ],
    );
    std::fs::write(server.dir.join("password"), format!("{PASSWORD}\n")).unwrap();
    let configure = |jmap: &str, dav: &str| {
        let login = format!(
            "url = \"{}\"\nuser = \"{OWNER}\"\npassword = \"file:password\"\n",
            server.url
        );
        std::fs::write(
            server.dir.join("crmc.toml"),
            format!(
                "[[source]]\nname = \"{jmap}\"\nkind = \"jmap\"\n{login}accounts = [\"{OWNER}\"]\n[[source]]\nname = \"{dav}\"\nkind = \"carddav\"\n{login}"
            ),
        )
        .unwrap();
    };
    configure("server", "dav");
    let before = account.states();

    let books = server.run(&["books"]);
    assert_eq!(books["total_cards"], 6, "{books}");
    let kinds: Vec<&str> = books["books"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["jmap", "carddav", "carddav"], "{books}");

    let dana = server.run(&["card", "dana@example.net"]);
    assert_eq!(dana["id"], "00000000-0000-4000-8000-000000000001", "{dana}");
    assert_eq!(dana["books"].as_array().unwrap().len(), 2, "{dana}");
    let kim = server.run(&["card", "+41440000003"]);
    assert_eq!(kim["answer"], "card", "{kim}");
    assert_eq!(server.run(&["card", "kim muster"])["id"], kim["id"]);
    let plan = server.run(&["plan", "--out", "proposal.json"]);
    assert_eq!(plan["counts"]["cards"], 6, "{plan}");
    assert_eq!(plan["counts"]["people"], 2, "{plan}");
    assert!(server.dir.join("proposal.json").is_file());
    // the names in the configuration are no part of an id
    configure("renamed", "also-renamed");
    assert_eq!(server.run(&["card", "+41440000003"])["id"], kim["id"]);
    assert_eq!(account.states(), before, "reading changed the server");

    // a running server keeps what it read and notices a change on either way
    let mut mcp = Mcp::start(&server);
    let asked = mcp.ask("card", json!({"who": "+41440000003"}));
    assert_eq!(asked["id"], kim["id"], "{asked}");
    let requests = server.requests.load(Ordering::SeqCst);
    mcp.ask("card", json!({"who": "+41440000001"}));
    let again = server.requests.load(Ordering::SeqCst) - requests;
    assert!(again <= 8, "{again} requests to see that nothing changed");
    account.create(
        "ContactCard",
        vec![card(
            &other,
            "plain-4",
            "New Person",
            "new@example.net",
            "+41 44 000 00 04",
        )],
    );
    assert_eq!(mcp.ask("books", json!({}))["total_cards"], 8);
    let new = mcp.ask("card", json!({"who": "+41440000004"}));
    assert_eq!(new["books"].as_array().unwrap().len(), 2, "{new}");
}

#[test]
fn series_are_expanded_here_and_floating_times_read_in_the_zone() {
    let Some((stalwart, cli)) = tools() else {
        return;
    };
    let server = Server::start(&stalwart, &cli);
    let account = server.owner();
    let calendar = account.first("Calendar");
    let event = |uid: &str, start: &str, guest: &str| {
        json!({"@type": "Event", "calendarIds": {calendar.clone(): true}, "uid": uid, "title": uid,
               "start": start, "duration": "PT1H",
               "organizerCalendarAddress": format!("mailto:{OWNER}"),
               "participants": {
                   "o": {"@type": "Participant", "calendarAddress": format!("mailto:{OWNER}"),
                         "roles": {"owner": true}, "participationStatus": "accepted"},
                   "g": {"@type": "Participant", "calendarAddress": format!("mailto:{guest}"),
                         "roles": {"attendee": true}, "participationStatus": "accepted"}}})
    };
    // 13,000 past dates: a server's own expansion leaves such a series out
    let mut daily = event("daily", "1990-01-01T10:00:00", "old@example.net");
    daily["timeZone"] = json!("Europe/Zurich");
    daily["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "daily"});
    // half past midnight in Auckland is the day before in UTC
    let floating = event("floating", "2025-03-01T00:30:00", "far@example.net");
    let mut hourly = event("hourly", "2025-01-01T10:00:00", "never@example.net");
    hourly["recurrenceRule"] =
        json!({"@type": "RecurrenceRule", "frequency": "hourly", "count": 3});
    account.create("CalendarEvent", vec![daily, floating, hourly]);
    server.configure();
    let config = std::fs::read_to_string(server.dir.join("crmc.toml")).unwrap();
    std::fs::write(
        server.dir.join("crmc.toml"),
        format!("zone = \"Pacific/Auckland\"\n{config}"),
    )
    .unwrap();
    let before = account.states();

    let old = server.run(&["person", "old@example.net"]);
    let person = &old["person"];
    assert!(
        person["first"].as_str().unwrap().starts_with("1990-01-01T"),
        "{person}"
    );
    assert!(person["last"].as_str().unwrap().starts_with("2026-05-31T"));
    assert_eq!(person["meetings"], 13_300);
    let far = server.run(&["person", "far@example.net", "--subjects"]);
    assert!(
        far["person"]["last"]
            .as_str()
            .unwrap()
            .starts_with("2025-02-28T"),
        "{far}"
    );
    assert_eq!(far["person"]["timeline"][0]["subject"], "floating");
    // what cannot be placed is counted and named
    assert_eq!(far["not_placed_total"], 1, "{far}");
    assert_eq!(far["from_events"]["not_placed"][0]["title"], "hourly");
    let one = server.run(&["person", "old@example.net", "--subjects"]);
    let timeline = one["person"]["timeline"].as_array().unwrap();
    assert!(timeline.iter().all(|t| t["subject"] == "daily"));
    assert_eq!(account.states(), before, "reading changes no state");
}

#[test]
fn cards_of_a_server_are_joined_with_a_file_and_read_again_when_they_change() {
    let Some((stalwart, cli)) = tools() else {
        return;
    };
    let server = Server::start(&stalwart, &cli);
    let account = server.owner();
    account.fill();
    server.configure();
    std::fs::write(
        server.dir.join("file.vcf"),
        "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Ann Example\r\nEMAIL:ann@example.org\r\nEND:VCARD\r\n",
    )
    .unwrap();
    let config = std::fs::read_to_string(server.dir.join("crmc.toml")).unwrap();
    std::fs::write(
        server.dir.join("crmc.toml"),
        format!("{config}[[source]]\nname = \"file\"\nkind = \"vcard\"\npath = \"file.vcf\"\n"),
    )
    .unwrap();
    let before = account.states();
    let mut mcp = Mcp::start(&server);
    let card = mcp.ask("card", json!({"who": "ann@example.org", "originals": true}));
    assert_eq!(card["books"], json!(["file", "server"]), "{card}");
    let forms: Vec<&str> = card["from_cards"]["originals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["form"].as_str().unwrap())
        .collect();
    assert!(
        forms.contains(&"vcard") && forms.contains(&"jscontact"),
        "{card}"
    );
    assert_eq!(account.states(), before, "reading changes no state");
    let book = account.first("AddressBook");
    account.create(
        "ContactCard",
        vec![json!({"@type": "Card", "version": "1.0",
        "addressBookIds": {book: true}, "uid": "urn:uuid:00000000-0000-4000-8000-000000000002",
        "name": {"full": "Zed Example"}, "emails": {"a": {"address": "zed@example.org"}}})],
    );
    let zed = mcp.ask("card", json!({"who": "zed@example.org"}));
    assert_eq!(zed["books"], json!(["server"]), "{zed}");
}

#[test]
fn an_all_day_date_stays_and_times_without_zone_read_as_utc_are_counted() {
    let Some((stalwart, cli)) = tools() else {
        return;
    };
    let server = Server::start(&stalwart, &cli);
    let account = server.owner();
    let calendar = account.first("Calendar");
    let event = |uid: &str, start: &str, more: Value| {
        let mut e = json!({"@type": "Event", "calendarIds": {calendar.clone(): true}, "uid": uid,
            "title": uid, "start": start, "duration": "P1D",
            "organizerCalendarAddress": format!("mailto:{OWNER}"),
            "participants": {
                "o": {"@type": "Participant", "calendarAddress": format!("mailto:{OWNER}"),
                      "roles": {"owner": true}, "participationStatus": "accepted"},
                "g": {"@type": "Participant", "calendarAddress": format!("mailto:{uid}@example.net"),
                      "roles": {"attendee": true}, "participationStatus": "accepted"}}});
        for (k, v) in more.as_object().unwrap() {
            e[k.as_str()] = v.clone();
        }
        e
    };
    account.create(
        "CalendarEvent",
        vec![
            event(
                "allday",
                "2026-03-10T00:00:00",
                json!({"showWithoutTime": true}),
            ),
            event(
                "floating",
                "2026-03-10T00:30:00",
                json!({"duration": "PT1H"}),
            ),
        ],
    );
    server.configure();
    let config = std::fs::read_to_string(server.dir.join("crmc.toml")).unwrap();
    for zone in [None, Some("Pacific/Auckland"), Some("America/Los_Angeles")] {
        let line = zone.map_or(String::new(), |z| format!("zone = \"{z}\"\n"));
        std::fs::write(server.dir.join("crmc.toml"), format!("{line}{config}")).unwrap();
        let answer = server.run(&["person", "allday@example.net"]);
        assert_eq!(answer["person"]["last"], "2026-03-10", "{zone:?} {answer}");
        let counted = &answer["floating_read_as_utc_total"];
        assert_eq!(counted.as_u64(), zone.is_none().then_some(1), "{answer}");
    }
}
