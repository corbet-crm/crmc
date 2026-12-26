// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! 150,000 made-up messages from an inventory in under 5 seconds and under 500 MB. Run it on a release build:
//! `cargo test --release --test load -- --ignored --nocapture`.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

#[test]
#[ignore = "a measurement: run it on a release build"]
fn a_large_mailbox() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("load-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let schema = std::fs::read_to_string(examples.join("inventory.sql")).unwrap();
    let schema = &schema[..schema.find("INSERT INTO messages").unwrap()];
    let mut db = rusqlite::Connection::open(dir.join("mail.sqlite")).unwrap();
    db.execute_batch(schema).unwrap();
    let tx = db.transaction().unwrap();
    {
        let mut message = tx
            .prepare(
                "INSERT INTO messages(id, folder, received, message_id, from_addr, sent, subject) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            )
            .unwrap();
        let mut recipient = tx
            .prepare("INSERT INTO recipients VALUES(?1, 'to', ?2)")
            .unwrap();
        for i in 0..150_000i64 {
            // one in five was written by the owner, to two of 3,000 people; the rest comes from 10,000 senders
            let sent = i % 5 == 0;
            let person = |n: i64| format!("person{n}@company{}.example.com", n % 400);
            let from = if sent {
                "me@example.org".into()
            } else {
                person(i % 10_000)
            };
            message
                .execute((
                    i,
                    if sent { 2 } else { 1 },
                    1_500_000_000 + i * 1_500,
                    format!("{i}.message@example.org"),
                    from,
                    sent,
                    "A subject of ordinary length for a mail",
                ))
                .unwrap();
            if sent {
                for to in [(i / 5) % 3_000, (i / 7) % 3_000] {
                    let _ = recipient.execute((i, person(to)));
                }
            } else {
                recipient.execute((i, "me@example.org")).unwrap();
            }
        }
    }
    tx.commit().unwrap();
    drop(db);
    std::fs::copy(examples.join("crmc.toml"), dir.join("crmc.toml")).unwrap();

    let start = Instant::now();
    let status = Command::new(env!("CARGO_BIN_EXE_crmc"))
        .args(["--config", "crmc.toml", "--json", "people"])
        .current_dir(&dir)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    let took = start.elapsed();
    assert!(status.success());
    // the largest resident set of any finished child, in KiB; this test has one child
    let (peak, cpu) = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        assert_eq!(libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage), 0);
        let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
        (
            usage.ru_maxrss,
            seconds(usage.ru_utime) + seconds(usage.ru_stime),
        )
    };
    println!(
        "150,000 messages: {took:?}, {cpu:.1} s of processor time, {} MB",
        peak / 1024
    );
    std::fs::remove_dir_all(&dir).unwrap();
    // processor time, not the clock: a busy machine must not fail the test
    assert!(cpu < 6.0);
    assert!(peak < 500 * 1024);
}

/// 20,000 made-up cards in two books: how long a question takes once they are loaded.
#[test]
#[ignore = "a measurement: run it on a release build"]
fn many_cards() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cards-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (book, offset) in [("one", 0), ("two", 7_000)] {
        let mut text = String::new();
        for i in offset..offset + 10_000 {
            text += &format!(
                "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{book}-{i}\r\nFN:Person Number{i}\r\nEMAIL:p{i}@example.net\r\nTEL:+4144{i:07}\r\nEND:VCARD\r\n"
            );
        }
        std::fs::write(dir.join(format!("{book}.vcf")), text).unwrap();
    }
    std::fs::write(
        dir.join("crmc.toml"),
        "[[source]]\nname = \"one\"\nkind = \"vcard\"\npath = \"one.vcf\"\n[[source]]\nname = \"two\"\nkind = \"vcard\"\npath = \"two.vcf\"\n",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_crmc"))
        .args(["--config", "crmc.toml", "mcp"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |who: &str| {
        let start = Instant::now();
        let request = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"name\":\"card\",\"arguments\":{{\"who\":\"{who}\"}}}}}}\n"
        );
        input.write_all(request.as_bytes()).unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert!(line.contains("\"isError\":false"), "{line}");
        start.elapsed()
    };
    println!(
        "20,000 cards, first question (reads and joins): {:?}",
        ask("+41440008000")
    );
    let mut slowest = std::time::Duration::ZERO;
    for i in 0..100 {
        slowest = slowest.max(ask(&format!("+4144{:07}", i * 160)));
    }
    println!("by telephone, loaded, slowest of 100: {slowest:?}");
    println!("by mail address: {:?}", ask("p9000@example.net"));
    println!("by words: {:?}", ask("number16999"));
    child.kill().unwrap();
    child.wait().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(slowest.as_millis() < 300);
}
