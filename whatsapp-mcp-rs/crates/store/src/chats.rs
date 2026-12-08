//! Chat and contact reads, as whatsapp.py does them.

use chrono::{DateTime, Local};
use rusqlite::{Connection, Row, ToSql};
use serde::{Deserialize, Serialize};

use crate::sql::{clamp, has_column, has_table, like, nonempty, opt_bool, opt_int, sender_ids, text, truthy};
use crate::time::{local_time, now_db, ser_time};
use crate::{Error, Result, Store};

/// whatsapp.py `Chat`; serializes with the same field names. None means not
/// known yet (the bridge has not read the chat's settings from WhatsApp).
#[derive(Debug, Clone, Default, Serialize)]
pub struct Chat {
    pub jid: String,
    pub name: Option<String>,
    #[serde(serialize_with = "ser_time")]
    pub last_message_time: Option<DateTime<Local>>,
    pub last_message: Option<String>,
    pub last_sender: Option<String>,
    pub last_is_from_me: Option<bool>,
    pub muted: Option<bool>,
    /// "forever" or a local time
    pub muted_until: Option<String>,
    pub archived: Option<bool>,
    pub pinned: Option<bool>,
    /// Messages since you last read it (counted from when tracking began)
    pub unread_count: Option<i64>,
    pub marked_unread: Option<bool>,
    pub disappearing_seconds: Option<i64>,
    pub labels: Option<String>,
}

impl Chat {
    pub fn is_group(&self) -> bool {
        self.jid.ends_with("@g.us")
    }
}

/// whatsapp.py `Contact`
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Contact {
    pub phone_number: String,
    pub name: Option<String>,
    pub jid: String,
}

/// The arguments of `list_chats`, with Python's defaults
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ListChats {
    pub query: Option<String>,
    pub limit: i64,
    pub page: i64,
    /// Accepted like Python's, which always includes the last message
    pub include_last_message: bool,
    /// "last_active" (default) or anything else for by name
    pub sort_by: String,
    pub archived: Option<bool>,
    pub muted: Option<bool>,
    pub groups_only: bool,
    pub people_only: bool,
    pub unread: Option<bool>,
    pub label: Option<String>,
}

impl Default for ListChats {
    fn default() -> Self {
        ListChats {
            query: None,
            limit: 20,
            page: 0,
            include_last_message: true,
            sort_by: "last_active".into(),
            archived: None,
            muted: None,
            groups_only: false,
            people_only: false,
            unread: None,
            label: None,
        }
    }
}

/// The newest message of chat c, one row per chat even when two share a second
const LAST_MESSAGE_JOIN: &str = "
    LEFT JOIN messages m ON m.rowid = (
        SELECT rowid FROM messages WHERE chat_jid = c.jid ORDER BY timestamp DESC, rowid DESC LIMIT 1
    )
";
const CHAT_COLUMNS: &str = "c.jid, c.name, c.last_message_time, m.content, m.sender, m.is_from_me";

/// Messages from them since you last read the chat; before tracking began counts as read
const UNREAD_COUNT: &str = "SELECT count(*) FROM messages u WHERE u.chat_jid = c.jid AND u.is_from_me = 0
    AND u.timestamp > max(COALESCE(c.read_until, ''), (SELECT value FROM meta WHERE key = 'unread_since'))";

/// Muted now: forever, or until a time still ahead. NULL (not read yet) is neither.
const MUTED_NOW: &str = "(c.muted_until = 'forever' OR c.muted_until > ?)";
const NOT_MUTED_NOW: &str = "(c.muted_until = '' OR (c.muted_until != 'forever' AND c.muted_until <= ?))";

/// `_chat_columns`: CHAT_COLUMNS plus mute, archive, pin, unread and labels,
/// where the database has them
fn chat_columns(conn: &Connection, last_message: bool) -> rusqlite::Result<String> {
    let base = if last_message { CHAT_COLUMNS } else { "c.jid, c.name, c.last_message_time, NULL, NULL, NULL" };
    let state = if has_column(conn, "chats", "muted_until")? {
        "c.muted_until, c.archived, c.pinned"
    } else {
        "NULL, NULL, NULL"
    };
    let more = if has_column(conn, "chats", "read_until")? {
        format!(
            "({UNREAD_COUNT}), c.marked_unread, c.disappearing_seconds,
            (SELECT group_concat(l.name, ', ') FROM chat_labels cl JOIN labels l ON l.id = cl.label_id AND l.deleted = 0
             WHERE cl.chat_jid = c.jid)"
        )
    } else {
        "NULL, NULL, NULL, NULL".into()
    };
    Ok(format!("{base}, {state}, {more}"))
}

/// `_chat`
fn chat_from_row(row: &Row) -> rusqlite::Result<Chat> {
    let mut chat = Chat {
        jid: text(row, 0)?.unwrap_or_default(),
        name: text(row, 1)?,
        last_message_time: local_time(text(row, 2)?.as_deref()),
        last_message: text(row, 3)?,
        last_sender: text(row, 4)?,
        last_is_from_me: opt_bool(row, 5)?,
        ..Chat::default()
    };
    if let Some(muted_until) = text(row, 6)? {
        if muted_until == "forever" {
            chat.muted = Some(true);
            chat.muted_until = Some("forever".into());
        } else if !muted_until.is_empty() && muted_until > now_db() {
            chat.muted = Some(true);
            chat.muted_until = Some(match local_time(Some(&muted_until)) {
                Some(t) => t.format("%Y-%m-%d %H:%M").to_string(),
                None => muted_until,
            });
        } else {
            chat.muted = Some(false);
        }
    }
    chat.archived = opt_bool(row, 7)?;
    chat.pinned = opt_bool(row, 8)?;
    if let Some(unread) = opt_int(row, 9)? {
        chat.unread_count = Some(unread);
        chat.marked_unread = Some(truthy(row, 10)?);
        chat.disappearing_seconds = opt_int(row, 11)?;
        chat.labels = text(row, 12)?;
    }
    Ok(chat)
}

fn query_chats(conn: &Connection, sql: &str, args: &[&dyn ToSql]) -> rusqlite::Result<Vec<Chat>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(args, chat_from_row)?;
    rows.collect()
}

fn list_chats(conn: &Connection, f: &ListChats) -> Result<Vec<Chat>> {
    let mut sql = format!("SELECT {} FROM chats c {LAST_MESSAGE_JOIN}", chat_columns(conn, true)?);
    let mut wheres: Vec<String> = Vec::new();
    let mut params: Vec<Box<dyn ToSql>> = Vec::new();

    if (f.archived.is_some() || f.muted.is_some()) && !has_column(conn, "chats", "muted_until")? {
        return Err(Error::Outdated(
            "This bridge does not save muted and archived chats yet: update and restart it".into(),
        ));
    }
    if let Some(a) = f.archived {
        wheres.push("c.archived = ?".into());
        params.push(Box::new(a as i64));
    }
    if let Some(m) = f.muted {
        wheres.push((if m { MUTED_NOW } else { NOT_MUTED_NOW }).into());
        params.push(Box::new(now_db()));
    }
    let label = f.label.as_deref().filter(|l| !l.is_empty());
    if (f.unread.is_some() || label.is_some()) && !has_column(conn, "chats", "read_until")? {
        return Err(Error::Outdated(
            "This bridge does not save unread chats and labels yet: update and restart it".into(),
        ));
    }
    if let Some(u) = f.unread {
        wheres.push(format!("{}(c.marked_unread = 1 OR ({UNREAD_COUNT}) > 0)", if u { "" } else { "NOT " }));
    }
    if let Some(l) = label {
        wheres.push(
            "EXISTS (SELECT 1 FROM chat_labels cl JOIN labels l ON l.id = cl.label_id
                WHERE cl.chat_jid = c.jid AND l.deleted = 0 AND LOWER(l.name) = LOWER(?))"
                .into(),
        );
        params.push(Box::new(l.to_string()));
    }
    if f.groups_only {
        wheres.push("c.jid LIKE '%@g.us'".into());
    }
    if f.people_only {
        wheres.push("c.jid NOT LIKE '%@g.us'".into());
    }
    if let Some(q) = f.query.as_deref().filter(|q| !q.is_empty()) {
        wheres.push("(LOWER(c.name) LIKE LOWER(?) ESCAPE '\\' OR c.jid LIKE ? ESCAPE '\\')".into());
        params.push(Box::new(format!("%{}%", like(q))));
        params.push(Box::new(format!("%{}%", like(q))));
    }
    if !wheres.is_empty() {
        sql += &format!(" WHERE {}", wheres.join(" AND "));
    }
    let order_by = if f.sort_by == "last_active" { "c.last_message_time DESC" } else { "c.name" };
    sql += &format!(" ORDER BY {order_by}");
    let (limit, page) = clamp(f.limit, f.page);
    sql += " LIMIT ? OFFSET ?";
    params.push(Box::new(limit));
    params.push(Box::new(page * limit));
    let args: Vec<&dyn ToSql> = params.iter().map(|b| b.as_ref()).collect();
    Ok(query_chats(conn, &sql, &args)?)
}

fn search_contacts(conn: &Connection, query: &str) -> Result<Vec<Contact>> {
    let pattern = format!("%{}%", like(query));
    let matches = "(LOWER(c.name) LIKE LOWER(?) ESCAPE '\\' OR LOWER(c.jid) LIKE LOWER(?) ESCAPE '\\')";
    let (sql, n) = if has_table(conn, "contacts")? {
        // Chats, plus people known only from groups; real names before ~profile names
        (
            format!(
                "SELECT jid, name, phone FROM (
                SELECT c.jid, c.name, k.phone FROM chats c LEFT JOIN contacts k ON k.jid = c.jid
                WHERE ({matches} OR k.phone LIKE ? ESCAPE '\\') AND c.jid NOT LIKE '%@g.us'
                UNION ALL
                SELECT c.jid, CASE c.source WHEN 'push' THEN '~' || c.name ELSE c.name END, c.phone
                FROM contacts c
                WHERE ({matches} OR c.phone LIKE ? ESCAPE '\\') AND c.jid NOT IN (SELECT jid FROM chats))
                ORDER BY name LIKE '~%', name, jid
                LIMIT 50"
            ),
            6,
        )
    } else {
        (
            format!(
                "SELECT c.jid, c.name, NULL FROM chats c
                WHERE {matches} AND c.jid NOT LIKE '%@g.us'
                ORDER BY c.name, c.jid
                LIMIT 50"
            ),
            2,
        )
    };
    let args: Vec<&dyn ToSql> = (0..n).map(|_| &pattern as &dyn ToSql).collect();
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(args.as_slice(), |r| {
        let jid = text(r, 0)?.unwrap_or_default();
        let phone = text(r, 2)?;
        Ok(Contact {
            phone_number: nonempty(&phone).map(str::to_string).unwrap_or_else(|| jid.split('@').next().unwrap_or("").into()),
            name: text(r, 1)?,
            jid,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn get_contact_chats(conn: &Connection, jid: &str, limit: i64, page: i64) -> Result<Vec<Chat>> {
    let (limit, page) = clamp(limit, page);
    let (user, full) = sender_ids(jid);
    let sql = format!(
        "SELECT {} FROM chats c {LAST_MESSAGE_JOIN} \
         WHERE c.jid = ? OR c.jid IN (SELECT chat_jid FROM messages WHERE sender IN (?, ?)) \
         ORDER BY c.last_message_time DESC LIMIT ? OFFSET ?",
        chat_columns(conn, true)?
    );
    Ok(query_chats(conn, &sql, &[&jid, &user, &full, &limit, &(page * limit)])?)
}

fn get_chat(conn: &Connection, chat_jid: &str, include_last_message: bool) -> Result<Option<Chat>> {
    let sql = if include_last_message {
        format!("SELECT {} FROM chats c {LAST_MESSAGE_JOIN} WHERE c.jid = ?", chat_columns(conn, true)?)
    } else {
        format!("SELECT {} FROM chats c WHERE c.jid = ?", chat_columns(conn, false)?)
    };
    Ok(query_chats(conn, &sql, &[&chat_jid])?.into_iter().next())
}

fn get_direct_chat_by_contact(conn: &Connection, phone: &str) -> Result<Option<Chat>> {
    let pattern = format!("{}@%", like(phone.trim_start_matches('+').trim()));
    let sql = format!(
        "SELECT {} FROM chats c {LAST_MESSAGE_JOIN} \
         WHERE c.jid LIKE ? ESCAPE '\\' AND c.jid NOT LIKE '%@g.us' ORDER BY c.last_message_time DESC LIMIT 1",
        chat_columns(conn, true)?
    );
    Ok(query_chats(conn, &sql, &[&pattern])?.into_iter().next())
}

impl Store {
    /// `list_chats`. Err(Outdated) when a filter needs columns an older bridge did not write.
    pub fn list_chats(&self, f: &ListChats) -> Result<Vec<Chat>> {
        list_chats(&self.conn(), f)
    }

    /// `search_contacts`: chats with people, and people known only from groups
    pub fn search_contacts(&self, query: &str) -> Result<Vec<Contact>> {
        search_contacts(&self.conn(), query)
    }

    /// `get_contact_chats`: the person's chat and the groups they wrote in, newest first
    pub fn get_contact_chats(&self, jid: &str, limit: i64, page: i64) -> Result<Vec<Chat>> {
        get_contact_chats(&self.conn(), jid, limit, page)
    }

    /// `get_chat`
    pub fn get_chat(&self, chat_jid: &str, include_last_message: bool) -> Result<Option<Chat>> {
        get_chat(&self.conn(), chat_jid, include_last_message)
    }

    /// `get_direct_chat_by_contact`: the newest chat with this exact number
    pub fn get_direct_chat_by_contact(&self, sender_phone_number: &str) -> Result<Option<Chat>> {
        get_direct_chat_by_contact(&self.conn(), sender_phone_number)
    }
}
