//! Calls, polls, group changes and attachments, as whatsapp.py reads them.

use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;

use crate::messages::{sender_name, vote_names};
use crate::sql::{clamp, has_table, nonempty, one_line, text, truthy};
use crate::time::{local_time, to_db_time};
use crate::{Result, Store};

/// One entry of get_group_info's recent_changes
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GroupChange {
    pub when: String,
    pub by: Option<String>,
    pub change: Option<String>,
    pub detail: Option<String>,
}

/// What downloading an attachment needs (the bridge's GetMediaInfo)
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaInfo {
    pub media_type: String,
    pub filename: String,
    pub url: String,
    pub media_key: Vec<u8>,
    pub file_sha256: Vec<u8>,
    pub file_enc_sha256: Vec<u8>,
    pub file_length: u64,
}

/// A stored time shown in this computer's zone with a strftime format; Python
/// prints "None" when it cannot read the time
fn shown(value: Option<&str>, format: &str) -> String {
    match local_time(value) {
        Some(t) => t.format(format).to_string(),
        None => "None".into(),
    }
}

fn list_calls(conn: &Connection, after: Option<&str>, limit: i64, page: i64) -> Result<String> {
    let (limit, page) = clamp(limit, page);
    if !has_table(conn, "calls")? {
        return Ok("This bridge does not save calls yet: update and restart it.".into());
    }
    let mut where_ = "";
    let mut args: Vec<String> = Vec::new();
    if let Some(a) = after.filter(|a| !a.is_empty()) {
        where_ = "WHERE offered_at > ?";
        args.push(to_db_time(a, "after")?);
    }
    let sql = format!(
        "SELECT call_id, caller, group_jid, is_video, is_group, offered_at, accepted_at,
            rejected_at, ended_at, end_reason FROM calls {where_}
            ORDER BY offered_at DESC LIMIT ? OFFSET ?"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut params: Vec<&dyn rusqlite::ToSql> = args.iter().map(|a| a as &dyn rusqlite::ToSql).collect();
    let offset = page * limit;
    params.push(&limit);
    params.push(&offset);
    type CallRow = (Option<String>, Option<String>, Option<String>, bool, bool, [Option<String>; 4], Option<String>);
    let rows: Vec<CallRow> = stmt
        .query_map(params.as_slice(), |r| {
            Ok((
                text(r, 0)?,
                text(r, 1)?,
                text(r, 2)?,
                truthy(r, 3)?,
                truthy(r, 4)?,
                [text(r, 5)?, text(r, 6)?, text(r, 7)?, text(r, 8)?],
                text(r, 9)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    if rows.is_empty() {
        return Ok("No calls saved (calls are saved from when the bridge started keeping them).".into());
    }
    let mut out = String::new();
    for (call_id, caller, group_jid, video, group, [offered, accepted, rejected, ended], reason) in rows {
        let kind = format!("{}{}", if group { "group " } else { "" }, if video { "video call" } else { "voice call" });
        let caller = match &caller {
            Some(c) => sender_name(conn, c),
            None => "None".into(),
        };
        let mut line = format!("[{}] {kind} from {}", shown(offered.as_deref(), "%Y-%m-%d %H:%M"), one_line(Some(&caller)));
        if let Some(g) = nonempty(&group_jid) {
            line += &format!(" in {g}");
        }
        if nonempty(&accepted).is_some() {
            line += &format!("; answered {}", shown(accepted.as_deref(), "%H:%M"));
        }
        if nonempty(&rejected).is_some() {
            line += &format!("; declined {}", shown(rejected.as_deref(), "%H:%M"));
        }
        if nonempty(&ended).is_some() {
            line += &format!("; ended {}", shown(ended.as_deref(), "%H:%M"));
            if let Some(r) = nonempty(&reason) {
                line += &format!(" ({r})");
            }
        }
        if nonempty(&accepted).is_none() && nonempty(&rejected).is_none() {
            line += "; no answer seen by this computer";
        }
        out += &format!("{line} [Call ID: {}]\n", call_id.as_deref().unwrap_or("None"));
    }
    Ok(out)
}

fn get_poll_results(conn: &Connection, message_id: &str, chat_jid: &str) -> Result<String> {
    if !has_table(conn, "poll_options")? {
        return Ok("This bridge does not save polls yet: update and restart it.".into());
    }
    let options: Vec<String> = {
        let mut stmt = conn.prepare("SELECT name FROM poll_options WHERE poll_id = ? AND chat_jid = ? ORDER BY idx")?;
        let rows = stmt.query_map([message_id, chat_jid], |r| Ok(text(r, 0)?.unwrap_or_else(|| "None".into())))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let votes: Vec<(Option<String>, Option<String>)> = {
        let mut stmt = conn.prepare("SELECT voter, options FROM poll_votes WHERE poll_id = ? AND chat_jid = ? ORDER BY at")?;
        let rows = stmt.query_map([message_id, chat_jid], |r| Ok((text(r, 0)?, text(r, 1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let question: Option<Option<String>> = conn
        .query_row("SELECT content FROM messages WHERE id = ? AND chat_jid = ?", [message_id, chat_jid], |r| text(r, 0))
        .optional()?;
    // Your own vote comes from your phone number or private ID
    let mut mine: Vec<Option<String>> = Vec::new();
    for (voter, _) in &votes {
        let is_mine = conn
            .prepare("SELECT 1 FROM messages WHERE is_from_me = 1 AND sender = ? LIMIT 1")?
            .exists([voter])?;
        if is_mine && !mine.contains(voter) {
            mine.push(voter.clone());
        }
    }
    if options.is_empty() {
        return Ok(format!(
            "No poll {message_id} in {chat_jid} is known: polls are only known from when the \
             bridge began saving them."
        ));
    }
    // Options in order, then any name a vote has that the poll does not
    let mut voters: Vec<(String, Vec<String>)> = options.iter().map(|o| (o.clone(), Vec::new())).collect();
    for (voter, chosen) in &votes {
        for name in vote_names(chosen.as_deref())? {
            let who = if mine.contains(voter) {
                "you".to_string()
            } else {
                match voter {
                    Some(v) => one_line(Some(&sender_name(conn, v))),
                    None => "None".into(),
                }
            };
            match voters.iter_mut().find(|(n, _)| *n == name) {
                Some((_, list)) => list.push(who),
                None => voters.push((name, vec![who])),
            }
        }
    }
    let question = question.flatten().filter(|q| !q.is_empty()).unwrap_or_else(|| message_id.to_string());
    // Saved as "[poll] question: option / option"
    let question = question.strip_prefix("[poll] ").unwrap_or(&question);
    let suffix = format!(": {}", options.join(" / "));
    let question = question.strip_suffix(suffix.as_str()).unwrap_or(question);
    let mut out = format!("Poll: {}\n", one_line(Some(question)));
    out += &format!("{} {} voted.\n", votes.len(), if votes.len() == 1 { "person" } else { "people" });
    for (name, who) in voters {
        out += &format!("- {name}: {}", who.len());
        if !who.is_empty() {
            out += &format!(" ({})", who.join(", "));
        }
        out += "\n";
    }
    Ok(out)
}

fn group_changes(conn: &Connection, group_jid: &str) -> Result<Vec<GroupChange>> {
    if !has_table(conn, "group_changes")? {
        return Ok(Vec::new());
    }
    let mut stmt =
        conn.prepare("SELECT at, by, kind, detail FROM group_changes WHERE group_jid = ? ORDER BY at DESC LIMIT 20")?;
    let rows: Vec<[Option<String>; 4]> = stmt
        .query_map([group_jid], |r| Ok([text(r, 0)?, text(r, 1)?, text(r, 2)?, text(r, 3)?]))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for [at, by, kind, detail] in rows {
        let people = matches!(kind.as_deref(), Some("joined" | "left" | "made admin" | "no longer admin"));
        let detail = match detail {
            Some(d) if people => {
                Some(d.split(',').filter(|u| !u.is_empty()).map(|u| sender_name(conn, u)).collect::<Vec<_>>().join(", "))
            }
            d => d,
        };
        out.push(GroupChange {
            when: shown(at.as_deref(), "%Y-%m-%d %H:%M"),
            by: nonempty(&by).map(|b| sender_name(conn, b)),
            change: kind,
            detail,
        });
    }
    Ok(out)
}

impl Store {
    /// `list_calls`: calls as WhatsApp reported them, newest first
    pub fn list_calls(&self, after: Option<&str>, limit: i64, page: i64) -> Result<String> {
        list_calls(&self.conn(), after, limit, page)
    }

    /// `get_poll_results`: a poll's options in order, with how many picked each and who
    pub fn get_poll_results(&self, message_id: &str, chat_jid: &str) -> Result<String> {
        get_poll_results(&self.conn(), message_id, chat_jid)
    }

    /// The `recent_changes` part of `get_group_info`, with names
    pub fn group_changes(&self, group_jid: &str) -> Result<Vec<GroupChange>> {
        group_changes(&self.conn(), group_jid)
    }

    /// `media_type_of`
    pub fn media_type_of(&self, message_id: &str, chat_jid: &str) -> Result<Option<String>> {
        let conn = self.conn();
        let row: Option<Option<String>> = conn
            .query_row("SELECT media_type FROM messages WHERE id = ? AND chat_jid = ?", [message_id, chat_jid], |r| {
                text(r, 0)
            })
            .optional()?;
        Ok(row.flatten())
    }

    /// What downloading a message's attachment needs; None when the message is not saved
    pub fn media_info(&self, message_id: &str, chat_jid: &str) -> Result<Option<MediaInfo>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT media_type, filename, url, media_key, file_sha256, file_enc_sha256, file_length \
                 FROM messages WHERE id = ? AND chat_jid = ?",
                [message_id, chat_jid],
                |r| {
                    Ok(MediaInfo {
                        media_type: text(r, 0)?.unwrap_or_default(),
                        filename: text(r, 1)?.unwrap_or_default(),
                        url: text(r, 2)?.unwrap_or_default(),
                        media_key: r.get::<_, Option<Vec<u8>>>(3)?.unwrap_or_default(),
                        file_sha256: r.get::<_, Option<Vec<u8>>>(4)?.unwrap_or_default(),
                        file_enc_sha256: r.get::<_, Option<Vec<u8>>>(5)?.unwrap_or_default(),
                        file_length: r.get::<_, Option<i64>>(6)?.unwrap_or(0).max(0) as u64,
                    })
                },
            )
            .optional()?)
    }
}
