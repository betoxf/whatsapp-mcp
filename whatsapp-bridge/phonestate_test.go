package main

import (
	"strings"
	"testing"
	"time"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/proto/waCommon"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
	waLog "go.mau.fi/whatsmeow/util/log"
	"google.golang.org/protobuf/proto"
)

func count(t *testing.T, s *MessageStore, query string, args ...any) int {
	t.Helper()
	var n int
	if err := s.db.QueryRow(query, args...).Scan(&n); err != nil {
		t.Fatal(err)
	}
	return n
}

// Sam has a phone-number chat and a private-ID chat
func samStore(t *testing.T) *MessageStore {
	s := newStore(t)
	s.ReplaceContacts([]contactRow{
		{"777@lid", "1001", "Sam", sourceContact}, {"1001@s.whatsapp.net", "1001", "Sam", sourceContact},
	})
	save(t, s, textEvent("1001@s.whatsapp.net", "1001", "a", "old", false, time.Unix(1000, 0)))
	save(t, s, textEvent("777@lid", "777", "b", "older starred", false, time.Unix(900, 0)))
	save(t, s, textEvent("777@lid", "777", "c", "newer", false, time.Unix(3000, 0)))
	s.SetStarred(types.NewJID("1001", types.DefaultUserServer), "b", true)
	return s
}

var sam = types.NewJID("1001", types.DefaultUserServer)

func TestReadUntilCoversBothChatsAndOnlyMovesForward(t *testing.T) {
	s := samStore(t)
	if n, _ := s.MarkReadMessages(sam, []types.MessageID{"c"}); n != 2 {
		t.Fatalf("marked %d chats", n)
	}
	s.MarkReadUntil(sam, time.Unix(1, 0))
	if got := count(t, s, "SELECT count(*) FROM chats WHERE read_until = ?", dbTime(time.Unix(3000, 0))); got != 2 {
		t.Fatalf("read_until went back: %d", got)
	}
	s.SetMarkedUnread(sam, true)
	if count(t, s, "SELECT count(*) FROM chats WHERE marked_unread = 1") != 2 {
		t.Fatal("marked unread")
	}
}

func TestPhoneDeletes(t *testing.T) {
	s := samStore(t)
	if n, _ := s.DeleteForMe(types.NewJID("777", types.HiddenUserServer), "a"); n != 1 {
		t.Fatalf("delete for me found %d in the other chat", n)
	}
	// Clearing up to 2000 keeps the starred message and the newer one
	s.ClearChat(sam, time.Unix(2000, 0), false)
	if got := count(t, s, "SELECT count(*) FROM messages"); got != 2 {
		t.Fatalf("after clear: %d messages", got)
	}
	// Deleting the chat up to 2000 removes the starred one, but a newer message keeps the chat
	s.ClearChat(sam, time.Unix(2000, 0), true)
	if count(t, s, "SELECT count(*) FROM messages") != 1 || count(t, s, "SELECT count(*) FROM chats WHERE jid = '777@lid'") != 1 {
		t.Fatal("delete chat removed newer messages or their chat")
	}
	s.ClearChat(sam, time.Unix(5000, 0), true)
	if count(t, s, "SELECT count(*) FROM chats") != 0 {
		t.Fatal("empty deleted chats remain")
	}
}

func TestOldDeletesWaitUntilApplied(t *testing.T) {
	s := samStore(t)
	logger := waLog.Noop
	handlePhoneStateEvent(s, &events.DeleteChat{JID: sam, Timestamp: time.Unix(5000, 0), FromFullSync: true}, logger)
	handlePhoneStateEvent(s, &events.DeleteForMe{ChatJID: sam, MessageID: "a", FromFullSync: true}, logger)
	if count(t, s, "SELECT count(*) FROM messages") != 3 {
		t.Fatal("a delete from the full read removed messages before it was agreed")
	}
	msgs, chats, err := s.PendingDeletes()
	if err != nil || msgs != 3 || chats != 2 {
		t.Fatalf("pending: %d messages in %d chats (%v)", msgs, chats, err)
	}
	if n, err := s.ApplyPendingDeletes(); err != nil || n != 3 {
		t.Fatalf("applied %d (%v)", n, err)
	}
	if count(t, s, "SELECT count(*) FROM pending_deletes") != 0 || count(t, s, "SELECT count(*) FROM messages") != 0 {
		t.Fatal("queue or messages left")
	}
}

func TestReactions(t *testing.T) {
	s := samStore(t)
	react := func(who, emoji string, at int64) {
		evt := textEvent("1001@s.whatsapp.net", who, "r"+who, "", false, time.Unix(at, 0))
		evt.Message = &waE2E.Message{ReactionMessage: &waE2E.ReactionMessage{
			Key: &waCommon.MessageKey{ID: proto.String("a")}, Text: proto.String(emoji)}}
		save(t, s, evt)
	}
	react("1001", "👍", 10)
	react("2002", "❤️", 11)
	react("1001", "😂", 12) // changes their reaction
	if got := count(t, s, "SELECT count(*) FROM reactions WHERE message_id = 'a'"); got != 2 {
		t.Fatalf("%d reactions", got)
	}
	react("2002", "", 13) // takes it back
	var emoji string
	s.db.QueryRow("SELECT group_concat(emoji) FROM reactions").Scan(&emoji)
	if emoji != "😂" {
		t.Fatalf("reactions now %q", emoji)
	}
	// A deleted message takes its reactions with it
	s.DeleteForMe(sam, "a")
	if count(t, s, "SELECT count(*) FROM reactions") != 0 {
		t.Fatal("reactions of a deleted message stayed")
	}
}

func TestPollVoteUnderTheOtherChatID(t *testing.T) {
	s := samStore(t)
	s.SavePollOptions("Q", "15550001@s.whatsapp.net", []string{"1. Red", "2. Blue"})
	s.SavePollVote("Q", "9990001@lid", "9990001", whatsmeow.HashPollOptions([]string{"2. Blue"}), time.Unix(10, 0))
	var chat, opts string
	s.db.QueryRow("SELECT chat_jid, options FROM poll_votes WHERE poll_id = 'Q'").Scan(&chat, &opts)
	if chat != "15550001@s.whatsapp.net" || opts != `["2. Blue"]` {
		t.Fatalf("vote saved as %s %s", chat, opts)
	}
}

func TestPollVotes(t *testing.T) {
	s := samStore(t)
	s.SavePollOptions("P", "120363@g.us", []string{"Monday", "Tuesday"})
	tuesday := whatsmeow.HashPollOptions([]string{"Tuesday"})
	s.SavePollVote("P", "120363@g.us", "1001", whatsmeow.HashPollOptions([]string{"Monday"}), time.Unix(10, 0))
	s.SavePollVote("P", "120363@g.us", "1001", tuesday, time.Unix(20, 0))
	s.SavePollVote("P", "120363@g.us", "1001", whatsmeow.HashPollOptions([]string{"Monday"}), time.Unix(15, 0)) // older, ignored
	var opts string
	s.db.QueryRow("SELECT options FROM poll_votes WHERE voter = '1001'").Scan(&opts)
	if opts != `["Tuesday"]` {
		t.Fatalf("vote %s", opts)
	}
	s.SavePollVote("P", "120363@g.us", "1001", nil, time.Unix(30, 0))
	if count(t, s, "SELECT count(*) FROM poll_votes") != 0 {
		t.Fatal("withdrawn vote stayed")
	}
}

func TestUndecryptablePlaceholderIsReplaced(t *testing.T) {
	s := newStore(t)
	info := types.MessageInfo{MessageSource: types.MessageSource{
		Chat: types.NewJID("2000", types.DefaultUserServer), Sender: types.NewJID("2000", types.DefaultUserServer)},
		ID: "X", Timestamp: time.Unix(100, 0)}
	s.SaveUndecryptable(&events.UndecryptableMessage{Info: info})
	if count(t, s, "SELECT count(*) FROM messages WHERE undecryptable IS NOT NULL") != 1 {
		t.Fatal("no placeholder")
	}
	save(t, s, textEvent("2000@s.whatsapp.net", "2000", "X", "it arrived", false, time.Unix(100, 0)))
	content, _, _, _ := row(t, s, "X")
	if content != "it arrived" || count(t, s, "SELECT count(*) FROM messages WHERE undecryptable IS NOT NULL") != 0 {
		t.Fatalf("placeholder not replaced: %q", content)
	}
	// And a late placeholder never hides a real message
	s.SaveUndecryptable(&events.UndecryptableMessage{Info: info})
	if content, _, _, _ := row(t, s, "X"); content != "it arrived" {
		t.Fatal("placeholder overwrote the message")
	}
}

func TestCalls(t *testing.T) {
	s := newStore(t)
	meta := types.BasicCallMeta{From: types.NewJID("2000", types.DefaultUserServer), CallID: "C1", Timestamp: time.Unix(100, 0)}
	logger := waLog.Noop
	handleCallEvent(s, &events.CallOfferNotice{BasicCallMeta: meta, Media: "video"}, logger)
	meta.Timestamp = time.Unix(130, 0)
	handleCallEvent(s, &events.CallTerminate{BasicCallMeta: meta, Reason: "timeout"}, logger)
	var caller, reason string
	var video bool
	s.db.QueryRow("SELECT caller, is_video, end_reason FROM calls WHERE call_id = 'C1' AND accepted_at IS NULL AND ended_at IS NOT NULL").
		Scan(&caller, &video, &reason)
	if caller != "2000" || !video || reason != "timeout" {
		t.Fatalf("call: %s %v %s", caller, video, reason)
	}
}

func TestGroupChanges(t *testing.T) {
	s := newStore(t)
	s.StoreChat("120363@g.us", "Old", time.Unix(1, 0))
	by := types.NewJID("2000", types.DefaultUserServer)
	handleGroupInfo(s, &events.GroupInfo{JID: types.NewJID("120363", types.GroupServer), Sender: &by, Timestamp: time.Unix(5, 0),
		Name: &types.GroupName{Name: "Yard crew"}, Join: []types.JID{types.NewJID("3000", types.DefaultUserServer)},
		Ephemeral: &types.GroupEphemeral{IsEphemeral: true, DisappearingTimer: 86400}}, waLog.Noop)
	if count(t, s, "SELECT count(*) FROM group_changes WHERE by = '2000'") != 3 {
		t.Fatal("changes not recorded")
	}
	if count(t, s, "SELECT count(*) FROM chats WHERE name = 'Yard crew' AND disappearing_seconds = 86400") != 1 {
		t.Fatal("name or timer not updated")
	}
}

func TestForwardedAndViewOnce(t *testing.T) {
	s := newStore(t)
	evt := textEvent("2000@s.whatsapp.net", "2000", "F", "", false, time.Unix(1, 0))
	evt.Message = textWith(&waE2E.ContextInfo{IsForwarded: proto.Bool(true), ForwardingScore: proto.Uint32(7)})
	evt.IsViewOnce = true
	c := eventChange(evt)
	noteAttention(&c.Row, evt.Message, me)
	s.StoreChat(c.Row.ChatJID, "", c.Row.Time)
	s.Apply(c)
	if count(t, s, "SELECT count(*) FROM messages WHERE forwarded_score = 7 AND view_once = 1") != 1 {
		t.Fatal("forwarded or view once not saved")
	}
}

func TestBlockedNumbersOncePerPerson(t *testing.T) {
	pn := types.JID{User: "15550001", Server: types.DefaultUserServer}
	lid := types.JID{User: "9990001", Server: types.HiddenUserServer}
	other := types.JID{User: "15550002", Server: types.DefaultUserServer}
	got := blockedNumbers([]types.BlocklistItem{{PN: pn}, {PN: pn, LID: lid}, {LID: lid}, {PN: other}})
	if strings.Join(got, ",") != "15550001,15550002" {
		t.Fatalf("got %v", got)
	}
}
