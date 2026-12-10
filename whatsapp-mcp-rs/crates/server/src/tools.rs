//! The MCP tools: the same names, arguments and answers as the Python server.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp::{
    ErrorData, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::*,
    schemars, tool, tool_handler, tool_router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use wa_client::{MediaKind, MediaRef, WaClient, convert::poll_labels};
use wa_security::{check_recipient, convert_to_voice, open_send_file, safe_name};
use wa_store::{ListChats, ListMessages};

use crate::App;

const MAX_WAIT_SECONDS: u64 = 600;
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(900);
const TRANSCRIBABLE: [&str; 2] = ["audio", "video"];

type Answer = Result<CallToolResult, ErrorData>;

fn text(s: impl Into<String>) -> Answer {
    Ok(CallToolResult::success(vec![ContentBlock::text(s.into())]))
}

fn failed(s: impl Into<String>) -> Answer {
    Ok(CallToolResult::error(vec![ContentBlock::text(s.into())]))
}

/// One JSON item per content block, as the Python server answers lists
fn items<T: serde::Serialize>(list: &[T]) -> Answer {
    Ok(CallToolResult::success(
        list.iter().map(|i| ContentBlock::text(serde_json::to_string(i).unwrap_or_default())).collect(),
    ))
}

fn one<T: serde::Serialize>(item: &T) -> Answer {
    text(serde_json::to_string(item).unwrap_or_default())
}

fn status(success: bool, message: impl Into<String>) -> Answer {
    one(&json!({"success": success, "message": message.into()}))
}

/// The recipient's user and server parts, for the recipient rules
fn recipient_parts(to: &str) -> (String, String) {
    let to = to.trim().trim_start_matches('+');
    match to.split_once('@') {
        Some((user, server)) => (user.split(':').next().unwrap_or(user).to_string(), server.to_string()),
        None => (to.to_string(), "s.whatsapp.net".to_string()),
    }
}

fn media_kind(path: &str) -> MediaKind {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" => MediaKind::Image,
        "ogg" => MediaKind::VoiceNote,
        "mp4" | "avi" | "mov" => MediaKind::Video,
        _ => MediaKind::Document,
    }
}

fn file_name(path: &str) -> String {
    Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string()
}

fn default_limit() -> i64 {
    20
}
fn default_true() -> bool {
    true
}
fn default_one() -> i64 {
    1
}
fn default_five() -> i64 {
    5
}
fn default_wait() -> u64 {
    120
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct SearchContacts {
    /// Search term to match against contact names or phone numbers
    query: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ListMessagesArgs {
    /// Optional ISO-8601 time to only return messages after it (no time zone means this computer's local time)
    after: Option<String>,
    /// Optional ISO-8601 time to only return messages before it
    before: Option<String>,
    /// Optional phone number to filter messages by sender
    sender_phone_number: Option<String>,
    /// Optional chat JID to filter messages by chat
    chat_jid: Option<String>,
    /// Optional search term to filter messages by content
    query: Option<String>,
    /// Maximum number of messages to return (default 20)
    #[serde(default = "default_limit")]
    limit: i64,
    /// Page number for pagination (default 0)
    #[serde(default)]
    page: i64,
    /// Whether to include messages before and after matches (default False)
    #[serde(default)]
    include_context: bool,
    /// Number of messages to include before each match (default 1)
    #[serde(default = "default_one")]
    context_before: i64,
    /// Number of messages to include after each match (default 1)
    #[serde(default = "default_one")]
    context_after: i64,
    /// Only messages you starred
    #[serde(default)]
    starred: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ListChatsArgs {
    /// Optional search term to filter chats by name or JID
    query: Option<String>,
    /// Maximum number of chats to return (default 20)
    #[serde(default = "default_limit")]
    limit: i64,
    /// Page number for pagination (default 0)
    #[serde(default)]
    page: i64,
    /// Whether to include the last message in each chat (default True)
    #[serde(default = "default_true")]
    include_last_message: bool,
    /// Field to sort results by, either "last_active" or "name" (default "last_active")
    sort_by: Option<String>,
    /// Optional: true for only archived chats, false for only chats not archived
    archived: Option<bool>,
    /// Optional: true for only muted (silenced) chats, false for only chats not muted
    muted: Option<bool>,
    /// Only groups
    #[serde(default)]
    groups_only: bool,
    /// Only chats with one person
    #[serde(default)]
    people_only: bool,
    /// Optional: true for chats with messages you have not read (or marked unread), false for read ones
    unread: Option<bool>,
    /// Optional: only chats with this WhatsApp Business label
    label: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct GetChat {
    /// The JID of the chat to retrieve
    chat_jid: String,
    /// Whether to include the last message (default True)
    #[serde(default = "default_true")]
    include_last_message: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ByPhone {
    /// The phone number to search for
    sender_phone_number: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ContactChats {
    /// The contact's JID to search for
    jid: String,
    /// Maximum number of chats to return (default 20)
    #[serde(default = "default_limit")]
    limit: i64,
    /// Page number for pagination (default 0)
    #[serde(default)]
    page: i64,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct Jid {
    /// The JID of the contact or chat
    jid: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct Context {
    /// The ID of the message to get context for
    message_id: String,
    /// Number of messages to include before the target message (default 5)
    #[serde(default = "default_five")]
    before: i64,
    /// Number of messages to include after the target message (default 5)
    #[serde(default = "default_five")]
    after: i64,
    /// The chat the message is in. Needed when the same message ID is in more than one chat.
    chat_jid: Option<String>,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
pub struct SendMessage {
    /// A phone number with country code but no + or other symbols, or a JID ("123456789@s.whatsapp.net", a group's "123456789@g.us")
    recipient: String,
    /// The message text to send
    message: String,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
pub struct SendFile {
    /// A phone number with country code but no + or other symbols, or a JID
    recipient: String,
    /// The absolute path of the file, in the outbox folder (next to the store folder) or a WHATSAPP_MEDIA_ROOTS folder
    media_path: String,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
pub struct MessageRef {
    /// The ID of the message
    message_id: String,
    /// The JID of the chat containing the message
    chat_jid: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct Mentions {
    /// Optional ISO-8601 time to only return messages after it (no time zone means this computer's local time)
    after: Option<String>,
    /// Also include replies to your messages (default True)
    #[serde(default = "default_true")]
    include_replies: bool,
    /// Maximum number of messages to return (default 20)
    #[serde(default = "default_limit")]
    limit: i64,
    /// Page number for pagination (default 0)
    #[serde(default)]
    page: i64,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct Calls {
    /// Optional ISO-8601 time to only return calls after it
    after: Option<String>,
    /// Maximum number of calls to return (default 20)
    #[serde(default = "default_limit")]
    limit: i64,
    /// Page number for pagination (default 0)
    #[serde(default)]
    page: i64,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct WaitForReply {
    /// The chat to watch (a person's chat or a group)
    chat_jid: String,
    /// How long to wait, at most 600 (default 120)
    #[serde(default = "default_wait")]
    timeout_seconds: u64,
    /// Also report whether they are typing or online. This marks you online for your contacts while waiting, so it is only allowed with WHATSAPP_ALLOW_ONLINE=1 (default False)
    #[serde(default)]
    watch_typing: bool,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
pub struct SendPoll {
    /// A phone number with country code but no + or other symbols, or a JID
    recipient: String,
    /// The poll question
    question: String,
    /// 2 to 12 different options
    options: Vec<String>,
    /// Let people pick more than one option (default: just one)
    #[serde(default)]
    allow_multiple: bool,
    /// Optional, one picture path per option in the same order ("" for none), from the outbox or a WHATSAPP_MEDIA_ROOTS folder
    image_paths: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
pub struct GroupJid {
    /// The group's JID (ends in @g.us)
    group_jid: String,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
pub struct PersonJid {
    /// The person's JID or phone number
    jid: String,
}

/// presence.go `onlineAllowed`: watching typing marks you online
fn online_refusal(policy: &wa_security::Policy) -> Option<&'static str> {
    if policy.read_only {
        return Some("watching typing marks you online, which read-only mode does not allow");
    }
    if !policy.allow_online {
        return Some("watching typing marks you online for your contacts; set WHATSAPP_ALLOW_ONLINE=1 to allow it");
    }
    None
}

/// whatsapp.py `describe_presence`
fn describe_presence(typing: Option<&wa_client::TypingState>, online: Option<&wa_client::OnlineState>) -> String {
    let mut out = String::new();
    if let Some(t) = typing {
        out += &format!("They were {} at {}.\n", t.state, t.at.with_timezone(&chrono::Local).format("%H:%M:%S"));
    }
    if let Some(o) = online {
        if o.online {
            out += "They are online.\n";
        } else if let Some(seen) = o.last_seen {
            out += &format!("Last seen {}.\n", seen.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M"));
        }
    }
    out
}

/// whatsapp.py `get_group_info`: the bridge's answer, members named, and recent changes
#[derive(serde::Serialize)]
struct GroupInfo {
    #[serde(flatten)]
    info: wa_client::GroupDetails,
    recent_changes: Vec<wa_store::GroupChange>,
}

/// Binds `$c` to the connected client; without one, the copy holding the
/// connection does the call
macro_rules! client {
    ($self:ident, $guard:ident, $c:ident, $tool:literal, $args:expr) => {
        if $self.app.client.read().await.is_none() {
            return $self.relay($tool, $args).await;
        }
        let $guard = $self.app.client.read().await;
        let Some($c) = $guard.as_ref() else {
            return failed($self.app.client_error.read().await.clone());
        };
    };
}

#[derive(Clone)]
pub struct Tools {
    app: Arc<App>,
    tool_router: ToolRouter<Self>,
    /// Doing a call for another copy: never pass it on again
    for_relay: bool,
}

impl Tools {
    pub fn new(app: Arc<App>) -> Self {
        Self { app, tool_router: Self::tool_router(), for_relay: false }
    }

    /// The tools as the copy holding the connection runs them for the others
    pub fn for_relay(app: Arc<App>) -> Self {
        Self { for_relay: true, ..Self::new(app) }
    }

    /// Does, for another copy, a call that needs the connection
    pub async fn relayed(&self, tool: &str, args: serde_json::Value) -> CallToolResult {
        fn p<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> Result<Parameters<T>, ErrorData> {
            serde_json::from_value(v).map(Parameters).map_err(|e| ErrorData::invalid_params(e.to_string(), None))
        }
        let answer = match tool {
            "send_message" => match p(args) { Ok(a) => self.send_message(a).await, Err(e) => Err(e) },
            "send_file" => match p(args) { Ok(a) => self.send_file(a).await, Err(e) => Err(e) },
            "send_audio_message" => match p(args) { Ok(a) => self.send_audio_message(a).await, Err(e) => Err(e) },
            "send_poll" => match p(args) { Ok(a) => self.send_poll(a).await, Err(e) => Err(e) },
            "download_media" => match p(args) { Ok(a) => self.download_media(a).await, Err(e) => Err(e) },
            "get_group_info" => match p(args) { Ok(a) => self.get_group_info(a).await, Err(e) => Err(e) },
            "get_contact_info" => match p(args) { Ok(a) => self.get_contact_info(a).await, Err(e) => Err(e) },
            "list_blocked_contacts" => self.list_blocked_contacts().await,
            _ => failed(format!("{tool} is not done for other sessions")),
        };
        answer.unwrap_or_else(|e| CallToolResult::error(vec![ContentBlock::text(e.message.to_string())]))
    }

    /// Passes the call to the copy holding the connection, or says why it cannot
    async fn relay_call(&self, tool: &str, args: &impl Serialize) -> Result<CallToolResult, String> {
        let why = self.app.client_error.read().await.clone();
        if self.for_relay {
            return Err(why);
        }
        let args = serde_json::to_value(args).map_err(|e| e.to_string())?;
        // Wait for a holder only while the connection may be changing hands;
        // a copy that could not connect itself says why at once
        let result = if [crate::relay::NO_HOLDER, crate::STILL_CONNECTING, crate::SERVICE_DOWN].contains(&why.as_str()) {
            crate::relay::call_waiting(&self.app.paths.store_dir, tool, args).await
        } else {
            crate::relay::call(&self.app.paths.store_dir, tool, args).await
        };
        if let Err(e) = &result {
            tracing::warn!(pid = std::process::id(), "relay: {tool} failed: {e}");
        }
        match result {
            Ok(answer) => Ok(answer),
            Err(crate::relay::Error::NoHolder) => {
                // A copy that cannot connect says why; one waiting says no holder answered
                Err(if why == crate::relay::NO_HOLDER || why.is_empty() { crate::relay::NO_HOLDER.into() } else { why })
            }
            Err(e) => Err(e.to_string()),
        }
    }

    async fn relay(&self, tool: &str, args: &impl Serialize) -> Answer {
        self.relay_call(tool, args).await.or_else(failed)
    }

    /// Downloads here, or through the copy holding the connection
    async fn download_path(&self, a: &MessageRef) -> Result<String, String> {
        if self.app.client.read().await.is_none() {
            let answer = self.relay_call("download_media", a).await?;
            let said: serde_json::Value = answer
                .content
                .first()
                .and_then(|c| c.as_text())
                .and_then(|t| serde_json::from_str(&t.text).ok())
                .unwrap_or_default();
            return match said["file_path"].as_str() {
                Some(path) if said["success"] == true => Ok(path.to_string()),
                _ => Err(said["message"].as_str().unwrap_or("the download failed").to_string()),
            };
        }
        let guard = self.app.client.read().await;
        let Some(c) = guard.as_ref() else {
            return Err(self.app.client_error.read().await.clone());
        };
        self.download(c, &a.message_id, &a.chat_jid).await
    }

    fn check_recipient(&self, to: &str) -> Result<(), String> {
        let (user, server) = recipient_parts(to);
        check_recipient(&self.app.policy, &user, &server).map_err(|e| e.to_string())
    }

    /// Downloads a message's media into the store, as the Go bridge names it
    async fn download(&self, client: &WaClient, message_id: &str, chat_jid: &str) -> Result<String, String> {
        let info = self
            .app
            .reads
            .media_info(message_id, chat_jid)
            .map_err(|e| e.to_string())?
            .filter(|m| !m.media_type.is_empty())
            .ok_or_else(|| format!("no media in message {message_id} of {chat_jid}"))?;
        let dir = self.app.paths.store_dir.join(safe_name(&chat_jid.replace(':', "_"), "chat"));
        let name = format!("{}_{}", safe_name(message_id, "message"), safe_name(&info.filename, &info.media_type));
        let path = dir.join(name);
        if !path.exists() {
            let media = MediaRef {
                media_type: info.media_type.clone(),
                url: info.url,
                media_key: info.media_key,
                file_sha256: info.file_sha256,
                file_enc_sha256: info.file_enc_sha256,
                file_length: info.file_length,
            };
            let bytes = client.download(&media).await.map_err(|e| e.to_string())?;
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
            let _ = wa_security::make_private(&dir);
        }
        Ok(path.canonicalize().unwrap_or(path).to_string_lossy().into_owned())
    }
}

#[tool_router]
impl Tools {
    #[tool(description = "Search WhatsApp contacts by name or phone number.")]
    async fn search_contacts(&self, Parameters(a): Parameters<SearchContacts>) -> Answer {
        match self.app.reads.search_contacts(&a.query) {
            Ok(list) => items(&list),
            Err(e) => failed(e.to_string()),
        }
    }

    #[tool(description = "Get WhatsApp messages matching specified criteria with optional context. Each message shows its ID, what it carries (\"voice note 1:15\", a document's name), reactions, poll votes, read receipts, tags and forwards.")]
    async fn list_messages(&self, Parameters(a): Parameters<ListMessagesArgs>) -> Answer {
        let f = ListMessages {
            after: a.after,
            before: a.before,
            sender_phone_number: a.sender_phone_number,
            chat_jid: a.chat_jid,
            query: a.query,
            limit: a.limit,
            page: a.page,
            include_context: a.include_context,
            context_before: a.context_before,
            context_after: a.context_after,
            starred: a.starred,
        };
        match self.app.reads.list_messages(&f) {
            Ok(s) => text(s),
            Err(e) => failed(e.to_string()),
        }
    }

    #[tool(description = "Get WhatsApp chats matching specified criteria. Each chat says whether it is muted (and until when), archived or pinned, how many messages you have not read, its disappearing-messages timer and labels; null means not known yet.")]
    async fn list_chats(&self, Parameters(a): Parameters<ListChatsArgs>) -> Answer {
        let f = ListChats {
            query: a.query,
            limit: a.limit,
            page: a.page,
            include_last_message: a.include_last_message,
            sort_by: a.sort_by.unwrap_or_else(|| "last_active".into()),
            archived: a.archived,
            muted: a.muted,
            groups_only: a.groups_only,
            people_only: a.people_only,
            unread: a.unread,
            label: a.label,
        };
        match self.app.reads.list_chats(&f) {
            Ok(list) => items(&list),
            Err(e) => failed(e.to_string()),
        }
    }

    #[tool(description = "Get WhatsApp chat metadata by JID.")]
    async fn get_chat(&self, Parameters(a): Parameters<GetChat>) -> Answer {
        match self.app.reads.get_chat(&a.chat_jid, a.include_last_message) {
            Ok(c) => one(&c),
            Err(e) => failed(e.to_string()),
        }
    }

    #[tool(description = "Get WhatsApp chat metadata by sender phone number.")]
    async fn get_direct_chat_by_contact(&self, Parameters(a): Parameters<ByPhone>) -> Answer {
        match self.app.reads.get_direct_chat_by_contact(&a.sender_phone_number) {
            Ok(c) => one(&c),
            Err(e) => failed(e.to_string()),
        }
    }

    #[tool(description = "Get all WhatsApp chats involving the contact.")]
    async fn get_contact_chats(&self, Parameters(a): Parameters<ContactChats>) -> Answer {
        match self.app.reads.get_contact_chats(&a.jid, a.limit, a.page) {
            Ok(list) => items(&list),
            Err(e) => failed(e.to_string()),
        }
    }

    #[tool(description = "Get most recent WhatsApp message involving the contact.")]
    async fn get_last_interaction(&self, Parameters(a): Parameters<Jid>) -> Answer {
        match self.app.reads.get_last_interaction(&a.jid) {
            Ok(s) => text(s.unwrap_or_default()),
            Err(e) => failed(e.to_string()),
        }
    }

    #[tool(description = "Get context around a specific WhatsApp message.")]
    async fn get_message_context(&self, Parameters(a): Parameters<Context>) -> Answer {
        match self.app.reads.get_message_context(&a.message_id, a.before, a.after, a.chat_jid.as_deref()) {
            Ok(c) => one(&c),
            Err(e) => failed(e.to_string()),
        }
    }

    #[tool(description = "Send a WhatsApp message to a person or group. For group chats use the JID.")]
    async fn send_message(&self, Parameters(a): Parameters<SendMessage>) -> Answer {
        if let Err(e) = self.check_recipient(&a.recipient) {
            return status(false, e);
        }
        client!(self, guard, c, "send_message", &a);
        {
            match c.send_text(&a.recipient, &a.message).await {
                Ok(sent) => one(&json!({"success": true, "message": format!("Message sent to {}", a.recipient), "id": sent.id})),
                Err(e) => status(false, format!("Error sending message: {e}")),
            }
        }
    }

    #[tool(description = "Send a file such as a picture, raw audio, video or document via WhatsApp. Files are only sent from the outbox folder or the folders in WHATSAPP_MEDIA_ROOTS; copy the file there first.")]
    async fn send_file(&self, Parameters(a): Parameters<SendFile>) -> Answer {
        if let Err(e) = self.check_recipient(&a.recipient) {
            return status(false, e);
        }
        let bytes = match open_send_file(&self.app.paths, &self.app.policy, &a.media_path) {
            Ok(b) => b,
            Err(e) => return status(false, e.to_string()),
        };
        client!(self, guard, c, "send_file", &a);
        {
            match c.send_media(&a.recipient, bytes, &file_name(&a.media_path), "", media_kind(&a.media_path)).await {
                Ok(sent) => one(&json!({"success": true, "message": format!("Message sent to {}", a.recipient), "id": sent.id})),
                Err(e) => status(false, format!("Error sending file: {e}")),
            }
        }
    }

    #[tool(description = "Send any audio file as a WhatsApp voice message. Files that are not .ogg are converted (with ffmpeg in this build). The file must be in the outbox folder or a WHATSAPP_MEDIA_ROOTS folder.")]
    async fn send_audio_message(&self, Parameters(a): Parameters<SendFile>) -> Answer {
        if let Err(e) = self.check_recipient(&a.recipient) {
            return status(false, e);
        }
        let mut bytes = match open_send_file(&self.app.paths, &self.app.policy, &a.media_path) {
            Ok(b) => b,
            Err(e) => return status(false, e.to_string()),
        };
        // Before converting: the copy holding the connection converts it again
        if self.app.client.read().await.is_none() {
            return self.relay("send_audio_message", &a).await;
        }
        if media_kind(&a.media_path) != MediaKind::VoiceNote {
            let paths = self.app.paths.clone();
            bytes = match tokio::task::spawn_blocking(move || convert_to_voice(&paths, &bytes)).await {
                Ok(Ok(b)) => b,
                Ok(Err(e)) => return status(false, e.to_string()),
                Err(e) => return status(false, e.to_string()),
            };
        }
        client!(self, guard, c, "send_audio_message", &a);
        {
            match c.send_media(&a.recipient, bytes, "voice.ogg", "", MediaKind::VoiceNote).await {
                Ok(sent) => one(&json!({"success": true, "message": format!("Message sent to {}", a.recipient), "id": sent.id})),
                Err(e) => status(false, format!("Error sending voice message: {e}")),
            }
        }
    }

    #[tool(description = "Download the photo, video, voice note, audio, sticker or document of a message and get the local file path.")]
    async fn download_media(&self, Parameters(a): Parameters<MessageRef>) -> Answer {
        client!(self, guard, c, "download_media", &a);
        {
            match self.download(c, &a.message_id, &a.chat_jid).await {
                Ok(path) => one(&json!({"success": true, "message": "Media downloaded successfully", "file_path": path})),
                Err(e) => status(false, format!("Failed to download media: {e}")),
            }
        }
    }

    #[tool(description = "Messages that tag you in a group (by name, or a tag without names, likely a tag for everyone) or reply to one of your messages, newest first.")]
    async fn list_mentions(&self, Parameters(a): Parameters<Mentions>) -> Answer {
        match self.app.reads.list_mentions(a.after.as_deref(), a.include_replies, a.limit, a.page) {
            Ok(s) => text(s),
            Err(e) => failed(e.to_string()),
        }
    }

    #[tool(description = "Wait until someone answers in a chat: returns the messages they sent after your last message there, as soon as there are any (at once if they already answered). If nobody answers in time, says so, with whether your last message was delivered or read; call it again to keep waiting. This waits within this conversation; it does not run in the background.")]
    async fn wait_for_reply(&self, Parameters(a): Parameters<WaitForReply>) -> Answer {
        let timeout = a.timeout_seconds.min(MAX_WAIT_SECONDS);
        let started = Instant::now();
        let since = wa_store::now_db();
        let mut note = String::new();
        let mut jids: Vec<String> = Vec::new();
        if a.watch_typing {
            jids = self.app.reads.person_chats(&a.chat_jid).unwrap_or_else(|_| vec![a.chat_jid.clone()]);
            let refusal = match online_refusal(&self.app.policy) {
                Some(r) => Some(r.to_string()),
                None => {
                    let guard = self.app.client.read().await;
                    match guard.as_ref() {
                        None => Some(self.app.client_error.read().await.clone()),
                        Some(c) => c.watch_presence(&jids, timeout + 10).await.err().map(|e| e.to_string()),
                    }
                }
            };
            if let Some(r) = refusal {
                note = format!("Typing not watched: {r}\n");
                jids.clear();
            }
        }
        let (mut last_typing, mut online) = (None, None);
        loop {
            let (replies, mine) = match self.app.reads.reply_status(&a.chat_jid, Some(&since)) {
                Ok(r) => r,
                Err(e) => return failed(e.to_string()),
            };
            let waited = started.elapsed().as_secs_f64();
            if !jids.is_empty()
                && let Some(c) = self.app.client.read().await.as_ref()
            {
                let st = c.presence_status(&jids);
                last_typing = st.typing.or(last_typing);
                online = st.online.or(online);
            }
            if !replies.is_empty() || waited >= timeout as f64 {
                return match self.app.reads.describe_wait(&a.chat_jid, &replies, mine.as_ref(), waited) {
                    Ok(mut s) => {
                        if replies.is_empty() {
                            s += &describe_presence(last_typing.as_ref(), online.as_ref());
                        }
                        text(format!("{note}{s}"))
                    }
                    Err(e) => failed(e.to_string()),
                };
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    #[tool(description = "Write down what a voice note, audio or video says. Downloads it, then runs the transcription command set in WHATSAPP_TRANSCRIBE_COMMAND (the file path is added at the end).")]
    async fn transcribe_media(&self, Parameters(a): Parameters<MessageRef>) -> Answer {
        let command = std::env::var("WHATSAPP_TRANSCRIBE_COMMAND").unwrap_or_default();
        let Some(argv) = shlex::split(command.trim()).filter(|v| !v.is_empty()) else {
            return text("No transcription command is set (WHATSAPP_TRANSCRIBE_COMMAND). Use download_media to get the file and transcribe it with your own tools.");
        };
        let kind = self.app.reads.media_type_of(&a.message_id, &a.chat_jid).ok().flatten().unwrap_or_default();
        if !TRANSCRIBABLE.contains(&kind.as_str()) {
            let has = if kind.is_empty() { "nothing" } else { kind.as_str() };
            return text(format!("Message {} has no voice note, audio or video (it has: {has}).", a.message_id));
        }
        {
            // The command runs here, with this session's settings
            let path = match self.download_path(&a).await {
                Ok(p) => p,
                Err(e) => return text(format!("Could not download it: {e}")),
            };
            let run = tokio::process::Command::new(&argv[0]).args(&argv[1..]).arg(&path).kill_on_drop(true).output();
            match tokio::time::timeout(TRANSCRIBE_TIMEOUT, run).await {
                Err(_) => text(format!("Transcription took longer than {} seconds and was stopped. The file is at {path}.", TRANSCRIBE_TIMEOUT.as_secs())),
                Ok(Err(e)) => text(format!("Transcription failed: {e}. The file is at {path}.")),
                Ok(Ok(out)) if !out.status.success() => {
                    let err = String::from_utf8_lossy(&out.stderr);
                    let err = err.trim();
                    let tail = &err[err.len().saturating_sub(500)..];
                    text(format!("Transcription failed ({}): {tail}. The file is at {path}.", out.status.code().unwrap_or(-1)))
                }
                Ok(Ok(out)) => {
                    let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    let said = if said.is_empty() { "(no speech found)".to_string() } else { said };
                    text(format!("Transcript of {kind} {} (file: {path}):\n{said}", a.message_id))
                }
            }
        }
    }

    #[tool(description = "Voice and video calls as WhatsApp reported them, newest first.")]
    async fn list_calls(&self, Parameters(a): Parameters<Calls>) -> Answer {
        match self.app.reads.list_calls(a.after.as_deref(), a.limit, a.page) {
            Ok(s) => text(s),
            Err(e) => failed(e.to_string()),
        }
    }

    #[tool(description = "A group's members (with names and who is admin), description, settings and recent changes (who joined, left, was made admin, renamed it). Asks WhatsApp, at most every 10 minutes per group.")]
    async fn get_group_info(&self, Parameters(a): Parameters<GroupJid>) -> Answer {
        if self.app.client.read().await.is_none() {
            return self.relay_call("get_group_info", &a).await.or_else(|e| one(&json!({"error": e})));
        }
        let guard = self.app.client.read().await;
        let Some(c) = guard.as_ref() else {
            return one(&json!({"error": self.app.client_error.read().await.clone()}));
        };
        let mut info = match c.group_info(&a.group_jid).await {
            Ok(i) => i,
            Err(e) => return one(&json!({"error": e.to_string()})),
        };
        for m in info.members.iter_mut().flatten() {
            let who = if m.phone.is_empty() { m.jid.split('@').next().unwrap_or(&m.jid).to_string() } else { m.phone.clone() };
            m.name = Some(self.app.reads.get_sender_name(&who));
        }
        let recent_changes = self.app.reads.group_changes(&a.group_jid).unwrap_or_default();
        one(&GroupInfo { info, recent_changes })
    }

    #[tool(description = "A person's WhatsApp \"about\" text, profile picture link, business name and whether you blocked them. Asks WhatsApp, at most every 10 minutes per person.")]
    async fn get_contact_info(&self, Parameters(a): Parameters<PersonJid>) -> Answer {
        if self.app.client.read().await.is_none() {
            return self.relay_call("get_contact_info", &a).await.or_else(|e| one(&json!({"error": e})));
        }
        let guard = self.app.client.read().await;
        let Some(c) = guard.as_ref() else {
            return one(&json!({"error": self.app.client_error.read().await.clone()}));
        };
        let jid = if a.jid.contains('@') { a.jid.clone() } else { format!("{}@s.whatsapp.net", a.jid.trim_start_matches('+')) };
        match c.person_info(&jid).await {
            Ok(mut info) => {
                info.name = Some(self.app.reads.get_sender_name(&a.jid));
                one(&info)
            }
            Err(e) => one(&json!({"error": e.to_string()})),
        }
    }

    #[tool(description = "The people you have blocked on WhatsApp.")]
    async fn list_blocked_contacts(&self) -> Answer {
        if self.app.client.read().await.is_none() {
            return self.relay_call("list_blocked_contacts", &json!({})).await.or_else(|e| items(&[json!({"error": e})]));
        }
        let guard = self.app.client.read().await;
        let Some(c) = guard.as_ref() else {
            return items(&[json!({"error": self.app.client_error.read().await.clone()})]);
        };
        match c.blocked_numbers().await {
            Ok(list) => {
                // One entry per person, by phone number when your contacts know
                // the private ID WhatsApp gave
                let mut seen = std::collections::HashSet::new();
                let people: Vec<_> = list
                    .iter()
                    .map(|u| self.app.reads.phone_of_lid(u).unwrap_or_else(|| u.clone()))
                    .filter(|u| seen.insert(u.clone()))
                    .map(|u| json!({"number": u, "name": self.app.reads.get_sender_name(&u)}))
                    .collect();
                items(&people)
            }
            Err(e) => items(&[json!({"error": e.to_string()})]),
        }
    }

    #[tool(description = "Send a WhatsApp poll people answer with a tap. WhatsApp polls cannot hold pictures, so with image_paths each picture is sent first, captioned with its numbered option (\"1. Red truck\"), then the poll with the same numbered options.")]
    async fn send_poll(&self, Parameters(a): Parameters<SendPoll>) -> Answer {
        if let Err(e) = self.check_recipient(&a.recipient) {
            return status(false, e);
        }
        let images = a.image_paths.clone().unwrap_or_default();
        if !images.is_empty() && images.len() != a.options.len() {
            return status(false, format!(
                "give one picture per option ({} options, {} pictures); use an empty path for an option without one",
                a.options.len(), images.len()));
        }
        let numbered = images.iter().any(|p| !p.is_empty());
        let labels = match poll_labels(&a.question, &a.options, numbered) {
            Ok(l) => l,
            Err(e) => return status(false, e.to_string()),
        };
        // Every picture is checked before anything is sent
        let mut pictures = Vec::new();
        for (i, path) in images.iter().enumerate() {
            if path.is_empty() {
                continue;
            }
            if media_kind(path) != MediaKind::Image {
                return status(false, format!("picture {} is not a JPG, PNG, GIF or WebP image: {path}", i + 1));
            }
            match open_send_file(&self.app.paths, &self.app.policy, path) {
                Ok(b) => pictures.push((i, path.clone(), b)),
                Err(e) => return status(false, format!("picture {}: {e}", i + 1)),
            }
        }
        client!(self, guard, c, "send_poll", &a);
        {
            let mut image_ids = Vec::new();
            for (i, path, bytes) in pictures {
                match c.send_media(&a.recipient, bytes, &file_name(&path), &labels[i], MediaKind::Image).await {
                    Ok(sent) => image_ids.push(sent.id),
                    Err(e) => {
                        return one(&json!({"success": false, "image_ids": image_ids, "message": format!(
                            "picture {} was not sent ({e}); {} pictures before it were sent, the poll was not",
                            i + 1, image_ids.len())}))
                    }
                }
            }
            match c.send_poll(&a.recipient, &a.question, &labels, a.allow_multiple).await {
                Ok(sent) => {
                    let mut msg = format!("Poll sent to {}", a.recipient);
                    if !image_ids.is_empty() {
                        msg += &format!(" after {} pictures", image_ids.len());
                    }
                    one(&json!({"success": true, "message": msg, "id": sent.id, "image_ids": image_ids}))
                }
                Err(e) => one(&json!({"success": false, "image_ids": image_ids, "message": format!(
                    "the poll was not sent ({e}); {} pictures were sent", image_ids.len())})),
            }
        }
    }

    #[tool(description = "How a poll is going: each option with how many picked it and who.")]
    async fn get_poll_results(&self, Parameters(a): Parameters<MessageRef>) -> Answer {
        match self.app.reads.get_poll_results(&a.message_id, &a.chat_jid) {
            Ok(s) => text(s),
            Err(e) => failed(e.to_string()),
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("whatsapp", env!("CARGO_PKG_VERSION")))
    }
}
