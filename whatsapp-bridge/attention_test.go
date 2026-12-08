package main

import (
	"database/sql"
	"testing"
	"time"

	"go.mau.fi/whatsmeow/appstate"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	"google.golang.org/protobuf/proto"
)

var me = map[string]bool{"1555": true, "9001": true} // phone number and private ID

func saveWithAttention(t *testing.T, s *MessageStore, chat, id string, msg *waE2E.Message) {
	t.Helper()
	evt := textEvent(chat, "2000", id, "", false, time.Unix(1000, 0))
	evt.Message = msg
	c := eventChange(evt)
	noteAttention(&c.Row, msg, me)
	if err := s.StoreChat(c.Row.ChatJID, "", c.Row.Time); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Apply(c); err != nil {
		t.Fatal(err)
	}
}

func attention(t *testing.T, s *MessageStore, id string) (mentions bool, nonJID int, quoted string, quotesMe bool) {
	t.Helper()
	var q sql.NullString
	if err := s.db.QueryRow("SELECT mentions_me, non_jid_mentions, quoted_id, quotes_me FROM messages WHERE id = ?", id).
		Scan(&mentions, &nonJID, &q, &quotesMe); err != nil {
		t.Fatal(err)
	}
	return mentions, nonJID, q.String, quotesMe
}

func textWith(ci *waE2E.ContextInfo) *waE2E.Message {
	return &waE2E.Message{ExtendedTextMessage: &waE2E.ExtendedTextMessage{Text: proto.String("hi"), ContextInfo: ci}}
}

func TestTagsAndRepliesAreNoted(t *testing.T) {
	s := newStore(t)
	g := "120363@g.us"
	saveWithAttention(t, s, g, "byPhone", textWith(&waE2E.ContextInfo{MentionedJID: []string{"1555@s.whatsapp.net"}}))
	saveWithAttention(t, s, g, "byID", textWith(&waE2E.ContextInfo{MentionedJID: []string{"7@s.whatsapp.net", "9001@lid"}}))
	saveWithAttention(t, s, g, "other", textWith(&waE2E.ContextInfo{MentionedJID: []string{"7@s.whatsapp.net"}}))
	saveWithAttention(t, s, g, "all", textWith(&waE2E.ContextInfo{NonJIDMentions: proto.Uint32(1)}))
	saveWithAttention(t, s, g, "reply", textWith(&waE2E.ContextInfo{StanzaID: proto.String("M1"), Participant: proto.String("9001@lid")}))
	saveWithAttention(t, s, g, "replyOther", textWith(&waE2E.ContextInfo{StanzaID: proto.String("M2"), Participant: proto.String("7@lid")}))
	// A tag in a photo caption lives in the image message
	saveWithAttention(t, s, g, "photo", &waE2E.Message{ImageMessage: &waE2E.ImageMessage{
		Caption: proto.String("look"), URL: proto.String("u"),
		ContextInfo: &waE2E.ContextInfo{MentionedJID: []string{"1555@s.whatsapp.net"}}}})

	for id, want := range map[string]bool{"byPhone": true, "byID": true, "other": false, "photo": true} {
		if got, _, _, _ := attention(t, s, id); got != want {
			t.Errorf("%s: mentions_me = %v", id, got)
		}
	}
	if _, n, _, _ := attention(t, s, "all"); n != 1 {
		t.Errorf("non-JID mentions = %d", n)
	}
	if _, _, q, mine := attention(t, s, "reply"); q != "M1" || !mine {
		t.Errorf("reply: %q %v", q, mine)
	}
	if _, _, q, mine := attention(t, s, "replyOther"); q != "M2" || mine {
		t.Errorf("reply to someone else: %q %v", q, mine)
	}

	// The same message again from history, without its context, keeps the tag
	saveWithAttention(t, s, g, "byPhone", textWith(nil))
	if got, _, _, _ := attention(t, s, "byPhone"); !got {
		t.Error("a re-delivered message lost its tag")
	}
}

func TestReceiptsMarkOnlyYourMessagesAndKeepTheFirstTime(t *testing.T) {
	s := newStore(t)
	chat := "2000@s.whatsapp.net"
	save(t, s, textEvent(chat, "1555", "mine", "hello", true, time.Unix(1000, 0)))
	save(t, s, textEvent(chat, "2000", "theirs", "hey", false, time.Unix(1001, 0)))

	t1, t2, t3 := time.Unix(2000, 0), time.Unix(3000, 0), time.Unix(4000, 0)
	for _, r := range []struct {
		kind types.ReceiptType
		at   time.Time
	}{{types.ReceiptTypeDelivered, t1}, {types.ReceiptTypeRead, t2}, {types.ReceiptTypeRead, t3}, {types.ReceiptTypePlayed, t3}} {
		if _, err := s.ApplyReceipt([]types.MessageID{"mine", "theirs"}, r.kind, r.at); err != nil {
			t.Fatal(err)
		}
	}
	var delivered, read, played string
	s.db.QueryRow("SELECT delivered_at || '', read_at || '', played_at || '' FROM messages WHERE id = 'mine'").
		Scan(&delivered, &read, &played)
	if delivered != dbTime(t1) || read != dbTime(t2) || played != dbTime(t3) {
		t.Errorf("mine: delivered %s, read %s, played %s", delivered, read, played)
	}
	var n int
	s.db.QueryRow("SELECT count(*) FROM messages WHERE id = 'theirs' AND read_at IS NOT NULL").Scan(&n)
	if n != 0 {
		t.Error("a receipt marked someone else's message")
	}
	// Read alone also means delivered
	save(t, s, textEvent(chat, "1555", "mine2", "again", true, time.Unix(5000, 0)))
	s.ApplyReceipt([]types.MessageID{"mine2"}, types.ReceiptTypeRead, t3)
	s.db.QueryRow("SELECT delivered_at || '' FROM messages WHERE id = 'mine2'").Scan(&delivered)
	if delivered != dbTime(t3) {
		t.Errorf("read without delivered: %q", delivered)
	}
}

func TestChatStateReachesBothOfAPersonsChats(t *testing.T) {
	s := newStore(t)
	for _, jid := range []string{"777@lid", "1001@s.whatsapp.net", "120363@g.us", "5@s.whatsapp.net"} {
		s.StoreChat(jid, "x", time.Unix(1, 0))
	}
	s.ReplaceContacts([]contactRow{
		{"777@lid", "1001", "Sam", sourceContact}, {"1001@s.whatsapp.net", "1001", "Sam", sourceContact},
	})
	if n, err := s.SetChatState(types.NewJID("1001", types.DefaultUserServer), "muted_until", "forever"); err != nil || n != 2 {
		t.Fatalf("muted %d chats: %v", n, err)
	}
	s.SetChatState(types.NewJID("120363", types.GroupServer), "archived", true)
	if _, err := s.SetChatState(types.NewJID("1", types.GroupServer), "name", "x"); err == nil {
		t.Fatal("any column could be set")
	}
	s.FinishChatState(appstate.WAPatchRegularHigh)
	s.FinishChatState(appstate.WAPatchRegularLow)

	got := map[string]string{}
	rows, _ := s.db.Query("SELECT jid, muted_until || '/' || archived || '/' || pinned FROM chats")
	for rows.Next() {
		var j, v string
		rows.Scan(&j, &v)
		got[j] = v
	}
	rows.Close()
	want := map[string]string{
		"777@lid": "forever/0/0", "1001@s.whatsapp.net": "forever/0/0",
		"120363@g.us": "/1/0", "5@s.whatsapp.net": "/0/0",
	}
	for j, v := range want {
		if got[j] != v {
			t.Errorf("%s: %q, want %q", j, got[j], v)
		}
	}
}

func TestVoiceNoteLengthIsSaved(t *testing.T) {
	s := newStore(t)
	evt := textEvent("2000@s.whatsapp.net", "2000", "v1", "", false, time.Unix(1000, 0))
	evt.Message = &waE2E.Message{AudioMessage: &waE2E.AudioMessage{URL: proto.String("u"), Seconds: proto.Uint32(42), PTT: proto.Bool(true)}}
	save(t, s, evt)
	var secs int
	var voice bool
	s.db.QueryRow("SELECT media_seconds, is_voice_note FROM messages WHERE id = 'v1'").Scan(&secs, &voice)
	if secs != 42 || !voice {
		t.Fatalf("seconds %d, voice note %v", secs, voice)
	}
}

func TestMuteValue(t *testing.T) {
	end := time.Date(2026, 12, 9, 8, 0, 0, 0, time.UTC)
	for _, c := range []struct {
		muted bool
		end   int64
		want  string
	}{{false, 0, ""}, {true, -1, "forever"}, {true, 0, "forever"}, {true, end.UnixMilli(), dbTime(end)}} {
		if got := muteValue(c.muted, c.end); got != c.want {
			t.Errorf("muteValue(%v, %d) = %q", c.muted, c.end, got)
		}
	}
}
