# Roadmap

What comes next, from a review (December 2026) of every open issue in [lharries/whatsapp-mcp](https://github.com/lharries/whatsapp-mcp/issues) (95), every open issue in [verygoodplugins/whatsapp-mcp](https://github.com/verygoodplugins/whatsapp-mcp/issues) (41), a security review and a code review. Upstream issue numbers are given as `lharries#N`.

## Done

- Connects with current whatsmeow (`Client outdated (405)`: lharries#94, #109, #124, #136, #153, #154, #164, #170, #192, #216, #237).
- Media downloads (403: lharries#222 partly, #344), captions (lharries#405 partly).
- Security: token, localhost only, outbox-only sending, safe download names, recipient limits, read-only mode, allowlist (lharries#57, #129, #215, #218, #241).
- Bridge starts and stops with the MCP server; configurable port (lharries#40); exits on logout instead of serving stale data (lharries#86).
- Exact phone matching, escaped search wildcards, capped limits; documents keep their name and type (lharries#327).
- Sent messages are stored and the send returns their ID (lharries#97, #225); every listed message shows its ID.
- History sync uses whatsmeow's own parsing, so disappearing, view-once and edited messages are kept; locations, contacts, polls and stickers are stored; edits and deletes apply, only from the message's author (lharries#45; verygoodplugins#219, #275).
- Times stored in UTC, with a one-time rewrite of older databases and a backup first (lharries#146).
- One row per chat with its real last message; `get_contact_chats` returns each chat once (lharries#282).
- Indexes, WAL, upserts and versioned migrations for older databases (lharries#39, #278, #286).
- What needs you: tags and replies, read receipts, muted/archived/pinned chats, unread chats, calls, reactions, poll votes, group changes, stars, labels, forwarded/view-once/disappearing; `wait_for_reply`; phone-side deletes followed (lharries#147 partly).
- Attachments named with their length; `transcribe_media` with your own command (lharries#84, #289).
- Polls: send them, single or multiple choice, with a picture per option sent first; `get_poll_results` shows the votes.
- Real names instead of long numbers: a `contacts` table from the phone's address book, business names and profile names (marked `~`, as WhatsApp does), private IDs (LID) linked to their phone number, kept current on contact and name changes (lharries#9, #48, #66 partly).

## Next: correctness (bugs people hit every day)

1. **One person, one chat (LID)** (lharries#198, #266): a person's private-ID chat and phone chat are still two chats, and older rows store group senders as whole JIDs. Merge them with `SenderAlt` / `Store.LIDs.GetPNForLID` and migrate old rows.
2. **Python dependencies**: `mcp` 1.6.0 is pinned and later versions reject our tools' declared return types. Fix the return types, pin `mcp<2`, then `uv lock --upgrade` (old h11/starlette/urllib3 advisories).
3. **Older media**: ask the phone to re-upload expired media (`SendMediaRetryReceipt`) (lharries#222).
4. **Presence pulse** after connect (verygoodplugins#319).

## Then: features people ask for

- Reply to a specific message (lharries#121).
- Edit and delete sent messages (lharries#405), reactions (lharries#147) sent and stored, mark as read: behind an opt-in setting.
- Fetch older messages for a chat (fix `requestHistorySync`, lharries#85).
- Structured JSON output (lharries#41) and accent-insensitive full-text search (FTS5).
- List groups and members; status tool ("my number", connected or not).
- One-click install (MCPB) and prebuilt bridges (lharries#87); CI with the Go and Python tests (lharries#149).

## Not planned

- Sending the pairing QR code through a website (lharries#140): it would let that site link a device to your account. Phone-number pairing (`PairPhone`) is the safe alternative.
- Webhooks or auto-download on by default: they widen what a stranger's message can trigger.
