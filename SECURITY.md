# Security

This server reads your WhatsApp messages and can send messages and files as you, so security problems matter here.

## Reporting a vulnerability

Please report privately through the **Report a vulnerability** button on this repository's Security tab (GitHub private vulnerability reporting), not in a public issue or pull request. Include what an attacker controls (a WhatsApp contact, a web page, a prompt injection, another local user) and what they can reach.

You will get an answer within a week. Fixes are released as soon as they are ready, and the report is credited unless you prefer otherwise.

## What the bridge protects

- The REST API listens on 127.0.0.1 only and needs the token in `whatsapp-bridge/store/.bridge-token`, a localhost `Host` header and JSON bodies. The MCP server checks `/api/health` answers with that token before using the port.
- File names chosen by senders are reduced to a plain name inside `whatsapp-bridge/store/`.
- Files are only sent from `whatsapp-bridge/outbox` (or `WHATSAPP_MEDIA_ROOTS`). The opened file is checked, not the path, and nothing in `store/` is sent. Voice conversion happens after that check, with ffmpeg limited to audio and video formats.
- Status, broadcast lists, channels and bots are never sent to. `WHATSAPP_READ_ONLY` turns sending off; `WHATSAPP_ALLOWED_RECIPIENTS` limits who can be messaged.
- `store/` (your login and every message) and everything in it is made readable only by you, and message text is kept out of the bridge's log.

## What it cannot protect

An agent that reads untrusted messages and can send messages can be steered by a prompt injection. Keep your MCP client asking before tools that send, and keep sensitive files out of the folders files can be sent from.
