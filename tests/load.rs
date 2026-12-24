// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! 150,000 made-up messages from an inventory in under 5 seconds and under 500 MB. Run it on a release build:
//! `cargo test --release --test load -- --ignored --nocapture`.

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
    let peak = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        assert_eq!(libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage), 0);
        usage.ru_maxrss
    };
    println!("150,000 messages: {took:?}, {} MB", peak / 1024);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(took.as_secs_f64() < 5.0);
    assert!(peak < 500 * 1024);
}
