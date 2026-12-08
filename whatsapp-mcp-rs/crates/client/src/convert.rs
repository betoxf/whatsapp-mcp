//! Pure conversions from library messages to `wa_types` rows. No network, no
//! client: everything here is unit-tested. Ports `eventChange`,
//! `extractTextContent`, `extractMediaInfo`, `mediaLength`, `noteAttention`,
//! `pollOptions` and `pollLabels` from the Go bridge.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use wa_types::{MessageChange, MessageRow};
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::waproto::whatsapp::message::protocol_message::Type as ProtocolType;

/// Your own phone number and private ID (user parts): a tag or a reply may
/// name either.
pub type OwnIds = HashSet<String>;

/// Where a message came from: the parts of the library's `MessageInfo` (or a
/// history `WebMessageInfo`) that a row needs.
#[derive(Debug, Clone, PartialEq)]
pub struct Origin {
    pub id: String,
    /// Full chat JID ("123@s.whatsapp.net", "456@lid", "789@g.us")
    pub chat_jid: String,
    /// Bare user part of the author ("123")
    pub sender: String,
    pub from_me: bool,
    pub time: DateTime<Utc>,
}

/// The user part of a JID string: "123:4@s.whatsapp.net" -> "123".
pub fn user_part(jid: &str) -> &str {
    let user = jid.split('@').next().unwrap_or("");
    user.split(':').next().unwrap_or("")
}

/// What a message does to the database, or None when it is not worth keeping
/// (no text, no media, an unknown protocol message, a poll vote).
pub fn message_change(origin: &Origin, msg: &wa::Message, me: &OwnIds) -> Option<MessageChange> {
    let base = msg.get_base_message();
    let mut row = MessageRow {
        id: origin.id.clone(),
        chat_jid: origin.chat_jid.clone(),
        sender: origin.sender.clone(),
        time: origin.time,
        from_me: origin.from_me,
        ..Default::default()
    };

    if let Some(r) = base.reaction_message.as_option() {
        let target = r.key.as_option().and_then(|k| k.id.clone()).unwrap_or_default();
        if target.is_empty() {
            return None;
        }
        return Some(MessageChange::Reaction {
            message_id: target,
            chat_jid: row.chat_jid,
            sender: row.sender,
            from_me: row.from_me,
            emoji: r.text.clone().unwrap_or_default(),
            at: row.time,
        });
    }

    if let Some(pm) = base.protocol_message.as_option() {
        let target = pm.key.as_option().and_then(|k| k.id.clone()).unwrap_or_default();
        if target.is_empty() {
            return None;
        }
        return match pm.r#type {
            Some(ProtocolType::MESSAGE_EDIT) => {
                row.content = pm.edited_message.as_option().map(text_content).unwrap_or_default();
                if row.content.is_empty() {
                    return None;
                }
                row.edited = true;
                Some(MessageChange::Edit { by: row, target_id: target })
            }
            Some(ProtocolType::REVOKE) => Some(MessageChange::Revoke { by: row, target_id: target }),
            _ => None,
        };
    }

    row.content = text_content(base);
    if let Some(media) = media_info(base, origin.time) {
        row.media_type = media.media_type.to_string();
        row.filename = media.filename;
        row.url = media.url;
        row.media_key = media.media_key;
        row.file_sha256 = media.file_sha256;
        row.file_enc_sha256 = media.file_enc_sha256;
        row.file_length = media.file_length;
    }
    (row.seconds, row.voice_note) = media_length(base);
    row.view_once = msg.is_view_once();
    // A history copy of a message that was edited arrives wrapped as edited
    row.edited = msg.edited_message.is_set();
    if row.content.is_empty() && row.media_type.is_empty() {
        return None;
    }
    note_attention(&mut row, base, me);
    Some(MessageChange::Store(row))
}

/// The words of a message: its text, a media caption, or a short written-out
/// form of a location, contact or poll.
pub fn text_content(msg: &wa::Message) -> String {
    let msg = msg.get_base_message();
    if let Some(text) = msg.conversation.as_deref().filter(|t| !t.is_empty()) {
        return text.to_string();
    }
    if let Some(ext) = msg.extended_text_message.as_option() {
        return ext.text.clone().unwrap_or_default();
    }
    if let Some(img) = msg.image_message.as_option() {
        return img.caption.clone().unwrap_or_default();
    }
    if let Some(vid) = msg.video_message.as_option() {
        return vid.caption.clone().unwrap_or_default();
    }
    if let Some(doc) = msg.document_message.as_option() {
        return doc.caption.clone().unwrap_or_default();
    }
    if let Some(inner) = msg.document_with_caption_message.as_option().and_then(|w| w.message.as_option()) {
        return text_content(inner);
    }
    if let Some(loc) = msg.location_message.as_option() {
        return format!(
            "[location] {:.6},{:.6} {} {}",
            loc.degrees_latitude.unwrap_or_default(),
            loc.degrees_longitude.unwrap_or_default(),
            loc.name.as_deref().unwrap_or(""),
            loc.address.as_deref().unwrap_or("")
        )
        .trim()
        .to_string();
    }
    if let Some(live) = msg.live_location_message.as_option() {
        return format!(
            "[live location] {:.6},{:.6} {}",
            live.degrees_latitude.unwrap_or_default(),
            live.degrees_longitude.unwrap_or_default(),
            live.caption.as_deref().unwrap_or("")
        )
        .trim()
        .to_string();
    }
    if let Some(contact) = msg.contact_message.as_option() {
        return format!("[contact] {}", contact.display_name.as_deref().unwrap_or(""));
    }
    if let Some(contacts) = msg.contacts_array_message.as_option() {
        let names: Vec<&str> =
            contacts.contacts.iter().map(|c| c.display_name.as_deref().unwrap_or("")).collect();
        return format!("[contacts] {}", names.join(", "));
    }
    if let Some(poll) = poll_creation(msg) {
        let names = option_names(poll);
        return format!("[poll] {}: {}", poll.name.as_deref().unwrap_or(""), names.join(" / "));
    }
    String::new()
}

/// Media fields of a message, as saved for a later download.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaInfo {
    pub media_type: &'static str,
    pub filename: String,
    pub url: String,
    pub media_key: Vec<u8>,
    pub file_sha256: Vec<u8>,
    pub file_enc_sha256: Vec<u8>,
    pub file_length: u64,
}

/// The URL to keep: the full URL, or the direct path when a message has none
/// (`direct_path_from_url` gives a direct path back unchanged).
fn keep_url(url: &Option<String>, direct_path: &Option<String>) -> String {
    match url.as_deref().filter(|u| !u.is_empty()) {
        Some(u) => u.to_string(),
        None => direct_path.clone().unwrap_or_default(),
    }
}

fn opt_bytes(b: &Option<Vec<u8>>) -> Vec<u8> {
    b.clone().unwrap_or_default()
}

/// Which media a message carries and how to fetch it. File names follow the
/// Go bridge, stamped with the message time rather than the time it arrived.
pub fn media_info(msg: &wa::Message, at: DateTime<Utc>) -> Option<MediaInfo> {
    let msg = msg.get_base_message();
    let stamp = at.format("%Y%m%d_%H%M%S");
    if let Some(m) = msg.image_message.as_option() {
        return Some(MediaInfo {
            media_type: "image",
            filename: format!("image_{stamp}.jpg"),
            url: keep_url(&m.url, &m.direct_path),
            media_key: opt_bytes(&m.media_key),
            file_sha256: opt_bytes(&m.file_sha256),
            file_enc_sha256: opt_bytes(&m.file_enc_sha256),
            file_length: m.file_length.unwrap_or_default(),
        });
    }
    // A round video note is a video too
    if let Some(m) = msg.video_message.as_option().or(msg.ptv_message.as_option()) {
        return Some(MediaInfo {
            media_type: "video",
            filename: format!("video_{stamp}.mp4"),
            url: keep_url(&m.url, &m.direct_path),
            media_key: opt_bytes(&m.media_key),
            file_sha256: opt_bytes(&m.file_sha256),
            file_enc_sha256: opt_bytes(&m.file_enc_sha256),
            file_length: m.file_length.unwrap_or_default(),
        });
    }
    if let Some(m) = msg.audio_message.as_option() {
        return Some(MediaInfo {
            media_type: "audio",
            filename: format!("audio_{stamp}.ogg"),
            url: keep_url(&m.url, &m.direct_path),
            media_key: opt_bytes(&m.media_key),
            file_sha256: opt_bytes(&m.file_sha256),
            file_enc_sha256: opt_bytes(&m.file_enc_sha256),
            file_length: m.file_length.unwrap_or_default(),
        });
    }
    if let Some(m) = msg.sticker_message.as_option() {
        return Some(MediaInfo {
            media_type: "sticker",
            filename: "sticker.webp".to_string(),
            url: keep_url(&m.url, &m.direct_path),
            media_key: opt_bytes(&m.media_key),
            file_sha256: opt_bytes(&m.file_sha256),
            file_enc_sha256: opt_bytes(&m.file_enc_sha256),
            file_length: m.file_length.unwrap_or_default(),
        });
    }
    let doc = msg.document_message.as_option().or_else(|| {
        msg.document_with_caption_message
            .as_option()
            .and_then(|w| w.message.as_option())
            .and_then(|m| m.document_message.as_option())
    });
    if let Some(m) = doc {
        let filename = m
            .file_name
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("document_{stamp}"));
        return Some(MediaInfo {
            media_type: "document",
            filename,
            url: keep_url(&m.url, &m.direct_path),
            media_key: opt_bytes(&m.media_key),
            file_sha256: opt_bytes(&m.file_sha256),
            file_enc_sha256: opt_bytes(&m.file_enc_sha256),
            file_length: m.file_length.unwrap_or_default(),
        });
    }
    None
}

/// How long a voice note, audio or video lasts, and whether the audio is a
/// voice note (recorded in the chat) rather than a sent file.
pub fn media_length(msg: &wa::Message) -> (u32, bool) {
    let msg = msg.get_base_message();
    if let Some(a) = msg.audio_message.as_option() {
        return (a.seconds.unwrap_or_default(), a.ptt.unwrap_or_default());
    }
    if let Some(v) = msg.video_message.as_option().or(msg.ptv_message.as_option()) {
        return (v.seconds.unwrap_or_default(), false);
    }
    (0, false)
}

/// A chat's disappearing-messages timer from a message: the setting itself,
/// or the timer every message in such a chat carries (main.go `noteDisappearing`)
pub fn disappearing(msg: &wa::Message) -> Option<u32> {
    let base = msg.get_base_message();
    if let Some(pm) = base.protocol_message.as_option()
        && pm.r#type == Some(ProtocolType::EPHEMERAL_SETTING)
    {
        return Some(pm.ephemeral_expiration.unwrap_or_default());
    }
    msg.context_info().and_then(|ci| ci.expiration).filter(|e| *e > 0)
}

/// Whether a message tags you, tags without naming anyone (usually "@all"),
/// replies to one of your messages, or was forwarded.
pub fn note_attention(row: &mut MessageRow, msg: &wa::Message, me: &OwnIds) {
    let Some(ci) = msg.context_info() else {
        return;
    };
    if ci.mentioned_jid.iter().any(|j| me.contains(user_part(j))) {
        row.mentions_me = true;
    }
    row.non_jid_mentions = ci.non_jid_mentions.unwrap_or_default();
    if ci.is_forwarded.unwrap_or_default() {
        row.forwarded_score = ci.forwarding_score.unwrap_or_default().max(1);
    }
    row.quoted_id = ci.stanza_id.clone().unwrap_or_default();
    if !row.quoted_id.is_empty()
        && let Some(p) = ci.participant.as_deref()
        && me.contains(user_part(p))
    {
        row.quotes_me = true;
    }
}

fn poll_creation(msg: &wa::Message) -> Option<&wa::message::PollCreationMessage> {
    [
        &msg.poll_creation_message,
        &msg.poll_creation_message_v2,
        &msg.poll_creation_message_v3,
        &msg.poll_creation_message_v5,
        &msg.poll_creation_message_v6,
    ]
    .into_iter()
    .find_map(|p| p.as_option())
}

fn option_names(poll: &wa::message::PollCreationMessage) -> Vec<String> {
    poll.options.iter().map(|o| o.option_name.clone().unwrap_or_default()).collect()
}

/// A poll's option names in order, if the message creates a poll.
pub fn poll_options(msg: &wa::Message) -> Option<Vec<String>> {
    poll_creation(msg.get_base_message()).map(option_names)
}

/// Most options WhatsApp allows in a poll.
pub const MAX_POLL_OPTIONS: usize = 12;

/// Checks a poll and returns the option names voters will see: numbered
/// ("1. Option") when there are pictures, so each caption points at its option.
pub fn poll_labels(question: &str, options: &[String], numbered: bool) -> anyhow::Result<Vec<String>> {
    if question.trim().is_empty() {
        anyhow::bail!("a poll needs a question");
    }
    if options.len() < 2 || options.len() > MAX_POLL_OPTIONS {
        anyhow::bail!("a poll needs 2 to {MAX_POLL_OPTIONS} options, not {}", options.len());
    }
    let mut seen = HashSet::new();
    let mut labels = Vec::with_capacity(options.len());
    for (i, option) in options.iter().enumerate() {
        let label = option.trim();
        if label.is_empty() {
            anyhow::bail!("option {} is empty", i + 1);
        }
        if !seen.insert(label.to_lowercase()) {
            anyhow::bail!("two options are the same: {label:?}");
        }
        labels.push(if numbered { format!("{}. {label}", i + 1) } else { label.to_string() });
    }
    Ok(labels)
}

/// How many options a voter may pick: 1, or 0 for any number.
pub fn selectable_count(multiple: bool) -> u32 {
    if multiple { 0 } else { 1 }
}


/// The CDN direct path inside a saved media URL. Keeps the query string: it
/// carries the auth tokens the CDN checks. A direct path comes back unchanged.
pub fn direct_path_from_url(url: &str) -> String {
    match url.split_once(".net/") {
        Some((_, rest)) => format!("/{rest}"),
        None => url.to_string(),
    }
}

/// A history-sync message's origin, by whatsmeow's rule for the sender: your
/// own when you sent it, the chat's person in a one-to-one chat, else the
/// participant. None for entries with no ID or time.
pub fn history_origin(chat_jid: &str, wmi: &wa::WebMessageInfo, own_user: &str) -> Option<Origin> {
    let key = wmi.key.as_option()?;
    let id = key.id.clone().filter(|i| !i.is_empty())?;
    let secs = wmi.message_timestamp.filter(|t| *t > 0)?;
    let time = DateTime::from_timestamp(i64::try_from(secs).ok()?, 0)?;
    let from_me = key.from_me.unwrap_or_default();
    let is_one_to_one = chat_jid.ends_with("@s.whatsapp.net") || chat_jid.ends_with("@lid");
    let sender = if from_me {
        own_user.to_string()
    } else if is_one_to_one {
        user_part(chat_jid).to_string()
    } else {
        let p = key
            .participant
            .as_deref()
            .filter(|p| !p.is_empty())
            .or(wmi.participant.as_deref())
            .unwrap_or("");
        user_part(p).to_string()
    };
    Some(Origin { id, chat_jid: chat_jid.to_string(), sender, from_me, time })
}

/// Milliseconds since the epoch as a time; `None` for zero or out of range.
pub fn from_millis(ms: i64) -> Option<DateTime<Utc>> {
    if ms <= 0 { None } else { DateTime::from_timestamp_millis(ms) }
}

/// The muted-until value from a mute action: WhatsApp sends milliseconds,
/// -1 (or nothing) for forever.
pub fn mute_value(muted: bool, end_ms: Option<i64>) -> wa_types::Mute {
    if !muted {
        return wa_types::Mute::No;
    }
    match end_ms.and_then(from_millis) {
        Some(t) => wa_types::Mute::Until(t),
        None => wa_types::Mute::Forever,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use whatsapp_rust::waproto::protobuf::MessageField;

    fn me() -> OwnIds {
        ["111".to_string(), "999".to_string()].into_iter().collect()
    }

    fn origin() -> Origin {
        Origin {
            id: "M1".into(),
            chat_jid: "222@s.whatsapp.net".into(),
            sender: "222".into(),
            from_me: false,
            time: DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        }
    }

    fn text(t: &str) -> wa::Message {
        let mut m = wa::Message::default();
        m.conversation = Some(t.into());
        m
    }

    fn key(id: &str) -> MessageField<wa::MessageKey> {
        let mut k = wa::MessageKey::default();
        k.id = Some(id.into());
        MessageField::some(k)
    }

    fn store(c: Option<MessageChange>) -> MessageRow {
        match c {
            Some(MessageChange::Store(r)) => r,
            other => panic!("expected Store, got {other:?}"),
        }
    }

    #[test]
    fn plain_text_is_stored() {
        let r = store(message_change(&origin(), &text("hello"), &me()));
        assert_eq!(r.content, "hello");
        assert_eq!((r.id.as_str(), r.chat_jid.as_str(), r.sender.as_str()), ("M1", "222@s.whatsapp.net", "222"));
        assert!(!r.from_me && !r.mentions_me && !r.quotes_me && r.media_type.is_empty());
    }

    #[test]
    fn empty_message_is_skipped() {
        assert_eq!(message_change(&origin(), &wa::Message::default(), &me()), None);
    }

    #[test]
    fn ephemeral_wrapper_is_unwrapped() {
        let mut outer = wa::Message::default();
        let mut fp = wa::message::FutureProofMessage::default();
        fp.message = MessageField::some(text("secret"));
        outer.ephemeral_message = MessageField::some(fp);
        assert_eq!(store(message_change(&origin(), &outer, &me())).content, "secret");
    }

    fn with_context(ci: wa::ContextInfo) -> wa::Message {
        let mut ext = wa::message::ExtendedTextMessage::default();
        ext.text = Some("hey".into());
        ext.context_info = MessageField::some(ci);
        let mut m = wa::Message::default();
        m.extended_text_message = MessageField::some(ext);
        m
    }

    #[test]
    fn mention_of_my_phone_or_lid_counts() {
        for jid in ["111@s.whatsapp.net", "999@lid", "111:3@s.whatsapp.net"] {
            let mut ci = wa::ContextInfo::default();
            ci.mentioned_jid = vec!["333@s.whatsapp.net".into(), jid.into()];
            assert!(store(message_change(&origin(), &with_context(ci), &me())).mentions_me, "{jid}");
        }
        let mut ci = wa::ContextInfo::default();
        ci.mentioned_jid = vec!["333@s.whatsapp.net".into()];
        assert!(!store(message_change(&origin(), &with_context(ci), &me())).mentions_me);
    }

    #[test]
    fn everyone_tag_and_forwarding() {
        let mut ci = wa::ContextInfo::default();
        ci.non_jid_mentions = Some(1);
        ci.is_forwarded = Some(true);
        let r = store(message_change(&origin(), &with_context(ci.clone()), &me()));
        assert_eq!((r.non_jid_mentions, r.forwarded_score), (1, 1));
        ci.forwarding_score = Some(7);
        assert_eq!(store(message_change(&origin(), &with_context(ci), &me())).forwarded_score, 7);
    }

    #[test]
    fn reply_to_me_and_to_someone_else() {
        let mut ci = wa::ContextInfo::default();
        ci.stanza_id = Some("Q1".into());
        ci.participant = Some("999@lid".into());
        let r = store(message_change(&origin(), &with_context(ci.clone()), &me()));
        assert_eq!(r.quoted_id, "Q1");
        assert!(r.quotes_me);
        ci.participant = Some("333@s.whatsapp.net".into());
        let r = store(message_change(&origin(), &with_context(ci), &me()));
        assert_eq!(r.quoted_id, "Q1");
        assert!(!r.quotes_me);
    }

    #[test]
    fn image_with_caption_keeps_media_fields() {
        let mut img = wa::message::ImageMessage::default();
        img.caption = Some("look".into());
        img.url = Some("https://mmg.whatsapp.net/v/t62/abc.enc?oh=1".into());
        img.media_key = Some(vec![1; 32]);
        img.file_sha256 = Some(vec![2; 32]);
        img.file_enc_sha256 = Some(vec![3; 32]);
        img.file_length = Some(42);
        let mut m = wa::Message::default();
        m.image_message = MessageField::some(img);
        let r = store(message_change(&origin(), &m, &me()));
        assert_eq!((r.content.as_str(), r.media_type.as_str()), ("look", "image"));
        assert_eq!(r.filename, "image_20231114_221320.jpg");
        assert_eq!((r.media_key.len(), r.file_sha256[0], r.file_enc_sha256[0], r.file_length), (32, 2, 3, 42));
        assert_eq!(direct_path_from_url(&r.url), "/v/t62/abc.enc?oh=1");
    }

    #[test]
    fn voice_note_length_and_view_once() {
        let mut a = wa::message::AudioMessage::default();
        a.seconds = Some(12);
        a.ptt = Some(true);
        a.direct_path = Some("/v/t62/voice.enc".into());
        let mut inner = wa::Message::default();
        inner.audio_message = MessageField::some(a);
        let mut fp = wa::message::FutureProofMessage::default();
        fp.message = MessageField::some(inner);
        let mut m = wa::Message::default();
        m.view_once_message_v2 = MessageField::some(fp);
        let r = store(message_change(&origin(), &m, &me()));
        assert_eq!((r.media_type.as_str(), r.seconds, r.voice_note, r.view_once), ("audio", 12, true, true));
        // No URL: the direct path is kept, and comes back unchanged
        assert_eq!(direct_path_from_url(&r.url), "/v/t62/voice.enc");
    }

    #[test]
    fn document_without_name_and_document_with_caption() {
        let mut d = wa::message::DocumentMessage::default();
        d.file_name = Some("report.pdf".into());
        d.caption = Some("the report".into());
        let mut inner = wa::Message::default();
        inner.document_message = MessageField::some(d);
        let mut fp = wa::message::FutureProofMessage::default();
        fp.message = MessageField::some(inner);
        let mut m = wa::Message::default();
        m.document_with_caption_message = MessageField::some(fp);
        let r = store(message_change(&origin(), &m, &me()));
        assert_eq!((r.content.as_str(), r.media_type.as_str(), r.filename.as_str()), ("the report", "document", "report.pdf"));

        let mut m = wa::Message::default();
        m.document_message = MessageField::some(wa::message::DocumentMessage::default());
        assert_eq!(store(message_change(&origin(), &m, &me())).filename, "document_20231114_221320");
    }

    #[test]
    fn reaction_and_its_removal() {
        let mut r = wa::message::ReactionMessage::default();
        r.key = key("T1");
        r.text = Some("👍".into());
        let mut m = wa::Message::default();
        m.reaction_message = MessageField::some(r.clone());
        match message_change(&origin(), &m, &me()) {
            Some(MessageChange::Reaction { message_id, emoji, sender, .. }) => {
                assert_eq!((message_id.as_str(), emoji.as_str(), sender.as_str()), ("T1", "👍", "222"))
            }
            other => panic!("{other:?}"),
        }
        r.text = None;
        m.reaction_message = MessageField::some(r);
        assert!(matches!(message_change(&origin(), &m, &me()), Some(MessageChange::Reaction { emoji, .. }) if emoji.is_empty()));
    }

    #[test]
    fn edit_and_revoke() {
        let mut pm = wa::message::ProtocolMessage::default();
        pm.key = key("T1");
        pm.r#type = Some(ProtocolType::MESSAGE_EDIT);
        pm.edited_message = MessageField::some(text("fixed"));
        let mut m = wa::Message::default();
        m.protocol_message = MessageField::some(pm.clone());
        match message_change(&origin(), &m, &me()) {
            Some(MessageChange::Edit { by, target_id }) => {
                assert_eq!((by.content.as_str(), target_id.as_str()), ("fixed", "T1"));
                assert!(by.edited);
            }
            other => panic!("{other:?}"),
        }
        // Edits come wrapped in editedMessage too
        let mut fp = wa::message::FutureProofMessage::default();
        fp.message = MessageField::some(m.clone());
        let mut wrapped = wa::Message::default();
        wrapped.edited_message = MessageField::some(fp);
        assert!(matches!(message_change(&origin(), &wrapped, &me()), Some(MessageChange::Edit { .. })));

        pm.r#type = Some(ProtocolType::REVOKE);
        pm.edited_message = MessageField::none();
        m.protocol_message = MessageField::some(pm.clone());
        assert!(matches!(message_change(&origin(), &m, &me()), Some(MessageChange::Revoke { target_id, .. }) if target_id == "T1"));

        pm.r#type = Some(ProtocolType::EPHEMERAL_SETTING);
        m.protocol_message = MessageField::some(pm);
        assert_eq!(message_change(&origin(), &m, &me()), None);
    }

    #[test]
    fn poll_text_and_options() {
        let mut p = wa::message::PollCreationMessage::default();
        p.name = Some("Lunch?".into());
        for n in ["Tacos", "Pizza"] {
            let mut o = wa::message::poll_creation_message::Option::default();
            o.option_name = Some(n.into());
            p.options.push(o);
        }
        let mut m = wa::Message::default();
        m.poll_creation_message_v3 = MessageField::some(p);
        assert_eq!(store(message_change(&origin(), &m, &me())).content, "[poll] Lunch?: Tacos / Pizza");
        assert_eq!(poll_options(&m), Some(vec!["Tacos".to_string(), "Pizza".to_string()]));
        assert_eq!(poll_options(&text("x")), None);
    }

    #[test]
    fn poll_labels_number_only_with_pictures() {
        let opts = vec![" Red ".to_string(), "Blue".to_string()];
        assert_eq!(poll_labels("Color?", &opts, false).unwrap(), vec!["Red", "Blue"]);
        assert_eq!(poll_labels("Color?", &opts, true).unwrap(), vec!["1. Red", "2. Blue"]);
        assert!(poll_labels(" ", &opts, false).is_err());
        assert!(poll_labels("Q", &opts[..1], false).is_err());
        assert!(poll_labels("Q", &["a".into(), "A".into()], false).is_err());
        assert!(poll_labels("Q", &["a".into(), " ".into()], false).is_err());
        assert!(poll_labels("Q", &vec!["x".to_string(); 13], false).is_err());
        assert_eq!((selectable_count(false), selectable_count(true)), (1, 0));
    }

    #[test]
    fn disappearing_timer_from_setting_or_context() {
        let mut m = wa::Message::default();
        assert_eq!(disappearing(&m), None);
        let mut pm = wa::message::ProtocolMessage::default();
        pm.r#type = Some(ProtocolType::EPHEMERAL_SETTING);
        pm.ephemeral_expiration = Some(0);
        m.protocol_message = MessageField::some(pm);
        assert_eq!(disappearing(&m), Some(0)); // turned off
        let mut ci = wa::ContextInfo::default();
        ci.expiration = Some(604800);
        assert_eq!(disappearing(&with_context(ci)), Some(604800));
        assert_eq!(disappearing(&with_context(wa::ContextInfo::default())), None);
    }

    #[test]
    fn vote_hashes_are_sha256_of_the_names() {
        // The store names votes by hashing the saved options the same way
        use sha2::Digest;
        for name in ["1. Red", "Ñandú 🚚", ""] {
            assert_eq!(whatsapp_rust::wacore::poll::compute_option_hash(name).to_vec(), sha2::Sha256::digest(name.as_bytes()).to_vec());
        }
    }

    #[test]
    fn history_sender_rule() {
        let mut wmi = wa::WebMessageInfo::default();
        let mut k = wa::MessageKey::default();
        k.id = Some("H1".into());
        k.from_me = Some(false);
        wmi.key = MessageField::some(k.clone());
        wmi.message_timestamp = Some(1_700_000_000);
        let o = history_origin("222@s.whatsapp.net", &wmi, "111").unwrap();
        assert_eq!((o.sender.as_str(), o.from_me), ("222", false));

        wmi.participant = Some("333:2@lid".into());
        assert_eq!(history_origin("g1@g.us", &wmi, "111").unwrap().sender, "333");
        k.participant = Some("444@s.whatsapp.net".into());
        wmi.key = MessageField::some(k.clone());
        assert_eq!(history_origin("g1@g.us", &wmi, "111").unwrap().sender, "444");

        k.from_me = Some(true);
        wmi.key = MessageField::some(k);
        let o = history_origin("g1@g.us", &wmi, "111").unwrap();
        assert_eq!((o.sender.as_str(), o.from_me), ("111", true));

        wmi.message_timestamp = None;
        assert_eq!(history_origin("g1@g.us", &wmi, "111"), None);
    }

    #[test]
    fn mute_values() {
        assert_eq!(mute_value(false, Some(5)), wa_types::Mute::No);
        assert_eq!(mute_value(true, Some(-1)), wa_types::Mute::Forever);
        assert_eq!(mute_value(true, None), wa_types::Mute::Forever);
        assert_eq!(
            mute_value(true, Some(1_700_000_000_000)),
            wa_types::Mute::Until(DateTime::from_timestamp(1_700_000_000, 0).unwrap())
        );
    }

    #[test]
    fn user_parts() {
        assert_eq!(user_part("123:4@s.whatsapp.net"), "123");
        assert_eq!(user_part("456@lid"), "456");
        assert_eq!(user_part("789"), "789");
    }
}
