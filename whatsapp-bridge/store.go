package main

import (
	"database/sql"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	waE2E "go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
)

// Times are stored as UTC text, so they sort and compare correctly as text
// whatever time zone the computer was in when each message arrived.
const dbTimeLayout = "2006-01-02 15:04:05"

func dbTime(t time.Time) string {
	return t.UTC().Format(dbTimeLayout) + "+00:00"
}

// Database handler for storing message history
type MessageStore struct {
	db *sql.DB
}

// NewMessageStore opens store/messages.db and brings an older database up to date.
func NewMessageStore() (*MessageStore, error) {
	if err := os.MkdirAll(storeDir, 0700); err != nil {
		return nil, fmt.Errorf("failed to create store directory: %v", err)
	}
	return openMessageStore(filepath.Join(storeDir, "messages.db"))
}

func openMessageStore(path string) (*MessageStore, error) {
	// WAL lets the MCP server read while the bridge writes; the busy timeout
	// waits for a moment instead of failing when both touch the file at once
	db, err := sql.Open("sqlite3", "file:"+path+"?_foreign_keys=on&_journal_mode=WAL&_busy_timeout=5000")
	if err != nil {
		return nil, fmt.Errorf("failed to open message database: %v", err)
	}

	_, err = db.Exec(`
		CREATE TABLE IF NOT EXISTS chats (
			jid TEXT PRIMARY KEY,
			name TEXT,
			last_message_time TIMESTAMP
		);

		CREATE TABLE IF NOT EXISTS messages (
			id TEXT,
			chat_jid TEXT,
			sender TEXT,
			content TEXT,
			timestamp TIMESTAMP,
			is_from_me BOOLEAN,
			media_type TEXT,
			filename TEXT,
			url TEXT,
			media_key BLOB,
			file_sha256 BLOB,
			file_enc_sha256 BLOB,
			file_length INTEGER,
			is_edited BOOLEAN NOT NULL DEFAULT 0,
			is_deleted BOOLEAN NOT NULL DEFAULT 0,
			PRIMARY KEY (id, chat_jid),
			FOREIGN KEY (chat_jid) REFERENCES chats(jid)
		);
	`)
	if err != nil {
		db.Close()
		return nil, fmt.Errorf("failed to create tables: %v", err)
	}
	if err := migrate(db, path); err != nil {
		db.Close()
		return nil, fmt.Errorf("failed to update the message database: %v", err)
	}
	return &MessageStore{db: db}, nil
}

// Close the database connection
func (store *MessageStore) Close() error {
	return store.db.Close()
}

// Columns added after the first release; databases made by older versions lack some
var addedColumns = []struct{ name, decl string }{
	{"media_type", "TEXT"},
	{"filename", "TEXT"},
	{"url", "TEXT"},
	{"media_key", "BLOB"},
	{"file_sha256", "BLOB"},
	{"file_enc_sha256", "BLOB"},
	{"file_length", "INTEGER"},
	{"is_edited", "BOOLEAN NOT NULL DEFAULT 0"},
	{"is_deleted", "BOOLEAN NOT NULL DEFAULT 0"},
}

// migrate brings the database to the current version, one step per
// PRAGMA user_version, each step in one transaction.
func migrate(db *sql.DB, path string) error {
	var version int
	if err := db.QueryRow("PRAGMA user_version").Scan(&version); err != nil {
		return err
	}

	if version < 1 {
		err := inTx(db, func(tx *sql.Tx) error {
			have := map[string]bool{}
			rows, err := tx.Query("PRAGMA table_info(messages)")
			if err != nil {
				return err
			}
			for rows.Next() {
				var cid, notNull, pk int
				var name, typ string
				var dflt sql.NullString
				if err := rows.Scan(&cid, &name, &typ, &notNull, &dflt, &pk); err != nil {
					rows.Close()
					return err
				}
				have[name] = true
			}
			rows.Close()
			for _, c := range addedColumns {
				if !have[c.name] {
					if _, err := tx.Exec("ALTER TABLE messages ADD COLUMN " + c.name + " " + c.decl); err != nil {
						return err
					}
				}
			}
			for _, stmt := range []string{
				"CREATE INDEX IF NOT EXISTS idx_messages_chat_time ON messages(chat_jid, timestamp)",
				"CREATE INDEX IF NOT EXISTS idx_messages_time ON messages(timestamp)",
				"CREATE INDEX IF NOT EXISTS idx_messages_sender ON messages(sender)",
				"CREATE INDEX IF NOT EXISTS idx_chats_last_time ON chats(last_message_time)",
				"PRAGMA user_version = 1",
			} {
				if _, err := tx.Exec(stmt); err != nil {
					return err
				}
			}
			return nil
		})
		if err != nil {
			return fmt.Errorf("step 1 (columns and indexes): %v", err)
		}
	}

	if version < 2 {
		// Older versions stored each time with the computer's offset at that
		// moment (+09:00, -06:00, ...), which sorts wrong as text. Rewrite them
		// as UTC; the same moment, only written differently. Keep a copy first.
		var n int
		if err := db.QueryRow("SELECT (SELECT count(*) FROM messages) + (SELECT count(*) FROM chats)").Scan(&n); err != nil {
			return err
		}
		if n > 0 {
			backup := strings.TrimSuffix(path, ".db") + "-before-utc.db"
			if !fileExists(backup) {
				if _, err := db.Exec("VACUUM INTO ?", backup); err != nil {
					return fmt.Errorf("backing up before step 2: %v", err)
				}
				os.Chmod(backup, 0600)
			}
		}
		err := inTx(db, func(tx *sql.Tx) error {
			for _, stmt := range []string{
				`UPDATE messages SET timestamp = strftime('%Y-%m-%d %H:%M:%S+00:00', timestamp)
				 WHERE timestamp IS NOT NULL AND strftime('%Y-%m-%d %H:%M:%S+00:00', timestamp) IS NOT NULL`,
				`UPDATE chats SET last_message_time = strftime('%Y-%m-%d %H:%M:%S+00:00', last_message_time)
				 WHERE last_message_time IS NOT NULL AND strftime('%Y-%m-%d %H:%M:%S+00:00', last_message_time) IS NOT NULL`,
				// Older versions could leave a chat's time behind its newest message
				`UPDATE chats SET last_message_time = (SELECT max(timestamp) FROM messages
					WHERE chat_jid = chats.jid AND timestamp GLOB '[0-9][0-9][0-9][0-9]-*+00:00')
				 WHERE (SELECT max(timestamp) FROM messages
					WHERE chat_jid = chats.jid AND timestamp GLOB '[0-9][0-9][0-9][0-9]-*+00:00') > COALESCE(last_message_time, '')`,
				"PRAGMA user_version = 2",
			} {
				if _, err := tx.Exec(stmt); err != nil {
					return err
				}
			}
			return nil
		})
		if err != nil {
			return fmt.Errorf("step 2 (UTC times): %v", err)
		}
	}

	if version < 3 {
		// Names for people, copied from what whatsmeow knows (see names.go)
		err := inTx(db, func(tx *sql.Tx) error {
			for _, stmt := range []string{
				`CREATE TABLE IF NOT EXISTS contacts (
					jid TEXT PRIMARY KEY,
					phone TEXT,
					name TEXT NOT NULL,
					source TEXT NOT NULL
				)`,
				"PRAGMA user_version = 3",
			} {
				if _, err := tx.Exec(stmt); err != nil {
					return err
				}
			}
			return nil
		})
		if err != nil {
			return fmt.Errorf("step 3 (contacts): %v", err)
		}
	}

	if version < 4 {
		// What needs your attention (see attention.go). Rows saved before this
		// have no tag, reply or receipt data: meta.attention_since says from when.
		err := inTx(db, func(tx *sql.Tx) error {
			for _, stmt := range []string{
				"ALTER TABLE messages ADD COLUMN mentions_me BOOLEAN NOT NULL DEFAULT 0",
				"ALTER TABLE messages ADD COLUMN non_jid_mentions INTEGER NOT NULL DEFAULT 0",
				"ALTER TABLE messages ADD COLUMN quoted_id TEXT",
				"ALTER TABLE messages ADD COLUMN quotes_me BOOLEAN NOT NULL DEFAULT 0",
				"ALTER TABLE messages ADD COLUMN delivered_at TIMESTAMP",
				"ALTER TABLE messages ADD COLUMN read_at TIMESTAMP",
				"ALTER TABLE messages ADD COLUMN played_at TIMESTAMP",
				// NULL until WhatsApp says; muted_until is '', 'forever' or a UTC time
				"ALTER TABLE chats ADD COLUMN muted_until TEXT",
				"ALTER TABLE chats ADD COLUMN archived BOOLEAN",
				"ALTER TABLE chats ADD COLUMN pinned BOOLEAN",
				"CREATE INDEX IF NOT EXISTS idx_messages_attention ON messages(timestamp) WHERE " + attentionWhere,
				"CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT)",
				"INSERT OR IGNORE INTO meta VALUES ('attention_since', '" + dbTime(time.Now()) + "')",
				"PRAGMA user_version = 4",
			} {
				if _, err := tx.Exec(stmt); err != nil {
					return err
				}
			}
			return nil
		})
		if err != nil {
			return fmt.Errorf("step 4 (tags, receipts, chat state): %v", err)
		}
	}

	if version < 5 {
		// How long a voice note, audio or video is, so an agent can decide
		// whether to download and transcribe it
		err := inTx(db, func(tx *sql.Tx) error {
			for _, stmt := range []string{
				"ALTER TABLE messages ADD COLUMN media_seconds INTEGER NOT NULL DEFAULT 0",
				"ALTER TABLE messages ADD COLUMN is_voice_note BOOLEAN NOT NULL DEFAULT 0",
				"PRAGMA user_version = 5",
			} {
				if _, err := tx.Exec(stmt); err != nil {
					return err
				}
			}
			return nil
		})
		if err != nil {
			return fmt.Errorf("step 5 (media length): %v", err)
		}
	}

	if version < 6 {
		// What else WhatsApp sends (see phonestate.go and extras.go). Unread
		// counts start at meta.unread_since; older messages count as read.
		err := inTx(db, func(tx *sql.Tx) error {
			for _, stmt := range []string{
				"ALTER TABLE chats ADD COLUMN read_until TEXT",
				"ALTER TABLE chats ADD COLUMN marked_unread BOOLEAN NOT NULL DEFAULT 0",
				"ALTER TABLE chats ADD COLUMN disappearing_seconds INTEGER",
				"ALTER TABLE messages ADD COLUMN starred BOOLEAN NOT NULL DEFAULT 0",
				"ALTER TABLE messages ADD COLUMN forwarded_score INTEGER NOT NULL DEFAULT 0",
				"ALTER TABLE messages ADD COLUMN view_once BOOLEAN NOT NULL DEFAULT 0",
				"ALTER TABLE messages ADD COLUMN undecryptable TEXT",
				`CREATE TABLE IF NOT EXISTS reactions (message_id TEXT, chat_jid TEXT, sender TEXT, from_me BOOLEAN,
					emoji TEXT NOT NULL, at TIMESTAMP, PRIMARY KEY (message_id, chat_jid, sender))`,
				`CREATE TABLE IF NOT EXISTS poll_options (poll_id TEXT, chat_jid TEXT, idx INTEGER, name TEXT,
					PRIMARY KEY (poll_id, chat_jid, idx))`,
				`CREATE TABLE IF NOT EXISTS poll_votes (poll_id TEXT, chat_jid TEXT, voter TEXT, options TEXT NOT NULL,
					at TIMESTAMP, PRIMARY KEY (poll_id, chat_jid, voter))`,
				`CREATE TABLE IF NOT EXISTS calls (call_id TEXT PRIMARY KEY, caller TEXT, group_jid TEXT,
					is_video BOOLEAN, is_group BOOLEAN, offered_at TIMESTAMP, accepted_at TIMESTAMP,
					rejected_at TIMESTAMP, ended_at TIMESTAMP, end_reason TEXT)`,
				`CREATE TABLE IF NOT EXISTS group_changes (group_jid TEXT, at TIMESTAMP, by TEXT, kind TEXT, detail TEXT)`,
				"CREATE INDEX IF NOT EXISTS idx_group_changes ON group_changes(group_jid, at)",
				`CREATE TABLE IF NOT EXISTS labels (id TEXT PRIMARY KEY, name TEXT, color INTEGER, deleted BOOLEAN NOT NULL DEFAULT 0)`,
				`CREATE TABLE IF NOT EXISTS chat_labels (chat_jid TEXT, label_id TEXT, PRIMARY KEY (chat_jid, label_id))`,
				// Deletes from your phone found by the one-time full read: kept
				// here until you agree to apply them (see ApplyPendingDeletes)
				`CREATE TABLE IF NOT EXISTS pending_deletes (kind TEXT, chat_jid TEXT, message_id TEXT, until TEXT)`,
				"INSERT OR IGNORE INTO meta VALUES ('unread_since', '" + dbTime(time.Now()) + "')",
				"PRAGMA user_version = 6",
			} {
				if _, err := tx.Exec(stmt); err != nil {
					return err
				}
			}
			return nil
		})
		if err != nil {
			return fmt.Errorf("step 6 (unread, deletes, calls, reactions, polls, groups, labels): %v", err)
		}
	}
	return nil
}

func inTx(db *sql.DB, fn func(*sql.Tx) error) error {
	tx, err := db.Begin()
	if err != nil {
		return err
	}
	if err := fn(tx); err != nil {
		tx.Rollback()
		return err
	}
	return tx.Commit()
}

// StoreChat adds a chat or updates it: a name only replaces the old one when
// it is not empty, and the last message time only moves forward.
func (store *MessageStore) StoreChat(jid, name string, lastMessageTime time.Time) error {
	_, err := store.db.Exec(`
		INSERT INTO chats (jid, name, last_message_time) VALUES (?, ?, ?)
		ON CONFLICT(jid) DO UPDATE SET
			name = COALESCE(NULLIF(excluded.name, ''), chats.name),
			last_message_time = CASE
				WHEN chats.last_message_time IS NULL OR excluded.last_message_time > chats.last_message_time
				THEN excluded.last_message_time ELSE chats.last_message_time END`,
		jid, name, dbTime(lastMessageTime),
	)
	return err
}

// msgRow is one message as stored.
type msgRow struct {
	ID, ChatJID, Sender, Content string
	Time                         time.Time
	FromMe, Edited               bool
	MediaType, Filename, URL     string
	MediaKey, SHA256, EncSHA256  []byte
	Length                       uint64
	Seconds                      uint32 // voice notes, audio and video
	VoiceNote                    bool
	ViewOnce                     bool
	ForwardedScore               uint32 // 1 forwarded, 5 or more "forwarded many times"

	// Filled by noteAttention: does it tag you, tag without names, or reply to you
	MentionsMe, QuotesMe bool
	NonJIDMentions       uint32
	QuotedID             string
}

// What an incoming event does to the database
type changeKind int

const (
	changeNone     changeKind = iota
	changeStore               // a new message (or a history copy of one)
	changeEdit                // the author changed the text of TargetID
	changeRevoke              // the author deleted TargetID for everyone
	changeReaction            // someone reacted to TargetID (an empty emoji takes it back)
)

type msgChange struct {
	Kind     changeKind
	Row      msgRow // for changeStore; for edits and revokes, who did it and the new text
	TargetID string // for changeEdit and changeRevoke
}

// eventChange works out what a message event changes, without touching the
// client or the database, so it can be tested on its own.
func eventChange(evt *events.Message) msgChange {
	msg := evt.Message
	if msg == nil {
		return msgChange{}
	}
	row := msgRow{
		ID:      evt.Info.ID,
		ChatJID: evt.Info.Chat.String(),
		Sender:  evt.Info.Sender.User,
		Time:    evt.Info.Timestamp,
		FromMe:  evt.Info.IsFromMe,
		Edited:  evt.IsEdit,
	}

	if r := msg.GetReactionMessage(); r != nil {
		if r.GetKey().GetID() == "" {
			return msgChange{}
		}
		row.Content = r.GetText()
		return msgChange{Kind: changeReaction, Row: row, TargetID: r.GetKey().GetID()}
	}

	if pm := msg.GetProtocolMessage(); pm != nil {
		target := pm.GetKey().GetID()
		if target == "" {
			return msgChange{}
		}
		switch pm.GetType() {
		case waE2E.ProtocolMessage_MESSAGE_EDIT:
			row.Content = extractTextContent(pm.GetEditedMessage())
			if row.Content == "" {
				return msgChange{}
			}
			return msgChange{Kind: changeEdit, Row: row, TargetID: target}
		case waE2E.ProtocolMessage_REVOKE:
			return msgChange{Kind: changeRevoke, Row: row, TargetID: target}
		}
		return msgChange{}
	}

	row.Content = extractTextContent(msg)
	row.MediaType, row.Filename, row.URL, row.MediaKey, row.SHA256, row.EncSHA256, row.Length = extractMediaInfo(msg)
	row.Seconds, row.VoiceNote = mediaLength(msg)
	row.ViewOnce = evt.IsViewOnce
	if row.Content == "" && row.MediaType == "" {
		return msgChange{}
	}
	return msgChange{Kind: changeStore, Row: row}
}

// sameAuthor is SQL that is true when the stored message (messages.*) was
// written by the person in the bound is_from_me / sender / is-group values:
// nobody else may edit or delete it. Senders saved by older versions may be
// a whole JID (123@lid) instead of the user part (123).
const sameAuthor = `(messages.is_from_me = :from_me AND (:from_me = 1 OR :is_group = 0
	OR messages.sender = :sender OR substr(messages.sender, 1, length(:sender) + 1) = :sender || '@'))`

// Apply writes a change; for changeStore the chat must already exist.
func (store *MessageStore) Apply(c msgChange) (bool, error) {
	r := c.Row
	isGroup := 0
	if strings.HasSuffix(r.ChatJID, "@"+types.GroupServer) {
		isGroup = 1
	}
	author := []any{
		sql.Named("from_me", r.FromMe), sql.Named("sender", r.Sender), sql.Named("is_group", isGroup),
	}

	var res sql.Result
	var err error
	switch c.Kind {
	case changeStore:
		// A history sync can deliver a message again, or deliver its edited
		// version under the same ID. Keep the first time, never undo a
		// delete, and take new text only from the message's own author.
		res, err = store.db.Exec(`
			INSERT INTO messages (id, chat_jid, sender, content, timestamp, is_from_me, media_type,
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
				content = CASE WHEN messages.is_deleted = 0 AND `+sameAuthor+`
					THEN excluded.content ELSE messages.content END,
				is_edited = CASE WHEN messages.is_deleted = 0 AND `+sameAuthor+` AND excluded.is_edited = 1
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
					THEN excluded.file_length ELSE messages.file_length END`,
			append(author,
				sql.Named("id", r.ID), sql.Named("chat", r.ChatJID), sql.Named("content", r.Content),
				sql.Named("time", dbTime(r.Time)), sql.Named("media_type", r.MediaType),
				sql.Named("filename", r.Filename), sql.Named("url", r.URL), sql.Named("media_key", r.MediaKey),
				sql.Named("sha", r.SHA256), sql.Named("enc_sha", r.EncSHA256), sql.Named("length", r.Length),
				sql.Named("edited", r.Edited), sql.Named("mentions_me", r.MentionsMe),
				sql.Named("non_jid", r.NonJIDMentions), sql.Named("quoted_id", r.QuotedID),
				sql.Named("quotes_me", r.QuotesMe), sql.Named("seconds", r.Seconds),
				sql.Named("voice", r.VoiceNote), sql.Named("view_once", r.ViewOnce),
				sql.Named("fwd", r.ForwardedScore),
			)...,
		)
	case changeEdit:
		res, err = store.db.Exec(`
			UPDATE messages SET content = :content, is_edited = 1
			WHERE id = :target AND chat_jid = :chat AND is_deleted = 0 AND `+sameAuthor,
			append(author, sql.Named("content", r.Content), sql.Named("target", c.TargetID),
				sql.Named("chat", r.ChatJID))...,
		)
	case changeRevoke:
		// Keep the row so the conversation still reads in order, but drop
		// what the author took back, like WhatsApp shows it
		res, err = store.db.Exec(`
			UPDATE messages SET is_deleted = 1, content = '', url = '', media_key = NULL,
				file_sha256 = NULL, file_enc_sha256 = NULL, file_length = 0
			WHERE id = :target AND chat_jid = :chat AND `+sameAuthor,
			append(author, sql.Named("target", c.TargetID), sql.Named("chat", r.ChatJID))...,
		)
	case changeReaction:
		return store.SaveReaction(c.TargetID, r.ChatJID, r.Sender, r.FromMe, r.Content, r.Time)
	default:
		return false, nil
	}
	if err != nil {
		return false, err
	}
	n, _ := res.RowsAffected()
	return n > 0, nil
}
