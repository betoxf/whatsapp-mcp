# whatsapp-mcp in Rust

One program instead of the Go bridge plus the Python server: it holds the
WhatsApp connection, saves messages to `messages.db` and answers MCP tool calls
on stdin/stdout. Prebuilt programs are on the
[releases page](https://github.com/betoxf/whatsapp-mcp/releases/latest); the Go
bridge and Python server remain for the tools listed at the end.

```bash
cargo build --release              # target/release/whatsapp-mcp, ~18 MB, no Go, Python or uv
whatsapp-mcp link                  # link once: shows a QR code (--phone 15551234567 for a pair code)
whatsapp-mcp                       # run as the MCP server
```

- Data goes in `--store DIR`, `WHATSAPP_STORE_DIR`, or a `store` folder next to
  the program; files are sent from the `outbox` folder beside it.
- `WHATSAPP_MESSAGES_DB=path/to/messages.db` keeps the history in another
  database, such as the Go bridge's (never run both programs on it at once).
- Each MCP client session starts its own copy, but a login connects only once:
  the first copy holds `store/connection.lock` and connects; the others read
  the database and pass sends, downloads and lookups to it (over a loopback
  port and a secret in `store/relay.json` only you can read), and one takes
  over when the holder ends. Watching typing in `wait_for_reply` works only in
  the session holding the connection.
- `WHATSAPP_READ_DB=path/to/messages.db` makes the tools read another database
  (read-only), for comparing with the Python server.
- The same settings as today: `WHATSAPP_READ_ONLY`, `WHATSAPP_ALLOWED_RECIPIENTS`,
  `WHATSAPP_MEDIA_ROOTS`, `WHATSAPP_TRANSCRIBE_COMMAND`; logs go to
  `store/whatsapp-mcp.log` (`WHATSAPP_LOG=debug` for more).
- Linking makes a new login: the Go bridge's login can't be reused.

| Crate | What it does |
| --- | --- |
| `types` | What the WhatsApp side tells the database side |
| `store` | `messages.db`: the same schema (version 6) and the same answers as the Python server |
| `security` | Outbox-only sending, safe file names, recipient rules, voice notes (ffmpeg, or `--features native-voice`) |
| `client` | WhatsApp through [whatsapp-rust](https://github.com/oxidezap/whatsapp-rust) 0.8 (pinned); never sends read receipts, and shows you online only while `wait_for_reply` watches typing with `WHATSAPP_ALLOW_ONLINE=1` |
| `server` | The program and its 21 MCP tools |

It has every tool and record the Go bridge has: group and contact info, the blocked
list, typing while waiting for a reply, calls, labels, stars, group changes,
disappearing-message timers, and deletes from your phone. Deletes found by the
first full read of your phone's settings may be old, so they wait:
`whatsapp-mcp phone-deletes` says how many messages they would remove, and
`whatsapp-mcp phone-deletes --apply` removes them.

Known gap: whatsapp-rust 0.8 has an open issue with sending to groups
([oxidezap/whatsapp-rust#2233](https://github.com/oxidezap/whatsapp-rust/issues/2233));
sending to a group is not tested here yet. Sending to people works.
