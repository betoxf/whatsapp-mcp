package main

// Typing and online status, while you wait for someone. WhatsApp only sends
// these to devices that are online, so watching marks you online: your
// contacts can see it, and your phone may hold back notifications meanwhile.
// That is why it is off unless WHATSAPP_ALLOW_ONLINE=1, refused in read-only
// mode, and the bridge itself goes back offline when the watch ends.

import (
	"context"
	"fmt"
	"os"
	"strings"
	"sync"
	"time"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
	waLog "go.mau.fi/whatsmeow/util/log"
)

const (
	maxWatch    = 15 * time.Minute
	typingFresh = 30 * time.Second // WhatsApp repeats "composing" while someone types
)

type typingState struct {
	State string    `json:"state"` // "typing" or "recording"
	At    time.Time `json:"at"`
}

type onlineState struct {
	Online   bool      `json:"online"`
	LastSeen time.Time `json:"last_seen,omitempty"`
	At       time.Time `json:"at"`
}

type presenceWatch struct {
	client *whatsmeow.Client
	logger waLog.Logger
	now    func() time.Time

	mu     sync.Mutex
	until  time.Time
	timer  *time.Timer
	typing map[string]typingState // by chat JID
	online map[string]onlineState // by user part of the JID
}

func newPresenceWatch(client *whatsmeow.Client, logger waLog.Logger) *presenceWatch {
	return &presenceWatch{client: client, logger: logger, now: time.Now,
		typing: map[string]typingState{}, online: map[string]onlineState{}}
}

func onlineAllowed() error {
	if v := strings.ToLower(os.Getenv("WHATSAPP_READ_ONLY")); v == "1" || v == "true" || v == "yes" {
		return fmt.Errorf("watching typing marks you online, which read-only mode does not allow")
	}
	if v := strings.ToLower(os.Getenv("WHATSAPP_ALLOW_ONLINE")); v != "1" && v != "true" && v != "yes" {
		return fmt.Errorf("watching typing marks you online for your contacts; set WHATSAPP_ALLOW_ONLINE=1 to allow it")
	}
	return nil
}

// Watch goes online and subscribes to the chats for a while; a later watch
// extends the time. When it ends the bridge goes offline again.
func (p *presenceWatch) Watch(jids []types.JID, d time.Duration) error {
	if err := onlineAllowed(); err != nil {
		return err
	}
	if d <= 0 || d > maxWatch {
		d = maxWatch
	}
	ctx := context.Background()
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.until.IsZero() {
		if err := p.client.SendPresence(ctx, types.PresenceAvailable); err != nil {
			return err
		}
	}
	for _, jid := range jids {
		if jid.Server != types.GroupServer {
			if err := p.client.SubscribePresence(ctx, jid); err != nil {
				p.logger.Warnf("Could not subscribe to %s: %v", jid, err)
			}
		}
	}
	if until := p.now().Add(d); until.After(p.until) {
		p.until = until
		if p.timer != nil {
			p.timer.Stop()
		}
		p.timer = time.AfterFunc(d, p.end)
	}
	return nil
}

func (p *presenceWatch) end() {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.now().Before(p.until) {
		return // extended meanwhile
	}
	p.until = time.Time{}
	if err := p.client.SendPresence(context.Background(), types.PresenceUnavailable); err != nil {
		p.logger.Warnf("Could not go offline again: %v", err)
	}
}

// Handle keeps typing and online updates; it reports whether it handled the event.
func (p *presenceWatch) Handle(evt any) bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	switch v := evt.(type) {
	case *events.ChatPresence:
		state := ""
		if v.State == types.ChatPresenceComposing {
			state = "typing"
			if v.Media == types.ChatPresenceMediaAudio {
				state = "recording"
			}
		}
		p.typing[v.Chat.String()] = typingState{State: state, At: p.now()}
	case *events.Presence:
		p.online[v.From.User] = onlineState{Online: !v.Unavailable, LastSeen: v.LastSeen, At: p.now()}
	default:
		return false
	}
	return true
}

type watchStatus struct {
	Watching bool         `json:"watching"`
	Typing   *typingState `json:"typing,omitempty"` // only while it is fresh
	Online   *onlineState `json:"online,omitempty"`
}

// Status is what is known now about any of the chats (a person's phone-number
// chat and private-ID chat are watched together).
func (p *presenceWatch) Status(jids []types.JID) watchStatus {
	p.mu.Lock()
	defer p.mu.Unlock()
	st := watchStatus{Watching: p.now().Before(p.until)}
	for _, jid := range jids {
		if t, ok := p.typing[jid.String()]; ok && t.State != "" && p.now().Sub(t.At) < typingFresh {
			if st.Typing == nil || t.At.After(st.Typing.At) {
				st.Typing = &t
			}
		}
		if o, ok := p.online[jid.User]; ok && (st.Online == nil || o.At.After(st.Online.At)) {
			st.Online = &o
		}
	}
	return st
}
