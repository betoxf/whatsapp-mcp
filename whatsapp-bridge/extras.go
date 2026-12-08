package main

// Reactions, poll votes, calls, group changes, messages that could not be
// decrypted, and live lookups (group members, profiles, blocked contacts).

import (
	"bytes"
	"context"
	"encoding/json"
	"strings"
	"sync"
	"time"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/proto/waWeb"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
	waLog "go.mau.fi/whatsmeow/util/log"
)

// SaveReaction keeps one reaction per person per message; an empty emoji
// takes it back.
func (store *MessageStore) SaveReaction(messageID, chat, sender string, fromMe bool, emoji string, at time.Time) (bool, error) {
	var n int64
	var err error
	if emoji == "" {
		n, err = store.exec("DELETE FROM reactions WHERE message_id = ? AND chat_jid = ? AND sender = ?", messageID, chat, sender)
	} else {
		n, err = store.exec(`INSERT INTO reactions VALUES (?, ?, ?, ?, ?, ?)
			ON CONFLICT(message_id, chat_jid, sender) DO UPDATE SET emoji = excluded.emoji, at = excluded.at
			WHERE excluded.at >= reactions.at`, messageID, chat, sender, fromMe, emoji, dbTime(at))
	}
	return n > 0, err
}

func pollOptions(msg *waE2E.Message) []string {
	for _, poll := range []*waE2E.PollCreationMessage{
		msg.GetPollCreationMessage(), msg.GetPollCreationMessageV2(), msg.GetPollCreationMessageV3(),
	} {
		if poll != nil {
			names := make([]string, 0, len(poll.GetOptions()))
			for _, o := range poll.GetOptions() {
				names = append(names, o.GetOptionName())
			}
			return names
		}
	}
	return nil
}

// SavePollOptions keeps a poll's option names: votes arrive as hashes of them.
func (store *MessageStore) SavePollOptions(pollID, chat string, names []string) error {
	for i, name := range names {
		if _, err := store.db.Exec("INSERT OR IGNORE INTO poll_options VALUES (?, ?, ?, ?)", pollID, chat, i, name); err != nil {
			return err
		}
	}
	return nil
}

// pollChat is the chat a poll was saved under. In a chat with one person a
// vote can arrive under their private ID (LID) while the poll was saved under
// the phone number, or the other way round.
func (store *MessageStore) pollChat(pollID, chat string) string {
	rows, err := store.db.Query("SELECT DISTINCT chat_jid FROM poll_options WHERE poll_id = ?", pollID)
	if err != nil {
		return chat
	}
	defer rows.Close()
	var chats []string
	for rows.Next() {
		var c string
		rows.Scan(&c)
		if c == chat {
			return chat
		}
		chats = append(chats, c)
	}
	if len(chats) == 1 && !strings.HasSuffix(chat, "@g.us") && !strings.HasSuffix(chats[0], "@g.us") {
		return chats[0]
	}
	return chat
}

// SavePollVote keeps a person's latest vote; a vote with no options withdraws it.
func (store *MessageStore) SavePollVote(pollID, chat, voter string, hashes [][]byte, at time.Time) (int64, error) {
	chat = store.pollChat(pollID, chat)
	if len(hashes) == 0 {
		return store.exec("DELETE FROM poll_votes WHERE poll_id = ? AND chat_jid = ? AND voter = ?", pollID, chat, voter)
	}
	rows, err := store.db.Query("SELECT name FROM poll_options WHERE poll_id = ? AND chat_jid = ? ORDER BY idx", pollID, chat)
	if err != nil {
		return 0, err
	}
	var names []string
	for rows.Next() {
		var n string
		rows.Scan(&n)
		names = append(names, n)
	}
	rows.Close()
	var chosen []string
	for i, h := range whatsmeow.HashPollOptions(names) {
		for _, want := range hashes {
			if bytes.Equal(h, want) {
				chosen = append(chosen, names[i])
			}
		}
	}
	if len(chosen) == 0 {
		chosen = []string{"(an option this computer does not know)"}
	}
	opts, _ := json.Marshal(chosen)
	return store.exec(`INSERT INTO poll_votes VALUES (?, ?, ?, ?, ?)
		ON CONFLICT(poll_id, chat_jid, voter) DO UPDATE SET options = excluded.options, at = excluded.at
		WHERE excluded.at >= poll_votes.at`, pollID, chat, voter, string(opts), dbTime(at))
}

// handlePollVote decrypts a live vote (whatsmeow keeps the poll's secret).
func handlePollVote(client *whatsmeow.Client, store *MessageStore, evt *events.Message, logger waLog.Logger) bool {
	update := evt.Message.GetPollUpdateMessage()
	if update == nil {
		return false
	}
	vote, err := client.DecryptPollVote(context.Background(), evt)
	var n int64
	if err == nil {
		n, err = store.SavePollVote(update.GetPollCreationMessageKey().GetID(), evt.Info.Chat.String(),
			evt.Info.Sender.User, vote.GetSelectedOptions(), evt.Info.Timestamp)
	}
	stats.note("poll_vote", n)
	if err != nil {
		logger.Warnf("Failed to save a poll vote: %v", err)
	}
	return true
}

// historyExtras saves the reactions and poll votes history sync attaches to a message.
func historyExtras(store *MessageStore, chat types.JID, webMsg *waWeb.WebMessageInfo, me types.JID) {
	key := webMsg.GetKey()
	whoReacted := func(fromMe bool, participant string) string {
		if fromMe {
			return me.User
		}
		if participant != "" {
			if jid, err := types.ParseJID(participant); err == nil {
				return jid.User
			}
		}
		return chat.User
	}
	for _, r := range webMsg.GetReactions() {
		store.SaveReaction(key.GetID(), chat.String(), whoReacted(r.GetKey().GetFromMe(), r.GetKey().GetParticipant()),
			r.GetKey().GetFromMe(), r.GetText(), time.UnixMilli(r.GetSenderTimestampMS()))
	}
	for _, u := range webMsg.GetPollUpdates() {
		k := u.GetPollUpdateMessageKey()
		store.SavePollVote(key.GetID(), chat.String(), whoReacted(k.GetFromMe(), k.GetParticipant()),
			u.GetVote().GetSelectedOptions(), time.UnixMilli(u.GetSenderTimestampMS()))
	}
}

// SaveUndecryptable keeps a placeholder for a message this computer could
// not decrypt, so nothing looks missing; the real message replaces it if it
// arrives later.
func (store *MessageStore) SaveUndecryptable(evt *events.UndecryptableMessage) (int64, error) {
	reason := "could not be decrypted"
	if evt.IsUnavailable {
		reason = "not sent to this device"
		if evt.UnavailableType != "" {
			reason += " (" + string(evt.UnavailableType) + ")"
		}
	}
	chat := evt.Info.Chat.String()
	if err := store.StoreChat(chat, "", evt.Info.Timestamp); err != nil {
		return 0, err
	}
	return store.exec(`INSERT OR IGNORE INTO messages (id, chat_jid, sender, content, timestamp, is_from_me, undecryptable)
		VALUES (?, ?, ?, '', ?, ?, ?)`, evt.Info.ID, chat, evt.Info.Sender.User, dbTime(evt.Info.Timestamp),
		evt.Info.IsFromMe, reason)
}

func callerOf(m types.BasicCallMeta) string {
	if !m.CallCreator.IsEmpty() {
		return m.CallCreator.User
	}
	return m.From.User
}

// handleCallEvent records calls as WhatsApp reports them: offered, accepted,
// rejected, ended (with WhatsApp's own reason).
func handleCallEvent(store *MessageStore, evt any, logger waLog.Logger) bool {
	var n int64
	var err error
	kind := ""
	offer := func(m types.BasicCallMeta, video, group bool) {
		groupJID := ""
		if !m.GroupJID.IsEmpty() {
			groupJID, group = m.GroupJID.String(), true
		}
		n, err = store.exec(`INSERT INTO calls (call_id, caller, group_jid, is_video, is_group, offered_at)
			VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(call_id) DO UPDATE SET
			is_video = max(calls.is_video, excluded.is_video), is_group = max(calls.is_group, excluded.is_group)`,
			m.CallID, callerOf(m), groupJID, video, group, dbTime(m.Timestamp))
	}
	set := func(m types.BasicCallMeta, column, reason string) {
		n, err = store.exec("UPDATE calls SET "+column+" = COALESCE("+column+", ?), end_reason = COALESCE(NULLIF(?, ''), end_reason) WHERE call_id = ?",
			dbTime(m.Timestamp), reason, m.CallID)
	}
	switch v := evt.(type) {
	case *events.CallOffer:
		kind = "call_offer"
		_, video := v.Data.GetOptionalChildByTag("video")
		offer(v.BasicCallMeta, video, false)
	case *events.CallOfferNotice:
		kind = "call_offer"
		offer(v.BasicCallMeta, v.Media == "video", v.Type == "group")
	case *events.CallAccept:
		kind = "call_accept"
		set(v.BasicCallMeta, "accepted_at", "")
	case *events.CallReject:
		kind = "call_reject"
		set(v.BasicCallMeta, "rejected_at", "")
	case *events.CallTerminate:
		kind = "call_end"
		set(v.BasicCallMeta, "ended_at", v.Reason)
	default:
		return false
	}
	stats.note(kind, n)
	if err != nil {
		logger.Warnf("Failed to save %s: %v", kind, err)
	}
	return true
}

func users(jids []types.JID) string {
	out := make([]string, len(jids))
	for i, j := range jids {
		out[i] = j.User
	}
	return strings.Join(out, ",")
}

// handleGroupInfo records who joined, left, was made admin, and changes to
// the group's name, description and settings.
func handleGroupInfo(store *MessageStore, v *events.GroupInfo, logger waLog.Logger) {
	by := ""
	if v.Sender != nil {
		by = v.Sender.User
	}
	var changes [][2]string
	add := func(kind, detail string) { changes = append(changes, [2]string{kind, detail}) }
	if v.Name != nil {
		add("name", v.Name.Name)
	}
	if v.Topic != nil {
		add("description", v.Topic.Topic)
	}
	if len(v.Join) > 0 {
		add("joined", users(v.Join))
	}
	if len(v.Leave) > 0 {
		add("left", users(v.Leave))
	}
	if len(v.Promote) > 0 {
		add("made admin", users(v.Promote))
	}
	if len(v.Demote) > 0 {
		add("no longer admin", users(v.Demote))
	}
	if v.Announce != nil {
		add("only admins send", map[bool]string{true: "on", false: "off"}[v.Announce.IsAnnounce])
	}
	if v.Locked != nil {
		add("only admins edit info", map[bool]string{true: "on", false: "off"}[v.Locked.IsLocked])
	}
	if v.Ephemeral != nil {
		secs := uint32(0)
		if v.Ephemeral.IsEphemeral {
			secs = v.Ephemeral.DisappearingTimer
		}
		store.SetDisappearing(v.JID, secs)
		add("disappearing messages", (time.Duration(secs) * time.Second).String())
	}
	if v.Delete != nil {
		add("deleted", "")
	}
	var n int64
	for _, c := range changes {
		m, err := store.exec("INSERT INTO group_changes VALUES (?, ?, ?, ?, ?)", v.JID.String(), dbTime(v.Timestamp), by, c[0], c[1])
		if err != nil {
			logger.Warnf("Failed to save a group change: %v", err)
		}
		n += m
	}
	if v.Name != nil && v.Name.Name != "" {
		store.db.Exec("UPDATE chats SET name = ? WHERE jid = ?", v.Name.Name, v.JID.String())
	}
	stats.note("group_change", n)
}

// lookups asks WhatsApp about groups, people and your blocked list, at most
// once every 10 minutes per question, so a loop over many chats cannot flood
// your account.
type lookups struct {
	client *whatsmeow.Client
	mu     sync.Mutex
	cache  map[string]cached
}

type cached struct {
	at  time.Time
	val any
	err error
}

const lookupTTL = 10 * time.Minute

func (l *lookups) get(key string, fetch func(context.Context) (any, error)) (any, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if c, ok := l.cache[key]; ok && time.Since(c.at) < lookupTTL {
		return c.val, c.err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	val, err := fetch(ctx)
	l.cache[key] = cached{time.Now(), val, err}
	return val, err
}

type groupMember struct {
	JID        string `json:"jid"`
	Phone      string `json:"phone,omitempty"`
	Admin      bool   `json:"admin"`
	SuperAdmin bool   `json:"owner"`
}

type groupDetails struct {
	JID                 string        `json:"jid"`
	Name                string        `json:"name"`
	Description         string        `json:"description"`
	Created             time.Time     `json:"created"`
	Owner               string        `json:"owner,omitempty"`
	OnlyAdminsSend      bool          `json:"only_admins_send"`
	OnlyAdminsEditInfo  bool          `json:"only_admins_edit_info"`
	DisappearingSeconds uint32        `json:"disappearing_seconds"`
	Members             []groupMember `json:"members"`
}

func (l *lookups) Group(jid types.JID) (any, error) {
	return l.get("group:"+jid.String(), func(ctx context.Context) (any, error) {
		g, err := l.client.GetGroupInfo(ctx, jid)
		if err != nil {
			return nil, err
		}
		d := groupDetails{JID: g.JID.String(), Name: g.Name, Description: g.Topic, Created: g.GroupCreated,
			Owner: g.OwnerJID.User, OnlyAdminsSend: g.IsAnnounce, OnlyAdminsEditInfo: g.IsLocked}
		if g.IsEphemeral {
			d.DisappearingSeconds = g.DisappearingTimer
		}
		for _, p := range g.Participants {
			d.Members = append(d.Members, groupMember{JID: p.JID.String(), Phone: p.PhoneNumber.User,
				Admin: p.IsAdmin || p.IsSuperAdmin, SuperAdmin: p.IsSuperAdmin})
		}
		return d, nil
	})
}

type personDetails struct {
	JID          string `json:"jid"`
	About        string `json:"about"`
	HasPicture   bool   `json:"has_picture"`
	PictureURL   string `json:"picture_url,omitempty"`
	BusinessName string `json:"business_name,omitempty"`
	Blocked      bool   `json:"blocked"`
}

// blockedPeople is your blocked list, one entry per person: their phone
// number if WhatsApp gives it, else their private ID.
func (l *lookups) blockedPeople() ([]types.BlocklistItem, error) {
	v, err := l.get("blocklist", func(ctx context.Context) (any, error) {
		b, err := l.client.GetBlocklist(ctx, "")
		if err != nil {
			return nil, err
		}
		return b.Items, nil
	})
	if err != nil {
		return nil, err
	}
	return v.([]types.BlocklistItem), nil
}

func (l *lookups) blocked() (map[string]bool, error) {
	items, err := l.blockedPeople()
	if err != nil {
		return nil, err
	}
	out := map[string]bool{}
	for _, item := range items {
		for _, j := range []types.JID{item.LID, item.PN} {
			if !j.IsEmpty() {
				out[j.User] = true
			}
		}
	}
	return out, nil
}

func (l *lookups) Blocklist() (any, error) {
	items, err := l.blockedPeople()
	if err != nil {
		return nil, err
	}
	return blockedNumbers(items), nil
}

// blockedNumbers gives one entry per person: WhatsApp can list the same
// person twice, by phone number and by private ID.
func blockedNumbers(items []types.BlocklistItem) []string {
	out := make([]string, 0, len(items))
	seen := map[string]bool{}
	for _, item := range items {
		id := item.PN
		if id.IsEmpty() {
			id = item.LID
		}
		if id.IsEmpty() {
			continue
		}
		known := seen[id.User] || (!item.LID.IsEmpty() && seen[item.LID.User])
		seen[id.User] = true
		if !item.LID.IsEmpty() {
			seen[item.LID.User] = true
		}
		if !known {
			out = append(out, id.User)
		}
	}
	return out
}

func newLookups(client *whatsmeow.Client) *lookups {
	return &lookups{client: client, cache: map[string]cached{}}
}

func (l *lookups) Person(jid types.JID) (any, error) {
	v, err := l.get("person:"+jid.String(), func(ctx context.Context) (any, error) {
		d := personDetails{JID: jid.String()}
		info, err := l.client.GetUserInfo(ctx, []types.JID{jid})
		if err != nil {
			return nil, err
		}
		if u, ok := info[jid]; ok {
			d.About = u.Status
			d.HasPicture = u.PictureID != ""
			if u.VerifiedName != nil && u.VerifiedName.Details != nil {
				d.BusinessName = u.VerifiedName.Details.GetVerifiedName()
			}
		}
		if pic, err := l.client.GetProfilePictureInfo(ctx, jid, nil); err == nil && pic != nil {
			d.HasPicture, d.PictureURL = true, pic.URL
		}
		return d, nil
	})
	if err != nil {
		return nil, err
	}
	d := v.(personDetails)
	if b, err := l.blocked(); err == nil {
		d.Blocked = b[jid.User]
	}
	return d, nil
}
