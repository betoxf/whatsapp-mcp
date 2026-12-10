<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/whatsapp-mcp-logo-dark.svg">
    <img src="assets/brand/whatsapp-mcp-logo-light.svg" alt="WhatsApp MCP logo: a chat bubble with a command prompt in it" width="120">
  </picture>

  <h3>WhatsApp MCP</h3>
  <p><strong>Your WhatsApp, ready for your agent.</strong></p>
  <p>An MCP server that lets Claude, Cursor and other agents search your chats, read photos and documents, and send messages and files from your own WhatsApp account. It signs in as a linked device and keeps your messages in a local database on your computer.</p>

  <p><strong>🦀 Rewritten in Rust.</strong> It's now one 18 MB program: download it and run it, with no Go, Python or uv to install. It starts in 40 ms instead of 290 ms, answers 3 to 14 times faster and uses about 20 MB of memory instead of over 90 MB. <a href="#install">Install it</a>. It has every tool the original Go + Python version has, which is still here too.</p>

  <p>
    <a href="LICENSE"><img src="assets/badges/license.svg" alt="MIT license"></a>
    <img src="assets/badges/mcp.svg" alt="MCP server">
    <img src="assets/badges/rust.svg" alt="Written in Rust">
    <img src="assets/badges/go.svg" alt="Go bridge">
    <img src="assets/badges/python.svg" alt="Python 3.11 or newer">
    <img src="assets/badges/platforms.svg" alt="macOS, Linux and Windows">
  </p>

  <p>
    <a href="#install">Install</a> ·
    <a href="#quick-start">Quick start</a> ·
    <a href="#tools">Tools</a> ·
    <a href="#settings">Settings</a> ·
    <a href="#how-it-works">How it works</a> ·
    <a href="#security">Security</a> ·
    <a href="#faq">FAQ</a> ·
    <a href="ROADMAP.md">Roadmap</a> ·
    <a href="SECURITY.md">Report a vulnerability</a>
  </p>
</div>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/readme/hero-dark.png">
    <img src="assets/readme/hero-light.png" alt="Illustration: you ask your agent what Sam said about Friday's delivery. The agent searches your WhatsApp messages, quotes Sam asking to move it to Saturday at 9 AM, and asks your OK before sending the reply. Next to it, your phone with the bridge as a linked device, and a note that messages stay in a database on your computer." width="880">
  </picture>
</p>

## Why this one

This is a maintained continuation of [lharries/whatsapp-mcp](https://github.com/lharries/whatsapp-mcp) by Luke
Harries, which has had no merges since July 2025 while WhatsApp kept changing. It keeps the same tools, folders and
database, so an existing install [moves over](#moving-over-from-lharrieswhatsapp-mcp) without scanning a new QR code.

| Capability | What it gives you |
| --- | --- |
| Connects today | whatsmeow is current, so WhatsApp no longer refuses the bridge with `Client outdated (405)`. |
| Reads everything | Text, captions, locations, contacts, polls, stickers, and disappearing, view-once and edited messages, live and from history. |
| Real names | Senders show as "Name (phone)" from your address book, business names and profile names (marked `~`, as WhatsApp does), also behind WhatsApp's private IDs. |
| Knows what needs you | Tags and replies to you, unread chats, read receipts on your messages, muted, archived and pinned chats, calls, reactions and poll votes. |
| Follows your phone | Messages and chats you delete or clear on your phone are removed here too; stars and labels match. |
| Waits for an answer | `wait_for_reply` returns as soon as someone answers, within the conversation. |
| Sees what it sent | Messages your agent sends are saved too, with their ID, so it can quote and follow up on them. |
| Keeps edits and deletes | An edit replaces the text and a delete removes it, but only when the person who wrote the message made it. |
| Opens media | Each message says what it carries ("voice note 1:15", a document's name), so the agent decides what to download, look at or transcribe. |
| Sends files and voice | Images, videos and documents, and any audio as a playable voice message (ffmpeg converts it). |
| Sends polls | Polls people answer with a tap, single or multiple choice, optionally with a picture for each option; `get_poll_results` shows who picked what. |
| Correct times | Times are stored in UTC and shown in your time zone, so "after Monday 9 AM" means what you think. |
| Fast lists | Indexes and one row per chat: listing chats or a chat's history takes milliseconds on tens of thousands of messages. |
| Starts by itself | The MCP server starts the bridge when a tool needs it and stops it when it exits. |
| Locked to your computer | The bridge only answers `127.0.0.1`, with a token only you can read. A web page can't drive it. |
| Sends only what you put out | Files go out only from one outbox folder. Status, broadcast lists, channels and bots are refused. |
| You set the limits | Read-only mode, or a list of the only people it may send to. |

> [!CAUTION]
> Like any MCP server that reads private data and can send messages, this one is exposed to
> [the lethal trifecta](https://simonwillison.net/2025/Jun/16/the-lethal-trifecta/): a message written to trick your
> agent could try to make it send your data somewhere. The limits above make that harder, not impossible. Keep your MCP
> client asking before every tool that sends, or turn on [read-only mode](#settings).

## Install

### Rust version (one download)

Download the program for your computer from the [latest release](https://github.com/betoxf/whatsapp-mcp/releases/latest):
`macos-arm64` (Apple silicon), `macos-x64`, `linux-x64`, `linux-arm64` or `windows-x64`. For example, on a Mac with
Apple silicon:

```bash
mkdir -p ~/whatsapp-mcp && cd ~/whatsapp-mcp
curl -L https://github.com/betoxf/whatsapp-mcp/releases/latest/download/whatsapp-mcp-macos-arm64.tar.gz | tar xz
./whatsapp-mcp link
```

`link` shows a QR code: scan it with WhatsApp on your phone (**Settings > Linked Devices > Link a device**). Then add
it to your MCP client and restart the client:

```bash
claude mcp add whatsapp -- ~/whatsapp-mcp/whatsapp-mcp
```

```json
{ "mcpServers": { "whatsapp": { "command": "/Users/you/whatsapp-mcp/whatsapp-mcp" } } }
```

It keeps its data in a `store` folder next to the program and sends files only from the `outbox` folder beside it.
The same [settings](#settings) apply. Deletes you made on your phone before linking wait until you run
`./whatsapp-mcp phone-deletes` (it says how many) and `./whatsapp-mcp phone-deletes --apply`. To build it yourself instead: `cd whatsapp-mcp-rs && cargo build --release`. More in
[whatsapp-mcp-rs](whatsapp-mcp-rs/README.md).

#### Many apps and sessions, one connection

A WhatsApp login can be connected only once, but every Claude session (and any other MCP client) starts its own copy.
The copies share the connection: one holds it, and the others pass it the calls that need it (sending, downloads,
group and contact lookups). By default the first copy started holds it. On a Mac you can instead run it as a service of
its own, so it holds the connection whatever apps are open. launchd starts it at login and again if it stops:

```bash
~/whatsapp-mcp/whatsapp-mcp service install    # also: status, restart, stop, start, uninstall
```

Your apps keep the same MCP setting. Their copies then pass their calls to the service. After you install a new
version over the program, the service restarts into it within a minute. To link again, run `service stop`, then
`link`, then `service start`.

### Go + Python version

You need:

- [Go](https://go.dev/dl/) 1.26 or newer, with a C compiler (on Windows, [see below](#windows))
- Python 3.11 or newer and [uv](https://docs.astral.sh/uv/) (`curl -LsSf https://astral.sh/uv/install.sh | sh`)
- An MCP client: Claude Code, Claude Desktop, Cursor or another
- [ffmpeg](https://ffmpeg.org) (optional), only to turn other audio into voice messages

**1. Clone it and build the bridge**

```bash
git clone https://github.com/betoxf/whatsapp-mcp.git
cd whatsapp-mcp/whatsapp-bridge
go build -o whatsapp-bridge .
```

**2. Link it to your phone, once**

```bash
./whatsapp-bridge
```

Scan the QR code with WhatsApp on your phone (**Settings > Linked Devices > Link a device**). When it says it is
connected, stop it with Ctrl+C. From now on the MCP server starts the bridge when it needs it. After about 20 days
without use, WhatsApp may ask you to link it again.

**3. Add the server to your MCP client**

Claude Code:

```bash
claude mcp add whatsapp -- uv --directory /path/to/whatsapp-mcp/whatsapp-mcp-server run main.py
```

Claude Desktop (`~/Library/Application Support/Claude/claude_desktop_config.json`), Cursor (`~/.cursor/mcp.json`)
and most other clients:

```json
{
  "mcpServers": {
    "whatsapp": {
      "command": "/path/to/uv",
      "args": ["--directory", "/path/to/whatsapp-mcp/whatsapp-mcp-server", "run", "main.py"]
    }
  }
}
```

`/path/to/uv` is what `which uv` prints. Then restart your client.

<details id="windows">
<summary><strong>Windows</strong></summary>

The bridge's SQLite driver needs CGO, which is off by default on Windows. Install a C compiler, for example through
[MSYS2](https://www.msys2.org/) with its `ucrt64\bin` folder on your `PATH`
([guide](https://code.visualstudio.com/docs/cpp/config-mingw)), then build with CGO on:

```bash
cd whatsapp-bridge
go env -w CGO_ENABLED=1
go build -o whatsapp-bridge.exe .
```

Without it the bridge stops with `Binary was compiled with 'CGO_ENABLED=0', go-sqlite3 requires cgo to work`.

</details>

### Moving over from lharries/whatsapp-mcp

Keep your `whatsapp-bridge/store/` folder: it holds the login and your messages. Pull this repository into your
existing clone, or copy `store/` into a new one:

```bash
git remote add maintained https://github.com/betoxf/whatsapp-mcp.git
git pull maintained main
```

Then rebuild the bridge (step 1, no QR code needed) and restart your MCP client. On its first start the bridge brings
the database up to date: it adds what is missing and rewrites stored times in UTC, after saving a copy as
`whatsapp-bridge/store/messages-before-utc.db`. Delete that copy once everything looks right.

## Quick start

Ask your agent, in your own words:

```text
What did Sam say about the delivery this week?
Summarize the Family group since Friday.
Show me the last photo Ana sent and tell me what's in it.
Send Sam "Saturday at 9 works, see you then".
```

Every message the agent reads comes with its ID, so it can open the conversation around it or download its photo. When
it wants to send, your MCP client asks you first, unless you have told it not to.

## Tools

| Tool | What it does |
| --- | --- |
| `search_contacts` | Find people by name or phone number. |
| `list_chats` | Chats with their last message, unread count, and whether they are muted, archived or pinned. Filters by unread, muted, archived, label, groups or people. |
| `get_chat` | One chat by its JID. |
| `get_direct_chat_by_contact` | The one-to-one chat with a phone number. |
| `get_contact_chats` | Every chat, group or direct, that a person is in. |
| `list_messages` | Messages by chat, sender, words in them, time (`after` and `before` take ISO-8601; a time with no zone is your computer's) or starred. Optionally with the messages around each one. They show reactions, poll votes, read receipts, tags and forwards. |
| `list_mentions` | Messages that tag you or reply to you, newest first. |
| `wait_for_reply` | Waits up to 10 minutes for someone to answer in a chat. With `watch_typing` and `WHATSAPP_ALLOW_ONLINE=1`, also says if they are typing. |
| `list_calls` | Voice and video calls: who, when, answered or not. |
| `get_group_info` | A group's members, admins, description, settings and recent changes. |
| `get_contact_info` | A person's about text, profile picture and whether you blocked them. |
| `list_blocked_contacts` | The people you blocked. |
| `get_message_context` | The messages before and after one message. |
| `get_last_interaction` | The latest message with a person. |
| `download_media` | Saves a message's photo, video, audio, sticker or document, and returns its path. |
| `transcribe_media` | Writes down what a voice note, audio or video says, with the command you set in `WHATSAPP_TRANSCRIBE_COMMAND`. |
| `send_message` | Sends text to a phone number or a group JID. |
| `send_file` | Sends an image, video, document or raw audio from the outbox. |
| `send_audio_message` | Sends audio from the outbox as a voice message, converting it with ffmpeg when it isn't Ogg Opus. |
| `send_poll` | Sends a poll with 2 to 12 options. With pictures, each one goes first captioned "1. Option", then the poll with the same numbered options (WhatsApp polls can't hold pictures). |
| `get_poll_results` | Each option of a poll with how many picked it and who. |

To send a file, the agent copies it into `whatsapp-bridge/outbox/` first. Anything else is refused, unless you allow
more folders with `WHATSAPP_MEDIA_ROOTS`.

## Settings

Set these for the MCP server in your client's config (`"env": { "WHATSAPP_READ_ONLY": "1" }`). The bridge it starts
uses the same values.

| Variable | Default | What it does |
| --- | --- | --- |
| `WHATSAPP_READ_ONLY` | off | `1` refuses every send. The agent can only read and search. |
| `WHATSAPP_ALLOWED_RECIPIENTS` | anyone | Comma-separated phone numbers or JIDs. Sends to anyone else are refused. |
| `WHATSAPP_MEDIA_ROOTS` | `whatsapp-bridge/outbox` | Folders files may be sent from, as a PATH-style list (`:` on macOS and Linux, `;` on Windows). |
| `WHATSAPP_TRANSCRIBE_COMMAND` | none | A command that prints the transcript of the file given as its last argument, for `transcribe_media`. It decides where the audio goes. |
| `WHATSAPP_ALLOW_ONLINE` | off | `1` lets `wait_for_reply` watch typing. That shows you online to your contacts while it waits, and your phone may hold notifications. |
| `WHATSAPP_BRIDGE_PORT` | `8080` | Port of the bridge's local API. |
| `WHATSAPP_BRIDGE_TOKEN` | the token in `whatsapp-bridge/store/.bridge-token` | Only needed when the bridge and the MCP server don't share a folder. |

## How it works

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/readme/how-it-works-dark.png">
    <img src="assets/readme/how-it-works-light.png" alt="Diagram: your MCP client talks to the MCP server (Python) over stdio. The MCP server asks the bridge (Go, whatsmeow) to send or download, through an API locked with a token to 127.0.0.1. The bridge is a linked device of your WhatsApp, end-to-end encrypted. The bridge writes messages to messages.db, which the MCP server reads, and sends files only from the outbox folder. Everything but WhatsApp itself is on your computer." width="880">
  </picture>
</p>

The **bridge** (`whatsapp-bridge/`, Go) signs in to WhatsApp as one of your linked devices with
[whatsmeow](https://github.com/tulir/whatsmeow), the same way WhatsApp Web does. It saves every message it receives,
from history and as it arrives, plus the ones it sends, to a SQLite database in `whatsapp-bridge/store/`. It also
serves a small local API for sending and downloading.

The **MCP server** (`whatsapp-mcp-server/`, Python) gives your agent the tools. Reading and searching go straight to
the database; sending and downloading go through the bridge. Your messages reach the model only when the agent calls a
tool that reads them.

| Path | What it holds |
| --- | --- |
| `whatsapp-bridge/main.go` | Connecting, the local API, sending and downloading. |
| `whatsapp-bridge/store.go` | How messages are saved: edits, deletes, history, UTC times, database upgrades. |
| `whatsapp-bridge/security.go` | The token, the outbox check, recipient limits and safe file names. |
| `whatsapp-mcp-server/main.py` | The MCP tools. |
| `whatsapp-mcp-server/whatsapp.py` | The database queries and the calls to the bridge. |
| `whatsapp-mcp-server/bridge.py` | Starting, checking and stopping the bridge. |
| `whatsapp-bridge/store/` | Your login, your messages, downloads and the bridge's log. Private; never commit or share it. |

## Security

- **Only this computer can use the API.** The bridge listens on `127.0.0.1` and every call needs the token in
  `whatsapp-bridge/store/.bridge-token` (made on first start, readable only by you), a localhost `Host` header and, with
  a body, JSON. A web page you visit can't drive it, and DNS rebinding is refused. The MCP server checks
  `/api/health` before it trusts the port.
- **Files only leave from the outbox.** The bridge opens the file first and checks where the opened file really is, so
  links, hard links, other letter case or swapping the file mid-check don't get around it, and nothing in `store/` is
  ever sent. Voice conversion runs after that check, and ffmpeg may only read audio and video formats.
- **Downloaded names are cleaned.** A sender chooses a document's name; it becomes one plain file name, starting with
  the message ID, so `../../.zshrc` can't be written outside `store/`.
- **No impersonated edits.** An edit or delete only changes a stored message when it comes from that message's author.
- **Message text can't fake a transcript.** Line breaks inside a message are shown as `\n`.
- **`store/` is private.** The folder and its files are made readable only by you on every start, and message text is
  never written to the log.

Found a vulnerability? Report it privately with GitHub's **Report a vulnerability** button (see
[SECURITY.md](SECURITY.md)), not in a public issue.

## Troubleshooting

<details>
<summary><strong>A tool says WhatsApp is not linked</strong></summary>

WhatsApp logged the bridge out, or it was never linked. Run `./whatsapp-bridge` from `whatsapp-bridge/` and scan the
QR code again. The bridge's output is in `whatsapp-bridge/store/bridge.log`.

</details>

<details>
<summary><strong><code>Missing or wrong token</code> (401)</strong></summary>

The bridge and the MCP server read different tokens. Restart your MCP client after updating, or set the same
`WHATSAPP_BRIDGE_TOKEN` for both.

</details>

<details>
<summary><strong><code>Another program is using port 8080</code></strong></summary>

Something else listens there, or an older bridge without `/api/health` is still running: stop it. Or set
`WHATSAPP_BRIDGE_PORT` to a free port.

</details>

<details>
<summary><strong><code>refusing to send …: copy it into …/outbox first</code></strong></summary>

Put the file in `whatsapp-bridge/outbox/`, or add its folder to `WHATSAPP_MEDIA_ROOTS`.

</details>

<details>
<summary><strong>No messages, or old media won't download</strong></summary>

Right after linking, history can take a few minutes to arrive. WhatsApp keeps media on its servers for a limited time,
so photos from long ago may no longer download. If the database gets out of sync, stop the bridge, delete
`store/messages.db` and `store/whatsapp.db`, and link again.

</details>

<details>
<summary><strong>Too many linked devices</strong></summary>

WhatsApp limits linked devices. Remove one on your phone under **Settings > Linked Devices**, then link again.

</details>

## FAQ

**Is this an official WhatsApp API?**
No. It uses your personal account as a linked device, like WhatsApp Web, through whatsmeow. It isn't the WhatsApp
Business API, and automated use can break WhatsApp's terms, so use it for your own account and your own messages.

**Where do my messages go?**
Into `whatsapp-bridge/store/messages.db` on your computer. They reach a model only when your agent calls a tool that
reads them, and then only what that tool returns.

**Can the agent send without asking me?**
Only if your MCP client lets it. Keep approval on for `send_message`, `send_file`, `send_audio_message` and `send_poll`, or set
`WHATSAPP_READ_ONLY=1`, or limit recipients with `WHATSAPP_ALLOWED_RECIPIENTS`.

**Does it see messages from before I linked it?**
It sees what WhatsApp shares with a new linked device, usually recent history, and everything from then on.

**Why do some senders still show as a number?**
WhatsApp hides some phone numbers behind private IDs. The bridge matches them to your address book, business names
and the names people give themselves (shown with `~`). A number stays when WhatsApp has shared no name for it.

**Does it get WhatsApp's voice-note transcripts?**
No. WhatsApp makes them on your phone and doesn't share them with linked devices. Use `transcribe_media` with a
command of your choice, or `download_media` and your own tools.

**Are unread counts, tags and calls complete?**
They start when you update the bridge. Older messages count as read and have no tag or receipt data.

**Why Go and Python?**
whatsmeow, the most complete WhatsApp library, is Go. The MCP side is Python because it only reads a database and
forwards a few calls; lists take milliseconds, so the time you wait is the model's.

## Tests

```bash
cd whatsapp-bridge && go test ./...
cd whatsapp-mcp-server && uv run python -m unittest discover -s tests
```

The README's pictures are drawn from `assets/readme/src/` with `assets/readme/src/render.sh`.

## Credits

Created by [Luke Harries](https://github.com/lharries) as [lharries/whatsapp-mcp](https://github.com/lharries/whatsapp-mcp),
with fixes from its contributors, and built on [whatsmeow](https://github.com/tulir/whatsmeow) by Tulir Asokan.

This is an independent project. It is not affiliated with, endorsed by or sponsored by WhatsApp, Meta, Anthropic or
any other company whose product it works with. WhatsApp and the other names here are trademarks of their owners, used
only to say what this project works with.

## License

[MIT](LICENSE).
