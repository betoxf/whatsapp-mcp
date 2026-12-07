package main

import (
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"unicode/utf8"
)

func TestSafeName(t *testing.T) {
	cases := map[string]string{
		"photo.jpg":             "photo.jpg",
		"../../.zshrc":          "zshrc",
		"..\\..\\evil.exe":      "evil.exe",
		"/etc/passwd":           "passwd",
		"..":                    "fallback",
		"":                      "fallback",
		".hidden":               "hidden",
		"a\x00b\nc.txt":         "a_b_c.txt",
		"120363@g.us":           "120363@g.us",
		"5218_1@s.whatsapp.net": "5218_1@s.whatsapp.net",
	}
	for in, want := range cases {
		if got := safeName(in, "fallback"); got != want {
			t.Errorf("safeName(%q) = %q, want %q", in, got, want)
		}
	}
	cut := safeName(strings.Repeat("é", 100)+".pdf", "x")
	if !utf8.ValidString(cut) || len(cut) > maxNameBytes {
		t.Errorf("multi-byte name cut badly: %d bytes, valid=%v", len(cut), utf8.ValidString(cut))
	}
	long := strings.Repeat("a", 300) + ".pdf"
	if got := safeName(long, "x"); len(got) > maxNameBytes || !strings.HasSuffix(got, ".pdf") {
		t.Errorf("long name not shortened with its extension: %d %q", len(got), got[len(got)-8:])
	}
}

func TestInsideDir(t *testing.T) {
	if !insideDir("/a/b", "/a/b/c.txt") || !insideDir("/a/b", "/a/b") {
		t.Error("paths inside should be inside")
	}
	if insideDir("/a/b", "/a/bc/d") || insideDir("/a/b", "/a/b/../c") || insideDir("/a/b", "/etc/passwd") {
		t.Error("paths outside should be outside")
	}
}

func TestOpenSendFile(t *testing.T) {
	dir := t.TempDir()
	t.Chdir(dir) // the store folder is relative to the bridge's folder
	allowed := filepath.Join(dir, "allowed")
	other := filepath.Join(dir, "other")
	for _, d := range []string{allowed, other, storeDir} {
		os.MkdirAll(d, 0700)
	}
	good := filepath.Join(allowed, "pic.jpg")
	bad := filepath.Join(other, "secret.txt")
	login := filepath.Join(storeDir, "whatsapp.db")
	for _, f := range []string{good, bad, login} {
		os.WriteFile(f, []byte("x"), 0600)
	}
	os.Symlink(bad, filepath.Join(allowed, "link.txt"))
	os.Link(bad, filepath.Join(allowed, "hardlink.txt"))
	os.Symlink(mustAbs(storeDir), filepath.Join(allowed, "store-link"))
	t.Setenv("WHATSAPP_MEDIA_ROOTS", allowed+string(os.PathListSeparator)+dir)

	if _, err := openSendFile(good); err != nil {
		t.Errorf("file in an allowed folder refused: %v", err)
	}
	t.Setenv("WHATSAPP_MEDIA_ROOTS", allowed)
	for name, path := range map[string]string{
		"outside the allowed folders":  bad,
		"symlink pointing outside":     filepath.Join(allowed, "link.txt"),
		"hard link to an outside file": filepath.Join(allowed, "hardlink.txt"),
		"../ escape":                   filepath.Join(allowed, "..", "other", "secret.txt"),
		"a folder":                     allowed,
	} {
		if _, err := openSendFile(path); err == nil {
			t.Errorf("%s was accepted: %s", name, path)
		}
	}
	// The store is refused even when it sits inside an allowed folder, by any
	// spelling: a link to it, or other letter case on case-insensitive disks
	t.Setenv("WHATSAPP_MEDIA_ROOTS", dir)
	for _, path := range []string{
		login,
		filepath.Join(allowed, "store-link", "whatsapp.db"),
		filepath.Join(dir, "STORE", "whatsapp.db"),
	} {
		if _, err := os.Stat(path); err != nil {
			continue // case-sensitive disk: that spelling does not exist
		}
		if _, err := openSendFile(path); err == nil {
			t.Errorf("file in the store was accepted: %s", path)
		}
	}
}

func TestDefaultRootIsTheOutbox(t *testing.T) {
	dir := t.TempDir()
	t.Chdir(dir)
	os.MkdirAll(outboxDir, 0700)
	os.WriteFile(filepath.Join(outboxDir, "a.pdf"), []byte("x"), 0600)
	os.WriteFile("b.pdf", []byte("x"), 0600)
	t.Setenv("WHATSAPP_MEDIA_ROOTS", "")
	if _, err := openSendFile(filepath.Join(outboxDir, "a.pdf")); err != nil {
		t.Errorf("outbox file refused: %v", err)
	}
	if _, err := openSendFile("b.pdf"); err == nil {
		t.Error("file outside the outbox accepted by default")
	}
}

func TestCheckRecipient(t *testing.T) {
	for _, s := range []string{"broadcast", "newsletter", "bot"} {
		if checkRecipient("status", s) == nil {
			t.Errorf("%s accepted", s)
		}
	}
	if err := checkRecipient("15551234", "s.whatsapp.net"); err != nil {
		t.Errorf("normal recipient refused: %v", err)
	}
	t.Setenv("WHATSAPP_ALLOWED_RECIPIENTS", "+15551234, 1203@g.us")
	if checkRecipient("15551234", "s.whatsapp.net") != nil || checkRecipient("1203", "g.us") != nil {
		t.Error("allowed recipient refused")
	}
	if checkRecipient("1555123", "s.whatsapp.net") == nil {
		t.Error("recipient outside the allowlist accepted")
	}
	t.Setenv("WHATSAPP_READ_ONLY", "1")
	if checkRecipient("15551234", "s.whatsapp.net") == nil {
		t.Error("send allowed in read-only mode")
	}
}

func TestAnalyzeOggOpusTruncated(t *testing.T) {
	page := append([]byte("OggS"), make([]byte, 23)...)
	page[26] = 1 // one segment
	page = append(page, 255)
	if _, _, err := analyzeOggOpus(page); err != nil && strings.Contains(err.Error(), "panic") {
		t.Fatal(err)
	}
}

func TestGuardAPI(t *testing.T) {
	h := guardAPI("secret", func(w http.ResponseWriter, r *http.Request) { w.WriteHeader(http.StatusOK) })
	try := func(host, auth, ct string) int {
		r := httptest.NewRequest(http.MethodPost, "http://"+host+"/api/send", strings.NewReader("{}"))
		if auth != "" {
			r.Header.Set("Authorization", auth)
		}
		if ct != "" {
			r.Header.Set("Content-Type", ct)
		}
		w := httptest.NewRecorder()
		h(w, r)
		return w.Code
	}
	if c := try("localhost:8080", "Bearer secret", "application/json"); c != http.StatusOK {
		t.Errorf("good request: %d", c)
	}
	if c := try("127.0.0.1:8080", "Bearer secret", "application/json; charset=utf-8"); c != http.StatusOK {
		t.Errorf("good request with charset: %d", c)
	}
	if c := try("localhost:8080", "", "application/json"); c != http.StatusUnauthorized {
		t.Errorf("no token: %d", c)
	}
	if c := try("localhost:8080", "Bearer wrong", "application/json"); c != http.StatusUnauthorized {
		t.Errorf("wrong token: %d", c)
	}
	if c := try("localhost:8080", "Bearer secret", "text/plain"); c != http.StatusUnsupportedMediaType {
		t.Errorf("text/plain (what a web page can send): %d", c)
	}
	if c := try("evil.example:8080", "Bearer secret", "application/json"); c != http.StatusForbidden {
		t.Errorf("rebinding host: %d", c)
	}
}
