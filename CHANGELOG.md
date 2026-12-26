# Changelog

## 0.1.0

- First version: people, person, orgs, duplicates, check and mcp; the inventory and jmap sources.
- `people --left-out` and the counts per rule in `check`.
- `mcp` keeps what it read and asks only for changes. Trash is no contact.
- A `crmc.toml` in the current folder is read only when named; unknown MCP arguments are refused.
- `books`, `card` and `plan` (MCP `books`, `card`, `suggestions`) over JMAP, CardDAV and vCard address books; new source kinds `vcard` and `carddav`, new key `country`.
- Joining leaves doubtful cards apart: generations, birthdays, genders, role and household addresses, telephone numbers with unequal names.
- Ids come from the server host, the account and the card's uid, never from a source name.
- What a vCard holds that could not be taken over is listed by `books`.
- A CardDAV password goes only to the configured scheme, host and port and to the hosts in `also`.
- Time and size limits for CardDAV; `max_bytes` and `max_cards` per address book source.
- `card --originals` (MCP `originals`): the text of the source cards, in pieces.
- Answers say what is incomplete; `not_carried_over_total` counts losses. Names that cards choose are inside `from_cards`.
- Control characters and direction marks are written out in every output; every text is cut.
- vCard 2.1: a card embedded in `AGENT:` no longer takes the outer card with it.
- Recurring events are expanded here (`calz`): long series are no longer left out, and times without a zone are read in the new key `zone`. Events that cannot be placed are counted and named.
- `plan --weak` (MCP `suggestions` with `weak`) lists the joins that rest on little; `card` shows what each join rests on; new `plan --offset`.
- Caps over all address books together (`max_bytes`, `max_cards` at the top of the file). Much less memory: cards are held as text, `books` builds no proposal, `mcp` reads again only the file, book or account that changed.
- The file of `plan --out` holds one person or pair on each line and says what is `incomplete`.
