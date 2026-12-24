// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! An answer as text for a terminal. What came from mail is stripped of control characters.

use serde_json::Value;
use std::fmt::Write as _;

/// The text of a JSON value: empty for null, nothing that could steer a terminal.
fn text(v: &Value) -> String {
    let raw = match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    raw.chars()
        .map(|c| {
            if c.is_control() || is_direction_mark(c) {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn is_direction_mark(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn joined(v: &Value, separator: &str) -> String {
    list(v).map(text).collect::<Vec<_>>().join(separator)
}

/// Columns as wide as their widest cell; the first line names them.
fn table(head: &[&str], rows: Vec<Vec<String>>) -> String {
    let mut widths: Vec<usize> = head.iter().map(|h| h.chars().count()).collect();
    for row in &rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    let head: Vec<String> = head.iter().map(|h| (*h).to_owned()).collect();
    for row in std::iter::once(&head).chain(&rows) {
        let mut line = String::new();
        for (cell, width) in row.iter().zip(&widths) {
            let pad = width - cell.chars().count();
            let _ = write!(line, "{cell}{}  ", " ".repeat(pad));
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn quiet(days: &Value) -> String {
    match days.as_u64() {
        None => String::new(),
        Some(d) if d < 60 => format!("{d}d"),
        Some(d) if d < 1095 => format!("{}m", d * 12 / 365),
        Some(d) => format!("{}y", d / 365),
    }
}

fn organisation(p: &Value) -> String {
    let name = text(&p["organisation_name"]);
    if name.is_empty() {
        text(&p["organisation"])
    } else {
        name
    }
}

fn people(v: &Value) -> String {
    let rows = list(v)
        .map(|p| {
            vec![
                text(&p["name"]),
                text(&p["address"]),
                organisation(p),
                text(&p["first"]),
                text(&p["last"]),
                text(&p["sent"]),
                text(&p["received"]),
                text(&p["meetings"]),
                quiet(&p["quiet_days"]),
            ]
        })
        .collect();
    table(
        &[
            "name",
            "address",
            "organisation",
            "first",
            "last",
            "sent",
            "recv",
            "met",
            "quiet",
        ],
        rows,
    )
}

fn person(p: &Value) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "name:         {}", text(&p["name"]));
    let _ = writeln!(out, "title:        {}", text(&p["title"]));
    let _ = writeln!(out, "organisation: {}", organisation(p));
    let _ = writeln!(out, "phones:       {}", joined(&p["phones"], ", "));
    let _ = writeln!(
        out,
        "contact:      {} to {} ({} sent, {} received, {} meetings), quiet {}",
        text(&p["first"]),
        text(&p["last"]),
        text(&p["sent"]),
        text(&p["received"]),
        text(&p["meetings"]),
        quiet(&p["quiet_days"]),
    );
    out.push('\n');
    let addresses = list(&p["addresses"])
        .map(|a| {
            ["address", "sent", "received", "meetings", "last"]
                .iter()
                .map(|k| text(&a[*k]))
                .collect()
        })
        .collect();
    out += &table(&["address", "sent", "recv", "met", "last"], addresses);
    out.push('\n');
    let timeline = list(&p["timeline"])
        .map(|i| {
            vec![
                text(&i["date"]),
                text(&i["kind"]),
                text(&i["direction"]),
                format!("{}:{}", text(&i["source"]), text(&i["id"])),
                text(&i["subject"]),
            ]
        })
        .collect();
    out + &table(&["date", "kind", "direction", "where", "subject"], timeline)
}

fn orgs(v: &Value) -> String {
    let mut out = String::new();
    for o in list(v) {
        let name = text(&o["name"]);
        let domain = text(&o["domain"]);
        let _ = match name.is_empty() {
            true => writeln!(out, "{domain}"),
            false => writeln!(out, "{name} ({domain})"),
        };
        for p in list(&o["people"]) {
            let _ = writeln!(
                out,
                "  {}  {}  {}",
                text(&p["name"]),
                text(&p["address"]),
                text(&p["last"])
            );
        }
    }
    out
}

fn check(v: &Value) -> String {
    let mut out = String::new();
    for s in list(&v["sources"]) {
        let _ = write!(out, "{} ({}): ", text(&s["name"]), text(&s["kind"]));
        if s["ok"] == true {
            let _ = writeln!(
                out,
                "{} messages ({} sent), {} events, {} cards",
                text(&s["messages"]),
                text(&s["messages_sent"]),
                text(&s["events"]),
                text(&s["cards"]),
            );
            for note in list(&s["notes"]) {
                let _ = writeln!(out, "  {}", text(note));
            }
        } else {
            let _ = writeln!(out, "failed: {}", text(&s["error"]));
        }
    }
    let _ = writeln!(out, "people: {}", text(&v["people"]));
    let counts: Vec<String> = ["list", "role", "relay", "pattern", "mass"]
        .iter()
        .map(|rule| format!("{rule} {}", text(&v["left_out"][*rule])))
        .collect();
    let _ = writeln!(
        out,
        "addresses left out by rule (crmc people --left-out): {}",
        counts.join(", ")
    );
    let undeclared = joined(&v["sent_from_undeclared_addresses"], ", ");
    if !undeclared.is_empty() {
        let _ = writeln!(
            out,
            "sent mail from addresses not declared as own: {undeclared}"
        );
    }
    out
}

pub fn render(answer: &Value) -> String {
    match answer["answer"].as_str() {
        Some("people") => people(&answer["people"]),
        Some("left_out") => table(
            &["address", "rule"],
            list(&answer["left_out"])
                .map(|l| vec![text(&l["address"]), text(&l["reason"])])
                .collect(),
        ),
        Some("candidates") => format!("Several people match:\n{}", people(&answer["people"])),
        Some("person") => person(&answer["person"]),
        Some("orgs") => orgs(&answer["organisations"]),
        Some("duplicates") => table(
            &["name", "addresses", "reason"],
            list(&answer["suggestions"])
                .map(|s| {
                    vec![
                        text(&s["name"]),
                        joined(&s["addresses"], ", "),
                        text(&s["reason"]),
                    ]
                })
                .collect(),
        ),
        Some("check") => check(answer),
        _ => String::new(),
    }
}
