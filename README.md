# wa-agent

**An MCP-first WhatsApp client built for agents: poll-based, presence-safe, never online.**

`wa-agent` is a small Rust command-line tool and MCP server that lets an AI
agent send and receive WhatsApp messages without living inside WhatsApp.
It is disconnected by default: it connects only to poll for new messages or
to send a message, then disconnects. It never holds a connection open, never
shows you as online, never sends typing indicators, and never marks
messages read unless explicitly told to.

## Why this exists

Browser automation is how most agents use WhatsApp today, and it is the
wrong shape for the job:

| | Browser automation | wa-agent |
|---|---|---|
| Presence | Shows you online the whole session | Disconnected by default; brief poll windows only |
| Typing / read receipts | Leaks activity as you work | Never sent, except explicit opt-in read receipts |
| Reliability | QR re-pairing, layout changes, session death | Persistent linked-device session, reconnects per operation |
| Agent interface | Screen-scraping | CLI + MCP tools with strict JSON schemas and cursors |
| Message history | Re-read the chat every time | Local inbox store; reads need no connection at all |

If you want an agent that can negotiate with vendors, answer customers, or
triage an inbox on a schedule — without looking like it never sleeps —
this is the shape that fits.

## Features

- **Disconnected by default.** No daemon, no listener, no standing
  connection. Connections happen only for `poll` and `send` operations.
- **Poll, don't listen.** `poll` connects, collects new messages into a
  local inbox, and disconnects. Recommended cadence: every 30 minutes
  inside configured windows (e.g. 09:00–21:00 America/Sao_Paulo), plus
  on-demand polls before any send batch.
- **No typing indicators, no auto-read.** Messages are never marked read
  automatically; `mark-read` is an explicit opt-in operation.
- **Presence minimized.** Every connection immediately sends presence
  `unavailable`. See [Presence](#presence) for the honest limitation.
- **Local inbox.** `chats` and `messages` read from a local JSONL store,
  so reviewing history never requires connecting.
- **MCP server over stdio.** Seven tools with strict JSON schemas:
  `wa_status`, `wa_poll`, `wa_list_chats`, `wa_fetch_messages`,
  `wa_send_message`, `wa_mark_read`, `wa_search_contacts`.
- **One message per send.** `send` connects, sends exactly one message,
  and disconnects. `--dry-run` validates without sending anything.

## Quickstart

### Build

```sh
cargo build
# binary: ./target/debug/wa-agent
```

### Pair (one time)

```sh
./target/debug/wa-agent pair
```

This prints a QR code and saves a QR PNG to `<state-dir>/qr.png`.
On your phone: **WhatsApp > Settings > Linked Devices > Link a Device**,
then scan the code. The session is persisted, so later runs reuse it
without re-pairing.

Pair-code mode instead of QR:

```sh
./target/debug/wa-agent pair --phone 15551234567
# Enter the printed code on your phone:
# WhatsApp > Linked Devices > Link with phone number
```

### Check status

```sh
./target/debug/wa-agent status
```

### First poll

```sh
./target/debug/wa-agent poll --window-secs 60
./target/debug/wa-agent chats
./target/debug/wa-agent messages --chat 15551234567@s.whatsapp.net --limit 20
```

### First send

```sh
# Always dry-run first when scripting:
./target/debug/wa-agent send --to 15551234567 --text "Hello!" --dry-run
./target/debug/wa-agent send --to 15551234567 --text "Hello!"
```

### MCP server mode

```sh
./target/debug/wa-agent mcp
```

This speaks JSON-RPC 2.0 over stdio (newline-delimited): `initialize`,
`tools/list`, `tools/call`, `ping`. Point any MCP client at the binary
with `mcp` as its argument. The seven tools are listed under
[Features](#features) above; their input schemas are served by
`tools/list`.

### Recommended polling schedule

Poll every 30 minutes inside business hours, plus an on-demand poll
before any send batch. Example (cron, America/Sao_Paulo):

```cron
*/30 9-21 * * * /path/to/wa-agent poll --window-secs 60
```

Sends go out inside the same windows — never as instant replies at all
hours. That is both the presence policy and, conveniently, good
negotiation: a party that answers on its own schedule looks like it has
alternatives.

## State and configuration

All state lives under one directory (created with `0700` permissions):

- `session.db` — the linked-device session. **This is equivalent to
  account access.** Never share it, commit it, paste it into chat, or
  upload it anywhere.
- `inbox.jsonl` — messages captured by `poll`.
- `cursor.json` — last-poll bookkeeping.
- `qr.png` — the most recent pairing QR code.

Resolution order: `--state-dir` flag > `WA_AGENT_STATE` environment
variable > `~/.config/wa-agent`. No personal paths are hardcoded.

## CLI reference

```
wa-agent pair [--phone <digits>] [--code <8 chars>] [--qr-out <path>] [--timeout-secs N]
wa-agent status
wa-agent poll [--window-secs N]            # default 60
wa-agent send --to <phone|jid> --text <text> [--dry-run]
wa-agent chats
wa-agent messages --chat <jid> [--since <unix>] [--limit N] [--oldest-first]
wa-agent mark-read --chat <jid> --message-ids <id,id,...>
wa-agent mcp
```

## Presence

On every connection, wa-agent immediately sends presence `unavailable`
and never sends `available`, typing indicators, or read receipts (except
explicit `mark-read`).

**Honest limitation:** the underlying `whatsapp-rust` library emits an
`available` stanza during its own (re)connect sequence, before
wa-agent's `unavailable` stanza lands. A contact could therefore glimpse
a brief online flash in the seconds around a poll or send. The design
keeps that window short and infrequent — brief scheduled polls, not a
standing connection — so presence is *minimized*, not cryptographically
zero. If absolute invisibility is ever required, do not connect at all.

## Disclaimer

This is an **unofficial client**. It is not affiliated with, endorsed
by, or supported by Meta or WhatsApp. Using it may violate Meta's Terms
of Service and could lead to account suspension or banning. Keep volume
human-paced: occasional batches inside business hours, never spam, never
bulk messaging. You are responsible for how you use it.

## License

MIT — see [LICENSE](LICENSE).
