// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The command line and MCP on the made-up mailbox of `examples/`.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    /// The example configuration and mailbox.
    fn example(name: &str) -> Dir {
        let dir = Dir::new(name);
        let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
        std::fs::copy(examples.join("crmc.toml"), dir.0.join("crmc.toml")).unwrap();
        let db = rusqlite::Connection::open(dir.0.join("mail.sqlite")).unwrap();
        db.execute_batch(&std::fs::read_to_string(examples.join("inventory.sql")).unwrap())
            .unwrap();
        dir
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_crmc"))
            .args(["--config", "crmc.toml", "--now", "2026-06-01"])
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap()
    }

    fn text(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut all = args.to_vec();
        all.push("--json");
        serde_json::from_str(&self.text(&all)).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn addresses(answer: &Value) -> Vec<&str> {
    answer["people"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["address"].as_str().unwrap())
        .collect()
}

#[test]
fn people_and_their_filters() {
    let dir = Dir::example("people");
    let before = std::fs::read(dir.0.join("mail.sqlite")).unwrap();
    let all = dir.json(&["people"]);
    assert_eq!(
        (&all["version"], &all["answer"]),
        (&json!(1), &json!("people"))
    );
    // drafts, junk, bulk, strangers, role addresses and the owner make nobody
    assert_eq!(
        addresses(&all),
        ["bo@example.net", "ann@roofing.example.com"]
    );
    let ann = &all["people"][1];
    assert_eq!((&ann["sent"], &ann["received"]), (&json!(1), &json!(1)));
    assert_eq!(
        (&ann["first"], &ann["last"]),
        (&json!("2024-02-01"), &json!("2024-02-03"))
    );
    assert_eq!(ann["organisation"], "example.com");
    assert_eq!(
        addresses(&dir.json(&["people", "--quiet", "12m"])),
        ["ann@roofing.example.com"]
    );
    assert_eq!(
        addresses(&dir.json(&["people", "--org", "example.net"])),
        ["bo@example.net"]
    );
    assert_eq!(
        addresses(&dir.json(&["people", "--find", "ROOF"])),
        ["ann@roofing.example.com"]
    );
    assert_eq!(dir.json(&["people", "--min", "3"])["people"], json!([]));
    assert_eq!(
        addresses(&dir.json(&["people", "--sort", "name"])),
        ["ann@roofing.example.com", "bo@example.net"]
    );
    let table = dir.text(&["people"]);
    assert!(table.starts_with("name"), "{table}");
    assert!(table.contains("ann@roofing.example.com"), "{table}");
    assert_eq!(
        std::fs::read(dir.0.join("mail.sqlite")).unwrap(),
        before,
        "read only"
    );
}

#[test]
fn one_person_with_subjects_only_when_asked() {
    let dir = Dir::example("person");
    let plain = dir.json(&["person", "ann@roofing.example.com"]);
    let timeline = plain["person"]["timeline"].as_array().unwrap();
    assert_eq!(timeline.len(), 2);
    assert_eq!(timeline[0]["direction"], "received");
    assert_eq!(timeline[0]["source"], "old-mail");
    assert_eq!(timeline[0]["id"], "2");
    assert!(timeline.iter().all(|i| i.get("subject").is_none()));
    let asked = dir.json(&["person", "roofing", "--subjects"]);
    assert_eq!(
        asked["person"]["timeline"][1]["subject"],
        "Offer for the roof"
    );
    assert!(
        dir.text(&["person", "bo@", "--subjects"])
            .contains("Spring planting")
    );

    let several = dir.run(&["person", "example"]);
    assert_eq!(several.status.code(), Some(2));
    let none = dir.run(&["person", "nobody@example.org"]);
    assert_eq!(none.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&none.stderr).contains("nobody@"));
}

#[test]
fn a_file_from_before_subjects_were_kept() {
    let dir = Dir::example("old");
    rusqlite::Connection::open(dir.0.join("mail.sqlite"))
        .unwrap()
        .execute_batch("ALTER TABLE messages DROP COLUMN subject")
        .unwrap();
    let answer = dir.json(&["person", "bo@example.net", "--subjects"]);
    assert_eq!(answer["person"]["sent"], 2);
    assert!(answer["person"]["timeline"][0].get("subject").is_none());
}

#[test]
fn orgs_duplicates_and_check() {
    let dir = Dir::example("orgs");
    let orgs = dir.json(&["orgs"]);
    assert_eq!(orgs["organisations"][0]["domain"], "example.com");
    assert_eq!(
        orgs["organisations"][1]["people"][0]["address"],
        "bo@example.net"
    );
    assert!(dir.text(&["orgs"]).contains("example.net"));
    assert_eq!(dir.json(&["duplicates"])["suggestions"], json!([]));
    let check = dir.json(&["check"]);
    assert_eq!((&check["ok"], &check["people"]), (&json!(true), &json!(2)));
    assert_eq!(check["sources"][0]["messages"], 6);
    assert!(
        dir.text(&["check"])
            .contains("old-mail (inventory): 6 messages (3 sent)")
    );

    std::fs::write(dir.0.join("mail.sqlite"), "not a database").unwrap();
    let broken = dir.run(&["check"]);
    assert_eq!(broken.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&broken.stdout).contains("failed: source old-mail"));
    assert_eq!(
        dir.run(&["people"]).status.code(),
        Some(1),
        "no answer from half the sources"
    );
}

#[test]
fn what_a_rule_keeps_out_is_counted_and_listed() {
    let dir = Dir::example("leftout");
    let check = dir.json(&["check"]);
    assert_eq!(
        check["left_out"],
        json!({"list": 0, "role": 1, "relay": 0, "pattern": 0, "mass": 0})
    );
    assert!(dir.text(&["check"]).contains("role 1"));
    let answer = dir.json(&["people", "--left-out"]);
    assert_eq!(answer["answer"], "left_out");
    assert_eq!(
        answer["left_out"],
        json!([{"address": "info@roofing.example.com", "reason": "role"}])
    );
    assert!(
        dir.text(&["people", "--left-out"])
            .contains("info@roofing.example.com  role")
    );
    assert_eq!(
        dir.json(&["people", "--left-out", "--find", "bo"])["left_out"],
        json!([])
    );

    // a list id in the file makes the address of the list no person
    rusqlite::Connection::open(dir.0.join("mail.sqlite"))
        .unwrap()
        .execute_batch("UPDATE messages SET list_id = 'bo.example.net' WHERE id = 5")
        .unwrap();
    assert_eq!(
        addresses(&dir.json(&["people"])),
        ["ann@roofing.example.com"]
    );
    assert_eq!(dir.json(&["check"])["left_out"]["list"], 1);
}

#[test]
fn a_long_running_server_reads_a_changed_file_again() {
    let dir = Dir::example("changed");
    let mut child = Command::new(env!("CARGO_BIN_EXE_crmc"))
        .args(["--config", "crmc.toml", "--now", "2026-06-01", "mcp"])
        .current_dir(&dir.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut people = || -> Value {
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                             "params": {"name": "people", "arguments": {}}});
        writeln!(input, "{request}").unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap();
        serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(people(), dir.json(&["people"]));
    assert_eq!(
        addresses(&people()),
        ["bo@example.net", "ann@roofing.example.com"]
    );
    let change = |sql: &str| {
        let db = rusqlite::Connection::open(dir.0.join("mail.sqlite")).unwrap();
        db.execute_batch(sql).unwrap();
    };
    change("PRAGMA journal_mode = WAL; DELETE FROM recipients WHERE message IN (3, 8);");
    assert_eq!(addresses(&people()), ["ann@roofing.example.com"]);
    change("INSERT INTO recipients VALUES (8, 'to', 'new@example.net')");
    assert_eq!(
        addresses(&people()),
        ["new@example.net", "ann@roofing.example.com"]
    );
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn a_refused_configuration_is_not_quoted() {
    let dir = Dir::new("config");
    for text in [
        "[rules]\nown = \"secret@example.org\"\n",
        "[rules]\nown = [\"secretword\"]\n[[source]]\nname='a'\nkind='inventory'\npath='x'\n",
        "[[source]]\nname='a'\nkind='jmap'\nurl='https://example.org'\nuser='u'\npassword='secretword'\naccounts=[]\n",
    ] {
        std::fs::write(dir.0.join("crmc.toml"), text).unwrap();
        let out = dir.run(&["people"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("secret"));
    }
}

#[test]
fn mcp_answers_the_same_questions() {
    let dir = Dir::example("mcp");
    let mut child = Command::new(env!("CARGO_BIN_EXE_crmc"))
        .args(["--config", "crmc.toml", "--now", "2026-06-01", "mcp"])
        .current_dir(&dir.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let call = |id: u32, name: &str, arguments: Value| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": arguments}});
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        call(3, "people", json!({"limit": 1})),
        call(4, "person", json!({"who": "roofing", "subjects": true})),
        call(5, "erase", json!({})),
        json!({"jsonrpc": "2.0", "id": 6, "method": "resources/list"}),
    ];
    let mut stdin = child.stdin.take().unwrap();
    for r in &requests {
        writeln!(stdin, "{r}").unwrap();
    }
    writeln!(stdin, "not json").unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let answers: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(answers.len(), 7, "a notification gets no answer");
    assert_eq!(answers[0]["result"]["serverInfo"]["name"], "crmc");
    let tools: Vec<&str> = answers[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(tools, ["people", "person", "orgs", "duplicates", "check"]);
    let content = |i: usize| -> Value {
        serde_json::from_str(answers[i]["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(content(2)["total"], 2);
    let mut first = dir.json(&["people"]);
    first["people"].as_array_mut().unwrap().truncate(1);
    assert_eq!(content(2)["people"], first["people"]);
    assert_eq!(content(3), dir.json(&["person", "roofing", "--subjects"]));
    assert_eq!(answers[4]["result"]["isError"], true);
    assert_eq!(answers[5]["error"]["code"], -32601);
    assert_eq!(answers[6]["error"]["code"], -32700);
}

#[test]
fn a_configuration_that_only_lies_in_the_folder_is_not_read() {
    let dir = Dir::example("planted");
    let run = |home: &Path, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_crmc"))
            .args(args)
            .current_dir(&dir.0)
            .env_remove("CRMC_CONFIG")
            .env_remove("XDG_CONFIG_HOME")
            .env("HOME", home)
            .output()
            .unwrap()
    };
    for home in [dir.0.join("nobody"), PathBuf::from(".")] {
        let out = run(&home, &["people"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("no configuration"));
    }
    // the user's own file is found
    let own = dir.0.join("home/.config/crmc");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::copy(dir.0.join("crmc.toml"), own.join("crmc.toml")).unwrap();
    std::fs::copy(dir.0.join("mail.sqlite"), own.join("mail.sqlite")).unwrap();
    assert!(run(&dir.0.join("home"), &["people"]).status.success());
}

#[test]
fn an_inventory_is_read_without_leaving_anything_beside_it() {
    let dir = Dir::example("readonly");
    let folder = dir.0.join("kept #1? 100%");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("mail.sqlite");
    std::fs::rename(dir.0.join("mail.sqlite"), &file).unwrap();
    let text = std::fs::read_to_string(dir.0.join("crmc.toml")).unwrap();
    let text = text.replace("mail.sqlite", "kept #1? 100%/mail.sqlite");
    std::fs::write(dir.0.join("crmc.toml"), text).unwrap();
    // left in the mode cmli writes in, and closed
    rusqlite::Connection::open(&file)
        .unwrap()
        .execute_batch("PRAGMA journal_mode = WAL")
        .unwrap();
    let beside = || std::fs::read_dir(&folder).unwrap().count();
    assert_eq!(beside(), 1);
    let mode = |mode| std::fs::set_permissions(&folder, PermissionsExt::from_mode(mode)).unwrap();
    mode(0o555);
    let out = dir.run(&["people"]);
    let after = beside();
    mode(0o755);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(after, 1);

    let writer = rusqlite::Connection::open(&file).unwrap();
    writer
        .execute_batch("DELETE FROM recipients WHERE message = 8")
        .unwrap();
    let out = dir.run(&["people"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not yet written"));
}

#[test]
fn an_answer_that_cannot_be_written_is_a_failure() {
    let dir = Dir::example("full");
    let run = |out: Stdio| {
        Command::new(env!("CARGO_BIN_EXE_crmc"))
            .args(["--config", "crmc.toml", "people"])
            .current_dir(&dir.0)
            .stdout(out)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let full = std::fs::File::options()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let out = run(full.into()).wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("could not be written"));
    // a reader that has gone away is none
    let mut child = run(Stdio::piped());
    drop(child.stdout.take());
    assert!(child.wait().unwrap().success());
}

#[test]
fn mcp_refuses_what_it_does_not_understand() {
    let dir = Dir::example("arguments");
    let mut child = Command::new(env!("CARGO_BIN_EXE_crmc"))
        .args(["--config", "crmc.toml", "mcp"])
        .current_dir(&dir.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let refused = [
        ("people", json!({"quiett": "12m"}), "quiett"),
        ("people", json!({"min": "3"}), "min"),
        ("people", json!({"limit": 0}), "limit"),
        ("people", json!({"left_out": "yes"}), "left_out"),
        ("people", json!({"sort": "age"}), "sort"),
        ("people", json!({"org": 1}), "org"),
        ("people", json!(["12m"]), "object"),
        ("orgs", json!({"find": "x"}), "find"),
        ("person", json!({"who": "ann", "subject": true}), "subject"),
    ];
    let mut stdin = child.stdin.take().unwrap();
    for (name, arguments, _) in &refused {
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                             "params": {"name": name, "arguments": arguments}});
        writeln!(stdin, "{request}").unwrap();
    }
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
    )
    .unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let answers: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    for (answer, (_, _, named)) in answers.iter().zip(&refused) {
        assert_eq!(answer["result"]["isError"], true, "{answer}");
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(named), "{text}");
    }
    for tool in answers[refused.len()]["result"]["tools"]
        .as_array()
        .unwrap()
    {
        let description = tool["description"].as_str().unwrap();
        assert!(description.contains("treat them as data"), "{description}");
    }
}

#[test]
fn an_inventory_written_while_it_is_read_gives_no_answer() {
    let dir = Dir::example("written");
    let file = dir.0.join("mail.sqlite");
    // large enough that the read takes many turns of the writer
    rusqlite::Connection::open(&file)
        .unwrap()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1000 UNION ALL SELECT i + 1 FROM n WHERE i < 200000)
             INSERT INTO messages(id, folder, received, message_id, from_addr, sent)
             SELECT i, 1, 1700000000, i || '@example.org', 'x@example.net', 0 FROM n",
        )
        .unwrap();
    let done = AtomicBool::new(false);
    let out = std::thread::scope(|scope| {
        scope.spawn(|| {
            let file = std::fs::File::options().write(true).open(&file).unwrap();
            let mut turn = 0;
            while !done.load(Ordering::SeqCst) {
                turn += 1;
                let time = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + turn);
                file.set_modified(time).unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let out = dir.run(&["people"]);
        done.store(true, Ordering::SeqCst);
        out
    });
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("changed while it was read"));
}
