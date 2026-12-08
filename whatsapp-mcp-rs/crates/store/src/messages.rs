//! Message reads and their text, as whatsapp.py writes it.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Local};
use rusqlite::{Connection, Row, ToSql, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::schema::ATTENTION_WHERE;
use crate::sql::{
    clamp, columns, has_column, has_table, int, like, nonempty, one_line, sender_ids, text, truthy,
};
use crate::time::{local_time, ser_time, to_db_time};
use crate::{Error, Result, Store};

/// whatsapp.py `Message`; serializes with the same field names
#[derive(Debug, Clone, Default, Serialize)]
pub struct Message {
    #[serde(serialize_with = "ser_time")]
    pub timestamp: Option<DateTime<Local>>,
    pub sender: Option<String>,
    pub content: Option<String>,
    pub is_from_me: bool,
    pub chat_jid: String,
    pub id: String,
    pub chat_name: Option<String>,
    pub media_type: Option<String>,
    pub is_edited: bool,
    pub is_deleted: bool,
    /// Your messages: when they were delivered, read and played (None: no receipt yet)
    #[serde(serialize_with = "ser_time")]
    pub delivered_at: Option<DateTime<Local>>,
    #[serde(serialize_with = "ser_time")]
    pub read_at: Option<DateTime<Local>>,
    #[serde(serialize_with = "ser_time")]
    pub played_at: Option<DateTime<Local>>,
    /// Their messages: tags you, tags without names (likely everyone), replies to you
    pub mentions_me: bool,
    pub non_jid_mentions: i64,
    pub quotes_me: bool,
    pub filename: Option<String>,
    /// Voice notes, audio and video; 0 when not known
    pub media_seconds: i64,
    pub is_voice_note: bool,
    pub starred: bool,
    pub forwarded_score: i64,
    pub view_once: bool,
    pub undecryptable: Option<String>,
    /// Filled by the message lists
    pub reactions: Option<String>,
    pub votes: Option<String>,
    /// The time as stored, and the row's place, to find what is before and after
    #[serde(skip)]
    pub(crate) stored_time: Option<String>,
    #[serde(skip)]
    pub(crate) rowid: i64,
}

/// whatsapp.py `MessageContext`
#[derive(Debug, Clone, Serialize)]
pub struct MessageContext {
    pub message: Message,
    pub before: Vec<Message>,
    pub after: Vec<Message>,
}

/// The arguments of `list_messages`, with Python's defaults
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ListMessages {
    pub after: Option<String>,
    pub before: Option<String>,
    pub sender_phone_number: Option<String>,
    pub chat_jid: Option<String>,
    pub query: Option<String>,
    pub limit: i64,
    pub page: i64,
    pub include_context: bool,
    pub context_before: i64,
    pub context_after: i64,
    pub starred: bool,
}

impl Default for ListMessages {
    fn default() -> Self {
        ListMessages {
            after: None,
            before: None,
            sender_phone_number: None,
            chat_jid: None,
            query: None,
            limit: 20,
            page: 0,
            include_context: false,
            context_before: 1,
            context_after: 1,
            starred: false,
        }
    }
}

const MEDIA_HINT: &str = "(Attachments: download_media(message_id, chat_jid) saves one as a local file to look at; \
transcribe_media(message_id, chat_jid) writes down what a voice note, audio or video says.)\n";

/// `_message_columns`: the columns every message query reads, from messages m
/// joined to chats c. Older databases lack some; they read as empty.
pub(crate) fn message_columns(conn: &Connection) -> rusqlite::Result<String> {
    let have: HashSet<String> = columns(conn, "messages")?.into_iter().collect();
    let flags = if have.contains("is_edited") && have.contains("is_deleted") {
        "m.is_edited, m.is_deleted"
    } else {
        "0, 0"
    };
    let attention = if have.contains("read_at") {
        "m.delivered_at, m.read_at, m.played_at, m.mentions_me, m.non_jid_mentions, m.quotes_me"
    } else {
        "NULL, NULL, NULL, 0, 0, 0"
    };
    let length = if have.contains("media_seconds") { "m.media_seconds, m.is_voice_note" } else { "0, 0" };
    let filename = if have.contains("filename") { "m.filename" } else { "NULL" };
    let more = if have.contains("starred") {
        "m.starred, m.forwarded_score, m.view_once, m.undecryptable"
    } else {
        "0, 0, 0, NULL"
    };
    Ok(format!(
        "m.timestamp, m.sender, c.name, m.content, m.is_from_me, c.jid, m.id, m.media_type, {flags}, m.rowid, \
         {attention}, {filename}, {length}, {more}"
    ))
}

/// `_message`
pub(crate) fn message_from_row(row: &Row) -> rusqlite::Result<Message> {
    let stored_time = text(row, 0)?;
    Ok(Message {
        timestamp: local_time(stored_time.as_deref()),
        sender: text(row, 1)?,
        chat_name: text(row, 2)?,
        content: text(row, 3)?,
        is_from_me: truthy(row, 4)?,
        chat_jid: text(row, 5)?.unwrap_or_default(),
        id: text(row, 6)?.unwrap_or_default(),
        media_type: text(row, 7)?,
        is_edited: truthy(row, 8)?,
        is_deleted: truthy(row, 9)?,
        rowid: int(row, 10)?,
        delivered_at: local_time(text(row, 11)?.as_deref()),
        read_at: local_time(text(row, 12)?.as_deref()),
        played_at: local_time(text(row, 13)?.as_deref()),
        mentions_me: truthy(row, 14)?,
        non_jid_mentions: int(row, 15)?,
        quotes_me: truthy(row, 16)?,
        filename: text(row, 17)?,
        media_seconds: int(row, 18)?,
        is_voice_note: truthy(row, 19)?,
        starred: truthy(row, 20)?,
        forwarded_score: int(row, 21)?,
        view_once: truthy(row, 22)?,
        undecryptable: text(row, 23)?,
        reactions: None,
        votes: None,
        stored_time,
    })
}

pub(crate) fn query_messages(conn: &Connection, sql: &str, args: &[&dyn ToSql]) -> rusqlite::Result<Vec<Message>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(args, message_from_row)?;
    rows.collect()
}

// --- Names ---

/// `_contact_label`: the sender's name from the address book, WhatsApp
/// Business or their own profile, with the phone number so two people with the
/// same name stay apart. Profile names anyone can choose start with ~.
fn contact_label(conn: &Connection, sender: &str) -> rusqlite::Result<Option<String>> {
    let user = sender.split('@').next().unwrap_or("");
    // Senders are stored as a bare number, which may be a phone number or a private ID
    let jids: Vec<String> =
        if sender.contains('@') { vec![sender.into()] } else { vec![format!("{user}@lid"), format!("{user}@s.whatsapp.net")] };
    let marks = vec!["?"; jids.len()].join(",");
    let mut stmt = conn.prepare(&format!("SELECT phone, name, source FROM contacts WHERE jid IN ({marks})"))?;
    let mut people: Vec<(Option<String>, Option<String>, Option<String>)> = Vec::new();
    let rows = stmt.query_map(params_from_iter(&jids), |r| Ok((text(r, 0)?, text(r, 1)?, text(r, 2)?)))?;
    for p in rows {
        let p = p?;
        if !people.contains(&p) {
            people.push(p);
        }
    }
    Ok(match people.len() {
        0 => None,
        // The number means different people as a phone number and as a private ID
        1 => {
            let (phone, name, source) = &people[0];
            let tilde = if source.as_deref() == Some("push") { "~" } else { "" };
            let shown = nonempty(phone).unwrap_or(user);
            Some(format!("{tilde}{} ({shown})", name.as_deref().unwrap_or("None")))
        }
        _ => Some(user.to_string()),
    })
}

/// `get_sender_name`: a contact's label, else the name of their chat, else what was given
pub(crate) fn sender_name(conn: &Connection, sender: &str) -> String {
    sender_name_from_db(conn, sender).unwrap_or_else(|_| sender.to_string())
}

fn sender_name_from_db(conn: &Connection, sender: &str) -> rusqlite::Result<String> {
    if has_table(conn, "contacts")?
        && let Some(label) = contact_label(conn, sender)?
    {
        return Ok(label);
    }
    let one = |sql: &str, arg: &str| -> rusqlite::Result<Option<Option<String>>> {
        let mut stmt = conn.prepare(sql)?;
        let mut rows = stmt.query([arg])?;
        match rows.next()? {
            Some(r) => Ok(Some(text(r, 0)?)),
            None => Ok(None),
        }
    };
    let mut result = one("\n            SELECT name\n            FROM chats\n            WHERE jid = ?\n            LIMIT 1\n        ", sender)?;
    if result.is_none() {
        let phone_part = sender.split('@').next().unwrap_or("");
        result = one(
            "\n                SELECT name\n                FROM chats\n                WHERE jid LIKE ? ESCAPE '\\' AND jid NOT LIKE '%@g.us'\n                LIMIT 1\n            ",
            &format!("{}@%", like(phone_part)),
        )?;
    }
    Ok(match result.flatten() {
        Some(name) if !name.is_empty() => name,
        _ => sender.to_string(),
    })
}

// --- Text ---

/// `_media_label`: what the attachment is, so the agent can decide whether to
/// open or transcribe it
fn media_label(m: &Message) -> String {
    let mut kind = if m.is_voice_note { "voice note".to_string() } else { m.media_type.clone().unwrap_or_default() };
    if m.media_seconds != 0 {
        kind += &format!(" {}:{:02}", m.media_seconds.div_euclid(60), m.media_seconds.rem_euclid(60));
    }
    if m.media_type.as_deref() == Some("document")
        && let Some(f) = nonempty(&m.filename)
    {
        kind += &format!(" \"{}\"", one_line(Some(f)));
    }
    kind
}

/// `_marks`: receipts on your messages; tags and replies on theirs
fn marks(m: &Message) -> String {
    let mut marks: Vec<String> = Vec::new();
    if m.is_from_me {
        for (word, when) in [("played", m.played_at), ("read", m.read_at), ("delivered", m.delivered_at)] {
            if let Some(w) = when {
                marks.push(format!("{word} {}", w.format("%Y-%m-%d %H:%M")));
                break;
            }
        }
    } else {
        if m.mentions_me {
            marks.push("tagged you".into());
        }
        if m.non_jid_mentions != 0 {
            marks.push("tag without names, likely everyone".into());
        }
        if m.quotes_me {
            marks.push("replied to you".into());
        }
    }
    if m.forwarded_score >= 5 {
        marks.push("forwarded many times".into());
    } else if m.forwarded_score != 0 {
        marks.push("forwarded".into());
    }
    if m.view_once {
        marks.push("view once".into());
    }
    if m.starred {
        marks.push("starred".into());
    }
    if let Some(r) = nonempty(&m.reactions) {
        marks.push(format!("reactions: {r}"));
    }
    if let Some(v) = nonempty(&m.votes) {
        marks.push(format!("votes: {v}"));
    }
    if marks.is_empty() { String::new() } else { format!(" [{}]", marks.join("; ")) }
}

/// `format_message`: one transcript line
pub(crate) fn format_message(conn: &Connection, m: &Message, show_chat_info: bool) -> String {
    let when = match m.timestamp {
        Some(t) => t.format("%Y-%m-%d %H:%M:%S").to_string(),
        None => "unknown time".into(),
    };
    let mut out = match nonempty(&m.chat_name) {
        Some(name) if show_chat_info => format!("[{when}] Chat: {} ", one_line(Some(name))),
        _ => format!("[{when}] "),
    };
    // Every message shows its ID, so it can be passed to get_message_context or download_media
    let prefix = if nonempty(&m.media_type).is_some() {
        format!("[{} - Message ID: {} - Chat JID: {}] ", media_label(m), m.id, m.chat_jid)
    } else {
        format!("[Message ID: {}] ", m.id)
    };
    let mut body = if m.is_deleted {
        "(deleted)".to_string()
    } else if let Some(u) = nonempty(&m.undecryptable) {
        format!("(this computer did not get this message: {u}; it may be readable on the phone)")
    } else {
        let mut b = one_line(m.content.as_deref());
        if m.is_edited {
            b += " (edited)";
        }
        b
    };
    body += &marks(m);
    let sender = if m.is_from_me {
        "Me".to_string()
    } else {
        match &m.sender {
            Some(s) => sender_name(conn, s),
            // Python fails on a missing sender and leaves the line unfinished
            None => return out,
        }
    };
    out += &format!("From: {}: {prefix}{body}\n", one_line(Some(&sender)));
    out
}

/// `_attach_extras`: reactions and poll votes for these messages, as short summaries
fn attach_extras(conn: &Connection, messages: &mut [Message]) -> Result<()> {
    if messages.is_empty() || !has_table(conn, "reactions")? {
        return Ok(());
    }
    let keys: Vec<(String, String)> = messages.iter().map(|m| (m.id.clone(), m.chat_jid.clone())).collect();
    let mut where_ = vec!["(message_id = ? AND chat_jid = ?)"; keys.len()].join(" OR ");
    let flat: Vec<&String> = keys.iter().flat_map(|(a, b)| [a, b]).collect();

    let mut by_msg: HashMap<(String, String), Vec<String>> = HashMap::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT message_id, chat_jid, emoji, count(*) FROM reactions WHERE {where_} GROUP BY 1, 2, 3 ORDER BY 4 DESC"
        ))?;
        let mut rows = stmt.query(params_from_iter(&flat))?;
        while let Some(r) = rows.next()? {
            let key = (text(r, 0)?.unwrap_or_default(), text(r, 1)?.unwrap_or_default());
            let entry = format!("{} {}", text(r, 2)?.unwrap_or_else(|| "None".into()), int(r, 3)?);
            by_msg.entry(key).or_default().push(entry);
        }
    }

    // Each poll's tally keeps the order names first appear in; ties stay in that order
    let mut votes: HashMap<(String, String), Vec<(String, i64)>> = HashMap::new();
    where_ = where_.replace("message_id", "poll_id");
    {
        let mut stmt = conn.prepare(&format!("SELECT poll_id, chat_jid, options FROM poll_votes WHERE {where_}"))?;
        let mut rows = stmt.query(params_from_iter(&flat))?;
        while let Some(r) = rows.next()? {
            let key = (text(r, 0)?.unwrap_or_default(), text(r, 1)?.unwrap_or_default());
            let tally = votes.entry(key).or_default();
            for name in vote_names(text(r, 2)?.as_deref())? {
                match tally.iter_mut().find(|(n, _)| *n == name) {
                    Some((_, c)) => *c += 1,
                    None => tally.push((name, 1)),
                }
            }
        }
    }

    for m in messages.iter_mut() {
        let key = (m.id.clone(), m.chat_jid.clone());
        if let Some(r) = by_msg.get(&key) {
            m.reactions = Some(r.join(", "));
        }
        if let Some(t) = votes.get(&key) {
            let mut t = t.clone();
            t.sort_by_key(|(_, c)| -c);
            m.votes = Some(t.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", "));
        }
    }
    Ok(())
}

/// The option names of a saved vote (a JSON list)
pub(crate) fn vote_names(json: Option<&str>) -> Result<Vec<String>> {
    let json = json.unwrap_or("null");
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| Error::Invalid(format!("a saved poll vote is not JSON: {e}")))?;
    let items = value.as_array().ok_or_else(|| Error::Invalid("a saved poll vote is not a list".into()))?;
    Ok(items
        .iter()
        .map(|v| match v {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .collect())
}

/// `format_messages_list`
pub(crate) fn format_messages_list(conn: &Connection, messages: &mut [Message], show_chat_info: bool) -> Result<String> {
    if messages.is_empty() {
        return Ok("No messages to display.".into());
    }
    for chunk in messages.chunks_mut(400) {
        // SQLite allows 999 bound values
        attach_extras(conn, chunk)?;
    }
    let mut out = String::new();
    for m in messages.iter() {
        out += &format_message(conn, m, show_chat_info);
    }
    if messages.iter().any(|m| nonempty(&m.media_type).is_some() && !m.is_deleted) {
        out += MEDIA_HINT;
    }
    Ok(out)
}

// --- Reads ---

fn list_messages(conn: &Connection, f: &ListMessages) -> Result<String> {
    let (limit, page) = clamp(f.limit, f.page);
    let context_before = f.context_before.clamp(0, 20);
    let context_after = f.context_after.clamp(0, 20);
    let mut sql = format!("SELECT {} FROM messages m JOIN chats c ON m.chat_jid = c.jid", message_columns(conn)?);
    let mut wheres: Vec<&str> = Vec::new();
    let mut params: Vec<Box<dyn ToSql>> = Vec::new();

    // Times are stored as UTC text, so compare with UTC text
    if let Some(after) = f.after.as_deref().filter(|s| !s.is_empty()) {
        wheres.push("m.timestamp > ?");
        params.push(Box::new(to_db_time(after, "after")?));
    }
    if let Some(before) = f.before.as_deref().filter(|s| !s.is_empty()) {
        wheres.push("m.timestamp < ?");
        params.push(Box::new(to_db_time(before, "before")?));
    }
    if let Some(sender) = f.sender_phone_number.as_deref().filter(|s| !s.is_empty()) {
        wheres.push("m.sender IN (?, ?)");
        let (user, jid) = sender_ids(sender);
        params.push(Box::new(user));
        params.push(Box::new(jid));
    }
    if let Some(chat) = f.chat_jid.as_deref().filter(|s| !s.is_empty()) {
        wheres.push("m.chat_jid = ?");
        params.push(Box::new(chat.to_string()));
    }
    if let Some(q) = f.query.as_deref().filter(|s| !s.is_empty()) {
        wheres.push("LOWER(m.content) LIKE LOWER(?) ESCAPE '\\'");
        params.push(Box::new(format!("%{}%", like(q))));
    }
    if f.starred {
        wheres.push("m.starred = 1");
    }
    if !wheres.is_empty() {
        sql += &format!(" WHERE {}", wheres.join(" AND "));
    }
    sql += " ORDER BY m.timestamp DESC, m.rowid DESC LIMIT ? OFFSET ?";
    params.push(Box::new(limit));
    params.push(Box::new(page * limit));
    let args: Vec<&dyn ToSql> = params.iter().map(|b| b.as_ref()).collect();
    let result = query_messages(conn, &sql, &args)?;

    if !(f.include_context && !result.is_empty()) {
        let mut result = result;
        return format_messages_list(conn, &mut result, true);
    }
    // Each message once, even when two matches are close together
    let mut with_context: Vec<Message> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for msg in &result {
        let ctx = get_message_context(conn, &msg.id, context_before, context_after, Some(&msg.chat_jid))?;
        for m in ctx.before.into_iter().chain([ctx.message]).chain(ctx.after) {
            if seen.insert((m.chat_jid.clone(), m.id.clone())) {
                with_context.push(m);
            }
        }
    }
    format_messages_list(conn, &mut with_context, true)
}

fn get_message_context(
    conn: &Connection,
    message_id: &str,
    before: i64,
    after: i64,
    chat_jid: Option<&str>,
) -> Result<MessageContext> {
    let before = before.clamp(0, 50);
    let after = after.clamp(0, 50);
    let columns = message_columns(conn)?;
    let rows = query_messages(
        conn,
        &format!(
            "SELECT {columns} FROM messages m JOIN chats c ON m.chat_jid = c.jid \
             WHERE m.id = ? AND (? IS NULL OR m.chat_jid = ?) LIMIT 2"
        ),
        &[&message_id, &chat_jid, &chat_jid],
    )?;
    let target = match rows.len() {
        0 => return Err(Error::Invalid(format!("Message with ID {message_id} not found"))),
        // A sender chooses its message IDs, so one ID can exist in two chats
        2.. => {
            return Err(Error::Invalid(format!("Message ID {message_id} is in more than one chat; pass chat_jid")));
        }
        _ => rows.into_iter().next().unwrap(),
    };
    let (chat, stored, rowid) = (&target.chat_jid, &target.stored_time, target.rowid);
    // Two messages in the same second are told apart by the order they were saved
    let mut before_messages = query_messages(
        conn,
        &format!(
            "SELECT {columns} FROM messages m JOIN chats c ON m.chat_jid = c.jid \
             WHERE m.chat_jid = ? AND (m.timestamp < ? OR (m.timestamp = ? AND m.rowid < ?)) \
             ORDER BY m.timestamp DESC, m.rowid DESC LIMIT ?"
        ),
        &[chat, stored, stored, &rowid, &before],
    )?;
    before_messages.reverse();
    let after_messages = query_messages(
        conn,
        &format!(
            "SELECT {columns} FROM messages m JOIN chats c ON m.chat_jid = c.jid \
             WHERE m.chat_jid = ? AND (m.timestamp > ? OR (m.timestamp = ? AND m.rowid > ?)) \
             ORDER BY m.timestamp ASC, m.rowid ASC LIMIT ?"
        ),
        &[chat, stored, stored, &rowid, &after],
    )?;
    Ok(MessageContext { message: target, before: before_messages, after: after_messages })
}

fn list_mentions(conn: &Connection, after: Option<&str>, include_replies: bool, limit: i64, page: i64) -> Result<String> {
    let (limit, page) = clamp(limit, page);
    if !has_column(conn, "messages", "mentions_me")? {
        return Ok("This bridge does not save tags and replies yet: update and restart it.".into());
    }
    let since: Option<Option<String>> = {
        let mut stmt = conn.prepare("SELECT value FROM meta WHERE key = 'attention_since'")?;
        let mut rows = stmt.query([])?;
        match rows.next()? {
            Some(r) => Some(text(r, 0)?),
            None => None,
        }
    };
    let mut where_ =
        if include_replies { format!("({ATTENTION_WHERE})") } else { "(m.mentions_me = 1 OR m.non_jid_mentions > 0)".into() };
    let mut params: Vec<Box<dyn ToSql>> = Vec::new();
    if let Some(a) = after.filter(|s| !s.is_empty()) {
        where_ += " AND m.timestamp > ?";
        params.push(Box::new(to_db_time(a, "after")?));
    }
    params.push(Box::new(limit));
    params.push(Box::new(page * limit));
    let args: Vec<&dyn ToSql> = params.iter().map(|b| b.as_ref()).collect();
    let sql = format!(
        "SELECT {} FROM messages m JOIN chats c ON m.chat_jid = c.jid \
         WHERE m.is_from_me = 0 AND {where_} ORDER BY m.timestamp DESC, m.rowid DESC LIMIT ? OFFSET ?",
        message_columns(conn)?
    );
    let mut messages = query_messages(conn, &sql, &args)?;
    let note = match since {
        Some(s) => format!(
            "(Tags and replies are known for messages saved since {}.)\n",
            local_time(s.as_deref()).map(|t| t.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_else(|| "None".into())
        ),
        None => String::new(),
    };
    Ok(note + &format_messages_list(conn, &mut messages, true)?)
}

/// `_person_chats`: a chat, plus the person's other chat (their phone number
/// and private ID can be two chats)
pub(crate) fn person_chats(conn: &Connection, chat_jid: &str) -> Result<Vec<String>> {
    let mut jids: Vec<String> = vec![chat_jid.to_string()];
    if !chat_jid.ends_with("@g.us") && has_table(conn, "contacts")? {
        let mut stmt = conn.prepare(
            "SELECT b.jid FROM contacts a JOIN contacts b ON b.phone = a.phone WHERE a.jid = ? AND a.phone != ''",
        )?;
        for j in stmt.query_map([chat_jid], |r| text(r, 0))? {
            if let Some(j) = j?
                && !jids.contains(&j)
            {
                jids.push(j);
            }
        }
    }
    jids.sort();
    Ok(jids)
}

fn reply_status(conn: &Connection, chat_jid: &str, since: Option<&str>) -> Result<(Vec<Message>, Option<Message>)> {
    let chats = person_chats(conn, chat_jid)?;
    let marks = vec!["?"; chats.len()].join(",");
    let columns = message_columns(conn)?;
    let chat_args: Vec<&dyn ToSql> = chats.iter().map(|c| c as &dyn ToSql).collect();
    let mine = query_messages(
        conn,
        &format!(
            "SELECT {columns} FROM messages m JOIN chats c ON m.chat_jid = c.jid \
             WHERE m.chat_jid IN ({marks}) AND m.is_from_me = 1 ORDER BY m.timestamp DESC, m.rowid DESC LIMIT 1"
        ),
        &chat_args,
    )?
    .into_iter()
    .next();
    let start = match &mine {
        Some(m) => m.stored_time.clone(),
        None => since.map(str::to_string),
    };
    let Some(start) = start else {
        return Ok((Vec::new(), None));
    };
    let mut args = chat_args.clone();
    args.push(&start);
    let replies = query_messages(
        conn,
        &format!(
            "SELECT {columns} FROM messages m JOIN chats c ON m.chat_jid = c.jid \
             WHERE m.chat_jid IN ({marks}) AND m.is_from_me = 0 AND m.timestamp > ? ORDER BY m.timestamp, m.rowid LIMIT 20"
        ),
        &args,
    )?;
    Ok((replies, mine))
}

fn get_last_interaction(conn: &Connection, jid: &str) -> Result<Option<String>> {
    let (user, full) = sender_ids(jid);
    let rows = query_messages(
        conn,
        &format!(
            "SELECT {} FROM messages m JOIN chats c ON m.chat_jid = c.jid \
             WHERE m.sender IN (?, ?) OR c.jid = ? ORDER BY m.timestamp DESC, m.rowid DESC LIMIT 1",
            message_columns(conn)?
        ),
        &[&user, &full, &jid],
    )?;
    Ok(rows.first().map(|m| format_message(conn, m, true)))
}

impl Store {
    /// `list_messages`: matching messages, newest first, as transcript text
    pub fn list_messages(&self, f: &ListMessages) -> Result<String> {
        list_messages(&self.conn(), f)
    }

    /// `get_message_context`: a message with the ones before and after it.
    /// Err(Invalid) when it is not found, or its ID is in two chats and no chat was given.
    pub fn get_message_context(
        &self,
        message_id: &str,
        before: i64,
        after: i64,
        chat_jid: Option<&str>,
    ) -> Result<MessageContext> {
        get_message_context(&self.conn(), message_id, before, after, chat_jid)
    }

    /// `get_last_interaction`: the newest message from or with this person, as text
    pub fn get_last_interaction(&self, jid: &str) -> Result<Option<String>> {
        get_last_interaction(&self.conn(), jid)
    }

    /// `list_mentions`: messages that tag you or reply to you, newest first
    pub fn list_mentions(&self, after: Option<&str>, include_replies: bool, limit: i64, page: i64) -> Result<String> {
        list_mentions(&self.conn(), after, include_replies, limit, page)
    }

    /// `person_chats`: the chat and the person's other chat, sorted
    pub fn person_chats(&self, chat_jid: &str) -> Result<Vec<String>> {
        person_chats(&self.conn(), chat_jid)
    }

    /// `reply_status`: messages they sent after your last message in the chat
    /// (or after `since`, a database time, if you have not written), and your last message
    pub fn reply_status(&self, chat_jid: &str, since: Option<&str>) -> Result<(Vec<Message>, Option<Message>)> {
        reply_status(&self.conn(), chat_jid, since)
    }

    /// `describe_wait`: what wait_for_reply says
    pub fn describe_wait(&self, chat_jid: &str, replies: &[Message], mine: Option<&Message>, waited: f64) -> Result<String> {
        let conn = self.conn();
        if !replies.is_empty() {
            let mut replies = replies.to_vec();
            return Ok(format!("They answered:\n{}", format_messages_list(&conn, &mut replies, true)?));
        }
        let mut out = format!(
            "No answer yet in {chat_jid} after waiting {} seconds. Call wait_for_reply again to keep waiting.\n",
            waited.trunc() as i64
        );
        if let Some(m) = mine {
            out += "Your last message: ";
            out += &format_message(&conn, m, false);
            if m.read_at.is_none() && m.delivered_at.is_none() {
                out += "No delivery or read receipt yet (they may have read receipts turned off).\n";
            }
        }
        Ok(out)
    }

    /// `get_sender_name`
    /// The phone number saved for a private ID (LID) user part, if known
    pub fn phone_of_lid(&self, lid_user: &str) -> Option<String> {
        self.conn()
            .query_row(
                "SELECT phone FROM contacts WHERE jid = ? AND phone != '' LIMIT 1",
                [format!("{lid_user}@lid")],
                |r| r.get(0),
            )
            .ok()
    }

    pub fn get_sender_name(&self, sender: &str) -> String {
        sender_name(&self.conn(), sender)
    }

    /// `format_message`, for one message read earlier
    pub fn format_message(&self, message: &Message, show_chat_info: bool) -> String {
        format_message(&self.conn(), message, show_chat_info)
    }

    /// `format_messages_list`, with reactions and votes
    pub fn format_messages_list(&self, messages: &[Message], show_chat_info: bool) -> Result<String> {
        let mut messages = messages.to_vec();
        format_messages_list(&self.conn(), &mut messages, show_chat_info)
    }
}
