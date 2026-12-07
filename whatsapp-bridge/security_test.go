package main

import (
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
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
	long := strings.Repeat("a", 300) + ".pdf"
	if got := safeName(long, "x"); len(got) > 200 || !strings.HasSuffix(got, ".pdf") {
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

func TestCheckSendPath(t *testing.T) {
	dir := t.TempDir()
	allowed := filepath.Join(dir, "allowed")
	other := filepath.Join(dir, "other")
	os.MkdirAll(allowed, 0700)
	os.MkdirAll(other, 0700)
	good := filepath.Join(allowed, "pic.jpg")
	bad := filepath.Join(other, "secret.txt")
	os.WriteFile(good, []byte("x"), 0600)
	os.WriteFile(bad, []byte("x"), 0600)
	link := filepath.Join(allowed, "link.txt")
	os.Symlink(bad, link)
	t.Setenv("WHATSAPP_MEDIA_ROOTS", allowed)

	if _, err := checkSendPath(good); err != nil {
		t.Errorf("file in an allowed folder refused: %v", err)
	}
	if _, err := checkSendPath(bad); err == nil {
		t.Error("file outside the allowed folders was accepted")
	}
	if _, err := checkSendPath(link); err == nil {
		t.Error("symlink pointing outside the allowed folders was accepted")
	}
	if _, err := checkSendPath(filepath.Join(allowed, "..", "other", "secret.txt")); err == nil {
		t.Error("../ escape was accepted")
	}
	if _, err := checkSendPath(allowed); err == nil {
		t.Error("a folder was accepted as a file")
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
