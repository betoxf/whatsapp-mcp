package main

import (
	"testing"
	"time"

	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
)

func TestTypingIsFreshOnlyForAWhile(t *testing.T) {
	now := time.Unix(1000, 0)
	p := newPresenceWatch(nil, nil)
	p.now = func() time.Time { return now }
	lid, phone := types.NewJID("777", types.HiddenUserServer), types.NewJID("1001", types.DefaultUserServer)

	p.Handle(&events.ChatPresence{MessageSource: types.MessageSource{Chat: lid}, State: types.ChatPresenceComposing,
		Media: types.ChatPresenceMediaAudio})
	p.Handle(&events.Presence{From: phone, LastSeen: time.Unix(900, 0), Unavailable: true})

	st := p.Status([]types.JID{phone, lid}) // a person's two chats, watched together
	if st.Typing == nil || st.Typing.State != "recording" {
		t.Fatalf("typing: %+v", st.Typing)
	}
	if st.Online == nil || st.Online.Online || !st.Online.LastSeen.Equal(time.Unix(900, 0)) {
		t.Fatalf("online: %+v", st.Online)
	}
	now = now.Add(typingFresh + time.Second)
	if p.Status([]types.JID{lid}).Typing != nil {
		t.Error("old typing still shown")
	}
	p.Handle(&events.ChatPresence{MessageSource: types.MessageSource{Chat: lid}, State: types.ChatPresencePaused})
	if p.Status([]types.JID{lid}).Typing != nil {
		t.Error("stopped typing still shown")
	}
}

func TestGoingOnlineNeedsPermission(t *testing.T) {
	p := newPresenceWatch(nil, nil)
	jids := []types.JID{types.NewJID("1001", types.DefaultUserServer)}
	t.Setenv("WHATSAPP_ALLOW_ONLINE", "")
	if err := p.Watch(jids, time.Minute); err == nil {
		t.Fatal("went online without WHATSAPP_ALLOW_ONLINE")
	}
	t.Setenv("WHATSAPP_ALLOW_ONLINE", "1")
	t.Setenv("WHATSAPP_READ_ONLY", "1")
	if err := p.Watch(jids, time.Minute); err == nil {
		t.Fatal("went online in read-only mode")
	}
}
