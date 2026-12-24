// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The inventory `cmli survey` writes (SQLite), opened read only. It holds headers, no body and no display
//! names; a file from before subjects were kept has no `subject` column.

use crate::error::{Error, Result};
use crml::{Input, Mailbox, Message, Pointer};
use rusqlite::{Connection, OpenFlags, params_from_iter};
use std::collections::HashMap;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const SCHEMA_VERSION: i64 = 1;

fn sql(_: rusqlite::Error) -> Error {
    Error("the inventory cannot be read (is it a file of cmli survey?)".into())
}

fn open(path: &Path) -> Result<Connection> {
    if !path.is_file() {
        return Err(Error("there is no inventory at the configured path".into()));
    }
    // `immutable` leaves nothing beside the file and works in a folder that cannot be written to; it also
    // ignores a log, so a file with one is not read at all
    let pending = ["-wal", "-journal"].iter().any(|end| {
        let mut log = path.as_os_str().to_owned();
        log.push(end);
        std::fs::metadata(log).is_ok_and(|m| m.len() > 0)
    });
    if pending {
        return Err(Error(
            "the inventory has changes that are not yet written into it: wait until the survey ends, or, if \
             it was interrupted, run it again"
                .into(),
        ));
    }
    let db = Connection::open_with_flags(
        uri(path),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(sql)?;
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(sql)?;
    if version != SCHEMA_VERSION {
        return Err(Error(format!(
            "the inventory has schema {version}; this tool reads schema {SCHEMA_VERSION}"
        )));
    }
    Ok(db)
}

/// The path as an SQLite URI, every byte that could mean something there escaped.
fn uri(path: &Path) -> String {
    let mut uri = String::from(if path.is_absolute() {
        "file://"
    } else {
        "file:"
    });
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(char::from(b));
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri.push_str("?immutable=1");
    uri
}

/// What tells that the file changed: size, time and inode of it and of its write-ahead log.
pub type Stamp = Vec<(u64, i64, i64, u64)>;

pub fn stamp(path: &Path) -> Option<Stamp> {
    let of = |p: &Path| {
        std::fs::metadata(p)
            .ok()
            .map(|m| (m.len(), m.mtime(), m.mtime_nsec(), m.ino()))
    };
    let mut log = path.as_os_str().to_owned();
    log.push("-wal");
    let mut all = vec![of(path)?];
    all.extend(of(Path::new(&log)));
    Some(all)
}

/// Drafts were never sent; junk and trash are no contact.
const MESSAGES: &str = "
SELECT m.id, m.received, m.from_addr, m.list_id, m.list_unsub, m.precedence, m.auto_submitted,
       m.sent, m.message_id
FROM messages m JOIN folders f ON f.id = m.folder
WHERE COALESCE(f.role, '') NOT IN ('drafts', 'junk', 'trash')
  AND instr(m.flags, '\\Draft') = 0
  AND NOT EXISTS (SELECT 1 FROM labels l WHERE l.message = m.id
                  AND lower(ltrim(l.label, '\\')) IN ('draft', 'drafts', 'junk', 'spam', 'trash', 'bin'))
ORDER BY m.id";

const RECIPIENTS: &str =
    "SELECT message, address FROM recipients WHERE field IN ('to', 'cc', 'bcc') ORDER BY message";

pub fn read(name: &str, path: &Path) -> Result<Input> {
    let before = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let db = open(path)?;
    let mut messages: Vec<Message> = Vec::new();
    let mut at: HashMap<i64, usize> = HashMap::new();
    let mut st = db.prepare(MESSAGES).map_err(sql)?;
    let mut rows = st.query([]).map_err(sql)?;
    while let Some(row) = rows.next().map_err(sql)? {
        let id: i64 = row.get(0).map_err(sql)?;
        let from: Option<String> = row.get(2).map_err(sql)?;
        at.insert(id, messages.len());
        messages.push(Message {
            pointer: Pointer {
                source: name.to_owned(),
                id: id.to_string(),
                message_id: row.get(8).map_err(sql)?,
            },
            date: row.get(1).map_err(sql)?,
            from: from.iter().map(|a| Mailbox::new(None, a)).collect(),
            recipients: Vec::new(),
            list_id: row.get(3).map_err(sql)?,
            list_unsubscribe: row.get(4).map_err(sql)?,
            precedence: row.get(5).map_err(sql)?,
            auto_submitted: row.get(6).map_err(sql)?,
            sent: row.get(7).map_err(sql)?,
        });
    }
    let mut st = db.prepare(RECIPIENTS).map_err(sql)?;
    let mut rows = st.query([]).map_err(sql)?;
    while let Some(row) = rows.next().map_err(sql)? {
        if let Some(&i) = at.get(&row.get(0).map_err(sql)?) {
            let address: String = row.get(1).map_err(sql)?;
            messages[i].recipients.push(Mailbox {
                name: None,
                address,
            });
        }
    }
    // read without a lock: a survey may have written into the file meanwhile
    if std::fs::metadata(path).and_then(|m| m.modified()).ok() != before {
        return Err(Error(
            "the inventory changed while it was read; ask again".into(),
        ));
    }
    Ok(Input {
        messages,
        ..Input::default()
    })
}

/// The subjects of the named messages; none for a file that keeps none.
pub fn subjects(path: &Path, ids: &[&str]) -> Result<HashMap<String, String>> {
    let db = open(path)?;
    let has: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('messages') WHERE name = 'subject'",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    let mut all = HashMap::new();
    if has == 0 {
        return Ok(all);
    }
    for chunk in ids.chunks(500) {
        let marks = vec!["?"; chunk.len()].join(",");
        let query = format!(
            "SELECT id, subject FROM messages WHERE subject IS NOT NULL AND id IN ({marks})"
        );
        let mut st = db.prepare(&query).map_err(sql)?;
        let numbers = chunk.iter().filter_map(|i| i.parse::<i64>().ok());
        let numbers: Vec<i64> = numbers.collect();
        if numbers.len() != chunk.len() {
            continue;
        }
        let rows = st
            .query_map(params_from_iter(numbers), |r| {
                Ok((r.get::<_, i64>(0)?, r.get(1)?))
            })
            .map_err(sql)?;
        for row in rows {
            let (id, subject) = row.map_err(sql)?;
            all.insert(id.to_string(), subject);
        }
    }
    Ok(all)
}
