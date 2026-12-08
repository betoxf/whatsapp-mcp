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
    /// A decrypted vote: the option names chosen; empty withdraws it
    PollVote { poll_id: String, chat_jid: String, voter: String, options: Vec<String>, at: DateTime<Utc> },
}
