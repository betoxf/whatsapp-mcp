package main

import (
	"database/sql"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	waCommon "go.mau.fi/whatsmeow/proto/waCommon"
	waE2E "go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
	"google.golang.org/protobuf/proto"
)

const group = "120363@g.us"

func newStore(t *testing.T) *MessageStore {
	t.Helper()
	s, err := openMessageStore(filepath.Join(t.TempDir(), "messages.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { s.Close() })
	return s
}

func textEvent(chat, sender, id, text string, fromMe bool, at time.Time) *events.Message {
	c, _ := types.ParseJID(chat)
	return &events.Message{
		Info: types.MessageInfo{
			MessageSource: types.MessageSource{
				Chat: c, Sender: types.NewJID(sender, types.DefaultUserServer), IsFromMe: fromMe,
				IsGroup: c.Server == types.GroupServer,
			},
			ID: id, Timestamp: at,
		},
		Message: &waE2E.Message{Conversation: proto.String(text)},
	}
}

func protocolEvent(chat, sender, id, target string, fromMe bool, kind waE2E.ProtocolMessage_Type, newText string) *events.Message {
	evt := textEvent(chat, sender, id, "", fromMe, time.Unix(2000, 0))
	pm := &waE2E.ProtocolMessage{Type: kind.Enum(), Key: &waCommon.MessageKey{ID: proto.String(target)}}
	if newText != "" {
		pm.EditedMessage = &waE2E.Message{Conversation: proto.String(newText)}
	}
	evt.Message = &waE2E.Message{ProtocolMessage: pm}
	return evt
}

func save(t *testing.T, s *MessageStore, evt *events.Message) bool {
	t.Helper()
	c := eventChange(evt)
	if c.Kind == changeStore {
		if err := s.StoreChat(c.Row.ChatJID, "", c.Row.Time); err != nil {
			t.Fatal(err)
		}
	}
	ok, err := s.Apply(c)
	if err != nil {
		t.Fatal(err)
	}
	return ok
}

func row(t *testing.T, s *MessageStore, id string) (content, ts string, edited, deleted bool) {
	t.Helper()
	err := s.db.QueryRow("SELECT content, timestamp || '', is_edited, is_deleted FROM messages WHERE id = ?", id).
		Scan(&content, &ts, &edited, &deleted)
	if err != nil {
		t.Fatal(err)
	}
	return
}

func TestTimesAreStoredAsUTC(t *testing.T) {
	s := newStore(t)
	seoul := time.FixedZone("KST", 9*3600)
	save(t, s, textEvent("111@s.whatsapp.net", "111", "M1", "hi", false, time.Date(2026, 12, 8, 9, 0, 0, 0, seoul)))
	if _, ts, _, _ := row(t, s, "M1"); ts != "2026-12-08 00:00:00+00:00" {
		t.Fatalf("timestamp = %q", ts)
	}
}

func TestChatKeepsNameAndNewestTime(t *testing.T) {
	s := newStore(t)
	late, early := time.Unix(2000, 0), time.Unix(1000, 0)
	for _, step := range []struct {
		name string
		at   time.Time
	}{{"Alice", late}, {"", early}, {"Alice B", early}} {
		if err := s.StoreChat("111@s.whatsapp.net", step.name, step.at); err != nil {
			t.Fatal(err)
		}
	}
	var name, last string
	s.db.QueryRow("SELECT name, last_message_time || '' FROM chats").Scan(&name, &last)
	if name != "Alice B" || last != dbTime(late) {
		t.Fatalf("got %q %q", name, last)
	}
}

func TestEditsAndDeletesOnlyByTheAuthor(t *testing.T) {
	s := newStore(t)
	save(t, s, textEvent(group, "111", "G1", "meet at 5", false, time.Unix(1000, 0)))

	// Another member cannot rewrite or delete it
	if save(t, s, protocolEvent(group, "222", "X1", "G1", false, waE2E.ProtocolMessage_MESSAGE_EDIT, "meet at 9")) {
		t.Fatal("another member's edit was applied")
	}
	if save(t, s, protocolEvent(group, "222", "X2", "G1", false, waE2E.ProtocolMessage_REVOKE, "")) {
		t.Fatal("another member's delete was applied")
	}
	// Nor can I, since I did not write it
	if save(t, s, protocolEvent(group, "999", "X3", "G1", true, waE2E.ProtocolMessage_MESSAGE_EDIT, "mine now")) {
		t.Fatal("my edit of someone else's message was applied")
	}
	if c, _, _, _ := row(t, s, "G1"); c != "meet at 5" {
		t.Fatalf("content = %q", c)
	}

	// The author can
	if !save(t, s, protocolEvent(group, "111", "X4", "G1", false, waE2E.ProtocolMessage_MESSAGE_EDIT, "meet at 6")) {
		t.Fatal("author's edit was not applied")
	}
	if c, ts, edited, _ := row(t, s, "G1"); c != "meet at 6" || !edited || ts != dbTime(time.Unix(1000, 0)) {
		t.Fatalf("after edit: %q edited=%v time=%q", c, edited, ts)
	}
	if !save(t, s, protocolEvent(group, "111", "X5", "G1", false, waE2E.ProtocolMessage_REVOKE, "")) {
		t.Fatal("author's delete was not applied")
	}
	// A history sync delivering the old text again does not bring it back
	save(t, s, textEvent(group, "111", "G1", "meet at 5", false, time.Unix(1000, 0)))
	if c, _, _, deleted := row(t, s, "G1"); c != "" || !deleted {
		t.Fatalf("after delete: %q deleted=%v", c, deleted)
	}
}

func TestOlderWholeJIDSenderStillCountsAsAuthor(t *testing.T) {
	s := newStore(t)
	s.StoreChat(group, "Team", time.Unix(1000, 0))
	s.db.Exec(`INSERT INTO messages (id, chat_jid, sender, content, timestamp, is_from_me)
		VALUES ('OLD', ?, '111@lid', 'old text', ?, 0)`, group, dbTime(time.Unix(1000, 0)))
	evt := protocolEvent(group, "111", "X1", "OLD", false, waE2E.ProtocolMessage_MESSAGE_EDIT, "new text")
	evt.Info.Sender = types.NewJID("111", types.HiddenUserServer)
	if !save(t, s, evt) {
		t.Fatal("edit by the same person was refused")
	}
	// "11" is a different person even though "111@lid" starts with it
	s.db.Exec("UPDATE messages SET content = 'old text' WHERE id = 'OLD'")
	if save(t, s, protocolEvent(group, "11", "X2", "OLD", false, waE2E.ProtocolMessage_MESSAGE_EDIT, "hijack")) {
		t.Fatal("edit by a sender whose number is a prefix was applied")
	}
}

func TestHistoryRedeliveryKeepsFirstTimeAndTakesEditedText(t *testing.T) {
	s := newStore(t)
	save(t, s, textEvent("111@s.whatsapp.net", "111", "H1", "draft", false, time.Unix(1000, 0)))
	// ParseWebMessage hands an edit over as the original ID with the new text
	edited := textEvent("111@s.whatsapp.net", "111", "H1", "final", false, time.Unix(5000, 0))
	edited.IsEdit = true
	save(t, s, edited)
	if c, ts, e, _ := row(t, s, "H1"); c != "final" || !e || ts != dbTime(time.Unix(1000, 0)) {
		t.Fatalf("got %q edited=%v time=%q", c, e, ts)
	}
}

func TestSentMediaIsStoredWithWhatDownloadNeeds(t *testing.T) {
	s := newStore(t)
	evt := textEvent("111@s.whatsapp.net", "999", "S1", "", true, time.Unix(1000, 0))
	evt.Message = &waE2E.Message{ImageMessage: &waE2E.ImageMessage{
		Caption: proto.String("the truck"), URL: proto.String("https://mmg.whatsapp.net/v/x.enc?oh=1"),
		MediaKey: []byte{1}, FileSHA256: []byte{2}, FileEncSHA256: []byte{3}, FileLength: proto.Uint64(10),
	}}
	save(t, s, evt)
	mt, _, url, key, sha, enc, n, err := s.GetMediaInfo("S1", "111@s.whatsapp.net")
	if err != nil || mt != "image" || url == "" || len(key) == 0 || len(sha) == 0 || len(enc) == 0 || n != 10 {
		t.Fatalf("media info: %v %q %q %v", err, mt, url, n)
	}
	if c, _, _, _ := row(t, s, "S1"); c != "the truck" {
		t.Fatalf("caption = %q", c)
	}
}

func TestMessagesWithNoTextOfTheirOwn(t *testing.T) {
	for _, tc := range []struct {
		msg  *waE2E.Message
		want string
	}{
		{&waE2E.Message{LocationMessage: &waE2E.LocationMessage{DegreesLatitude: proto.Float64(31.99), DegreesLongitude: proto.Float64(-102.07), Name: proto.String("Yard")}}, "[location] 31.990000,-102.070000 Yard"},
		{&waE2E.Message{ContactMessage: &waE2E.ContactMessage{DisplayName: proto.String("Eduardo")}}, "[contact] Eduardo"},
		{&waE2E.Message{PollCreationMessageV3: &waE2E.PollCreationMessage{Name: proto.String("Lunch?"), Options: []*waE2E.PollCreationMessage_Option{{OptionName: proto.String("Yes")}, {OptionName: proto.String("No")}}}}, "[poll] Lunch?: Yes / No"},
	} {
		if got := extractTextContent(tc.msg); got != tc.want {
			t.Errorf("got %q, want %q", got, tc.want)
		}
	}
	sticker := &waE2E.Message{StickerMessage: &waE2E.StickerMessage{URL: proto.String("u")}}
	if mt, _, _, _, _, _, _ := extractMediaInfo(sticker); mt != "sticker" {
		t.Errorf("sticker media type = %q", mt)
	}
}

// An older database: no edit/delete or media columns, times in two offsets, a NULL
func TestMigrationFromAnOlderDatabase(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "messages.db")
	old, err := sql.Open("sqlite3", "file:"+path)
	if err != nil {
		t.Fatal(err)
	}
	_, err = old.Exec(`
		CREATE TABLE chats (jid TEXT PRIMARY KEY, name TEXT, last_message_time TIMESTAMP);
		CREATE TABLE messages (id TEXT, chat_jid TEXT, sender TEXT, content TEXT, timestamp TIMESTAMP,
			is_from_me BOOLEAN, PRIMARY KEY (id, chat_jid), FOREIGN KEY (chat_jid) REFERENCES chats(jid));
		INSERT INTO chats VALUES ('a@s.whatsapp.net', 'A', '2026-12-08 09:00:00+09:00'), ('b@s.whatsapp.net', 'B', NULL);
		INSERT INTO messages VALUES
			('1', 'a@s.whatsapp.net', 'a', 'korea', '2026-12-08 09:00:00+09:00', 0),
			('2', 'a@s.whatsapp.net', 'a', 'texas', '2026-12-07 18:30:00-06:00', 0),
			('3', 'a@s.whatsapp.net', 'a', 'odd', 'not a time', 0);`)
	old.Close()
	if err != nil {
		t.Fatal(err)
	}

	for i := 0; i < 2; i++ { // opening twice must not change anything again
		s, err := openMessageStore(path)
		if err != nil {
			t.Fatal(err)
		}
		var version int
		s.db.QueryRow("PRAGMA user_version").Scan(&version)
		if version != 5 {
			t.Fatalf("user_version = %d", version)
		}
		if _, err := s.db.Exec("SELECT jid, phone, name, source FROM contacts"); err != nil {
			t.Fatalf("contacts table: %v", err)
		}
		var since string
		if s.db.QueryRow("SELECT value FROM meta WHERE key = 'attention_since'").Scan(&since); since == "" {
			t.Fatal("no attention_since")
		}
		got := map[string]string{}
		rows, _ := s.db.Query("SELECT id, timestamp || '' FROM messages")
		for rows.Next() {
			var id, ts string
			rows.Scan(&id, &ts)
			got[id] = ts
		}
		rows.Close()
		// 09:00 in Seoul and 18:30 the day before in Texas are both written in UTC now,
		// and sort in the order they happened
		if got["1"] != "2026-12-08 00:00:00+00:00" || got["2"] != "2026-12-08 00:30:00+00:00" || got["3"] != "not a time" {
			t.Fatalf("times: %v", got)
		}
		var last sql.NullString
		s.db.QueryRow("SELECT last_message_time || '' FROM chats WHERE jid = 'b@s.whatsapp.net'").Scan(&last)
		if last.Valid {
			t.Fatalf("NULL time became %q", last.String)
		}
		// Chat A said 09:00 Seoul, but its newest message is 18:30 Texas the day before = 00:30 UTC
		s.db.QueryRow("SELECT last_message_time || '' FROM chats WHERE jid = 'a@s.whatsapp.net'").Scan(&last)
		if last.String != "2026-12-08 00:30:00+00:00" {
			t.Fatalf("chat time = %q, want its newest message's", last.String)
		}
		// The new columns work on old rows
		if !save(t, s, protocolEvent("a@s.whatsapp.net", "a", "X", "1", false, waE2E.ProtocolMessage_REVOKE, "")) {
			t.Fatal("revoke on a migrated row failed")
		}
		s.Close()
	}

	backup := filepath.Join(dir, "messages-before-utc.db")
	info, err := os.Stat(backup)
	if err != nil {
		t.Fatal("no backup before rewriting times:", err)
	}
	if info.Mode().Perm() != 0600 {
		t.Fatalf("backup mode %v", info.Mode().Perm())
	}
	b, _ := sql.Open("sqlite3", "file:"+backup+"?mode=ro")
	defer b.Close()
	var ts string
	b.QueryRow("SELECT timestamp || '' FROM messages WHERE id = '1'").Scan(&ts)
	if !strings.HasSuffix(ts, "+09:00") {
		t.Fatalf("backup holds %q, want the original time", ts)
	}
}
