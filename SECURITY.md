# Security

This server reads your WhatsApp messages and can send messages and files as you, so security problems matter here.

## Reporting a vulnerability

Please report privately through the **Report a vulnerability** button on this repository's Security tab (GitHub private vulnerability reporting), not in a public issue or pull request. Include what an attacker controls (a WhatsApp contact, a web page, a prompt injection, another local user) and what they can reach.

You will get an answer within a week. Fixes are released as soon as they are ready, and the report is credited unless you prefer otherwise.

## What the bridge protects

- The REST API listens on 127.0.0.1 only and needs the token in `whatsapp-bridge/store/.bridge-token`, a JSON body and a localhost `Host` header.
- File names chosen by senders are reduced to a plain name inside `whatsapp-bridge/store/`.
- Files are only sent from the folders in `WHATSAPP_MEDIA_ROOTS` (by default your user folders and the temporary folders), never from `store/`.
- `store/` (your login and every message) is readable only by you.

## What it cannot protect

An agent that reads untrusted messages and can send messages can be steered by a prompt injection. Keep your MCP client asking before tools that send, and keep sensitive files out of the folders files can be sent from.
