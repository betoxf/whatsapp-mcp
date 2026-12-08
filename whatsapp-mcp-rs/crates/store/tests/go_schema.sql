CREATE TABLE chats (
			jid TEXT PRIMARY KEY,
			name TEXT,
			last_message_time TIMESTAMP
		, muted_until TEXT, archived BOOLEAN, pinned BOOLEAN, read_until TEXT, marked_unread BOOLEAN NOT NULL DEFAULT 0, disappearing_seconds INTEGER);
CREATE TABLE messages (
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
			is_deleted BOOLEAN NOT NULL DEFAULT 0, mentions_me BOOLEAN NOT NULL DEFAULT 0, non_jid_mentions INTEGER NOT NULL DEFAULT 0, quoted_id TEXT, quotes_me BOOLEAN NOT NULL DEFAULT 0, delivered_at TIMESTAMP, read_at TIMESTAMP, played_at TIMESTAMP, media_seconds INTEGER NOT NULL DEFAULT 0, is_voice_note BOOLEAN NOT NULL DEFAULT 0, starred BOOLEAN NOT NULL DEFAULT 0, forwarded_score INTEGER NOT NULL DEFAULT 0, view_once BOOLEAN NOT NULL DEFAULT 0, undecryptable TEXT,
			PRIMARY KEY (id, chat_jid),
			FOREIGN KEY (chat_jid) REFERENCES chats(jid)
		);
CREATE INDEX idx_messages_chat_time ON messages(chat_jid, timestamp);
CREATE INDEX idx_messages_time ON messages(timestamp);
CREATE INDEX idx_messages_sender ON messages(sender);
CREATE INDEX idx_chats_last_time ON chats(last_message_time);
CREATE TABLE contacts (
					jid TEXT PRIMARY KEY,
					phone TEXT,
					name TEXT NOT NULL,
					source TEXT NOT NULL
				);
CREATE INDEX idx_messages_attention ON messages(timestamp) WHERE mentions_me = 1 OR non_jid_mentions > 0 OR quotes_me = 1;
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE reactions (message_id TEXT, chat_jid TEXT, sender TEXT, from_me BOOLEAN,
					emoji TEXT NOT NULL, at TIMESTAMP, PRIMARY KEY (message_id, chat_jid, sender));
CREATE TABLE poll_options (poll_id TEXT, chat_jid TEXT, idx INTEGER, name TEXT,
					PRIMARY KEY (poll_id, chat_jid, idx));
CREATE TABLE poll_votes (poll_id TEXT, chat_jid TEXT, voter TEXT, options TEXT NOT NULL,
					at TIMESTAMP, PRIMARY KEY (poll_id, chat_jid, voter));
CREATE TABLE calls (call_id TEXT PRIMARY KEY, caller TEXT, group_jid TEXT,
					is_video BOOLEAN, is_group BOOLEAN, offered_at TIMESTAMP, accepted_at TIMESTAMP,
					rejected_at TIMESTAMP, ended_at TIMESTAMP, end_reason TEXT);
CREATE TABLE group_changes (group_jid TEXT, at TIMESTAMP, by TEXT, kind TEXT, detail TEXT);
CREATE INDEX idx_group_changes ON group_changes(group_jid, at);
CREATE TABLE labels (id TEXT PRIMARY KEY, name TEXT, color INTEGER, deleted BOOLEAN NOT NULL DEFAULT 0);
CREATE TABLE chat_labels (chat_jid TEXT, label_id TEXT, PRIMARY KEY (chat_jid, label_id));
CREATE TABLE pending_deletes (kind TEXT, chat_jid TEXT, message_id TEXT, until TEXT);
