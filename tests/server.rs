// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The jmap source on a throwaway Stalwart server with made-up mail, events and cards. Loopback only, its
//! own data folder. Without the programs named in the environment the test says so and passes:
//!
//! * `CRMC_TEST_STALWART`: the Stalwart server
//! * `CRMC_TEST_STALWART_CLI`: the Stalwart command line tool (sets the server up)

use cmll::{AccountId, Client, Login, Secret, Set};
use serde_json::{Value, json};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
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
        let (setup, port) = (next_port(), next_port());
        let dir =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("stalwart-{}", std::process::id()));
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
        let url = format!("http://127.0.0.1:{port}");
        let mut child = spawn(&[("STALWART_PUBLIC_URL", url.clone())]);
        wait_for(&mut child, port, &log);
        Server { child, dir, url }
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
        self.create(
            "CalendarEvent",
            vec![
                weekly,
                cancelled,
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
    let client = Client::connect(&Login::basic(&server.url, OWNER, Secret::new(PASSWORD))).unwrap();
    let id = client.account(OWNER).unwrap();
    let account = Account { client, id };
    account.fill();

    let password = server.dir.join("password");
    std::fs::write(&password, format!("{PASSWORD}\n")).unwrap();
    let config = format!(
        "[rules]\nown = [\"{OWNER}\"]\n[[source]]\nname = \"server\"\nkind = \"jmap\"\nurl = \"{}\"\nuser = \"{OWNER}\"\npassword = \"file:password\"\naccounts = [\"{OWNER}\"]\n",
        server.url
    );
    std::fs::write(server.dir.join("crmc.toml"), config).unwrap();
    let run = |args: &[&str]| -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_crmc"))
            .args(["--config", "crmc.toml", "--now", "2026-06-01", "--json"])
            .args(args)
            .current_dir(&server.dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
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
    assert_eq!(ann["last"], "2025-05-05");
    // 120 weeks from March 2024, of which those up to the day asked about
    let bo = &people["people"][1];
    assert_eq!(bo["first"], "2024-03-04", "{bo}");
    assert_eq!(bo["meetings"], 117, "{bo}");
    assert_eq!(bo["last"], "2026-05-25", "{bo}");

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
