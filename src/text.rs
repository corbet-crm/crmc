// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! An answer as text for a terminal. What came from mail is stripped of control characters.

use serde_json::Value;
use std::fmt::Write as _;

/// The longest text of any answer. Card answers cut shorter themselves.
pub const LONGEST: usize = 4096;

/// Characters that could steer a terminal or turn text around: C0, C1, DEL, bidi marks, line separators.
fn hostile(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Text with every such character written out, cut at `max` characters.
pub fn plain(text: &str, max: usize) -> String {
    let mut out = String::new();
    for (at, c) in text.chars().enumerate() {
        if at == max {
            out.push_str(" [cut]");
            break;
        }
        if hostile(c) {
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// Serialised JSON with what serde leaves raw (DEL, C1, bidi, line separators) written as `\uXXXX`: the same
/// values, nothing raw. Line feeds between members stay.
pub fn json(serialised: &str) -> String {
    let mut out = String::with_capacity(serialised.len());
    for c in serialised.chars() {
        if c != '\n' && hostile(c) {
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// Cuts every text and key longer than `max` characters.
pub fn cut(value: &mut Value, max: usize) {
    let short = |s: &str| {
        s.char_indices()
            .nth(max)
            .map(|(end, _)| format!("{} [cut]", &s[..end]))
    };
    match value {
        Value::String(s) => {
            // a text that was cut before stays as it is
            if (!s.ends_with(" [cut]") || s.chars().count() > max + 6)
                && let Some(cut) = short(s)
            {
                *s = cut;
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| cut(v, max)),
        Value::Object(o) => {
            if o.keys().any(|k| short(k).is_some()) {
                let old = std::mem::take(o);
                for (n, (key, value)) in old.into_iter().enumerate() {
                    let key = short(&key).map_or(key, |k| format!("{k} {n}"));
                    o.insert(key, value);
                }
            }
            o.values_mut().for_each(|v| cut(v, max));
        }
        _ => {}
    }
}

/// The text of a JSON value: empty for null, nothing that could steer a terminal.
fn text(v: &Value) -> String {
    let raw = match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    plain(&raw, LONGEST)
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

fn quoted(raw: &str) -> String {
    let mut out = String::from("\"");
    for (at, c) in raw.chars().enumerate() {
        if at == LONGEST {
            out.push_str(" [cut]");
            break;
        }
        if hostile(c) {
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        } else if matches!(c, '\\' | '"') {
            out.push('\\');
            out.push(c);
        } else {
            out.push(c);
        }
    }
    out.push('"');
    out
}

/// `cml SOURCE ID` or `cal UID [RECURRENCE]`: what the other tools take.
fn opened(open: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(family) = open["family"].as_str().filter(|s| !s.is_empty()) {
        parts.push(plain(family, LONGEST));
    }
    if let Some(source) = open["source"].as_str().filter(|s| !s.is_empty()) {
        if source
            .chars()
            .any(|c| c.is_whitespace() || hostile(c) || matches!(c, '"' | '\\'))
        {
            parts.push(quoted(source));
        } else {
            parts.push(plain(source, LONGEST));
        }
    }
    for key in ["uid", "id", "recurrence_id"] {
        if let Some(val) = open[key].as_str().filter(|s| !s.is_empty()) {
            parts.push(quoted(val));
        }
    }
    parts.join(" ")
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
    let _ = writeln!(
        out,
        "last sent {}, last received {}, last met {}, next meeting {}",
        text(&p["last_sent"]),
        text(&p["last_received"]),
        text(&p["last_met"]),
        text(&p["next_met"]),
    );
    out.push('\n');
    let columns = [
        "year",
        "sent",
        "received",
        "meetings",
        "median_reply_days_mine",
        "median_reply_days_theirs",
    ];
    let years = list(&p["by_year"])
        .map(|y| columns.iter().map(|k| text(&y[*k])).collect())
        .collect();
    out += &table(
        &[
            "year",
            "sent",
            "recv",
            "met",
            "my reply (days)",
            "their reply (days)",
        ],
        years,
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
            let open = opened(&i["open"]);
            let open = if open.is_empty() {
                format!("{}:{}", text(&i["source"]), text(&i["id"]))
            } else {
                open
            };
            vec![
                text(&i["date"]),
                text(&i["kind"]),
                text(&i["direction"]),
                open,
                text(&i["subject"]),
            ]
        })
        .collect();
    out + &table(&["date", "kind", "direction", "open", "subject"], timeline)
}

fn orgs(v: &Value) -> String {
    let mut out = String::new();
    for o in list(v) {
        let name = text(&o["name"]);
        let domain = text(&o["domain"]);
        let _ = match name == domain {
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
        let more = o["people_total"].as_u64().unwrap_or(0) - list(&o["people"]).count() as u64;
        if more > 0 {
            let _ = writeln!(out, "  and {more} more (crmc people --org {domain})");
        }
    }
    out
}

fn check(v: &Value) -> String {
    let mut out = String::new();
    for s in list(&v["sources"]) {
        let _ = write!(out, "{} ({}): ", text(&s["name"]), text(&s["kind"]));
        if s["ok"] == true && s["messages"].is_null() {
            let (cards, unreadable) = (text(&s["cards"]), text(&s["unreadable"]));
            let _ = writeln!(out, "{cards} cards, {unreadable} unreadable");
        } else if s["ok"] == true {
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

fn incomplete(gaps: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(n) = gaps["cards_refused"].as_u64() {
        parts.push(format!("{n} cards refused"));
    }
    for s in list(&gaps["sources_not_read"]) {
        parts.push(format!("source {} not read", text(&s["source"])));
    }
    let without = joined(&gaps["accounts_without_contacts"], ", ");
    if !without.is_empty() {
        parts.push(format!("accounts without contacts: {without}"));
    }
    for c in list(&gaps["caps_reached"]) {
        let cap = text(&c["cap"]);
        let src = text(&c["source"]);
        if let Some(not_read) = c["not_read"].as_u64() {
            parts.push(format!("{src} reached {cap} ({not_read} not read)"));
        } else {
            parts.push(format!("{src} reached {cap}"));
        }
    }
    if let Some(n) = gaps["cards_missing_total"].as_u64() {
        parts.push(format!("{n} cards missing"));
    }
    if parts.is_empty() {
        "incomplete\n".to_owned()
    } else {
        format!("incomplete: {}\n", parts.join("; "))
    }
}

pub fn render(answer: &Value) -> String {
    let mut out = body(answer);
    if let Some(next) = answer["next_offset"].as_u64() {
        let _ = writeln!(
            out,
            "of {} in all; --offset {next} goes on",
            text(&answer["total"])
        );
    }
    if let Some(total) = answer["floating_read_as_utc_total"].as_u64() {
        let _ = writeln!(
            out,
            "meetings without a zone, read as UTC because no `zone` is configured: {total}"
        );
    }
    if let Some(total) = answer["not_placed_total"].as_u64() {
        let _ = writeln!(out, "events without a usable time, not counted: {total}");
        for e in list(&answer["from_events"]["not_placed"]) {
            let _ = writeln!(out, "  {}: {}", text(&e["why"]), text(&e["title"]));
        }
    }
    let formatted = matches!(
        answer["answer"].as_str(),
        Some(
            "people"
                | "left_out"
                | "candidates"
                | "person"
                | "orgs"
                | "duplicates"
                | "check"
                | "anniversaries"
                | "no_contact_sources"
        )
    );
    if formatted && !answer["incomplete"].is_null() {
        out.push_str(&incomplete(&answer["incomplete"]));
    }
    out
}

fn body(answer: &Value) -> String {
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
        Some("anniversaries") => {
            let mut out = String::new();
            let note = text(&answer["note"]);
            if !note.is_empty() {
                let _ = writeln!(out, "{note}");
            }
            out + &table(
                &["date", "kind", "years", "name", "card"],
                list(&answer["from_cards"])
                    .flat_map(|c| {
                        list(&c["anniversaries"]).map(move |a| {
                            vec![
                                text(&a["next"]),
                                text(&a["kind"]),
                                text(&a["years"]),
                                c["name"]
                                    .as_str()
                                    .filter(|s| !s.is_empty())
                                    .map_or_else(String::new, quoted),
                                text(&c["card_id"]),
                            ]
                        })
                    })
                    .collect(),
            )
        }
        Some("no_contact_sources") => format!(
            "{}
",
            text(&answer["note"])
        ),
        _ => format!("{}\n", json(&format!("{answer:#}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn opened_quotes_external_uid_and_recurrence_id() {
        let spoofed = opened(&json!({
            "family": "cal",
            "kind": "event",
            "uid": "brief 2026-06-01T09:00:00",
        }));
        let real = opened(&json!({
            "family": "cal",
            "kind": "event",
            "uid": "brief",
            "recurrence_id": "2026-06-01T09:00:00",
        }));
        assert_ne!(spoofed, real);
        assert_eq!(spoofed, r#"cal "brief 2026-06-01T09:00:00""#);
        assert_eq!(real, r#"cal "brief" "2026-06-01T09:00:00""#);

        let escaped = opened(&json!({
            "family": "cal",
            "kind": "event",
            "uid": r#"brief" "2026-06-01T09:00:00"#,
        }));
        assert_ne!(escaped, real);
        assert_eq!(escaped, r#"cal "brief\" \"2026-06-01T09:00:00""#);
    }
}
