# WhatsApp MCP Server

A Model Context Protocol (MCP) server for your personal WhatsApp: search and read your messages (including images, videos, documents and audio), search your contacts, and send messages and files to people or groups.

It connects to your **personal WhatsApp account** as a linked device through the WhatsApp Web multi-device API (the [whatsmeow](https://github.com/tulir/whatsmeow) library). Your messages are stored in a local SQLite database and only reach an LLM (such as Claude) when the agent reads them through a tool.

![WhatsApp MCP](./example-use.png)

## Why this version

This is a maintained continuation of [lharries/whatsapp-mcp](https://github.com/lharries/whatsapp-mcp) by Luke Harries, which has had no merges since July 2025 while WhatsApp kept changing. It keeps the same layout, tools and database, so an existing install moves over without a new QR scan. Fixed so far:

- **Connects again.** whatsmeow is updated; the old version is refused by WhatsApp with `Client outdated (405)`.
- **Media downloads work.** Every download failed with 403 because the signed part of the media URL was dropped.
- **Captions are kept.** A photo, video or document sent with words now has those words as its message text, also for history sync.
- **The bridge starts by itself.** The MCP server starts the bridge when a tool needs it and stops it when the server exits.
- **`list_chats(include_last_message=False)`** no longer fails.
- **Security** (below): the API needs a token and only answers this computer, downloaded file names cannot escape the store folder, files are only sent from one outbox folder, and Status/broadcast/channel recipients are refused. Optional read-only mode and recipient allowlist.
- **Safer lookups:** a phone number is matched exactly (a number inside a longer one no longer picks the wrong person), and search treats `%` and `_` literally.

Issues and pull requests are welcome; small, focused PRs are the easiest to review.

> *Caution:* like most MCP servers that read private data and can send messages, this one is exposed to [the lethal trifecta](https://simonwillison.net/2025/Jun/16/the-lethal-trifecta/): a prompt injection in a message could try to make the agent send your data somewhere. The limits below make that harder, not impossible. Keep your MCP client asking before tools that send.

## Installation

### Prerequisites

- Go 1.26 or newer
- Python 3.11+ and [uv](https://docs.astral.sh/uv/) (`curl -LsSf https://astral.sh/uv/install.sh | sh`)
- Claude Desktop, Claude Code, Cursor or another MCP client
- FFmpeg (_optional_), only to send audio as playable voice messages. Without it, `send_file` still sends raw audio.

### Steps

1. **Clone this repository**

   ```bash
   git clone https://github.com/betoxf/whatsapp-mcp.git
   cd whatsapp-mcp
   ```

2. **Build the bridge and link your phone once**

   ```bash
   cd whatsapp-bridge
   go build -o whatsapp-bridge .
   ./whatsapp-bridge
   ```

   Scan the QR code with WhatsApp on your phone (Settings > Linked Devices). Once it says it is connected, stop it with Ctrl+C. From now on the MCP server starts the bridge when it needs it. You may need to scan again after about 20 days without use.

3. **Add the MCP server to your client**

   ```json
   {
     "mcpServers": {
       "whatsapp": {
         "command": "{{PATH_TO_UV}}",
         "args": [
           "--directory",
           "{{PATH_TO_SRC}}/whatsapp-mcp/whatsapp-mcp-server",
           "run",
           "main.py"
         ]
       }
     }
   }
   ```

   `{{PATH_TO_UV}}` is the output of `which uv`. For Claude Desktop the file is `~/Library/Application Support/Claude/claude_desktop_config.json`; for Cursor, `~/.cursor/mcp.json`.

4. **Restart your MCP client.**

### Moving over from lharries/whatsapp-mcp

Keep your `whatsapp-bridge/store/` folder (it holds the login and your messages): either pull this repository into your existing clone (`git remote add maintained https://github.com/betoxf/whatsapp-mcp.git && git pull maintained main`) or copy `store/` into a new clone. Then build the bridge (step 2, no QR scan needed) and restart your MCP client.

### Settings

| Variable | Default | What it does |
| --- | --- | --- |
| `WHATSAPP_MEDIA_ROOTS` | `whatsapp-bridge/outbox` | Folders files may be sent from, as a PATH-style list (`:` on macOS/Linux, `;` on Windows). By default the agent copies a file into the outbox, then sends it. |
| `WHATSAPP_READ_ONLY` | off | `1` refuses every send: the agent can only read and search. |
| `WHATSAPP_ALLOWED_RECIPIENTS` | anyone | Comma-separated phone numbers or JIDs; sends to anyone else are refused. |
| `WHATSAPP_BRIDGE_PORT` | `8080` | Port of the bridge's local API. Set the same value for the bridge and the MCP server. |
| `WHATSAPP_BRIDGE_TOKEN` | the random token in `whatsapp-bridge/store/.bridge-token` | API token, if the bridge and MCP server do not share a checkout. Set the same value for both. |

Set them for the MCP server in your client's config (`"env": { "WHATSAPP_READ_ONLY": "1" }`); the bridge it starts inherits them.

### Windows Compatibility

If you're running this project on Windows, be aware that `go-sqlite3` requires **CGO to be enabled** in order to compile and work properly. By default, **CGO is disabled on Windows**, so you need to explicitly enable it and have a C compiler installed.

#### Steps to get it working:

1. **Install a C compiler**  
   We recommend using [MSYS2](https://www.msys2.org/) to install a C compiler for Windows. After installing MSYS2, make sure to add the `ucrt64\bin` folder to your `PATH`.  
   → A step-by-step guide is available [here](https://code.visualstudio.com/docs/cpp/config-mingw).

2. **Enable CGO and run the app**

   ```bash
   cd whatsapp-bridge
   go env -w CGO_ENABLED=1
   go build -o whatsapp-bridge . && ./whatsapp-bridge
   ```

Without this setup, you'll likely run into errors like:

> `Binary was compiled with 'CGO_ENABLED=0', go-sqlite3 requires cgo to work.`

## Security

- **The API only answers this computer's MCP server.** The bridge listens on `127.0.0.1`, and every call needs the token from `whatsapp-bridge/store/.bridge-token` (created on first start, readable only by you), a localhost `Host` header and, with a body, JSON. A web page you visit cannot drive it, and DNS rebinding is refused. The MCP server calls `127.0.0.1` (not `localhost`, which may try `::1` first, where another program could listen) and checks `/api/health` before trusting the port.
- **Downloaded file names are cleaned.** A sender chooses a document's name; it is reduced to one plain file name (no folders, no invisible right-to-left characters) and prefixed with the message ID, so a file named `../../.zshrc` cannot be written outside `store/`.
- **Files are only sent from the outbox** (`whatsapp-bridge/outbox`, or `WHATSAPP_MEDIA_ROOTS`). The bridge opens the file first and checks where the opened file really is, so links, hard links, other letter case or swapping a file mid-check do not get around it, and nothing inside `store/` is ever sent. Voice messages are converted by the bridge after that check, and ffmpeg may only read audio and video formats (no playlists that name other files).
- **Recipients:** Status (`status@broadcast`), broadcast lists, channels and bots are refused. `WHATSAPP_READ_ONLY` and `WHATSAPP_ALLOWED_RECIPIENTS` narrow it further.
- **Message text cannot fake transcript lines**: line breaks inside a message are shown as `\n`.
- **`store/` is private**: the folder and every file in it are made readable only by you on each start. Message text is not written to `bridge.log`. `store/` is in `.gitignore`; never commit or share it.

Found a vulnerability? Please report it privately through GitHub's *Report a vulnerability* button on this repository (see [SECURITY.md](SECURITY.md)), not in a public issue.

## Architecture Overview

This application consists of two main components:

1. **Go WhatsApp Bridge** (`whatsapp-bridge/`): A Go application that connects to WhatsApp's web API, handles authentication via QR code, and stores message history in SQLite. It serves as the bridge between WhatsApp and the MCP server.

2. **Python MCP Server** (`whatsapp-mcp-server/`): A Python server implementing the Model Context Protocol (MCP), which provides standardized tools for Claude to interact with WhatsApp data and send/receive messages.

### Data Storage

- All message history is stored in a SQLite database within the `whatsapp-bridge/store/` directory
- The database maintains tables for chats and messages
- Messages are indexed for efficient searching and retrieval

## Usage

Once connected, you can interact with your WhatsApp contacts through Claude, leveraging Claude's AI capabilities in your WhatsApp conversations.

### MCP Tools

Claude can access the following tools to interact with WhatsApp:

- **search_contacts**: Search for contacts by name or phone number
- **list_messages**: Retrieve messages with optional filters and context (`after`/`before` take ISO-8601 times; a time with no zone is your computer's local time)
- **list_chats**: List available chats with metadata
- **get_chat**: Get information about a specific chat
- **get_direct_chat_by_contact**: Find a direct chat with a specific contact
- **get_contact_chats**: List all chats involving a specific contact
- **get_last_interaction**: Get the most recent message with a contact
- **get_message_context**: Retrieve context around a specific message
- **send_message**: Send a WhatsApp message to a specified phone number or group JID
- **send_file**: Send a file (image, video, raw audio, document) to a specified recipient
- **send_audio_message**: Send an audio file as a WhatsApp voice message (requires the file to be an .ogg opus file or ffmpeg must be installed)
- **download_media**: Download media from a WhatsApp message and get the local file path

### What is stored

Messages you send through the MCP are stored too. Edits and deletes are applied when the message's own author makes them; a deleted message stays in the conversation as "(deleted)" without its text. Times are stored in UTC and shown in your computer's time zone.

Updating from an older version rewrites stored times to UTC once. Before it does, the bridge copies the database to `whatsapp-bridge/store/messages-before-utc.db`; delete that copy once everything looks right.

### Media Handling Features

The MCP server supports both sending and receiving various media types:

#### Media Sending

You can send various media types to your WhatsApp contacts:

- **Images, Videos, Documents**: Use the `send_file` tool to share any supported media type.
- **Voice Messages**: Use the `send_audio_message` tool to send audio files as playable WhatsApp voice messages.
  - For optimal compatibility, audio files should be in `.ogg` Opus format.
  - With FFmpeg installed, the system will automatically convert other audio formats (MP3, WAV, etc.) to the required format.
  - Without FFmpeg, you can still send raw audio files using the `send_file` tool, but they won't appear as playable voice messages.

#### Media Downloading

By default, just the metadata of the media is stored in the local database. The message will indicate that media was sent. To access this media you need to use the download_media tool which takes the `message_id` and `chat_jid` (which are shown when printing messages containing the meda), this downloads the media and then returns the file path which can be then opened or passed to another tool.

## Technical Details

1. Claude sends requests to the Python MCP server
2. The MCP server queries the Go bridge for WhatsApp data or directly to the SQLite database
3. The Go accesses the WhatsApp API and keeps the SQLite database up to date
4. Data flows back through the chain to Claude
5. When sending messages, the request flows from Claude through the MCP server to the Go bridge and to WhatsApp

## Troubleshooting

- If you encounter permission issues when running uv, you may need to add it to your PATH or use the full path to the executable.
- The MCP server starts the bridge itself; its output is in `whatsapp-bridge/store/bridge.log`. If a tool says WhatsApp is not linked, run `./whatsapp-bridge` by hand once and scan the QR code.
- `Missing or wrong token` (401): the bridge and the MCP server read different tokens. Restart your MCP client after updating, or set the same `WHATSAPP_BRIDGE_TOKEN` for both.
- `Another program is using port 8080`: something else listens there (or an older bridge without `/api/health` is still running: stop it). Set `WHATSAPP_BRIDGE_PORT` to a free port.
- `refusing to send …: copy it into …/outbox first`: put the file in `whatsapp-bridge/outbox`, or add its folder to `WHATSAPP_MEDIA_ROOTS`.

### Authentication Issues

- **QR Code Not Displaying**: If the QR code doesn't appear, try restarting the authentication script. If issues persist, check if your terminal supports displaying QR codes.
- **WhatsApp Already Logged In**: If your session is already active, the Go bridge will automatically reconnect without showing a QR code.
- **Device Limit Reached**: WhatsApp limits the number of linked devices. If you reach this limit, you'll need to remove an existing device from WhatsApp on your phone (Settings > Linked Devices).
- **No Messages Loading**: After initial authentication, it can take several minutes for your message history to load, especially if you have many chats.
- **WhatsApp Out of Sync**: If your WhatsApp messages get out of sync with the bridge, delete both database files (`whatsapp-bridge/store/messages.db` and `whatsapp-bridge/store/whatsapp.db`) and restart the bridge to re-authenticate.

For additional Claude Desktop integration troubleshooting, see the [MCP documentation](https://modelcontextprotocol.io/quickstart/server#claude-for-desktop-integration-issues). The documentation includes helpful tips for checking logs and resolving common issues.

## Credits

Created by [Luke Harries](https://github.com/lharries) as [lharries/whatsapp-mcp](https://github.com/lharries/whatsapp-mcp), with fixes from its contributors. MIT licensed; see [LICENSE](LICENSE).
