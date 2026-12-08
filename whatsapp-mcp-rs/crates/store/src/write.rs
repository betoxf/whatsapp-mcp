//! What the client reports, written the way the Go bridge writes it.

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, ToSql, named_params, params};
use wa_types::{MessageChange, MessageRow, Mute, NameSource, ReceiptKind, StoreEvent};

use crate::time::db_time;
use crate::{Result, Store};

/// One row of the contacts table: a JID, the phone number it belongs to
/// ("" when unknown) and the best name for that person
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactRow {
    pub jid: String,
    pub phone: String,
    pub name: String,
    pub source: NameSource,
}

/// A chat setting from the phone (attention.go `SetChatState`)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChatState {
    Muted(Mute),
    Archived(bool),
    Pinned(bool),
}

/// sameAuthor: true when the stored message was written by the person in the
/// bound :from_me / :sender / :is_group values; nobody else may edit or delete
/// it. Senders saved by older versions may be a whole JID (123@lid).
const SAME_AUTHOR: &str = "(messages.is_from_me = :from_me AND (:from_me = 1 OR :is_group = 0
	OR messages.sender = :sender OR substr(messages.sender, 1, length(:sender) + 1) = :sender || '@'))";

/// Applies to the chat and, for a person, their other chat (phone number and
/// private ID). Bind the JID twice.
const PERSON_CHATS: &str = "(SELECT ? UNION SELECT b.jid FROM contacts a JOIN contacts b ON b.phone = a.phone
	WHERE a.jid = ? AND a.phone != '')";

impl Store {
    /// Writes one event; returns how many rows it changed (0: nothing to do,
    /// or refused, like an edit by someone who is not the author).
    pub fn apply(&self, event: &StoreEvent) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let n = apply_event(&tx, event)?;
        tx.commit()?;
        Ok(n)
    }

    /// store.go `StoreChat`: adds a chat or updates it; a name replaces the old
    /// one only when it is not empty, and the last message time only moves forward.
    pub fn store_chat(&self, jid: &str, name: &str, last_message_time: Option<DateTime<Utc>>) -> Result<()> {
        store_chat(&self.conn(), jid, name, last_message_time)
    }

    /// names.go `ReplaceContacts`: writes the whole contacts table, and names the
    /// one-to-one chats that have no name yet, are named after a number, or have
    /// a push name a better one may replace. Group names are never touched.
    pub fn replace_contacts(&self, rows: &[ContactRow]) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM contacts", [])?;
        {
            let mut stmt = tx.prepare("INSERT INTO contacts (jid, phone, name, source) VALUES (?, ?, ?, ?)")?;
            for r in rows {
                stmt.execute(params![r.jid, r.phone, r.name, r.source.as_str()])?;
            }
        }
        tx.execute(&format!("{RENAME_CHATS} {RENAME_WHERE}"), [])?;
        tx.commit()?;
        Ok(())
    }

    /// phonestate.go `MarkReadMessages`: you read these messages (on your phone
    /// or another device); the chat is read up to the newest of them.
    pub fn mark_read_messages(&self, chat: &str, ids: &[String]) -> Result<usize> {
        mark_read_messages(&self.conn(), chat, ids)
    }
}

fn apply_event(conn: &Connection, event: &StoreEvent) -> Result<usize> {
    Ok(match event {
        StoreEvent::Message(change) => apply_message(conn, change)?,
        StoreEvent::Chat { jid, name, last_message_time } => {
            let name = chat_name(conn, jid, name.as_deref())?;
            store_chat(conn, jid, &name, *last_message_time)?;
            fill_chat_name(conn, jid)?;
            1
        }
        StoreEvent::Contact { jid, phone, name, source } => save_contact(conn, jid, phone, name, *source)?,
        StoreEvent::LidPhone { lid, phone } => link_lid_phone(conn, lid, phone)?,
        StoreEvent::Receipt { chat_jid: _, message_ids, kind, at } => apply_receipt(conn, message_ids, *kind, *at)?,
        StoreEvent::ChatSettings { jid, mute, archived, pinned } => {
            let mut n = 0;
            if let Some(m) = mute {
                n += set_chat_state(conn, jid, ChatState::Muted(*m))?;
            }
            if let Some(a) = archived {
                n += set_chat_state(conn, jid, ChatState::Archived(*a))?;
            }
            if let Some(p) = pinned {
                n += set_chat_state(conn, jid, ChatState::Pinned(*p))?;
            }
            n
        }
        StoreEvent::ReadUntil { chat_jid, until } => mark_read_until(conn, chat_jid, *until)?,
        StoreEvent::PollOptions { poll_id, chat_jid, names } => save_poll_options(conn, poll_id, chat_jid, names)?,
        StoreEvent::PollVote { poll_id, chat_jid, voter, options, at } => {
            save_poll_vote(conn, poll_id, chat_jid, voter, options, *at)?
        }
    })
}

pub(crate) fn store_chat(conn: &Connection, jid: &str, name: &str, last: Option<DateTime<Utc>>) -> Result<()> {
    conn.execute(
        "INSERT INTO chats (jid, name, last_message_time) VALUES (?, ?, ?)
		ON CONFLICT(jid) DO UPDATE SET
			name = COALESCE(NULLIF(excluded.name, ''), chats.name),
			last_message_time = CASE
				WHEN chats.last_message_time IS NULL OR excluded.last_message_time > chats.last_message_time
				THEN excluded.last_message_time ELSE chats.last_message_time END",
        params![jid, name, last.map(db_time)],
    )?;
    Ok(())
}

/// The part of the bridge's GetChatName that needs the database: a group keeps
/// the name it has, and a person's chat keeps a real name (not none, a number
/// or a push name). "" keeps the saved name.
fn chat_name(conn: &Connection, jid: &str, name: Option<&str>) -> Result<String> {
    let Some(name) = name.filter(|n| !n.is_empty()) else {
        return Ok(String::new());
    };
    let existing: Option<Option<String>> =
        conn.query_row("SELECT name FROM chats WHERE jid = ?", [jid], |r| r.get(0)).optional()?;
    let existing = existing.flatten().unwrap_or_default();
    let keep = !existing.is_empty() && (jid.ends_with("@g.us") || !needs_name(&existing));
    Ok(if keep { String::new() } else { name.to_string() })
}

/// The rest of GetChatName: a person's chat that needs a name takes the best
/// name of either of their two addresses, else their number
fn fill_chat_name(conn: &Connection, jid: &str) -> Result<()> {
    if is_group(jid) {
        return Ok(());
    }
    conn.execute(&format!("{RENAME_CHATS} {RENAME_WHERE} AND jid = ?"), [jid])?;
    conn.execute("UPDATE chats SET name = ? WHERE jid = ? AND COALESCE(name, '') = ''", [user_of(jid), jid])?;
    Ok(())
}

/// names.go `needsName`: a chat name that is none, only digits (a number shown
/// in place of a name), or a push name that a better name may replace
pub fn needs_name(name: &str) -> bool {
    name.trim_matches(|c: char| c.is_ascii_digit()).is_empty() || name.starts_with('~')
}

fn is_group(chat: &str) -> bool {
    chat.ends_with("@g.us")
}

fn opt_blob(b: &[u8]) -> Option<&[u8]> {
    // An absent key is NULL, so a later copy of the message can fill it in
    if b.is_empty() { None } else { Some(b) }
}

fn apply_message(conn: &Connection, change: &MessageChange) -> Result<usize> {
    match change {
        MessageChange::Store(r) => {
            // Messages point to their chat: the chat row comes first
            store_chat(conn, &r.chat_jid, "", Some(r.time))?;
            fill_chat_name(conn, &r.chat_jid)?;
            if r.from_me {
                // Writing in a chat means you have read it
                mark_read_until(conn, &r.chat_jid, r.time)?;
            }
            store_message(conn, r)
        }
        MessageChange::Edit { by, target_id } => Ok(conn.execute(
            &format!(
                "UPDATE messages SET content = :content, is_edited = 1
			WHERE id = :target AND chat_jid = :chat AND is_deleted = 0 AND {SAME_AUTHOR}"
            ),
            named_params! {
                ":content": by.content, ":target": target_id, ":chat": by.chat_jid,
                ":from_me": by.from_me, ":sender": by.sender, ":is_group": is_group(&by.chat_jid),
            },
        )?),
        // Keep the row so the conversation still reads in order, but drop what
        // the author took back, like WhatsApp shows it
        MessageChange::Revoke { by, target_id } => Ok(conn.execute(
            &format!(
                "UPDATE messages SET is_deleted = 1, content = '', url = '', media_key = NULL,
				file_sha256 = NULL, file_enc_sha256 = NULL, file_length = 0
			WHERE id = :target AND chat_jid = :chat AND {SAME_AUTHOR}"
            ),
            named_params! {
                ":target": target_id, ":chat": by.chat_jid,
                ":from_me": by.from_me, ":sender": by.sender, ":is_group": is_group(&by.chat_jid),
            },
        )?),
        MessageChange::Reaction { message_id, chat_jid, sender, from_me, emoji, at } => {
            save_reaction(conn, message_id, chat_jid, sender, *from_me, emoji, *at)
        }
    }
}

/// A history sync can deliver a message again, or deliver its edited version
/// under the same ID. Keep the first time, never undo a delete, and take new
/// text only from the message's own author.
fn store_message(conn: &Connection, r: &MessageRow) -> Result<usize> {
    let sql = format!(
        "INSERT INTO messages (id, chat_jid, sender, content, timestamp, is_from_me, media_type,
				filename, url, media_key, file_sha256, file_enc_sha256, file_length, is_edited,
				mentions_me, non_jid_mentions, quoted_id, quotes_me, media_seconds, is_voice_note,
				view_once, forwarded_score)
			VALUES (:id, :chat, :sender, :content, :time, :from_me, :media_type,
				:filename, :url, :media_key, :sha, :enc_sha, :length, :edited,
				:mentions_me, :non_jid, :quoted_id, :quotes_me, :seconds, :voice, :view_once, :fwd)
			ON CONFLICT(id, chat_jid) DO UPDATE SET
				undecryptable = NULL,
				view_once = max(messages.view_once, excluded.view_once),
				forwarded_score = max(messages.forwarded_score, excluded.forwarded_score),
				media_seconds = max(messages.media_seconds, excluded.media_seconds),
				is_voice_note = max(messages.is_voice_note, excluded.is_voice_note),
				mentions_me = max(messages.mentions_me, excluded.mentions_me),
				non_jid_mentions = max(messages.non_jid_mentions, excluded.non_jid_mentions),
				quoted_id = COALESCE(NULLIF(messages.quoted_id, ''), excluded.quoted_id),
				quotes_me = max(messages.quotes_me, excluded.quotes_me),
				content = CASE WHEN messages.is_deleted = 0 AND {SAME_AUTHOR}
					THEN excluded.content ELSE messages.content END,
				is_edited = CASE WHEN messages.is_deleted = 0 AND {SAME_AUTHOR} AND excluded.is_edited = 1
					THEN 1 ELSE messages.is_edited END,
				media_type = CASE WHEN messages.is_deleted = 0 AND COALESCE(messages.media_type, '') = ''
					THEN excluded.media_type ELSE messages.media_type END,
				filename = CASE WHEN messages.is_deleted = 0 AND COALESCE(messages.media_type, '') = ''
					THEN excluded.filename ELSE messages.filename END,
				url = CASE WHEN messages.is_deleted = 0 AND COALESCE(messages.url, '') = ''
					THEN excluded.url ELSE messages.url END,
				media_key = CASE WHEN messages.is_deleted = 0 AND messages.media_key IS NULL
					THEN excluded.media_key ELSE messages.media_key END,
				file_sha256 = CASE WHEN messages.is_deleted = 0 AND messages.file_sha256 IS NULL
					THEN excluded.file_sha256 ELSE messages.file_sha256 END,
				file_enc_sha256 = CASE WHEN messages.is_deleted = 0 AND messages.file_enc_sha256 IS NULL
					THEN excluded.file_enc_sha256 ELSE messages.file_enc_sha256 END,
				file_length = CASE WHEN messages.is_deleted = 0 AND COALESCE(messages.file_length, 0) = 0
					THEN excluded.file_length ELSE messages.file_length END"
    );
    Ok(conn.execute(
        &sql,
        named_params! {
            ":id": r.id, ":chat": r.chat_jid, ":sender": r.sender, ":content": r.content,
            ":time": db_time(r.time), ":from_me": r.from_me, ":media_type": r.media_type,
            ":filename": r.filename, ":url": r.url, ":media_key": opt_blob(&r.media_key),
            ":sha": opt_blob(&r.file_sha256), ":enc_sha": opt_blob(&r.file_enc_sha256),
            ":length": r.file_length as i64, ":edited": r.edited, ":mentions_me": r.mentions_me,
            ":non_jid": r.non_jid_mentions, ":quoted_id": r.quoted_id, ":quotes_me": r.quotes_me,
            ":seconds": r.seconds, ":voice": r.voice_note, ":view_once": r.view_once,
            ":fwd": r.forwarded_score, ":is_group": is_group(&r.chat_jid),
        },
    )?)
}

/// extras.go `SaveReaction`: one reaction per person per message; an empty
/// emoji takes it back
fn save_reaction(
    conn: &Connection,
    message_id: &str,
    chat: &str,
    sender: &str,
    from_me: bool,
    emoji: &str,
    at: DateTime<Utc>,
) -> Result<usize> {
    if emoji.is_empty() {
        return Ok(conn.execute(
            "DELETE FROM reactions WHERE message_id = ? AND chat_jid = ? AND sender = ?",
            params![message_id, chat, sender],
        )?);
    }
    Ok(conn.execute(
        "INSERT INTO reactions VALUES (?, ?, ?, ?, ?, ?)
			ON CONFLICT(message_id, chat_jid, sender) DO UPDATE SET emoji = excluded.emoji, at = excluded.at
			WHERE excluded.at >= reactions.at",
        params![message_id, chat, sender, from_me, emoji, db_time(at)],
    )?)
}

// --- Names (names.go) ---

const RENAME_CHATS: &str = "
			UPDATE chats SET name = (
				SELECT CASE source WHEN 'push' THEN '~' || name ELSE name END FROM contacts WHERE contacts.jid = chats.jid)";
const RENAME_WHERE: &str = "
			WHERE jid NOT LIKE '%@g.us'
			  AND EXISTS (SELECT 1 FROM contacts WHERE contacts.jid = chats.jid)
			  AND (name IS NULL OR name NOT GLOB '*[^0-9]*' OR name LIKE '~%')";

fn rank(source: &str) -> i32 {
    match source {
        "contact" => 3,
        "business" => 2,
        "push" => 1,
        _ => 0,
    }
}

fn user_of(jid: &str) -> &str {
    jid.split('@').next().unwrap_or("")
}

/// The JIDs one person is known by: their private ID, their phone number, and
/// any other row with that phone number
fn person_jids(conn: &Connection, lid: Option<&str>, phone: &str) -> Result<Vec<String>> {
    let mut jids: Vec<String> = Vec::new();
    if let Some(l) = lid {
        jids.push(format!("{l}@lid"));
    }
    if !phone.is_empty() {
        jids.push(format!("{phone}@s.whatsapp.net"));
        let mut stmt = conn.prepare("SELECT jid FROM contacts WHERE phone = ? ORDER BY jid")?;
        for j in stmt.query_map([phone], |r| r.get::<_, String>(0))? {
            let j = j?;
            if !jids.contains(&j) {
                jids.push(j);
            }
        }
    }
    Ok(jids)
}

/// The best name saved for any of these JIDs, best source first
fn best_saved(conn: &Connection, jids: &[String]) -> Result<Option<(String, String)>> {
    let mut best: Option<(String, String)> = None;
    for j in jids {
        let row: Option<(String, String)> = conn
            .query_row("SELECT name, source FROM contacts WHERE jid = ?", [j], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some(r) = row
            && best.as_ref().is_none_or(|b| rank(&r.1) > rank(&b.1))
        {
            best = Some(r);
        }
    }
    Ok(best)
}

/// Writes one person's name to all their rows and names their chats where
/// ReplaceContacts would
fn write_person(conn: &Connection, jids: &[String], phone: &str, name: &str, source: &str) -> Result<usize> {
    let mut n = 0;
    for j in jids {
        n += conn.execute(
            "INSERT INTO contacts (jid, phone, name, source) VALUES (?, ?, ?, ?)
			ON CONFLICT(jid) DO UPDATE SET phone = excluded.phone, name = excluded.name, source = excluded.source",
            params![j, phone, name, source],
        )?;
        conn.execute(&format!("{RENAME_CHATS} {RENAME_WHERE} AND jid = ?"), [j])?;
    }
    Ok(n)
}

/// A person's name, one at a time (Go rebuilds the whole table instead, with
/// the same result): a name never replaces a better one, and the phone-number
/// and private-ID rows of one person share the best name of either.
fn save_contact(conn: &Connection, jid: &str, phone: &str, name: &str, source: NameSource) -> Result<usize> {
    if name.is_empty() {
        return Ok(0);
    }
    let (lid, phone) = if jid.ends_with("@lid") {
        let mut phone = phone.to_string();
        if phone.is_empty() {
            let saved: Option<Option<String>> =
                conn.query_row("SELECT phone FROM contacts WHERE jid = ?", [jid], |r| r.get(0)).optional()?;
            phone = saved.flatten().unwrap_or_default();
        }
        (Some(user_of(jid)), phone)
    } else if jid.ends_with("@s.whatsapp.net") {
        (None, user_of(jid).to_string())
    } else {
        return Ok(0);
    };
    let jids = person_jids(conn, lid, &phone)?;
    let (name, source) = match best_saved(conn, &jids)? {
        Some(b) if rank(&b.1) > rank(source.as_str()) => b,
        _ => (name.to_string(), source.as_str().to_string()),
    };
    write_person(conn, &jids, &phone, &name, &source)
}

/// A private ID and the phone number it belongs to: both rows get the best
/// name either has. Without any name there is no row to keep the link in.
fn link_lid_phone(conn: &Connection, lid: &str, phone: &str) -> Result<usize> {
    let lid = lid.strip_suffix("@lid").unwrap_or(lid);
    let phone = phone.strip_suffix("@s.whatsapp.net").unwrap_or(phone);
    if lid.is_empty() || phone.is_empty() {
        return Ok(0);
    }
    let jids = person_jids(conn, Some(lid), phone)?;
    match best_saved(conn, &jids)? {
        Some((name, source)) => write_person(conn, &jids, phone, &name, &source),
        None => Ok(0),
    }
}

// --- Chat settings and receipts (attention.go) ---

/// attention.go `muteValue`: '' not muted, 'forever', or the UTC time it ends
fn mute_value(m: Mute) -> String {
    match m {
        Mute::No => String::new(),
        Mute::Forever => "forever".into(),
        Mute::Until(t) => db_time(t),
    }
}

/// attention.go `SetChatState`: a person's chat may be stored under their phone
/// number or their private ID while WhatsApp names the other, so both are updated.
fn set_chat_state(conn: &Connection, jid: &str, state: ChatState) -> Result<usize> {
    let (column, value): (&str, Box<dyn ToSql>) = match state {
        ChatState::Muted(m) => ("muted_until", Box::new(mute_value(m))),
        ChatState::Archived(a) => ("archived", Box::new(a)),
        ChatState::Pinned(p) => ("pinned", Box::new(p)),
    };
    Ok(conn.execute(
        &format!(
            "UPDATE chats SET {column} = ?
		WHERE jid = ? OR jid IN (
			SELECT b.jid FROM contacts a JOIN contacts b ON b.phone = a.phone
			WHERE a.jid = ? AND a.phone != '')"
        ),
        params![value, jid, jid],
    )?)
}

/// attention.go `ApplyReceipt`: when your messages were delivered, read or
/// played; the first time counts. Reading implies delivery, playing implies
/// reading. Matched by ID: the receipt may name the chat by phone number while
/// the message was saved under the private ID, or the other way round.
fn apply_receipt(conn: &Connection, ids: &[String], kind: ReceiptKind, at: DateTime<Utc>) -> Result<usize> {
    let cols: &[&str] = match kind {
        ReceiptKind::Delivered => &["delivered_at"],
        ReceiptKind::Read => &["delivered_at", "read_at"],
        ReceiptKind::Played => &["delivered_at", "read_at", "played_at"],
    };
    if ids.is_empty() {
        return Ok(0);
    }
    let set: Vec<String> = cols.iter().map(|c| format!("{c} = COALESCE({c}, ?)")).collect();
    let marks = vec!["?"; ids.len()].join(",");
    let t = db_time(at);
    let mut args: Vec<&dyn ToSql> = cols.iter().map(|_| &t as &dyn ToSql).collect();
    args.extend(ids.iter().map(|i| i as &dyn ToSql));
    Ok(conn.execute(
        &format!("UPDATE messages SET {} WHERE is_from_me = 1 AND id IN ({marks})", set.join(", ")),
        args.as_slice(),
    )?)
}

// --- Reading on the phone (phonestate.go) ---

/// phonestate.go `MarkReadUntil`: you read a chat (both of a person's chats)
/// up to a time; it only moves forward
fn mark_read_until(conn: &Connection, chat: &str, until: DateTime<Utc>) -> Result<usize> {
    let t = db_time(until);
    Ok(conn.execute(
        &format!(
            "UPDATE chats SET marked_unread = 0,
		read_until = CASE WHEN read_until IS NULL OR read_until < ? THEN ? ELSE read_until END
		WHERE jid IN {PERSON_CHATS}"
        ),
        params![t, t, chat, chat],
    )?)
}

fn mark_read_messages(conn: &Connection, chat: &str, ids: &[String]) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let marks = vec!["?"; ids.len()].join(",");
    let mut args: Vec<&dyn ToSql> = vec![&chat, &chat];
    args.extend(ids.iter().map(|i| i as &dyn ToSql));
    let newest: String = conn.query_row(
        &format!("SELECT COALESCE(max(timestamp), '') FROM messages WHERE chat_jid IN {PERSON_CHATS} AND id IN ({marks})"),
        args.as_slice(),
        |r| r.get(0),
    )?;
    if newest.is_empty() {
        return Ok(0);
    }
    let until = DateTime::parse_from_str(&newest, "%Y-%m-%d %H:%M:%S%:z")
        .map_err(|e| crate::Error::Invalid(format!("stored time {newest:?}: {e}")))?;
    mark_read_until(conn, chat, until.with_timezone(&Utc))
}

// --- Polls (extras.go) ---

/// extras.go `SavePollOptions`: a poll's option names, in order
fn save_poll_options(conn: &Connection, poll_id: &str, chat: &str, names: &[String]) -> Result<usize> {
    let mut n = 0;
    for (i, name) in names.iter().enumerate() {
        n += conn.execute("INSERT OR IGNORE INTO poll_options VALUES (?, ?, ?, ?)", params![poll_id, chat, i as i64, name])?;
    }
    Ok(n)
}

/// extras.go `pollChat`: the chat a poll was saved under. In a chat with one
/// person a vote can arrive under their private ID while the poll was saved
/// under the phone number, or the other way round.
fn poll_chat(conn: &Connection, poll_id: &str, chat: &str) -> Result<String> {
    let mut stmt = conn.prepare("SELECT DISTINCT chat_jid FROM poll_options WHERE poll_id = ?")?;
    let chats: Vec<String> = stmt.query_map([poll_id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    if chats.iter().any(|c| c == chat) {
        return Ok(chat.to_string());
    }
    if chats.len() == 1 && !is_group(chat) && !is_group(&chats[0]) {
        return Ok(chats[0].clone());
    }
    Ok(chat.to_string())
}

/// extras.go `SavePollVote`: a person's latest vote; no options withdraws it.
/// Saved as a JSON list of option names, written like Go's encoding/json.
fn save_poll_vote(
    conn: &Connection,
    poll_id: &str,
    chat: &str,
    voter: &str,
    options: &[String],
    at: DateTime<Utc>,
) -> Result<usize> {
    let chat = poll_chat(conn, poll_id, chat)?;
    if options.is_empty() {
        return Ok(conn.execute(
            "DELETE FROM poll_votes WHERE poll_id = ? AND chat_jid = ? AND voter = ?",
            params![poll_id, chat, voter],
        )?);
    }
    Ok(conn.execute(
        "INSERT INTO poll_votes VALUES (?, ?, ?, ?, ?)
		ON CONFLICT(poll_id, chat_jid, voter) DO UPDATE SET options = excluded.options, at = excluded.at
		WHERE excluded.at >= poll_votes.at",
        params![poll_id, chat, voter, go_json(options), db_time(at)],
    )?)
}

/// A list of strings as Go's json.Marshal writes it (HTML characters escaped)
fn go_json(items: &[String]) -> String {
    let json = serde_json::to_string(items).unwrap_or_else(|_| "[]".into());
    json.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}
