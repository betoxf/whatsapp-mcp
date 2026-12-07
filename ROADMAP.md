# Roadmap

What comes next, from a review (December 2026) of every open issue in [lharries/whatsapp-mcp](https://github.com/lharries/whatsapp-mcp/issues) (95), every open issue in [verygoodplugins/whatsapp-mcp](https://github.com/verygoodplugins/whatsapp-mcp/issues) (41), a security review and a code review. Upstream issue numbers are given as `lharries#N`.

## Done

- Connects with current whatsmeow (`Client outdated (405)`: lharries#94, #109, #124, #136, #153, #154, #164, #170, #192, #216, #237).
- Media downloads (403: lharries#222 partly, #344), captions (lharries#405 partly).
- Security: token, localhost only, outbox-only sending, safe download names, recipient limits, read-only mode, allowlist (lharries#57, #129, #215, #218, #241).
- Bridge starts and stops with the MCP server; configurable port (lharries#40); exits on logout instead of serving stale data (lharries#86).
- Exact phone matching, escaped search wildcards, capped limits; documents keep their name and type (lharries#327).

## Next: correctness (bugs people hit every day)

1. **Store sent messages** (lharries#97, #225): the agent cannot see what it sent, and gets no message ID to reply to.
2. **One person, one chat (LID)** (lharries#9, #48, #66, #198, #266): senders are stored three ways and LID chats split from phone chats. Normalize with `SenderAlt` / `Store.LIDs.GetPNForLID`, migrate old rows, update names on `events.Contact` / `events.PushName`.
3. **Unwrap disappearing and view-once messages in history sync** (`ParseWebMessage`); keep reactions, polls, locations, contacts, stickers, edits and deletes instead of dropping them (lharries#45; verygoodplugins#219, #275).
4. **Times in UTC** (lharries#146): stored with the local offset and compared as text; an `after` in UTC returns everything.
5. **One row per chat and the right last message** (lharries#282): duplicates when two messages share a second; `get_contact_chats` returns one row per message.
6. **Indexes, WAL, upserts** (lharries#278, #286): reading a chat's history goes from 12.6 ms to 0.03 ms; each incoming message currently scans the chats table.
7. **Python dependencies**: `mcp` 1.6.0 is pinned and later versions reject our tools' declared return types. Fix the return types, pin `mcp<2`, then `uv lock --upgrade` (old h11/starlette/urllib3 advisories).
8. **Older media**: ask the phone to re-upload expired media (`SendMediaRetryReceipt`) (lharries#222).
9. **Schema migrations** for old databases (lharries#39) and a presence pulse after connect (verygoodplugins#319).

## Then: features people ask for

- Reply to a specific message (lharries#121) and return message IDs for every message.
- Edit and delete sent messages (lharries#405), reactions (lharries#147), mark as read: behind an opt-in setting.
- Fetch older messages for a chat (fix `requestHistorySync`, lharries#85).
- Structured JSON output (lharries#41) and accent-insensitive full-text search (FTS5).
- List groups and members; status tool ("my number", connected or not).
- Voice-note transcription, opt-in (lharries#84, #289).
- One-click install (MCPB) and prebuilt bridges (lharries#87); CI with the Go and Python tests (lharries#149).

## Not planned

- Sending the pairing QR code through a website (lharries#140): it would let that site link a device to your account. Phone-number pairing (`PairPhone`) is the safe alternative.
- Webhooks or auto-download on by default: they widen what a stranger's message can trigger.
