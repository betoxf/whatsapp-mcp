//! What the WhatsApp client tells the store. The client crate turns library
//! events into these; the store crate writes them to messages.db. Neither
//! knows about the other.

use chrono::{DateTime, Utc};

/// A message as it is saved: one row of the `messages` table.
/// Chats and senders are JID strings ("123@s.whatsapp.net", "456@lid",
/// "789@g.us"); `sender` is the bare user part ("123"), as the Go bridge stores it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MessageRow {
    pub id: String,
    pub chat_jid: String,
    pub sender: String,
    pub content: String,
    pub time: DateTime<Utc>,
    pub from_me: bool,
    pub edited: bool,
    /// "image", "video", "audio", "document", "sticker" or "" for none
    pub media_type: String,
    pub filename: String,
    pub url: String,
    pub media_key: Vec<u8>,
    pub file_sha256: Vec<u8>,
    pub file_enc_sha256: Vec<u8>,
    pub file_length: u64,
    /// Length of voice notes, audio and video
    pub seconds: u32,
    pub voice_note: bool,
    pub view_once: bool,
    /// 1 forwarded, 5 or more "forwarded many times"
    pub forwarded_score: u32,
    /// It tags you by name
    pub mentions_me: bool,
    /// It replies to one of your messages
    pub quotes_me: bool,
    /// Tags without a name (usually "@all")
    pub non_jid_mentions: u32,
    pub quoted_id: String,
}

/// What an incoming message event does to the database.
#[derive(Debug, Clone, PartialEq)]
pub enum MessageChange {
    /// A new message, or a history copy of one
    Store(MessageRow),
    /// The author changed the text of `target_id`; `by` holds who did it and the new text
    Edit { by: MessageRow, target_id: String },
    /// The author deleted `target_id` for everyone
    Revoke { by: MessageRow, target_id: String },
    /// Someone reacted to `target_id`; an empty emoji takes it back
    Reaction { message_id: String, chat_jid: String, sender: String, from_me: bool, emoji: String, at: DateTime<Utc> },
}

/// Where a name came from, best first: your address book, a business name,
/// or the name people give themselves (shown with "~").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameSource {
    AddressBook,
    Business,
    Push,
}

impl NameSource {
    /// As stored in `contacts.source`
    pub fn as_str(self) -> &'static str {
        match self {
            NameSource::AddressBook => "contact",
            NameSource::Business => "business",
            NameSource::Push => "push",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptKind {
    Delivered,
    Read,
    Played,
}

/// Muted until a time, forever, or not muted
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mute {
    No,
    Forever,
    Until(DateTime<Utc>),
}

/// Everything the client can report. The store applies each one.
#[derive(Debug, Clone, PartialEq)]
pub enum StoreEvent {
    Message(MessageChange),
    /// A chat seen in a message or history; `name` None keeps the saved name
    Chat { jid: String, name: Option<String>, last_message_time: Option<DateTime<Utc>> },
    /// A person's name; `phone` is "" when unknown. `jid` may be a phone JID or a LID.
    Contact { jid: String, phone: String, name: String, source: NameSource },
    /// A private ID (LID) and the phone number it belongs to
    LidPhone { lid: String, phone: String },
    /// Receipts on your own messages
    Receipt { chat_jid: String, message_ids: Vec<String>, kind: ReceiptKind, at: DateTime<Utc> },
    /// Settings from the phone; None leaves a setting as it is
    ChatSettings { jid: String, mute: Option<Mute>, archived: Option<bool>, pinned: Option<bool> },
    /// You read the chat up to this time (on any device)
    ReadUntil { chat_jid: String, until: DateTime<Utc> },
    /// A poll's option names, in order (votes arrive as hashes of them)
    PollOptions { poll_id: String, chat_jid: String, names: Vec<String> },
    /// A decrypted vote: the SHA-256 hashes of the options chosen (the store
    /// names them from the poll's saved options); empty withdraws it
    PollVote { poll_id: String, chat_jid: String, voter: String, hashes: Vec<Vec<u8>>, at: DateTime<Utc> },
    /// You marked a chat as unread (true) on your phone
    MarkedUnread { chat_jid: String, unread: bool },
    /// You starred or unstarred a message
    Star { chat_jid: String, message_id: String, starred: bool },
    /// You deleted a message for yourself. `from_full_sync`: found by a full
    /// read of your settings, so it may be old and only waits in pending_deletes.
    DeleteForMe { chat_jid: String, message_id: String, from_full_sync: bool },
    /// You cleared a chat (starred messages stay) or deleted it, up to `until`
    ClearChat { chat_jid: String, until: DateTime<Utc>, delete_chat: bool, from_full_sync: bool },
    /// A WhatsApp Business label was made, changed or deleted
    Label { id: String, name: String, color: i32, deleted: bool },
    /// A label was put on (`on`) or taken off a chat
    ChatLabel { chat_jid: String, label_id: String, on: bool },
    /// A chat's disappearing-messages timer; 0 is off
    Disappearing { chat_jid: String, seconds: u32 },
    /// A call was offered to you (or a group you are in)
    CallOffer { call_id: String, caller: String, group_jid: String, video: bool, group: bool, at: DateTime<Utc> },
    /// What happened to a call afterwards
    CallUpdate { call_id: String, outcome: CallOutcome, at: DateTime<Utc> },
    /// Changes to a group: who joined, left or was made admin, its name,
    /// description and settings. `by` is the user part of who did it, or "".
    GroupChange { group_jid: String, by: String, at: DateTime<Utc>, changes: Vec<GroupChangeKind> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallOutcome {
    Accepted,
    Rejected,
    /// Ended, with WhatsApp's reason if it gave one
    Ended(String),
}

/// One change to a group, as `group_changes` keeps it (extras.go `handleGroupInfo`)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupChangeKind {
    Name(String),
    Description(String),
    /// User parts of the people
    Joined(Vec<String>),
    Left(Vec<String>),
    MadeAdmin(Vec<String>),
    NoLongerAdmin(Vec<String>),
    OnlyAdminsSend(bool),
    OnlyAdminsEditInfo(bool),
    /// Seconds, 0 is off
    Disappearing(u32),
    Deleted,
}
