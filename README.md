# crmc

<!-- ccid:security:begin (rendered by ccid render; do not edit by hand) -->
**Security and dependencies:** watched by Renovate (with OSV vulnerability alerts); an update is merged only when its tests pass. See the [security policy](SECURITY.md).
<!-- ccid:security:end -->

The command line of the CRM family (the `c` letter): who your people are, when you last had contact, whom you have lost touch with, and one view over your address books. It only reads your mail, calendar and address books: none of that data is changed at any server, and no model is involved. The one file it writes besides `plan --out` is the session file of a sign-in (below). The rules live in [`crml`](https://git.corbet.ch/corbet-crm/crml).

## First example

On the made-up mailbox in `examples/`:

```sh
cp examples/inventory.sql examples/crmc.toml /some/empty/folder/ && cd /some/empty/folder
sqlite3 mail.sqlite < inventory.sql
crmc --config crmc.toml people
```

```
name  address                  organisation  first                   last                    sent  recv  met  quiet
      bo@example.net           example.net   2025-11-20T00:00+00:00  2025-12-10T00:00+00:00  2     0     0    5m
      ann@roofing.example.com  example.com   2024-02-01T00:00+00:00  2024-02-03T00:00+00:00  1     1     0    27m
```

(An inventory holds no display names, so the name column is empty here.)

## Sign in instead of a password

Where a JMAP server takes tokens of an identity provider, give the source these in place of `user` and `password` (both together are refused; CardDAV keeps its password):

```toml
url = "https://mail.example.org"
issuer = "https://id.example.org"
client = "a-client-id"               # of a public client with the device grant
# session = "session.json"           # else the one file the tools share
# scopes = ["openid", "email", "profile", "offline_access"]
```

`crmc sign-in` (`--source NAME` for another than the first) shows an address and a code, waits, and writes the session file; a renewal writes it again. `crmc sign-out` removes it and asks the provider to take the token back, which a provider may not offer or may fail to do: it then says to end the session there. `sign-in` and `sign-out` ignore `--json`. The other commands and `crmc mcp` never start a sign-in: they say which command to run. One sign-in serves `cmlc`, `crmc` and `calc` when they name the same server, issuer and client; with another server give each its own `session`.

The sign-in gives the full rights of the person at that server, to change and send too. Only the program restricts itself to reading. Whoever can read the session file can do all of that until the sign-in is ended at the provider or runs out, so it is worth as much as a password.

## Commands

| Command | Answer |
|---|---|
| `crmc people [--quiet 12m] [--min N] [--org X] [--find TEXT] [--first-after T] [--last-before T] [--after T] [--before T] [--sort last\|count\|name\|first\|sent\|received] [--include written\|received_only\|all]` | name, address, organisation, first and last contact (also last sent and received, in `--json`), sent, received, meetings, quiet since. With `--after`/`--before` the counts are of that span and only who has contact in it is listed. `--include` adds the senders nobody has written to (`written: false`) |
| `crmc person WHO... [--subjects] [--after T] [--before T] [--kind mail\|meeting]` | one person: last sent, received and met, the next meeting (of a series: within a year), tallies and median reply times by year, and a page of the timeline (20); subjects of that page are read only when asked. WHO is an address, a domain, a card id, or words of a name; several mean any of them. Exit code 2 and a list when several people match |
| `crmc orgs [--find TEXT] [--quiet 12m]` | organisations with their last contact and up to 20 of their people; the name is the domain when no card gives one |
| `crmc duplicates` | addresses that may be one person, with the reason |
| `crmc cards [--find TEXT] [--upcoming 14d]` | birthdays and other dates of the address books that are coming, the next first |
| `crmc people --left-out [--find TEXT]` | instead of people: the addresses written to or met that a rule keeps out, each with the rule (`list`, `role`, `relay`, `pattern`, `mass`) |
| `crmc check` | tries every configured source, address books included, and says what it can read (exit code 1 when one fails); how many addresses each rule kept out; the addresses that sent mail but are not declared as own |
| `crmc books` | the address books, their cards, and what of them could not be read |
| `crmc card WHO [--full] [--originals [--from N]]` | one person of all address books joined, with what each join rests on; WHO is an id, mail address, telephone number or words. `--full` adds every field with its source and the source cards. `--originals` adds the text of each source card as written (from a mail server: its JSContact card), 4000 characters at a time, `--from` to go on. Several WHO mean any of them. Exit code 2 and a list when several match |
| `crmc plan [--out FILE] [--weak] [--offset N] [--limit N]` | the proposed joined book and the pairs left apart, each with the reason; with `--weak` the joins that rest on little (same name and telephone number) instead. `--out` writes it to a new file for its owner only. Nothing is written to a server |
| `crmc mcp` | the same questions for agents, over MCP on standard input and output (tools `people`, `person`, `orgs`, `duplicates`, `cards`, `books`, `card` with `originals`, `suggestions` with `weak`, `check`) |

Lists are paged: `--limit` (50 rows; 20 for the timeline and card candidates) and `--offset`; the answer says `total`, and `next_offset` while there is more.

**Times.** Wherever a time is asked for (`T`): a day (`2026-05-01`), an instant (`2026-05-01T14:00+02:00`, also with `[Europe/Zurich]`), or a span back from now (`30d`, `8w`, `12m`, `2y`; months and years by the calendar). A day as `before` includes that day; an instant as `before` excludes itself. Answers give times to the minute with the offset, in `zone` of the configuration (else UTC), named once as `zone`; an all-day meeting stays a date.

**Opening in the other tools.** A timeline entry and an event that could not be placed carry `open`, the arguments for `cmlc` (`{"family":"cml","kind":"message","source":..,"id":..}`) or `calc` (`{"family":"cal","kind":"event","uid":..,"recurrence_id":..}`). `source` is the name of the source here: give it the same name in `cmlc`, with one source here for each mail account.

**Reply times** are estimates, as no threads are known: from the first mail of one side's turn to the next mail of the other side, left out when that took more than 30 days.

Every question: `--json` for a versioned shape (`"version": 1`), `--config FILE`, `--now YYYY-MM-DD` to answer as of a day.

## Configuration

`crmc.toml`: `[rules]` and one `[[source]]` or more; `examples/crmc.toml` shows every key. It is found by `--config`, `$CRMC_CONFIG`, else `$XDG_CONFIG_HOME/crmc/crmc.toml` or `~/.config/crmc/crmc.toml`. A `crmc.toml` in the current folder is not read unless named: it could send your password to a server of its own.

| Source kind | Reads |
|---|---|
| `inventory` | a file written by `cmli survey` (SQLite, opened read only): headers of an old mailbox. No names. Drafts, junk and trash are left out |
| `jmap` | a mail server: mail headers (never a body), calendar events with every past occurrence of recurring ones (expanded here, by `calz`), address book cards. Through the shared client [`cmll`](https://git.corbet.ch/corbet-mail/cmll) in its read-only mode. Drafts, junk and trash are left out |

For `jmap`: `url` (https; plain http to this machine only), `user`, `password` as `env:NAME` or `file:PATH` (never the password itself), and `accounts`, the names of the accounts to read. In place of `user` and `password`: a sign-in (above).

| Source kind | Address books |
|---|---|
| `jmap` | the contacts of each account |
| `vcard` | a vCard file, or a folder of `.vcf` files (`path`) |
| `carddav` | every address book of a CardDAV server (`url`, `user`, `password`, `also`) |

`vcard` and `carddav` books feed `books`, `card` and `plan`, not `people`, `person` or `orgs`: those come from mail and calendar (`jmap`, `inventory`). With only address books they answer that (`no_contact_sources`) instead of an empty table.

**Where a CardDAV password goes:** only to the scheme, host and port of `url`, and to the hosts in `also = ["p01.dav.example.org"]` (`host` or `host:port`). A redirect or an address in an answer that leads anywhere else is an error that names the host; nothing is sent there. Plain `http` to this machine only.

## Limits and what is left out

| Limit | Value |
|---|---|
| card text read from one address book source | `max_bytes` of the source, 64 MiB |
| cards read from one address book source | `max_cards` of the source, 200000 |
| card text of all address books together | `max_bytes` at the top of the file, 64 MiB |
| cards of all address books together | `max_cards` at the top of the file, 200000 |
| CardDAV | 20 s to connect, 120 s for an answer, 64 MiB for one answer |
| one vCard | 4 MiB, 50000 lines |
| text in an answer | cut at 500 characters for cards (4000 with `--full` and for originals), 4096 elsewhere; the file of `plan --out` is not cut |

`books`, `card`, `suggestions` and the file of `plan` carry `incomplete` when something is missing: cards refused, a source that could not be read, a mail account without contacts, a cap reached (with the number left, where it is known), cards a server lists and does not hand out. When no source can be read there is no answer. Control characters, direction marks and line separators are written out as `\uXXXX` in every output.

**Memory** is bounded by the two caps over all books. Measured on a release build: 30,000 cards in two books below 70 MB; 200,000 cards (54 MB of vCards) with 340,000 pairs left apart 570 MB; 291,504 cards (34 MB) with the caps raised 620 MB and 13 s. Raise the caps only with memory to spare.

**Events without a zone** (floating times) are read in `zone = "Europe/Zurich"`, set at the top of the file; without it in UTC, and the answers about contact and `check` then count the meetings so read (`floating_read_as_utc_total`). An all-day date stays that date in every zone. An event that cannot be given a time (an unknown time zone, a rule finer than daily, and the like) counts as no contact; the answers about people and `check` count such events (`not_placed_total`) and name them (`from_events`).

`country` is the calling code for telephone numbers written without one, as `country = "41"`. The rules of joining are in [`crmb`](https://git.corbet.ch/corbet-crm/crmb).

Trash is left out, the owner's own sent mail included, so that an answer does not change on the day a server empties it.

A command reads every source anew. `crmc mcp` keeps what it has read in memory while it runs, never on disk (behind a sign-in, only for the person it was read for), and asks only for what changed: of the address books a vCard file, a CardDAV book or a mail account is read again only when it changed (cards are held as their text); a mail server by the changes since the last read (one request per account when there are none; when it cannot say what changed, that part is read again, and a calendar with any change is read again as a whole), an inventory file when its size, time or inode (or that of its write-ahead log) differ. When a mail or inventory source cannot be read, the questions about people and contact have no answer (`check` says why); the address book answers go on without the source and say so.

## The rules

| Rule | Detail |
|---|---|
| Who becomes a person | somebody you wrote to, or met in an event with both of you in it. Received mail alone creates nobody (`people --include` lists such senders apart) |
| Own addresses | declared under `own`, with every plus form |
| Not a person | role names (info, support, noreply, ...; English, German, French, Italian), marketplace and ticket relays, declared patterns |
| Mailing lists | an address whose "@" replaced by "." is a List-Id seen anywhere is a list |
| Way out | `people = [...]` makes an address a person whatever the lists say; so does the address book card of one human being against a `List-Id` and the built-in lists |
| Drafts, junk, trash | are no contact; a message moved there stops counting, one moved out counts again |
| Invitations | an appointment noted without participants is no contact; a meeting counts when the owner organises it, has accepted it or may attend, or when it names no organiser and keeps no answer of the owner; rooms, resources and groups are no people |
| Bulk mail | never counts; what you wrote counts even when a copy came back through a list |
| Mass mail | more than 20 people creates nobody |
| Organisation | the registrable domain, never of a private provider |
| Same person | declared under `same`, or one address book card; the same full name is only a suggestion |

## Build

```sh
cargo build --release --locked
cargo test --locked
cargo test --release --test load -- --ignored --nocapture   # 150,000 messages and 20,000 cards: time and memory
```

The test on a real server needs `CRMC_TEST_STALWART` (the Stalwart server program) and `CRMC_TEST_STALWART_CLI`; without them it says that it is skipped. It starts a throwaway server on this machine and checks that reading changes no state.

## Licence

LGPL-3.0-only WITH LGPL-3.0-linking-exception. See `LICENSE`, `LICENSES/` and `REUSE.toml`.
