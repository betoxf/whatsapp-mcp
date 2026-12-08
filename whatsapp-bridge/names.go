package main

import (
	"context"
	"database/sql"
	"sort"
	"strings"
	"sync"
	"time"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/types"
	waLog "go.mau.fi/whatsmeow/util/log"
)

// Where a name comes from, best first. A push name is what people call
// themselves, so anyone can choose any name, also one of your contacts':
// it never replaces a better one, and it is shown with a "~" in front, the
// way WhatsApp shows it.
const (
	sourceContact  = "contact"  // your address book
	sourceBusiness = "business" // a verified business name
	sourcePush     = "push"     // the name the person chose
)

func sourceRank(source string) int {
	switch source {
	case sourceContact:
		return 3
	case sourceBusiness:
		return 2
	case sourcePush:
		return 1
	}
	return 0
}

type personName struct{ Name, Source string }

// shown is the name as chats and messages show it
func (n personName) shown() string {
	if n.Source == sourcePush {
		return "~" + n.Name
	}
	return n.Name
}

func nameOf(c types.ContactInfo) personName {
	switch {
	case c.FullName != "":
		return personName{c.FullName, sourceContact}
	case c.FirstName != "":
		return personName{c.FirstName, sourceContact}
	case c.BusinessName != "":
		return personName{c.BusinessName, sourceBusiness}
	case c.PushName != "":
		return personName{c.PushName, sourcePush}
	}
	return personName{}
}

func better(a, b personName) personName {
	if sourceRank(b.Source) > sourceRank(a.Source) {
		return b
	}
	return a
}

// contactRow is one row of the contacts table: a JID, the phone number it
// belongs to when known, and the best name for that person.
type contactRow struct {
	JID, Phone, Name, Source string
}

// buildContactRows gives every person one name. WhatsApp knows many people
// twice, by phone number and by private ID (LID), and may have a name for only
// one of the two: both get the best name of either. It needs no client or
// database, so it can be tested on its own.
func buildContactRows(contacts map[types.JID]types.ContactInfo, pnForLID map[string]string) []contactRow {
	type person struct {
		lid, pn string
		name    personName
	}
	people := map[string]*person{}
	get := func(lid, pn string) *person {
		key := "lid:" + lid
		if pn != "" {
			key = "pn:" + pn
		}
		p := people[key]
		if p == nil {
			p = &person{pn: pn}
			people[key] = p
		}
		if lid != "" {
			p.lid = lid
		}
		return p
	}
	for jid, info := range contacts {
		var p *person
		switch jid.Server {
		case types.HiddenUserServer:
			p = get(jid.User, pnForLID[jid.User])
		case types.DefaultUserServer:
			p = get("", jid.User)
		default:
			continue
		}
		p.name = better(p.name, nameOf(info))
	}
	for lid, pn := range pnForLID {
		get(lid, pn)
	}

	var rows []contactRow
	for _, p := range people {
		if p.name.Name == "" {
			continue
		}
		if p.lid != "" {
			rows = append(rows, contactRow{p.lid + "@" + types.HiddenUserServer, p.pn, p.name.Name, p.name.Source})
		}
		if p.pn != "" {
			rows = append(rows, contactRow{p.pn + "@" + types.DefaultUserServer, p.pn, p.name.Name, p.name.Source})
		}
	}
	sort.Slice(rows, func(i, j int) bool { return rows[i].JID < rows[j].JID })
	return rows
}

// ReplaceContacts writes the contacts table, and names the one-to-one chats
// that have no name yet, are named after their own number, or have a push
// name that may now be better. Group names are never touched.
func (store *MessageStore) ReplaceContacts(rows []contactRow) error {
	return inTx(store.db, func(tx *sql.Tx) error {
		if _, err := tx.Exec("DELETE FROM contacts"); err != nil {
			return err
		}
		stmt, err := tx.Prepare("INSERT INTO contacts (jid, phone, name, source) VALUES (?, ?, ?, ?)")
		if err != nil {
			return err
		}
		defer stmt.Close()
		for _, r := range rows {
			if _, err := stmt.Exec(r.JID, r.Phone, r.Name, r.Source); err != nil {
				return err
			}
		}
		_, err = tx.Exec(`
			UPDATE chats SET name = (
				SELECT CASE source WHEN 'push' THEN '~' || name ELSE name END FROM contacts WHERE contacts.jid = chats.jid)
			WHERE jid NOT LIKE '%@g.us'
			  AND EXISTS (SELECT 1 FROM contacts WHERE contacts.jid = chats.jid)
			  AND (name IS NULL OR name NOT GLOB '*[^0-9]*' OR name LIKE '~%')`)
		return err
	})
}

// contactName is the best name the client knows for one person, looking at
// both their phone number and their private ID.
func contactName(client *whatsmeow.Client, jid types.JID) personName {
	ctx := context.Background()
	best := personName{}
	if info, err := client.Store.Contacts.GetContact(ctx, jid); err == nil {
		best = nameOf(info)
	}
	var alt types.JID
	switch jid.Server {
	case types.HiddenUserServer:
		alt, _ = client.Store.LIDs.GetPNForLID(ctx, jid)
	case types.DefaultUserServer:
		alt, _ = client.Store.LIDs.GetLIDForPN(ctx, jid)
	}
	if !alt.IsEmpty() {
		if info, err := client.Store.Contacts.GetContact(ctx, alt); err == nil {
			best = better(best, nameOf(info))
		}
	}
	return best
}

// syncContacts copies the names whatsmeow knows into the contacts table.
func syncContacts(client *whatsmeow.Client, store *MessageStore) error {
	ctx := context.Background()
	all, err := client.Store.Contacts.GetAllContacts(ctx)
	if err != nil {
		return err
	}

	// Private IDs to look up: from contacts, chats and senders. A sender saved
	// without its server may be either kind; only a private ID has a phone.
	candidates := map[string]bool{}
	for jid := range all {
		if jid.Server == types.HiddenUserServer {
			candidates[jid.User] = true
		}
	}
	rows, err := store.db.Query(`
		SELECT DISTINCT substr(jid, 1, instr(jid, '@') - 1) FROM chats WHERE jid LIKE '%@lid'
		UNION SELECT DISTINCT CASE WHEN instr(sender, '@') > 0 THEN substr(sender, 1, instr(sender, '@') - 1) ELSE sender END
		FROM messages WHERE is_from_me = 0 AND (instr(sender, '@') = 0 OR sender LIKE '%@lid')`)
	if err != nil {
		return err
	}
	for rows.Next() {
		var user string
		if rows.Scan(&user) == nil && user != "" {
			candidates[user] = true
		}
	}
	rows.Close()

	pnForLID := map[string]string{}
	for user := range candidates {
		pn, err := client.Store.LIDs.GetPNForLID(ctx, types.NewJID(user, types.HiddenUserServer))
		if err == nil && !pn.IsEmpty() {
			pnForLID[user] = pn.User
		}
	}
	// Right after linking the phone has not sent its contacts yet: keep what we have
	if len(all) == 0 {
		return nil
	}
	return store.ReplaceContacts(buildContactRows(all, pnForLID))
}

// contactSyncer runs syncContacts a few seconds after the last change, off
// the event handler, one run at a time.
type contactSyncer struct {
	client *whatsmeow.Client
	store  *MessageStore
	logger waLog.Logger
	mu     sync.Mutex
	timer  *time.Timer
	run    sync.Mutex
}

func (s *contactSyncer) Kick() {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.timer != nil {
		s.timer.Stop()
	}
	s.timer = time.AfterFunc(3*time.Second, func() {
		s.run.Lock()
		defer s.run.Unlock()
		if err := syncContacts(s.client, s.store); err != nil {
			s.logger.Warnf("Failed to update contact names: %v", err)
		}
	})
}

// needsName is true when a direct chat has no real name yet: none, its own
// number, or a push name a better name may replace.
// A name that is only digits is a number shown in place of a name: the chat's
// own, or (from older bridges) the sender's
func needsName(name string, jid types.JID) bool {
	return strings.Trim(name, "0123456789") == "" || strings.HasPrefix(name, "~")
}
