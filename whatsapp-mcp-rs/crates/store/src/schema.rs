//! The tables and the steps that bring an older database up to date, one
//! step per PRAGMA user_version, as store.go does. SQLite keeps each table's
//! CREATE text with the ALTERs appended, so the text (tabs included) and the
//! order of the steps are the Go bridge's, and `.schema` comes out the same.

use std::path::Path;

use chrono::Utc;
use rusqlite::{Connection, Transaction};

use crate::time::db_time;

/// The partial index condition on messages; queries repeat it word for word
/// so SQLite uses the index.
pub(crate) const ATTENTION_WHERE: &str = "mentions_me = 1 OR non_jid_mentions > 0 OR quotes_me = 1";

const CREATE_TABLES: &str = "\n\t\tCREATE TABLE IF NOT EXISTS chats (\n\t\t\tjid TEXT PRIMARY KEY,\n\t\t\tname TEXT,\n\t\t\tlast_message_time TIMESTAMP\n\t\t);\n\n\t\tCREATE TABLE IF NOT EXISTS messages (\n\t\t\tid TEXT,\n\t\t\tchat_jid TEXT,\n\t\t\tsender TEXT,\n\t\t\tcontent TEXT,\n\t\t\ttimestamp TIMESTAMP,\n\t\t\tis_from_me BOOLEAN,\n\t\t\tmedia_type TEXT,\n\t\t\tfilename TEXT,\n\t\t\turl TEXT,\n\t\t\tmedia_key BLOB,\n\t\t\tfile_sha256 BLOB,\n\t\t\tfile_enc_sha256 BLOB,\n\t\t\tfile_length INTEGER,\n\t\t\tis_edited BOOLEAN NOT NULL DEFAULT 0,\n\t\t\tis_deleted BOOLEAN NOT NULL DEFAULT 0,\n\t\t\tPRIMARY KEY (id, chat_jid),\n\t\t\tFOREIGN KEY (chat_jid) REFERENCES chats(jid)\n\t\t);\n\t";

/// Columns added after the first release; databases made by older versions lack some
const ADDED_COLUMNS: [(&str, &str); 9] = [
    ("media_type", "TEXT"),
    ("filename", "TEXT"),
    ("url", "TEXT"),
    ("media_key", "BLOB"),
    ("file_sha256", "BLOB"),
    ("file_enc_sha256", "BLOB"),
    ("file_length", "INTEGER"),
    ("is_edited", "BOOLEAN NOT NULL DEFAULT 0"),
    ("is_deleted", "BOOLEAN NOT NULL DEFAULT 0"),
];

/// Creates the first tables and runs every step the database has not had yet.
pub(crate) fn migrate(conn: &mut Connection, path: &Path) -> rusqlite::Result<()> {
    conn.execute_batch(CREATE_TABLES)?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;

    if version < 1 {
        in_tx(conn, step1)?;
    }
    if version < 2 {
        backup_before_utc(conn, path)?;
        in_tx(conn, |tx| run(tx, &step2()))?;
    }
    if version < 3 {
        in_tx(conn, |tx| run(tx, &step3()))?;
    }
    if version < 4 {
        in_tx(conn, |tx| run(tx, &step4()))?;
    }
    if version < 5 {
        in_tx(conn, |tx| run(tx, &step5()))?;
    }
    if version < 6 {
        in_tx(conn, |tx| run(tx, &step6()))?;
    }
    Ok(())
}

fn in_tx(
    conn: &mut Connection,
    f: impl FnOnce(&Transaction) -> rusqlite::Result<()>,
) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    f(&tx)?;
    tx.commit()
}

fn run(tx: &Transaction, stmts: &[String]) -> rusqlite::Result<()> {
    for s in stmts {
        tx.execute_batch(s)?;
    }
    Ok(())
}

/// Step 1: columns and indexes
fn step1(tx: &Transaction) -> rusqlite::Result<()> {
    let have: Vec<String> = {
        let mut stmt = tx.prepare("PRAGMA table_info(messages)")?;
        stmt.query_map([], |r| r.get::<_, String>(1))?.collect::<rusqlite::Result<_>>()?
    };
    for (name, decl) in ADDED_COLUMNS {
        if !have.iter().any(|h| h == name) {
            tx.execute_batch(&format!("ALTER TABLE messages ADD COLUMN {name} {decl}"))?;
        }
    }
    run(
        tx,
        &[
            "CREATE INDEX IF NOT EXISTS idx_messages_chat_time ON messages(chat_jid, timestamp)".into(),
            "CREATE INDEX IF NOT EXISTS idx_messages_time ON messages(timestamp)".into(),
            "CREATE INDEX IF NOT EXISTS idx_messages_sender ON messages(sender)".into(),
            "CREATE INDEX IF NOT EXISTS idx_chats_last_time ON chats(last_message_time)".into(),
            "PRAGMA user_version = 1".into(),
        ],
    )
}

/// Older versions stored each time with the computer's offset at that moment,
/// which sorts wrong as text. Step 2 rewrites them as UTC; keep a copy first.
/// VACUUM INTO cannot run inside a transaction, so this comes before it.
fn backup_before_utc(conn: &Connection, path: &Path) -> rusqlite::Result<()> {
    let n: i64 = conn.query_row(
        "SELECT (SELECT count(*) FROM messages) + (SELECT count(*) FROM chats)",
        [],
        |r| r.get(0),
    )?;
    if n == 0 {
        return Ok(());
    }
    let p = path.to_string_lossy();
    let backup = format!("{}-before-utc.db", p.strip_suffix(".db").unwrap_or(&p));
    if Path::new(&backup).exists() {
        return Ok(());
    }
    conn.execute("VACUUM INTO ?", [&backup])?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn step2() -> Vec<String> {
    vec![
        "UPDATE messages SET timestamp = strftime('%Y-%m-%d %H:%M:%S+00:00', timestamp)\n\t\t\t\t WHERE timestamp IS NOT NULL AND strftime('%Y-%m-%d %H:%M:%S+00:00', timestamp) IS NOT NULL".into(),
        "UPDATE chats SET last_message_time = strftime('%Y-%m-%d %H:%M:%S+00:00', last_message_time)\n\t\t\t\t WHERE last_message_time IS NOT NULL AND strftime('%Y-%m-%d %H:%M:%S+00:00', last_message_time) IS NOT NULL".into(),
        // Older versions could leave a chat's time behind its newest message
        "UPDATE chats SET last_message_time = (SELECT max(timestamp) FROM messages\n\t\t\t\t\tWHERE chat_jid = chats.jid AND timestamp GLOB '[0-9][0-9][0-9][0-9]-*+00:00')\n\t\t\t\t WHERE (SELECT max(timestamp) FROM messages\n\t\t\t\t\tWHERE chat_jid = chats.jid AND timestamp GLOB '[0-9][0-9][0-9][0-9]-*+00:00') > COALESCE(last_message_time, '')".into(),
        "PRAGMA user_version = 2".into(),
    ]
}

/// Names for people (see write.rs, contacts)
fn step3() -> Vec<String> {
    vec![
        "CREATE TABLE IF NOT EXISTS contacts (\n\t\t\t\t\tjid TEXT PRIMARY KEY,\n\t\t\t\t\tphone TEXT,\n\t\t\t\t\tname TEXT NOT NULL,\n\t\t\t\t\tsource TEXT NOT NULL\n\t\t\t\t)".into(),
        "PRAGMA user_version = 3".into(),
    ]
}

/// What needs your attention. Rows saved before this have no tag, reply or
/// receipt data: meta.attention_since says from when.
fn step4() -> Vec<String> {
    vec![
        "ALTER TABLE messages ADD COLUMN mentions_me BOOLEAN NOT NULL DEFAULT 0".into(),
        "ALTER TABLE messages ADD COLUMN non_jid_mentions INTEGER NOT NULL DEFAULT 0".into(),
        "ALTER TABLE messages ADD COLUMN quoted_id TEXT".into(),
        "ALTER TABLE messages ADD COLUMN quotes_me BOOLEAN NOT NULL DEFAULT 0".into(),
        "ALTER TABLE messages ADD COLUMN delivered_at TIMESTAMP".into(),
        "ALTER TABLE messages ADD COLUMN read_at TIMESTAMP".into(),
        "ALTER TABLE messages ADD COLUMN played_at TIMESTAMP".into(),
        // NULL until WhatsApp says; muted_until is '', 'forever' or a UTC time
        "ALTER TABLE chats ADD COLUMN muted_until TEXT".into(),
        "ALTER TABLE chats ADD COLUMN archived BOOLEAN".into(),
        "ALTER TABLE chats ADD COLUMN pinned BOOLEAN".into(),
        format!("CREATE INDEX IF NOT EXISTS idx_messages_attention ON messages(timestamp) WHERE {ATTENTION_WHERE}"),
        "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT)".into(),
        format!("INSERT OR IGNORE INTO meta VALUES ('attention_since', '{}')", db_time(Utc::now())),
        "PRAGMA user_version = 4".into(),
    ]
}

/// How long a voice note, audio or video is
fn step5() -> Vec<String> {
    vec![
        "ALTER TABLE messages ADD COLUMN media_seconds INTEGER NOT NULL DEFAULT 0".into(),
        "ALTER TABLE messages ADD COLUMN is_voice_note BOOLEAN NOT NULL DEFAULT 0".into(),
        "PRAGMA user_version = 5".into(),
    ]
}

/// Unread counts (from meta.unread_since), deletes, calls, reactions, polls,
/// group changes and labels
fn step6() -> Vec<String> {
    vec![
        "ALTER TABLE chats ADD COLUMN read_until TEXT".into(),
        "ALTER TABLE chats ADD COLUMN marked_unread BOOLEAN NOT NULL DEFAULT 0".into(),
        "ALTER TABLE chats ADD COLUMN disappearing_seconds INTEGER".into(),
        "ALTER TABLE messages ADD COLUMN starred BOOLEAN NOT NULL DEFAULT 0".into(),
        "ALTER TABLE messages ADD COLUMN forwarded_score INTEGER NOT NULL DEFAULT 0".into(),
        "ALTER TABLE messages ADD COLUMN view_once BOOLEAN NOT NULL DEFAULT 0".into(),
        "ALTER TABLE messages ADD COLUMN undecryptable TEXT".into(),
        "CREATE TABLE IF NOT EXISTS reactions (message_id TEXT, chat_jid TEXT, sender TEXT, from_me BOOLEAN,\n\t\t\t\t\temoji TEXT NOT NULL, at TIMESTAMP, PRIMARY KEY (message_id, chat_jid, sender))".into(),
        "CREATE TABLE IF NOT EXISTS poll_options (poll_id TEXT, chat_jid TEXT, idx INTEGER, name TEXT,\n\t\t\t\t\tPRIMARY KEY (poll_id, chat_jid, idx))".into(),
        "CREATE TABLE IF NOT EXISTS poll_votes (poll_id TEXT, chat_jid TEXT, voter TEXT, options TEXT NOT NULL,\n\t\t\t\t\tat TIMESTAMP, PRIMARY KEY (poll_id, chat_jid, voter))".into(),
        "CREATE TABLE IF NOT EXISTS calls (call_id TEXT PRIMARY KEY, caller TEXT, group_jid TEXT,\n\t\t\t\t\tis_video BOOLEAN, is_group BOOLEAN, offered_at TIMESTAMP, accepted_at TIMESTAMP,\n\t\t\t\t\trejected_at TIMESTAMP, ended_at TIMESTAMP, end_reason TEXT)".into(),
        "CREATE TABLE IF NOT EXISTS group_changes (group_jid TEXT, at TIMESTAMP, by TEXT, kind TEXT, detail TEXT)".into(),
        "CREATE INDEX IF NOT EXISTS idx_group_changes ON group_changes(group_jid, at)".into(),
        "CREATE TABLE IF NOT EXISTS labels (id TEXT PRIMARY KEY, name TEXT, color INTEGER, deleted BOOLEAN NOT NULL DEFAULT 0)".into(),
        "CREATE TABLE IF NOT EXISTS chat_labels (chat_jid TEXT, label_id TEXT, PRIMARY KEY (chat_jid, label_id))".into(),
        // Deletes from your phone found by the one-time full read: kept here
        // until you agree to apply them
        "CREATE TABLE IF NOT EXISTS pending_deletes (kind TEXT, chat_jid TEXT, message_id TEXT, until TEXT)".into(),
        format!("INSERT OR IGNORE INTO meta VALUES ('unread_since', '{}')", db_time(Utc::now())),
        "PRAGMA user_version = 6".into(),
    ]
}
