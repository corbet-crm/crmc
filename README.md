# crmc

<!-- ccid:security:begin (rendered by ccid render; do not edit by hand) -->
**Security and dependencies:** watched by Renovate (with OSV vulnerability alerts); an update is merged only when its tests pass. See the [security policy](SECURITY.md).
<!-- ccid:security:end -->

The command line of the CRM family (the `c` letter): who your people are, when you last had contact, and whom you have lost touch with. It only reads: nothing is stored, nothing is changed anywhere, no model is involved. The rules live in [`crml`](https://git.corbet.ch/corbet-crm/crml).

## First example

On the made-up mailbox in `examples/`:

```sh
cp examples/inventory.sql examples/crmc.toml /some/empty/folder/ && cd /some/empty/folder
sqlite3 mail.sqlite < inventory.sql
crmc --config crmc.toml people
```

```
name  address                  organisation  first       last        sent  recv  met  quiet
      bo@example.net           example.net   2025-11-20  2025-12-10  2     0     0    5m
      ann@roofing.example.com  example.com   2024-02-01  2024-02-03  1     1     0    27m
```

(An inventory holds no display names, so the name column is empty here.)

## Commands

| Command | Answer |
|---|---|
| `crmc people [--quiet 12m] [--min N] [--org X] [--find TEXT] [--sort last\|count\|name]` | name, address, organisation, first and last contact, sent, received, meetings, quiet since |
| `crmc person WHO [--subjects]` | everything about one person and the timeline, as pointers to the source; subjects are read at the source only when asked. Exit code 2 and a list when several people match |
| `crmc orgs` | organisations with their people |
| `crmc duplicates` | addresses that may be one person, with the reason |
| `crmc people --left-out [--find TEXT]` | instead of people: the addresses written to or met that a rule keeps out, each with the rule (`list`, `role`, `relay`, `pattern`, `mass`) |
| `crmc check` | tries every configured source and says what it can read; how many addresses each rule kept out; the addresses that sent mail but are not declared as own |
| `crmc mcp` | the same questions for agents, over MCP on standard input and output (tools `people`, `person`, `orgs`, `duplicates`, `check`) |

Everywhere: `--json` for a versioned shape (`"version": 1`), `--config FILE`, `--now YYYY-MM-DD` to answer as of a day.

## Configuration

`crmc.toml`: `[rules]` and one `[[source]]` or more; `examples/crmc.toml` shows every key. It is found by `--config`, `$CRMC_CONFIG`, else `$XDG_CONFIG_HOME/crmc/crmc.toml` or `~/.config/crmc/crmc.toml`. A `crmc.toml` in the current folder is not read unless named: it could send your password to a server of its own.

| Source kind | Reads |
|---|---|
| `inventory` | a file written by `cmli survey` (SQLite, opened read only): headers of an old mailbox. No names. Drafts, junk and trash are left out |
| `jmap` | a mail server: mail headers (never a body), calendar events with every past occurrence of recurring ones, address book cards. Through the shared client [`cmll`](https://git.corbet.ch/corbet-mail/cmll) in its read-only mode. Drafts, junk and trash are left out |

For `jmap`: `url` (https; plain http to this machine only), `user`, `password` as `env:NAME` or `file:PATH` (never the password itself), and `accounts`, the names of the accounts to read.

Trash is left out, the owner's own sent mail included, so that an answer does not change on the day a server empties it.

A command reads every source anew. `crmc mcp` keeps what it has read in memory while it runs, never on disk, and asks only for what changed: a mail server by the changes since the last read (one request per account when there are none; when it cannot say what changed, that part is read again, and a calendar with any change is read again as a whole), an inventory file when its size, time or inode (or that of its write-ahead log) differ. When a source cannot be read, there is no answer (`check` says why).

## The rules

| Rule | Detail |
|---|---|
| Who becomes a person | somebody you wrote to, or met in an event with both of you in it. Received mail alone creates nobody |
| Own addresses | declared under `own`, with every plus form |
| Not a person | role names (info, support, noreply, ...; English, German, French, Italian), marketplace and ticket relays, declared patterns |
| Mailing lists | an address whose "@" replaced by "." is a List-Id seen anywhere is a list |
| Way out | `people = [...]` makes an address a person whatever the lists say; so does the address book card of one human being against a `List-Id` and the built-in lists |
| Drafts, junk, trash | are no contact; a message moved there stops counting, one moved out counts again |
| Invitations | a meeting counts when the owner organises it, has accepted it or may attend, or when it names no organiser and keeps no answer of the owner; rooms, resources and groups are no people |
| Bulk mail | never counts; what you wrote counts even when a copy came back through a list |
| Mass mail | more than 20 people creates nobody |
| Organisation | the registrable domain, never of a private provider |
| Same person | declared under `same`, or one address book card; the same full name is only a suggestion |

## Build

```sh
cargo build --release --locked
cargo test --locked
cargo test --release --test load -- --ignored --nocapture   # 150,000 messages: time and memory
```

The test on a real server needs `CRMC_TEST_STALWART` (the Stalwart server program) and `CRMC_TEST_STALWART_CLI`; without them it says that it is skipped. It starts a throwaway server on this machine and checks that reading changes no state.

## Licence

LGPL-3.0-only WITH LGPL-3.0-linking-exception. See `LICENSE`, `LICENSES/` and `REUSE.toml`.
