package main

import (
	"testing"
	"time"

	"go.mau.fi/whatsmeow/types"
)

func lid(u string) types.JID { return types.NewJID(u, types.HiddenUserServer) }
func pn(u string) types.JID  { return types.NewJID(u, types.DefaultUserServer) }

func rowsByJID(rows []contactRow) map[string]contactRow {
	m := map[string]contactRow{}
	for _, r := range rows {
		m[r.JID] = r
	}
	return m
}

func TestAddressBookNameBeatsBusinessAndPushNames(t *testing.T) {
	rows := rowsByJID(buildContactRows(map[types.JID]types.ContactInfo{
		pn("1001"): {FullName: "Sam Rivera", BusinessName: "Sam's Shop", PushName: "Sammy"},
		pn("1002"): {BusinessName: "Rivera Freight", PushName: "RF"},
		pn("1003"): {PushName: "Ana"},
		pn("1004"): {FirstName: "Leo"},
		pn("1005"): {},
	}, nil))
	for jid, want := range map[string]contactRow{
		"1001@s.whatsapp.net": {Name: "Sam Rivera", Source: sourceContact},
		"1002@s.whatsapp.net": {Name: "Rivera Freight", Source: sourceBusiness},
		"1003@s.whatsapp.net": {Name: "Ana", Source: sourcePush},
		"1004@s.whatsapp.net": {Name: "Leo", Source: sourceContact},
	} {
		if got := rows[jid]; got.Name != want.Name || got.Source != want.Source {
			t.Errorf("%s: got %q (%s), want %q (%s)", jid, got.Name, got.Source, want.Name, want.Source)
		}
	}
	if _, ok := rows["1005@s.whatsapp.net"]; ok {
		t.Error("a contact with no name got a row")
	}
}

func TestPrivateIDTakesTheNameOfItsPhoneNumber(t *testing.T) {
	rows := rowsByJID(buildContactRows(map[types.JID]types.ContactInfo{
		lid("777"): {PushName: "Sam from the yard"},
		pn("1001"): {FullName: "Sam Rivera"},
		lid("888"): {PushName: "Only an ID"},
	}, map[string]string{"777": "1001", "999": "1002"}))
	if r := rows["777@lid"]; r.Name != "Sam Rivera" || r.Source != sourceContact || r.Phone != "1001" {
		t.Errorf("private ID: %+v", r)
	}
	if r := rows["1001@s.whatsapp.net"]; r.Name != "Sam Rivera" {
		t.Errorf("phone: %+v", r)
	}
	if r := rows["888@lid"]; r.Name != "Only an ID" || r.Phone != "" {
		t.Errorf("unmapped private ID: %+v", r)
	}
	if _, ok := rows["999@lid"]; ok {
		t.Error("a mapping with no name got a row")
	}
}

// Anyone can call themselves by a contact's name; that stays a push name
func TestPushNameCopyingAContactStaysMarked(t *testing.T) {
	rows := rowsByJID(buildContactRows(map[types.JID]types.ContactInfo{
		pn("1001"): {FullName: "Mom"},
		lid("666"): {PushName: "Mom"},
	}, nil))
	if r := rows["666@lid"]; r.Source != sourcePush {
		t.Fatalf("impostor's name source = %q", r.Source)
	}
	if got := (personName{"Mom", sourcePush}).shown(); got != "~Mom" {
		t.Fatalf("shown as %q", got)
	}
}

func TestChatNamesFilledOnlyWhereMissing(t *testing.T) {
	s := newStore(t)
	at := time.Unix(1000, 0)
	for jid, name := range map[string]string{
		"777@lid":             "777",    // its own number: gets a name
		"1003@s.whatsapp.net": "~Old",   // a push name: may be replaced
		"1001@s.whatsapp.net": "My Sam", // a real name: kept
		"120363@g.us":         "Team",   // a group: never touched
		"1004@s.whatsapp.net": "1004",   // no contact: stays a number
		"888@lid":             "1001",   // named with another number by an older bridge
	} {
		if err := s.StoreChat(jid, name, at); err != nil {
			t.Fatal(err)
		}
	}
	err := s.ReplaceContacts([]contactRow{
		{"777@lid", "1001", "Sam Rivera", sourceContact},
		{"1001@s.whatsapp.net", "1001", "Sam Rivera", sourceContact},
		{"1003@s.whatsapp.net", "1003", "Ana", sourcePush},
		{"888@lid", "", "Leo", sourceContact},
		{"120363@g.us", "", "Not a group name", sourceContact},
	})
	if err != nil {
		t.Fatal(err)
	}
	got := map[string]string{}
	rows, _ := s.db.Query("SELECT jid, name FROM chats")
	for rows.Next() {
		var j, n string
		rows.Scan(&j, &n)
		got[j] = n
	}
	rows.Close()
	want := map[string]string{
		"777@lid": "Sam Rivera", "1003@s.whatsapp.net": "~Ana", "1001@s.whatsapp.net": "My Sam",
		"120363@g.us": "Team", "1004@s.whatsapp.net": "1004", "888@lid": "Leo",
	}
	for j, n := range want {
		if got[j] != n {
			t.Errorf("%s: got %q, want %q", j, got[j], n)
		}
	}
	// Running it again replaces the table instead of adding to it
	if err := s.ReplaceContacts([]contactRow{{"777@lid", "1001", "Sam Rivera", sourceContact}}); err != nil {
		t.Fatal(err)
	}
	var n int
	s.db.QueryRow("SELECT count(*) FROM contacts").Scan(&n)
	if n != 1 {
		t.Fatalf("contacts rows = %d", n)
	}
}

func TestNeedsName(t *testing.T) {
	for name, want := range map[string]bool{"": true, "777": true, "1001": true, "~Sam": true, "Sam": false, "Sam 2": false} {
		if got := needsName(name, lid("777")); got != want {
			t.Errorf("needsName(%q) = %v", name, got)
		}
	}
}
