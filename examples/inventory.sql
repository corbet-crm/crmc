-- SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
-- SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception
--
-- A made-up mailbox in the form `cmli survey` writes (the tables and columns crmc reads).
--   sqlite3 mail.sqlite < inventory.sql
PRAGMA user_version = 1;
CREATE TABLE folders(id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, role TEXT);
CREATE TABLE messages(
  id INTEGER PRIMARY KEY, folder INTEGER NOT NULL, received INTEGER, flags TEXT NOT NULL DEFAULT '',
  message_id TEXT, from_addr TEXT, list_id TEXT, list_unsub INTEGER NOT NULL DEFAULT 0,
  precedence TEXT, auto_submitted TEXT, sent INTEGER NOT NULL DEFAULT 0, subject TEXT);
CREATE TABLE recipients(message INTEGER NOT NULL, field TEXT NOT NULL, address TEXT NOT NULL,
  PRIMARY KEY(message, field, address)) WITHOUT ROWID;
CREATE TABLE labels(message INTEGER NOT NULL, label TEXT NOT NULL, PRIMARY KEY(message, label)) WITHOUT ROWID;

INSERT INTO folders VALUES (1, 'INBOX', NULL), (2, 'Sent', 'sent'), (3, 'Drafts', 'drafts'), (4, 'Spam', 'junk'), (5, 'Trash', 'trash');

INSERT INTO messages(id, folder, received, flags, message_id, from_addr, list_id, list_unsub, precedence, auto_submitted, sent, subject) VALUES
  (1, 2, unixepoch('2024-02-01'), '', 'a1@example.org', 'me@example.org', NULL, 0, NULL, NULL, 1, 'Offer for the roof'),
  (2, 1, unixepoch('2024-02-03'), '', 'a2@example.com', 'ann@roofing.example.com', NULL, 0, NULL, NULL, 0, 'Re: Offer for the roof'),
  (3, 2, unixepoch('2025-11-20'), '', 'a3@example.org', 'me+garden@example.org', NULL, 0, NULL, NULL, 1, 'Spring planting'),
  (4, 1, unixepoch('2025-11-21'), '', 'a4@example.net', 'offers@shop.example.net', '<offers.shop.example.net>', 1, 'bulk', NULL, 0, 'Sale'),
  (5, 1, unixepoch('2025-11-22'), '', 'a5@example.net', 'stranger@example.net', NULL, 0, NULL, NULL, 0, 'Hello'),
  (6, 3, unixepoch('2025-12-01'), '\Draft', 'a6@example.org', 'me@example.org', NULL, 0, NULL, NULL, 0, 'Never sent'),
  (7, 4, unixepoch('2025-12-02'), '', 'a7@example.net', 'ann@roofing.example.com', NULL, 0, NULL, NULL, 0, 'Junk'),
  (8, 2, unixepoch('2025-12-10'), '', 'a8@example.org', 'me@example.org', NULL, 0, NULL, NULL, 1, 'Lunch?'),
  -- an export that knows drafts and junk by a label only
  (9, 1, unixepoch('2025-12-11'), '', 'a9@example.org', 'me@example.org', NULL, 0, NULL, NULL, 0, 'Half a sentence'),
  (10, 5, unixepoch('2025-12-12'), '', 'a10@example.org', 'me@example.org', NULL, 0, NULL, NULL, 1, 'Thrown away');
INSERT INTO labels VALUES (9, 'Drafts');

INSERT INTO recipients VALUES
  (1, 'to', 'ann@roofing.example.com'), (1, 'cc', 'info@roofing.example.com'),
  (2, 'to', 'me@example.org'),
  (3, 'to', 'bo@example.net'), (3, 'bcc', 'me@example.org'),
  (4, 'to', 'me@example.org'), (5, 'to', 'me@example.org'),
  (6, 'to', 'draft@example.net'), (7, 'to', 'me@example.org'),
  (8, 'to', 'bo@example.net'), (8, 'delivered-to', 'other@example.net'),
  (9, 'to', 'labelled@example.net'), (10, 'to', 'binned@example.net');
