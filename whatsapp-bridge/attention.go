package main

// What needs your attention: messages that tag you or reply to you, which
// chats are muted, archived or pinned, and whether your messages were
// delivered, read or played.

import (
	"context"
	"fmt"
	"strings"
	"time"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/appstate"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
	waLog "go.mau.fi/whatsmeow/util/log"
	"google.golang.org/protobuf/reflect/protoreflect"
)

// attentionWhere is the condition of the partial index on messages; queries
// repeat it word for word so SQLite uses the index.
const attentionWhere = "mentions_me = 1 OR non_jid_mentions > 0 OR quotes_me = 1"

// myIDs is your own phone number and private ID (user parts): a tag or a
// reply may name either.
func myIDs(client *whatsmeow.Client) map[string]bool {
	me := map[string]bool{}
	if client == nil || client.Store == nil {
		return me
	}
	if jid := client.Store.GetJID(); jid.User != "" {
		me[jid.User] = true
	}
	if lid := client.Store.GetLID(); lid.User != "" {
		me[lid.User] = true
	}
	return me
}

// contextInfo finds the ContextInfo of whichever kind of message this is
// (text, image, voice note, poll...): tags and replies live there.
func contextInfo(msg *waE2E.Message) *waE2E.ContextInfo {
	if msg == nil {
		return nil
	}
	var ci *waE2E.ContextInfo
	msg.ProtoReflect().Range(func(fd protoreflect.FieldDescriptor, v protoreflect.Value) bool {
		if fd.Kind() != protoreflect.MessageKind || fd.IsList() || fd.IsMap() {
			return true
		}
		if c, ok := v.Message().Interface().(interface{ GetContextInfo() *waE2E.ContextInfo }); ok {
			if got := c.GetContextInfo(); got != nil {
				ci = got
				return false
			}
		}
		return true
	})
	return ci
}

// noteAttention records whether a message tags you, tags without naming
// anyone (nonJIDMentions; WhatsApp's tag for everyone is the likely use), or
// replies to one of your messages.
func noteAttention(row *msgRow, msg *waE2E.Message, me map[string]bool) {
	ci := contextInfo(msg)
	if ci == nil {
		return
	}
	for _, s := range ci.GetMentionedJID() {
		if jid, err := types.ParseJID(s); err == nil && me[jid.User] {
			row.MentionsMe = true
		}
	}
	row.NonJIDMentions = ci.GetNonJIDMentions()
	if ci.GetIsForwarded() {
		row.ForwardedScore = max(ci.GetForwardingScore(), 1)
	}
	row.QuotedID = ci.GetStanzaID()
	if s := ci.GetParticipant(); s != "" && row.QuotedID != "" {
		if jid, err := types.ParseJID(s); err == nil && me[jid.User] {
			row.QuotesMe = true
		}
	}
}

// muteValue is how muted_until is stored: ” not muted, 'forever', or the
// UTC time the mute ends. WhatsApp sends milliseconds, -1 for forever.
func muteValue(muted bool, endMillis int64) string {
	if !muted {
		return ""
	}
	if endMillis <= 0 {
		return "forever"
	}
	return dbTime(time.UnixMilli(endMillis))
}

// SetChatState saves muted_until, archived or pinned for a chat. A person's
// chat may be stored under their phone number or their private ID while
// WhatsApp names the other, so both are updated.
func (store *MessageStore) SetChatState(jid types.JID, column string, value any) (int64, error) {
	switch column {
	case "muted_until", "archived", "pinned":
	default:
		return 0, fmt.Errorf("unknown chat state %q", column)
	}
	res, err := store.db.Exec(`
		UPDATE chats SET `+column+` = ?
		WHERE jid = ? OR jid IN (
			SELECT b.jid FROM contacts a JOIN contacts b ON b.phone = a.phone
			WHERE a.jid = ? AND a.phone != '')`,
		value, jid.String(), jid.String())
	if err != nil {
		return 0, err
	}
	return res.RowsAffected()
}

// FinishChatState runs after a full read of a kind of chat settings: chats
// WhatsApp said nothing about are not muted, archived or pinned.
func (store *MessageStore) FinishChatState(name appstate.WAPatchName) error {
	var stmt string
	switch name {
	case appstate.WAPatchRegularHigh:
		stmt = "UPDATE chats SET muted_until = '' WHERE muted_until IS NULL"
	case appstate.WAPatchRegularLow:
		stmt = "UPDATE chats SET archived = COALESCE(archived, 0), pinned = COALESCE(pinned, 0) WHERE archived IS NULL OR pinned IS NULL"
	default:
		return nil
	}
	_, err := store.db.Exec(stmt)
	return err
}

// ApplyReceipt notes when your messages were delivered, read or played. In a
// group the first person to do so counts. Receipts from your own devices
// (you reading on your phone) are not about your messages and are skipped.
func (store *MessageStore) ApplyReceipt(ids []types.MessageID, kind types.ReceiptType, at time.Time) (int64, error) {
	// Reading implies delivery, playing a voice note implies reading
	var cols []string
	switch kind {
	case types.ReceiptTypeDelivered:
		cols = []string{"delivered_at"}
	case types.ReceiptTypeRead:
		cols = []string{"delivered_at", "read_at"}
	case types.ReceiptTypePlayed:
		cols = []string{"delivered_at", "read_at", "played_at"}
	default:
		return 0, nil
	}
	if len(ids) == 0 {
		return 0, nil
	}
	var args []any
	sets := make([]string, len(cols))
	for i, c := range cols {
		sets[i] = c + " = COALESCE(" + c + ", ?)"
		args = append(args, dbTime(at))
	}
	set := strings.Join(sets, ", ")
	marks := make([]string, len(ids))
	for i, id := range ids {
		marks[i] = "?"
		args = append(args, id)
	}
	// Matched by ID: the receipt may name the chat by phone number while the
	// message was saved under the private ID, or the other way round
	res, err := store.db.Exec("UPDATE messages SET "+set+" WHERE is_from_me = 1 AND id IN ("+
		strings.Join(marks, ",")+")", args...)
	if err != nil {
		return 0, err
	}
	return res.RowsAffected()
}

// syncSettingsOnce reads all of some kinds of chat settings once, under a
// meta key: WhatsApp only sends changes, and chats saved before a version
// that keeps them have none.
func syncSettingsOnce(client *whatsmeow.Client, store *MessageStore, logger waLog.Logger, key string, names ...appstate.WAPatchName) {
	var done string
	store.db.QueryRow("SELECT value FROM meta WHERE key = ?", key).Scan(&done)
	if done != "" {
		return
	}
	ctx := context.Background()
	for _, name := range names {
		if err := client.FetchAppState(ctx, name, true, false); err != nil {
			logger.Warnf("Could not read chat settings (%s): %v", name, err)
			return
		}
	}
	store.db.Exec("INSERT OR REPLACE INTO meta VALUES (?, ?)", key, dbTime(time.Now()))
	logger.Infof("Read all chat settings (%s)", key)
}

// handleAttentionEvent saves chat settings and receipts; it reports whether
// it handled the event.
func handleAttentionEvent(client *whatsmeow.Client, store *MessageStore, evt any, logger waLog.Logger) bool {
	var err error
	switch v := evt.(type) {
	case *events.Mute:
		_, err = store.SetChatState(v.JID, "muted_until", muteValue(v.Action.GetMuted(), v.Action.GetMuteEndTimestamp()))
	case *events.Archive:
		_, err = store.SetChatState(v.JID, "archived", v.Action.GetArchived())
	case *events.Pin:
		_, err = store.SetChatState(v.JID, "pinned", v.Action.GetPinned())
	case *events.AppStateSyncComplete:
		err = store.FinishChatState(v.Name)
	case *events.Receipt:
		var n int64
		if !v.IsFromMe {
			n, err = store.ApplyReceipt(v.MessageIDs, v.Type, v.Timestamp)
			stats.note("receipt", n)
		} else if v.Type == types.ReceiptTypeReadSelf || v.Type == types.ReceiptTypePlayedSelf {
			// You read these on your phone or another device
			n, err = store.MarkReadMessages(v.Chat, v.MessageIDs)
			stats.note("read_self", n)
		}
	default:
		return false
	}
	if err != nil {
		logger.Warnf("Failed to save %T: %v", evt, err)
	}
	return true
}
