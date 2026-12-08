package main

// What you do on your phone, mirrored here: what you have read, messages and
// chats you deleted or cleared, starred messages and labels.

import (
	"strings"
	"sync"
	"time"

	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
	waLog "go.mau.fi/whatsmeow/util/log"
)

// personChats is a subquery for a chat and, for a person, their other chat
// (phone number and private ID). Bind the JID twice.
const personChats = `(SELECT ? UNION SELECT b.jid FROM contacts a JOIN contacts b ON b.phone = a.phone
	WHERE a.jid = ? AND a.phone != '')`

// eventStats counts, per kind of event, how many arrived and how many rows
// they changed, so a live check can tell "no events" from "no effect".
type eventStats struct {
	mu       sync.Mutex
	received map[string]int
	changed  map[string]int64
}

var stats = &eventStats{received: map[string]int{}, changed: map[string]int64{}}

func (s *eventStats) note(kind string, rows int64) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.received[kind]++
	s.changed[kind] += rows
}

func (s *eventStats) snapshot() map[string][2]int64 {
	s.mu.Lock()
	defer s.mu.Unlock()
	out := map[string][2]int64{}
	for k, n := range s.received {
		out[k] = [2]int64{int64(n), s.changed[k]}
	}
	return out
}

func (store *MessageStore) exec(query string, args ...any) (int64, error) {
	res, err := store.db.Exec(query, args...)
	if err != nil {
		return 0, err
	}
	return res.RowsAffected()
}

// MarkReadUntil notes that you have read a chat up to a time.
func (store *MessageStore) MarkReadUntil(chat types.JID, until time.Time) (int64, error) {
	t := dbTime(until)
	return store.exec(`UPDATE chats SET marked_unread = 0,
		read_until = CASE WHEN read_until IS NULL OR read_until < ? THEN ? ELSE read_until END
		WHERE jid IN `+personChats, t, t, chat.String(), chat.String())
}

// MarkReadMessages notes that you read these messages (on your phone or
// another device): the chat is read up to the newest of them.
func (store *MessageStore) MarkReadMessages(chat types.JID, ids []types.MessageID) (int64, error) {
	if len(ids) == 0 {
		return 0, nil
	}
	args := []any{chat.String(), chat.String()}
	marks := make([]string, len(ids))
	for i, id := range ids {
		marks[i] = "?"
		args = append(args, id)
	}
	var newest string
	store.db.QueryRow("SELECT COALESCE(max(timestamp), '') FROM messages WHERE chat_jid IN "+personChats+
		" AND id IN ("+strings.Join(marks, ",")+")", args...).Scan(&newest)
	if newest == "" {
		return 0, nil
	}
	t, err := time.Parse("2006-01-02 15:04:05-07:00", newest)
	if err != nil {
		return 0, err
	}
	return store.MarkReadUntil(chat, t)
}

func (store *MessageStore) SetMarkedUnread(chat types.JID, unread bool) (int64, error) {
	return store.exec("UPDATE chats SET marked_unread = ? WHERE jid IN "+personChats, unread, chat.String(), chat.String())
}

func (store *MessageStore) SetStarred(chat types.JID, id string, starred bool) (int64, error) {
	return store.exec("UPDATE messages SET starred = ? WHERE id = ? AND chat_jid IN "+personChats,
		starred, id, chat.String(), chat.String())
}

func (store *MessageStore) SetDisappearing(chat types.JID, seconds uint32) (int64, error) {
	return store.exec("UPDATE chats SET disappearing_seconds = ? WHERE jid IN "+personChats,
		seconds, chat.String(), chat.String())
}

// deleteMessagesWhere removes messages and what hangs off them.
func (store *MessageStore) deleteMessagesWhere(where string, args ...any) (int64, error) {
	tx, err := store.db.Begin()
	if err != nil {
		return 0, err
	}
	defer tx.Rollback()
	for _, table := range []string{"reactions", "poll_options", "poll_votes"} {
		idCol := "message_id"
		if table != "reactions" {
			idCol = "poll_id"
		}
		if _, err := tx.Exec("DELETE FROM "+table+" WHERE ("+idCol+", chat_jid) IN (SELECT id, chat_jid FROM messages WHERE "+
			where+")", args...); err != nil {
			return 0, err
		}
	}
	res, err := tx.Exec("DELETE FROM messages WHERE "+where, args...)
	if err != nil {
		return 0, err
	}
	n, _ := res.RowsAffected()
	return n, tx.Commit()
}

// DeleteForMe removes a message you deleted for yourself on another device.
func (store *MessageStore) DeleteForMe(chat types.JID, id string) (int64, error) {
	return store.deleteMessagesWhere("id = ? AND chat_jid IN "+personChats, id, chat.String(), chat.String())
}

// ClearChat removes a chat's messages up to a time, as WhatsApp does when you
// clear it (starred messages stay). Deleting the chat removes all of them up
// to that time, and the chat itself if nothing newer is left. Messages after
// the time arrived since, so they stay.
func (store *MessageStore) ClearChat(chat types.JID, until time.Time, deleteChat bool) (int64, error) {
	where := "chat_jid IN " + personChats + " AND timestamp <= ?"
	if !deleteChat {
		where += " AND starred = 0"
	}
	n, err := store.deleteMessagesWhere(where, chat.String(), chat.String(), dbTime(until))
	if err != nil || !deleteChat {
		return n, err
	}
	_, err = store.db.Exec(`DELETE FROM chats WHERE jid IN `+personChats+`
		AND NOT EXISTS (SELECT 1 FROM messages WHERE chat_jid = chats.jid)`, chat.String(), chat.String())
	store.db.Exec("DELETE FROM chat_labels WHERE chat_jid NOT IN (SELECT jid FROM chats)")
	return n, err
}

// rangeEnd is the newest message a clear or delete covered, or when it happened.
func rangeEnd(lastMessageSeconds int64, at time.Time) time.Time {
	if lastMessageSeconds > 0 {
		return time.Unix(lastMessageSeconds, 0)
	}
	return at
}

// QueuePendingDelete keeps a delete found by a full read of your settings:
// it may be old, so nothing is removed until you agree.
func (store *MessageStore) QueuePendingDelete(kind string, chat types.JID, id string, until time.Time) error {
	_, err := store.db.Exec("INSERT INTO pending_deletes VALUES (?, ?, ?, ?)", kind, chat.String(), id, dbTime(until))
	return err
}

// PendingDeletes says how many messages and chats the queued deletes would remove.
func (store *MessageStore) PendingDeletes() (messages, chats int, err error) {
	err = store.db.QueryRow(`
		SELECT count(*), count(DISTINCT m.chat_jid) FROM messages m WHERE EXISTS (
			SELECT 1 FROM pending_deletes p WHERE
				(p.kind = 'message' AND p.message_id = m.id AND m.chat_jid IN (SELECT p.chat_jid UNION
					SELECT b.jid FROM contacts a JOIN contacts b ON b.phone = a.phone WHERE a.jid = p.chat_jid AND a.phone != ''))
				OR (p.kind IN ('clear', 'delete') AND m.timestamp <= p.until AND (p.kind = 'delete' OR m.starred = 0)
					AND m.chat_jid IN (SELECT p.chat_jid UNION
					SELECT b.jid FROM contacts a JOIN contacts b ON b.phone = a.phone WHERE a.jid = p.chat_jid AND a.phone != '')))`).
		Scan(&messages, &chats)
	return
}

// ApplyPendingDeletes carries out the queued deletes and empties the queue.
func (store *MessageStore) ApplyPendingDeletes() (int64, error) {
	rows, err := store.db.Query("SELECT kind, chat_jid, COALESCE(message_id, ''), until FROM pending_deletes")
	if err != nil {
		return 0, err
	}
	type pending struct{ kind, chat, id, until string }
	var all []pending
	for rows.Next() {
		var p pending
		if rows.Scan(&p.kind, &p.chat, &p.id, &p.until) == nil {
			all = append(all, p)
		}
	}
	rows.Close()
	var total int64
	for _, p := range all {
		chat, err := types.ParseJID(p.chat)
		if err != nil {
			continue
		}
		var n int64
		switch p.kind {
		case "message":
			n, err = store.DeleteForMe(chat, p.id)
		default:
			until, perr := time.Parse("2006-01-02 15:04:05-07:00", p.until)
			if perr != nil {
				continue
			}
			n, err = store.ClearChat(chat, until, p.kind == "delete")
		}
		if err != nil {
			return total, err
		}
		total += n
	}
	_, err = store.db.Exec("DELETE FROM pending_deletes")
	return total, err
}

func (store *MessageStore) SaveLabel(id, name string, color int32, deleted bool) (int64, error) {
	return store.exec(`INSERT INTO labels VALUES (?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET
		name = excluded.name, color = excluded.color, deleted = excluded.deleted`, id, name, color, deleted)
}

func (store *MessageStore) SetChatLabel(chat types.JID, label string, on bool) (int64, error) {
	if on {
		return store.exec("INSERT OR IGNORE INTO chat_labels VALUES (?, ?)", chat.String(), label)
	}
	return store.exec("DELETE FROM chat_labels WHERE chat_jid = ? AND label_id = ?", chat.String(), label)
}

// handlePhoneStateEvent applies what you did on another device; it reports
// whether it handled the event.
func handlePhoneStateEvent(store *MessageStore, evt any, logger waLog.Logger) bool {
	var n int64
	var err error
	kind := ""
	switch v := evt.(type) {
	case *events.MarkChatAsRead:
		kind = "mark_read"
		if v.Action.GetRead() {
			n, err = store.MarkReadUntil(v.JID, rangeEnd(v.Action.GetMessageRange().GetLastMessageTimestamp(), v.Timestamp))
		} else {
			n, err = store.SetMarkedUnread(v.JID, true)
		}
	case *events.Star:
		kind = "star"
		n, err = store.SetStarred(v.ChatJID, v.MessageID, v.Action.GetStarred())
	case *events.DeleteForMe:
		kind = "delete_for_me"
		if v.FromFullSync {
			err = store.QueuePendingDelete("message", v.ChatJID, v.MessageID, v.Timestamp)
		} else {
			n, err = store.DeleteForMe(v.ChatJID, v.MessageID)
		}
	case *events.ClearChat:
		kind = "clear_chat"
		until := rangeEnd(v.Action.GetMessageRange().GetLastMessageTimestamp(), v.Timestamp)
		if v.FromFullSync {
			err = store.QueuePendingDelete("clear", v.JID, "", until)
		} else {
			n, err = store.ClearChat(v.JID, until, false)
		}
	case *events.DeleteChat:
		kind = "delete_chat"
		until := rangeEnd(v.Action.GetMessageRange().GetLastMessageTimestamp(), v.Timestamp)
		if v.FromFullSync {
			err = store.QueuePendingDelete("delete", v.JID, "", until)
		} else {
			n, err = store.ClearChat(v.JID, until, true)
		}
	case *events.LabelEdit:
		kind = "label_edit"
		n, err = store.SaveLabel(v.LabelID, v.Action.GetName(), v.Action.GetColor(), v.Action.GetDeleted())
	case *events.LabelAssociationChat:
		kind = "label_chat"
		n, err = store.SetChatLabel(v.JID, v.LabelID, v.Action.GetLabeled())
	default:
		return false
	}
	stats.note(kind, n)
	if err != nil {
		logger.Warnf("Failed to save %s: %v", kind, err)
	}
	return true
}
