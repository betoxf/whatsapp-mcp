//! messages.db: the Go bridge's schema and writes (store.go, names.go,
//! attention.go, phonestate.go, extras.go) and the MCP server's reads
//! (whatsapp.py), with the same output text as the Python server.

mod chats;
mod extras;
mod messages;
mod schema;
mod sql;
mod time;
mod write;

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

pub use chats::{Chat, Contact, ListChats};
pub use extras::{GroupChange, MediaInfo};
pub use messages::{ListMessages, Message, MessageContext};
pub use sql::MAX_LIMIT;
pub use time::{db_time, local_time, now_db, to_db_time};
pub use write::{ContactRow, UNKNOWN_OPTION, needs_name};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A bad argument (Python's ValueError), with the text Python gives
    #[error("{0}")]
    Invalid(String),
    /// The database is older than the request needs (Python's RuntimeError)
    #[error("{0}")]
    Outdated(String),
    #[error(transparent)]
    Db(#[from] rusqlite::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// One connection to messages.db. Methods take `&self`; the connection is
/// behind a mutex, so a `Store` can be shared between tasks.
pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    /// Opens (or creates) the database for writing and brings it up to date.
    /// WAL lets readers in other processes read while this one writes; the busy
    /// timeout waits instead of failing when both touch the file at once.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        schema::migrate(&mut conn, path)?;
        Ok(Store { conn: Mutex::new(conn) })
    }

    /// Opens the database only to read it, as it is: no migrations, so a
    /// database written by an older bridge reads the way Python reads it.
    /// Works while another process writes it in WAL mode.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self> {
        let uri = format!("file:{}?mode=ro", uri_path(&path.as_ref().to_string_lossy()));
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(uri, flags)?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        Ok(Store { conn: Mutex::new(conn) })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A path as a file: URI needs it: characters with a meaning in URIs escaped
fn uri_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        match c {
            '%' | '?' | '#' => out += &format!("%{:02X}", c as u32),
            _ => out.push(c),
        }
    }
    out
}
