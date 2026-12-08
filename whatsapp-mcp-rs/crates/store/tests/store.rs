//! The Go bridge's store tests (store_test.go, names_test.go, attention_test.go,
//! phonestate_test.go), on the events the Rust client sends.

use std::path::PathBuf;

use chrono::{DateTime, FixedOffset, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension};
use tempfile::TempDir;
use wa_store::{ContactRow, Store, db_time, needs_name};
use sha2::Digest;
use wa_types::{CallOutcome, GroupChangeKind, MessageChange, MessageRow, Mute, NameSource, ReceiptKind, StoreEvent};

fn hash(name: &str) -> Vec<u8> {
    sha2::Sha256::digest(name.as_bytes()).to_vec()
}

const GROUP: &str = "120363@g.us";

struct T {
    _dir: TempDir,
    path: PathBuf,
    s: Store,
}

fn new_store() -> T {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("messages.db");
    let s = Store::open(&path).unwrap();
    T { _dir: dir, path, s }
}

impl T {
    fn db(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }
    fn count(&self, sql: &str) -> i64 {
        self.db().query_row(sql, [], |r| r.get(0)).unwrap()
    }
    fn text(&self, sql: &str) -> Option<String> {
        self.db().query_row(sql, [], |r| r.get(0)).optional().unwrap().flatten()
    }
    fn apply(&self, e: StoreEvent) -> bool {
        self.s.apply(&e).unwrap() > 0
    }
    /// content, timestamp, is_edited, is_deleted
    fn row(&self, id: &str) -> (String, String, bool, bool) {
        self.db()
            .query_row(
                "SELECT content, timestamp || '', is_edited, is_deleted FROM messages WHERE id = ?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
    }
}

fn unix(s: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(s, 0).unwrap()
}

fn text_row(chat: &str, sender: &str, id: &str, text: &str, from_me: bool, at: DateTime<Utc>) -> MessageRow {
    MessageRow {
        id: id.into(),
        chat_jid: chat.into(),
        sender: sender.into(),
        content: text.into(),
        time: at,
        from_me,
        ..Default::default()
    }
}

fn store(row: MessageRow) -> StoreEvent {
    StoreEvent::Message(MessageChange::Store(row))
}

fn edit(chat: &str, sender: &str, target: &str, from_me: bool, new_text: &str) -> StoreEvent {
    let by = text_row(chat, sender, "X", new_text, from_me, unix(2000));
    StoreEvent::Message(MessageChange::Edit { by, target_id: target.into() })
}

fn revoke(chat: &str, sender: &str, target: &str, from_me: bool) -> StoreEvent {
    let by = text_row(chat, sender, "X", "", from_me, unix(2000));
    StoreEvent::Message(MessageChange::Revoke { by, target_id: target.into() })
}

fn contact(jid: &str, phone: &str, name: &str, source: NameSource) -> ContactRow {
    ContactRow { jid: jid.into(), phone: phone.into(), name: name.into(), source }
}

// --- store_test.go ---

#[test]
fn schema_is_the_go_bridges() {
    let t = new_store();
    // What `sqlite3 messages.db .schema` prints for a database the Go bridge made
    assert_eq!(t.schema().trim_end(), include_str!("go_schema.sql").trim_end());
    assert_eq!(t.count("PRAGMA user_version"), 6);
    assert_eq!(t.text("PRAGMA journal_mode").as_deref(), Some("wal"));
    assert_eq!(t.count("SELECT count(*) FROM meta WHERE key IN ('attention_since', 'unread_since')"), 2);
}

impl T {
    fn schema(&self) -> String {
        let db = self.db();
        let mut stmt = db.prepare("SELECT sql || ';' FROM sqlite_master WHERE sql IS NOT NULL ORDER BY rowid").unwrap();
        let rows: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        rows.join("\n")
    }
}

#[test]
fn times_are_stored_as_utc() {
    let t = new_store();
    let seoul = FixedOffset::east_opt(9 * 3600).unwrap();
    let at = seoul.with_ymd_and_hms(2026, 12, 8, 9, 0, 0).unwrap().with_timezone(&Utc);
    t.apply(store(text_row("111@s.whatsapp.net", "111", "M1", "hi", false, at)));
    assert_eq!(t.row("M1").1, "2026-12-08 00:00:00+00:00");
}

#[test]
fn chat_keeps_name_and_newest_time() {
    let t = new_store();
    let (late, early) = (unix(2000), unix(1000));
    for (name, at) in [("Alice", late), ("", early), ("Alice B", early)] {
        t.s.store_chat("111@s.whatsapp.net", name, Some(at)).unwrap();
    }
    assert_eq!(t.text("SELECT name FROM chats").as_deref(), Some("Alice B"));
    assert_eq!(t.text("SELECT last_message_time || '' FROM chats"), Some(db_time(late)));
}

#[test]
fn edits_and_deletes_only_by_the_author() {
    let t = new_store();
    t.apply(store(text_row(GROUP, "111", "G1", "meet at 5", false, unix(1000))));
    // Another member cannot rewrite or delete it
    assert!(!t.apply(edit(GROUP, "222", "G1", false, "meet at 9")), "another member's edit was applied");
    assert!(!t.apply(revoke(GROUP, "222", "G1", false)), "another member's delete was applied");
    // Nor can I, since I did not write it
    assert!(!t.apply(edit(GROUP, "999", "G1", true, "mine now")), "my edit of someone else's message was applied");
    assert_eq!(t.row("G1").0, "meet at 5");

    // The author can
    assert!(t.apply(edit(GROUP, "111", "G1", false, "meet at 6")));
    let (c, ts, edited, _) = t.row("G1");
    assert_eq!((c.as_str(), edited, ts), ("meet at 6", true, db_time(unix(1000))));
    assert!(t.apply(revoke(GROUP, "111", "G1", false)));
    // A history sync delivering the old text again does not bring it back
    t.apply(store(text_row(GROUP, "111", "G1", "meet at 5", false, unix(1000))));
    let (c, _, _, deleted) = t.row("G1");
    assert_eq!((c.as_str(), deleted), ("", true));
}

#[test]
fn older_whole_jid_sender_still_counts_as_author() {
    let t = new_store();
    t.s.store_chat(GROUP, "Team", Some(unix(1000))).unwrap();
    t.db()
        .execute(
            "INSERT INTO messages (id, chat_jid, sender, content, timestamp, is_from_me) VALUES ('OLD', ?, '111@lid', 'old text', ?, 0)",
            [GROUP, &db_time(unix(1000))],
        )
        .unwrap();
    assert!(t.apply(edit(GROUP, "111", "OLD", false, "new text")), "edit by the same person was refused");
    // "11" is a different person even though "111@lid" starts with it
    t.db().execute("UPDATE messages SET content = 'old text' WHERE id = 'OLD'", []).unwrap();
    assert!(!t.apply(edit(GROUP, "11", "OLD", false, "hijack")), "edit by a sender whose number is a prefix was applied");
}

#[test]
fn history_redelivery_keeps_first_time_and_takes_edited_text() {
    let t = new_store();
    t.apply(store(text_row("111@s.whatsapp.net", "111", "H1", "draft", false, unix(1000))));
    // History hands an edit over as the original ID with the new text
    let mut edited = text_row("111@s.whatsapp.net", "111", "H1", "final", false, unix(5000));
    edited.edited = true;
    t.apply(store(edited));
    let (c, ts, e, _) = t.row("H1");
    assert_eq!((c.as_str(), e, ts), ("final", true, db_time(unix(1000))));
}

#[test]
fn sent_media_is_stored_with_what_download_needs() {
    let t = new_store();
    let mut row = text_row("111@s.whatsapp.net", "999", "S1", "the truck", true, unix(1000));
    row.media_type = "image".into();
    row.url = "https://mmg.whatsapp.net/v/x.enc?oh=1".into();
    row.media_key = vec![1];
    row.file_sha256 = vec![2];
    row.file_enc_sha256 = vec![3];
    row.file_length = 10;
    t.apply(store(row));
    let m = t.s.media_info("S1", "111@s.whatsapp.net").unwrap().unwrap();
    assert_eq!((m.media_type.as_str(), m.media_key, m.file_sha256, m.file_enc_sha256, m.file_length), ("image", vec![1], vec![2], vec![3], 10));
    assert!(!m.url.is_empty());
    assert_eq!(t.row("S1").0, "the truck");
}

#[test]
fn absent_media_keys_are_null_so_a_later_copy_fills_them() {
    let t = new_store();
    let mut row = text_row("111@s.whatsapp.net", "111", "S2", "", false, unix(1000));
    row.media_type = "image".into();
    t.apply(store(row.clone()));
    assert_eq!(t.count("SELECT count(*) FROM messages WHERE media_key IS NULL"), 1);
    row.media_key = vec![9];
    t.apply(store(row));
    assert_eq!(t.s.media_info("S2", "111@s.whatsapp.net").unwrap().unwrap().media_key, vec![9]);
}

/// An older database: no edit/delete or media columns, times in two offsets, a NULL
#[test]
fn migration_from_an_older_database() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("messages.db");
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TABLE chats (jid TEXT PRIMARY KEY, name TEXT, last_message_time TIMESTAMP);
            CREATE TABLE messages (id TEXT, chat_jid TEXT, sender TEXT, content TEXT, timestamp TIMESTAMP,
                is_from_me BOOLEAN, PRIMARY KEY (id, chat_jid), FOREIGN KEY (chat_jid) REFERENCES chats(jid));
            INSERT INTO chats VALUES ('a@s.whatsapp.net', 'A', '2026-12-08 09:00:00+09:00'), ('b@s.whatsapp.net', 'B', NULL);
            INSERT INTO messages VALUES
                ('1', 'a@s.whatsapp.net', 'a', 'korea', '2026-12-08 09:00:00+09:00', 0),
                ('2', 'a@s.whatsapp.net', 'a', 'texas', '2026-12-07 18:30:00-06:00', 0),
                ('3', 'a@s.whatsapp.net', 'a', 'odd', 'not a time', 0);",
        )
        .unwrap();

    for _ in 0..2 {
        // Opening twice must not change anything again
        let s = Store::open(&path).unwrap();
        let db = Connection::open(&path).unwrap();
        let q = |sql: &str| -> Option<String> { db.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 6);
        db.execute_batch("SELECT jid, phone, name, source FROM contacts").unwrap();
        assert!(q("SELECT value FROM meta WHERE key = 'attention_since'").is_some());
        // 09:00 in Seoul and 18:30 the day before in Texas are both in UTC now, in the order they happened
        assert_eq!(q("SELECT timestamp || '' FROM messages WHERE id = '1'").as_deref(), Some("2026-12-08 00:00:00+00:00"));
        assert_eq!(q("SELECT timestamp || '' FROM messages WHERE id = '2'").as_deref(), Some("2026-12-08 00:30:00+00:00"));
        assert_eq!(q("SELECT timestamp || '' FROM messages WHERE id = '3'").as_deref(), Some("not a time"));
        assert_eq!(q("SELECT last_message_time || '' FROM chats WHERE jid = 'b@s.whatsapp.net'"), None);
        // Chat A said 09:00 Seoul, but its newest message is 18:30 Texas the day before = 00:30 UTC
        assert_eq!(
            q("SELECT last_message_time || '' FROM chats WHERE jid = 'a@s.whatsapp.net'").as_deref(),
            Some("2026-12-08 00:30:00+00:00")
        );
        // The new columns work on old rows
        assert!(s.apply(&revoke("a@s.whatsapp.net", "a", "1", false)).unwrap() > 0, "revoke on a migrated row failed");
    }

    let backup = dir.path().join("messages-before-utc.db");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let b = Connection::open(&backup).unwrap();
    let ts: String = b.query_row("SELECT timestamp || '' FROM messages WHERE id = '1'", [], |r| r.get(0)).unwrap();
    assert!(ts.ends_with("+09:00"), "backup holds {ts}, want the original time");
}

#[test]
fn a_new_database_needs_no_backup() {
    let t = new_store();
    assert!(!t._dir.path().join("messages-before-utc.db").exists());
}

// --- Chat names (main.go GetChatName, the part in the database) ---

#[test]
fn chat_events_keep_real_names() {
    let t = new_store();
    let chat = |jid: &str, name: Option<&str>| {
        t.apply(StoreEvent::Chat { jid: jid.into(), name: name.map(Into::into), last_message_time: Some(unix(1000)) });
        t.text(&format!("SELECT name FROM chats WHERE jid = '{jid}'"))
    };
    assert_eq!(chat("1001@s.whatsapp.net", Some("1001")).as_deref(), Some("1001"));
    assert_eq!(chat("1001@s.whatsapp.net", Some("~Sam")).as_deref(), Some("~Sam")); // a number may be replaced
    assert_eq!(chat("1001@s.whatsapp.net", Some("Sam Rivera")).as_deref(), Some("Sam Rivera")); // so may a push name
    assert_eq!(chat("1001@s.whatsapp.net", Some("~Impostor")).as_deref(), Some("Sam Rivera")); // a real name stays
    assert_eq!(chat("1001@s.whatsapp.net", None).as_deref(), Some("Sam Rivera"));
    assert_eq!(chat(GROUP, Some("Team")).as_deref(), Some("Team"));
    assert_eq!(chat(GROUP, Some("Group 120363")).as_deref(), Some("Team")); // a group keeps its name
}

#[test]
fn a_message_creates_its_chat_and_yours_marks_it_read() {
    let t = new_store();
    assert!(t.apply(store(text_row("2000@s.whatsapp.net", "1555", "m", "hello", true, unix(1000)))));
    assert_eq!(t.text("SELECT read_until FROM chats"), Some(db_time(unix(1000))));
    assert_eq!(t.text("SELECT last_message_time FROM chats"), Some(db_time(unix(1000))));
}

#[test]
fn a_persons_new_chat_is_named_from_contacts_or_its_number() {
    let t = new_store();
    contact_event(&t, "1001@s.whatsapp.net", "", "Sam Rivera", NameSource::AddressBook);
    t.apply(StoreEvent::LidPhone { lid: "777".into(), phone: "1001".into() });
    t.apply(store(text_row("777@lid", "777", "a", "hi", false, unix(1000))));
    t.apply(store(text_row("4242@s.whatsapp.net", "4242", "b", "hi", false, unix(1000))));
    t.apply(store(text_row(GROUP, "4242", "c", "hi", false, unix(1000))));
    assert_eq!(t.text("SELECT name FROM chats WHERE jid = '777@lid'").as_deref(), Some("Sam Rivera"));
    assert_eq!(t.text("SELECT name FROM chats WHERE jid = '4242@s.whatsapp.net'").as_deref(), Some("4242"));
    assert_eq!(t.text("SELECT name FROM chats WHERE jid = '120363@g.us'").as_deref(), Some("")); // a group's name comes from the client
    t.apply(StoreEvent::Chat { jid: "4242@s.whatsapp.net".into(), name: Some("~Kim".into()), last_message_time: None });
    assert_eq!(t.text("SELECT name FROM chats WHERE jid = '4242@s.whatsapp.net'").as_deref(), Some("~Kim"));
}

// --- names_test.go ---

#[test]
fn chat_names_filled_only_where_missing() {
    let t = new_store();
    for (jid, name) in [
        ("777@lid", "777"),                 // its own number: gets a name
        ("1003@s.whatsapp.net", "~Old"),    // a push name: may be replaced
        ("1001@s.whatsapp.net", "My Sam"),  // a real name: kept
        (GROUP, "Team"),                    // a group: never touched
        ("1004@s.whatsapp.net", "1004"),    // no contact: stays a number
        ("888@lid", "1001"),                // named with another number by an older bridge
    ] {
        t.s.store_chat(jid, name, Some(unix(1000))).unwrap();
    }
    t.s.replace_contacts(&[
        contact("777@lid", "1001", "Sam Rivera", NameSource::AddressBook),
        contact("1001@s.whatsapp.net", "1001", "Sam Rivera", NameSource::AddressBook),
        contact("1003@s.whatsapp.net", "1003", "Ana", NameSource::Push),
        contact("888@lid", "", "Leo", NameSource::AddressBook),
        contact(GROUP, "", "Not a group name", NameSource::AddressBook),
    ])
    .unwrap();
    for (jid, want) in [
        ("777@lid", "Sam Rivera"),
        ("1003@s.whatsapp.net", "~Ana"),
        ("1001@s.whatsapp.net", "My Sam"),
        (GROUP, "Team"),
        ("1004@s.whatsapp.net", "1004"),
        ("888@lid", "Leo"),
    ] {
        assert_eq!(t.text(&format!("SELECT name FROM chats WHERE jid = '{jid}'")).as_deref(), Some(want), "{jid}");
    }
    // Running it again replaces the table instead of adding to it
    t.s.replace_contacts(&[contact("777@lid", "1001", "Sam Rivera", NameSource::AddressBook)]).unwrap();
    assert_eq!(t.count("SELECT count(*) FROM contacts"), 1);
}

#[test]
fn needs_name_rules() {
    for (name, want) in [("", true), ("777", true), ("1001", true), ("~Sam", true), ("Sam", false), ("Sam 2", false)] {
        assert_eq!(needs_name(name), want, "{name:?}");
    }
}

fn name_of(t: &T, jid: &str) -> Option<(String, String, String)> {
    t.db()
        .query_row("SELECT name, source, phone FROM contacts WHERE jid = ?", [jid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()
        .unwrap()
}

fn contact_event(t: &T, jid: &str, phone: &str, name: &str, source: NameSource) {
    t.s.apply(&StoreEvent::Contact { jid: jid.into(), phone: phone.into(), name: name.into(), source }).unwrap();
}

#[test]
fn address_book_name_beats_business_and_push_names() {
    let t = new_store();
    contact_event(&t, "1001@s.whatsapp.net", "", "Sammy", NameSource::Push);
    contact_event(&t, "1001@s.whatsapp.net", "", "Sam's Shop", NameSource::Business);
    contact_event(&t, "1001@s.whatsapp.net", "", "Sam Rivera", NameSource::AddressBook);
    contact_event(&t, "1001@s.whatsapp.net", "", "Sammy", NameSource::Push);
    contact_event(&t, "1002@s.whatsapp.net", "", "RF", NameSource::Push);
    contact_event(&t, "1002@s.whatsapp.net", "", "Rivera Freight", NameSource::Business);
    contact_event(&t, "1005@s.whatsapp.net", "", "", NameSource::Push);
    let n = |j| name_of(&t, j).map(|(n, s, _)| (n, s));
    assert_eq!(n("1001@s.whatsapp.net"), Some(("Sam Rivera".into(), "contact".into())));
    assert_eq!(n("1002@s.whatsapp.net"), Some(("Rivera Freight".into(), "business".into())));
    assert_eq!(n("1005@s.whatsapp.net"), None, "a contact with no name got a row");
    // A newer address-book name replaces the old one
    contact_event(&t, "1001@s.whatsapp.net", "", "Sam R.", NameSource::AddressBook);
    assert_eq!(n("1001@s.whatsapp.net"), Some(("Sam R.".into(), "contact".into())));
}

#[test]
fn private_id_takes_the_name_of_its_phone_number() {
    let t = new_store();
    contact_event(&t, "777@lid", "", "Sam from the yard", NameSource::Push);
    contact_event(&t, "1001@s.whatsapp.net", "", "Sam Rivera", NameSource::AddressBook);
    contact_event(&t, "888@lid", "", "Only an ID", NameSource::Push);
    t.apply(StoreEvent::LidPhone { lid: "777@lid".into(), phone: "1001".into() });
    t.apply(StoreEvent::LidPhone { lid: "999".into(), phone: "1002".into() });
    assert_eq!(name_of(&t, "777@lid"), Some(("Sam Rivera".into(), "contact".into(), "1001".into())));
    assert_eq!(name_of(&t, "1001@s.whatsapp.net").unwrap().0, "Sam Rivera");
    assert_eq!(name_of(&t, "888@lid"), Some(("Only an ID".into(), "push".into(), "".into())));
    assert!(name_of(&t, "999@lid").is_none(), "a mapping with no name got a row");
    // A later push name for the private ID does not replace the address-book name
    contact_event(&t, "777@lid", "", "Sammy", NameSource::Push);
    assert_eq!(name_of(&t, "777@lid").unwrap().0, "Sam Rivera");
    // A contact event that knows the phone links the two at once
    contact_event(&t, "555@lid", "1005", "Ana", NameSource::Push);
    contact_event(&t, "1005@s.whatsapp.net", "", "Ana Ruiz", NameSource::AddressBook);
    assert_eq!(name_of(&t, "555@lid"), Some(("Ana Ruiz".into(), "contact".into(), "1005".into())));
}

#[test]
fn push_name_copying_a_contact_stays_marked() {
    let t = new_store();
    contact_event(&t, "1001@s.whatsapp.net", "", "Mom", NameSource::AddressBook);
    contact_event(&t, "666@lid", "", "Mom", NameSource::Push);
    assert_eq!(name_of(&t, "666@lid").unwrap().1, "push");
    t.s.store_chat("666@lid", "", Some(unix(1))).unwrap();
    contact_event(&t, "666@lid", "", "Mom", NameSource::Push);
    assert_eq!(t.text("SELECT name FROM chats WHERE jid = '666@lid'").as_deref(), Some("~Mom"));
}

#[test]
fn contact_events_name_chats_like_replace_contacts() {
    let t = new_store();
    t.s.store_chat("777@lid", "777", Some(unix(1))).unwrap();
    t.s.store_chat("1001@s.whatsapp.net", "My Sam", Some(unix(1))).unwrap();
    contact_event(&t, "777@lid", "1001", "Sam Rivera", NameSource::AddressBook);
    assert_eq!(t.text("SELECT name FROM chats WHERE jid = '777@lid'").as_deref(), Some("Sam Rivera"));
    assert_eq!(t.text("SELECT name FROM chats WHERE jid = '1001@s.whatsapp.net'").as_deref(), Some("My Sam"));
}

// --- attention_test.go ---

#[test]
fn receipts_mark_only_your_messages_and_keep_the_first_time() {
    let t = new_store();
    let chat = "2000@s.whatsapp.net";
    t.apply(store(text_row(chat, "1555", "mine", "hello", true, unix(1000))));
    t.apply(store(text_row(chat, "2000", "theirs", "hey", false, unix(1001))));
    let (t1, t2, t3) = (unix(2000), unix(3000), unix(4000));
    let receipt = |ids: &[&str], kind, at| {
        t.s.apply(&StoreEvent::Receipt {
            chat_jid: chat.into(),
            message_ids: ids.iter().map(|s| s.to_string()).collect(),
            kind,
            at,
        })
        .unwrap()
    };
    for (kind, at) in [(ReceiptKind::Delivered, t1), (ReceiptKind::Read, t2), (ReceiptKind::Read, t3), (ReceiptKind::Played, t3)] {
        receipt(&["mine", "theirs"], kind, at);
    }
    assert_eq!(t.text("SELECT delivered_at FROM messages WHERE id = 'mine'"), Some(db_time(t1)));
    assert_eq!(t.text("SELECT read_at FROM messages WHERE id = 'mine'"), Some(db_time(t2)));
    assert_eq!(t.text("SELECT played_at FROM messages WHERE id = 'mine'"), Some(db_time(t3)));
    assert_eq!(t.count("SELECT count(*) FROM messages WHERE id = 'theirs' AND read_at IS NOT NULL"), 0);
    // Read alone also means delivered
    t.apply(store(text_row(chat, "1555", "mine2", "again", true, unix(5000))));
    receipt(&["mine2"], ReceiptKind::Read, t3);
    assert_eq!(t.text("SELECT delivered_at FROM messages WHERE id = 'mine2'"), Some(db_time(t3)));
}

#[test]
fn chat_state_reaches_both_of_a_persons_chats() {
    let t = new_store();
    for jid in ["777@lid", "1001@s.whatsapp.net", GROUP, "5@s.whatsapp.net"] {
        t.s.store_chat(jid, "x", Some(unix(1))).unwrap();
    }
    t.s.replace_contacts(&[
        contact("777@lid", "1001", "Sam", NameSource::AddressBook),
        contact("1001@s.whatsapp.net", "1001", "Sam", NameSource::AddressBook),
    ])
    .unwrap();
    let n = t
        .s
        .apply(&StoreEvent::ChatSettings { jid: "1001@s.whatsapp.net".into(), mute: Some(Mute::Forever), archived: None, pinned: None })
        .unwrap();
    assert_eq!(n, 2);
    t.apply(StoreEvent::ChatSettings { jid: GROUP.into(), mute: Some(Mute::No), archived: Some(true), pinned: Some(false) });
    let end = Utc.with_ymd_and_hms(2026, 12, 9, 8, 0, 0).unwrap();
    t.apply(StoreEvent::ChatSettings { jid: "5@s.whatsapp.net".into(), mute: Some(Mute::Until(end)), archived: None, pinned: None });
    let state = |jid: &str| t.text(&format!("SELECT muted_until || '/' || COALESCE(archived, 'NULL') || '/' || COALESCE(pinned, 'NULL') FROM chats WHERE jid = '{jid}'"));
    assert_eq!(state("777@lid").as_deref(), Some("forever/NULL/NULL"));
    assert_eq!(state("1001@s.whatsapp.net").as_deref(), Some("forever/NULL/NULL"));
    assert_eq!(state(GROUP).as_deref(), Some("/1/0"));
    assert_eq!(state("5@s.whatsapp.net"), Some(format!("{}/NULL/NULL", db_time(end))));
}

#[test]
fn voice_note_length_is_saved() {
    let t = new_store();
    let mut row = text_row("2000@s.whatsapp.net", "2000", "v1", "", false, unix(1000));
    row.media_type = "audio".into();
    row.url = "u".into();
    row.seconds = 42;
    row.voice_note = true;
    t.apply(store(row));
    assert_eq!(t.count("SELECT media_seconds FROM messages WHERE id = 'v1'"), 42);
    assert_eq!(t.count("SELECT is_voice_note FROM messages WHERE id = 'v1'"), 1);
}

#[test]
fn tags_replies_and_forwards_are_kept_on_redelivery() {
    let t = new_store();
    let mut row = text_row(GROUP, "2000", "a1", "hi", false, unix(1000));
    row.mentions_me = true;
    row.non_jid_mentions = 1;
    row.quoted_id = "q".into();
    row.quotes_me = true;
    row.forwarded_score = 6;
    row.view_once = true;
    t.apply(store(row));
    t.apply(store(text_row(GROUP, "2000", "a1", "hi", false, unix(1000))));
    assert_eq!(
        t.text("SELECT mentions_me || non_jid_mentions || quoted_id || quotes_me || forwarded_score || view_once FROM messages").as_deref(),
        Some("11q161")
    );
}

// --- phonestate_test.go ---

/// Sam has a phone-number chat and a private-ID chat
fn sam_store() -> T {
    let t = new_store();
    t.s.replace_contacts(&[
        contact("777@lid", "1001", "Sam", NameSource::AddressBook),
        contact("1001@s.whatsapp.net", "1001", "Sam", NameSource::AddressBook),
    ])
    .unwrap();
    t.apply(store(text_row("1001@s.whatsapp.net", "1001", "a", "old", false, unix(1000))));
    t.apply(store(text_row("777@lid", "777", "b", "older starred", false, unix(900))));
    t.apply(store(text_row("777@lid", "777", "c", "newer", false, unix(3000))));
    t
}

const SAM: &str = "1001@s.whatsapp.net";

#[test]
fn read_until_covers_both_chats_and_only_moves_forward() {
    let t = sam_store();
    assert_eq!(t.s.mark_read_messages(SAM, &["c".to_string()]).unwrap(), 2);
    t.apply(StoreEvent::ReadUntil { chat_jid: SAM.into(), until: unix(1) });
    assert_eq!(t.count(&format!("SELECT count(*) FROM chats WHERE read_until = '{}'", db_time(unix(3000)))), 2);
    assert_eq!(t.s.mark_read_messages(SAM, &["nope".to_string()]).unwrap(), 0);
}

#[test]
fn reactions() {
    let t = sam_store();
    let react = |who: &str, emoji: &str, at: i64| {
        t.apply(StoreEvent::Message(MessageChange::Reaction {
            message_id: "a".into(),
            chat_jid: SAM.into(),
            sender: who.into(),
            from_me: false,
            emoji: emoji.into(),
            at: unix(at),
        }));
    };
    react("1001", "👍", 10);
    react("2002", "❤️", 11);
    react("1001", "😂", 12); // changes their reaction
    assert_eq!(t.count("SELECT count(*) FROM reactions WHERE message_id = 'a'"), 2);
    react("1001", "👍", 5); // older, ignored
    react("2002", "", 13); // takes it back
    assert_eq!(t.text("SELECT group_concat(emoji) FROM reactions").as_deref(), Some("😂"));
}

#[test]
fn poll_vote_under_the_other_chat_id() {
    let t = sam_store();
    t.apply(StoreEvent::PollOptions { poll_id: "Q".into(), chat_jid: "15550001@s.whatsapp.net".into(), names: vec!["1. Red".into(), "2. Blue".into()] });
    t.apply(StoreEvent::PollVote {
        poll_id: "Q".into(),
        chat_jid: "9990001@lid".into(),
        voter: "9990001".into(),
        hashes: vec![hash("2. Blue")],
        at: unix(10),
    });
    assert_eq!(t.text("SELECT chat_jid FROM poll_votes WHERE poll_id = 'Q'").as_deref(), Some("15550001@s.whatsapp.net"));
    assert_eq!(t.text("SELECT options FROM poll_votes WHERE poll_id = 'Q'").as_deref(), Some(r#"["2. Blue"]"#));
}

#[test]
fn poll_votes() {
    let t = sam_store();
    t.apply(StoreEvent::PollOptions { poll_id: "P".into(), chat_jid: GROUP.into(), names: vec!["Monday".into(), "Tuesday".into()] });
    let vote = |opts: &[&str], at: i64| {
        t.s.apply(&StoreEvent::PollVote {
            poll_id: "P".into(),
            chat_jid: GROUP.into(),
            voter: "1001".into(),
            hashes: opts.iter().map(|s| hash(s)).collect(),
            at: unix(at),
        })
        .unwrap();
    };
    vote(&["Monday"], 10);
    vote(&["Tuesday"], 20);
    vote(&["Monday"], 15); // older, ignored
    assert_eq!(t.text("SELECT options FROM poll_votes WHERE voter = '1001'").as_deref(), Some(r#"["Tuesday"]"#));
    vote(&[], 30);
    assert_eq!(t.count("SELECT count(*) FROM poll_votes"), 0);
    // Options are kept once; names are written like Go's JSON
    t.apply(StoreEvent::PollOptions { poll_id: "P".into(), chat_jid: GROUP.into(), names: vec!["x".into()] });
    assert_eq!(t.text("SELECT name FROM poll_options WHERE idx = 0").as_deref(), Some("Monday"));
    // A vote for an option this computer does not know
    vote(&["Friday"], 40);
    assert_eq!(t.text("SELECT options FROM poll_votes").as_deref(), Some(r#"["(an option this computer does not know)"]"#));
    // Two options at once, named like Go's JSON
    t.apply(StoreEvent::PollOptions { poll_id: "R".into(), chat_jid: GROUP.into(), names: vec!["A & <B>".into(), "C".into()] });
    t.s.apply(&StoreEvent::PollVote { poll_id: "R".into(), chat_jid: GROUP.into(), voter: "2002".into(), hashes: vec![hash("C"), hash("A & <B>")], at: unix(50) }).unwrap();
    assert_eq!(t.text("SELECT options FROM poll_votes WHERE poll_id = 'R'").as_deref(), Some(r#"["A \u0026 \u003cB\u003e","C"]"#));
}

// --- phonestate.go, extras.go: stars, deletes, labels, calls, group changes ---

const SAM_LID: &str = "777@lid";

#[test]
fn stars_unread_and_disappearing_reach_both_chats_of_a_person() {
    let t = sam_store();
    t.apply(StoreEvent::Star { chat_jid: SAM_LID.into(), message_id: "a".into(), starred: true });
    assert_eq!(t.text("SELECT group_concat(id) FROM messages WHERE starred = 1").as_deref(), Some("a"));
    t.apply(StoreEvent::MarkedUnread { chat_jid: SAM.into(), unread: true });
    assert_eq!(t.count("SELECT count(*) FROM chats WHERE marked_unread = 1"), 2);
    t.apply(StoreEvent::Disappearing { chat_jid: SAM_LID.into(), seconds: 86400 });
    assert_eq!(t.count("SELECT count(*) FROM chats WHERE disappearing_seconds = 86400"), 2);
}

#[test]
fn deletes_from_the_phone() {
    let t = sam_store(); // a (phone chat, 1000), b (private-ID chat, 900), c (private-ID chat, 3000)
    t.apply(StoreEvent::Message(MessageChange::Reaction { message_id: "a".into(), chat_jid: SAM.into(), sender: "1001".into(), from_me: false, emoji: "👍".into(), at: unix(1001) }));
    t.apply(StoreEvent::DeleteForMe { chat_jid: SAM_LID.into(), message_id: "a".into(), from_full_sync: false });
    assert_eq!(t.text("SELECT group_concat(id) FROM messages").as_deref(), Some("b,c"));
    assert_eq!(t.count("SELECT count(*) FROM reactions"), 0);
    // Clearing keeps starred messages and newer ones
    t.apply(StoreEvent::Star { chat_jid: SAM.into(), message_id: "b".into(), starred: true });
    t.apply(StoreEvent::ClearChat { chat_jid: SAM.into(), until: unix(2000), delete_chat: false, from_full_sync: false });
    assert_eq!(t.count("SELECT count(*) FROM messages"), 2);
    // Deleting the chat removes all up to then, and the chats left empty
    t.apply(StoreEvent::ClearChat { chat_jid: SAM.into(), until: unix(2000), delete_chat: true, from_full_sync: false });
    assert_eq!(t.text("SELECT group_concat(id) FROM messages").as_deref(), Some("c"));
    assert_eq!(t.text("SELECT group_concat(jid) FROM chats").as_deref(), Some(SAM_LID));
    // A delete from the full read only waits until you agree
    t.apply(StoreEvent::ClearChat { chat_jid: SAM.into(), until: unix(4000), delete_chat: true, from_full_sync: true });
    assert_eq!(t.count("SELECT count(*) FROM messages"), 1);
    assert_eq!(t.s.pending_deletes().unwrap(), (1, 1));
    assert_eq!(t.s.apply_pending_deletes().unwrap(), 1);
    assert_eq!(t.count("SELECT count(*) FROM messages"), 0);
    assert_eq!(t.count("SELECT count(*) FROM chats"), 0);
    assert_eq!(t.count("SELECT count(*) FROM pending_deletes"), 0);
}

#[test]
fn labels_on_chats() {
    let t = sam_store();
    t.apply(StoreEvent::Label { id: "1".into(), name: "New customer".into(), color: 3, deleted: false });
    t.apply(StoreEvent::Label { id: "1".into(), name: "Customer".into(), color: 4, deleted: false });
    t.apply(StoreEvent::ChatLabel { chat_jid: SAM.into(), label_id: "1".into(), on: true });
    t.apply(StoreEvent::ChatLabel { chat_jid: SAM.into(), label_id: "1".into(), on: true });
    assert_eq!(t.text("SELECT name || color FROM labels").as_deref(), Some("Customer4"));
    assert_eq!(t.count("SELECT count(*) FROM chat_labels"), 1);
    t.apply(StoreEvent::ChatLabel { chat_jid: SAM.into(), label_id: "1".into(), on: false });
    assert_eq!(t.count("SELECT count(*) FROM chat_labels"), 0);
}

#[test]
fn calls_as_whatsapp_reports_them() {
    let t = sam_store();
    t.apply(StoreEvent::CallOffer { call_id: "C1".into(), caller: "1001".into(), group_jid: String::new(), video: false, group: false, at: unix(10) });
    t.apply(StoreEvent::CallOffer { call_id: "C1".into(), caller: "1001".into(), group_jid: String::new(), video: true, group: false, at: unix(11) });
    t.apply(StoreEvent::CallUpdate { call_id: "C1".into(), outcome: CallOutcome::Accepted, at: unix(12) });
    t.apply(StoreEvent::CallUpdate { call_id: "C1".into(), outcome: CallOutcome::Ended("timeout".into()), at: unix(20) });
    t.apply(StoreEvent::CallUpdate { call_id: "C1".into(), outcome: CallOutcome::Ended(String::new()), at: unix(30) });
    assert_eq!(t.count("SELECT count(*) FROM calls WHERE is_video = 1 AND accepted_at IS NOT NULL"), 1);
    assert_eq!(t.text("SELECT end_reason FROM calls").as_deref(), Some("timeout"));
    assert_eq!(t.text("SELECT ended_at FROM calls").as_deref(), Some(db_time(unix(20)).as_str()));
    t.apply(StoreEvent::CallOffer { call_id: "C2".into(), caller: "1001".into(), group_jid: GROUP.into(), video: false, group: false, at: unix(40) });
    assert_eq!(t.count("SELECT count(*) FROM calls WHERE is_group = 1"), 1);
    assert!(t.s.list_calls(None, 20, 0).unwrap().contains("Sam"));
}

#[test]
fn group_changes_like_the_go_bridge() {
    let t = sam_store();
    t.apply(StoreEvent::Chat { jid: GROUP.into(), name: Some("Old".into()), last_message_time: Some(unix(50)) });
    t.apply(StoreEvent::GroupChange {
        group_jid: GROUP.into(),
        by: "1001".into(),
        at: unix(100),
        changes: vec![
            GroupChangeKind::Name("Trips".into()),
            GroupChangeKind::Joined(vec!["1001".into(), "2002".into()]),
            GroupChangeKind::OnlyAdminsSend(true),
            GroupChangeKind::Disappearing(604800),
            GroupChangeKind::Disappearing(0),
        ],
    });
    assert_eq!(t.text("SELECT name FROM chats WHERE jid LIKE '%@g.us'").as_deref(), Some("Trips"));
    assert_eq!(
        t.text("SELECT group_concat(kind || '=' || detail, '|') FROM group_changes").as_deref(),
        Some("name=Trips|joined=1001,2002|only admins send=on|disappearing messages=168h0m0s|disappearing messages=0s")
    );
    let shown = t.s.group_changes(GROUP).unwrap();
    assert_eq!(shown.len(), 5);
    assert!(shown.iter().any(|c| c.change.as_deref() == Some("joined") && c.detail.as_deref().unwrap_or("").contains("Sam")));
}
