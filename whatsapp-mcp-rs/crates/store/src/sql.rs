//! Small helpers the reads share, named after their Python counterparts, and
//! SQLite values read the loose way Python reads them.

use rusqlite::types::ValueRef;
use rusqlite::{Connection, Row};

/// Most messages or chats one call returns
pub const MAX_LIMIT: i64 = 200;

/// `_clamp`
pub(crate) fn clamp(limit: i64, page: i64) -> (i64, i64) {
    (limit.clamp(1, MAX_LIMIT), page.max(0))
}

/// `_like`: LIKE wildcards matched as the characters themselves
pub(crate) fn like(text: &str) -> String {
    text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// `_one_line`: line breaks shown as \n, so message text cannot fake a transcript line
pub(crate) fn one_line(text: Option<&str>) -> String {
    text.unwrap_or("").replace('\r', "\\r").replace('\n', "\\n")
}

/// `_sender_ids`: a sender as the bridge stores it now (the number) and as
/// older versions did (a whole JID)
pub(crate) fn sender_ids(value: &str) -> (String, String) {
    let value = value.trim().trim_start_matches('+');
    let user = value.split('@').next().unwrap_or("").to_string();
    let jid = if value.contains('@') { value.to_string() } else { format!("{value}@s.whatsapp.net") };
    (user, jid)
}

pub(crate) fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    Ok(columns(conn, table)?.iter().any(|c| c == column))
}

pub(crate) fn columns(conn: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    stmt.query_map([], |r| r.get::<_, String>(1))?.collect()
}

pub(crate) fn has_table(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?")?;
    stmt.exists([name])
}

/// A column as text, whatever SQLite holds there; NULL is None
pub(crate) fn text(row: &Row, i: usize) -> rusqlite::Result<Option<String>> {
    Ok(match row.get_ref(i)? {
        ValueRef::Null => None,
        ValueRef::Integer(n) => Some(n.to_string()),
        ValueRef::Real(f) => Some(f.to_string()),
        ValueRef::Text(t) | ValueRef::Blob(t) => Some(String::from_utf8_lossy(t).into_owned()),
    })
}

/// Python's `bool(x)`
pub(crate) fn truthy(row: &Row, i: usize) -> rusqlite::Result<bool> {
    Ok(match row.get_ref(i)? {
        ValueRef::Null => false,
        ValueRef::Integer(n) => n != 0,
        ValueRef::Real(f) => f != 0.0,
        ValueRef::Text(t) | ValueRef::Blob(t) => !t.is_empty(),
    })
}

/// `None if x is None else bool(x)`
pub(crate) fn opt_bool(row: &Row, i: usize) -> rusqlite::Result<Option<bool>> {
    if matches!(row.get_ref(i)?, ValueRef::Null) { Ok(None) } else { truthy(row, i).map(Some) }
}

/// A number column; NULL is None
pub(crate) fn opt_int(row: &Row, i: usize) -> rusqlite::Result<Option<i64>> {
    Ok(match row.get_ref(i)? {
        ValueRef::Null => None,
        ValueRef::Integer(n) => Some(n),
        ValueRef::Real(f) => Some(f as i64),
        ValueRef::Text(t) => std::str::from_utf8(t).ok().and_then(|s| s.trim().parse().ok()),
        ValueRef::Blob(_) => None,
    })
}

/// `x or 0`
pub(crate) fn int(row: &Row, i: usize) -> rusqlite::Result<i64> {
    Ok(opt_int(row, i)?.unwrap_or(0))
}

/// Python's `if x` for an optional text
pub(crate) fn nonempty(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_capped() {
        assert_eq!(clamp(-1, -5), (1, 0));
        assert_eq!(clamp(1_000_000, 2), (MAX_LIMIT, 2));
    }
}
