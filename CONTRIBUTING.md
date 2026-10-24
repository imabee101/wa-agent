# Contributing to wa-agent

Small, readable, and boring is the goal. This is a tool its users will
own and modify, so clarity beats cleverness.

## Getting started

```sh
cargo build
cargo run -- --help
```

No account or phone is needed to build and inspect the code. Pairing
(`wa-agent pair`) is the only step that needs a real WhatsApp account,
and it is never required for development.

## Rules

- **Presence first.** Any change that connects must disconnect when it
  finishes. No daemons, no listeners, no background connections. Never
  add auto-read, typing indicators, or presence `available`.
- **No auto-replies, no drafting inside the binary.** wa-agent moves
  messages; the agent layer decides what they say.
- **Keep the surface small.** New subcommands or MCP tools need a clear
  reason in the PR description. Prefer extending the inbox store over
  adding new live queries.
- **Never commit state.** Session DBs, inbox files, cursors, and QR
  images are gitignored. If you accidentally stage one, stop and remove
  it from the index before pushing — and treat an exposed session DB as
  a compromised account: unlink the device from the phone.
- **Test what you can offline.** `cargo build` must stay clean, and
  `wa-agent mcp` must answer `initialize` and `tools/list` without a
  session present (those paths never connect).

## Pull requests

Keep them focused, note the presence implications of any change, and
update README.md if you change the CLI or MCP surface.
