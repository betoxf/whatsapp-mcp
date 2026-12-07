package main

import (
	"crypto/rand"
	"crypto/subtle"
	"encoding/hex"
	"fmt"
	"mime"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"strings"
)

// storeDir holds the WhatsApp login, the message database and downloaded media.
const storeDir = "store"

// tokenPath is where the bridge keeps the token every API request must carry.
// The MCP server reads the same file. WHATSAPP_BRIDGE_TOKEN overrides it.
var tokenPath = filepath.Join(storeDir, ".bridge-token")

// loadOrCreateToken returns the API token, creating a random one on first start.
func loadOrCreateToken() (string, error) {
	if t := strings.TrimSpace(os.Getenv("WHATSAPP_BRIDGE_TOKEN")); t != "" {
		return t, nil
	}
	if b, err := os.ReadFile(tokenPath); err == nil {
		if t := strings.TrimSpace(string(b)); t != "" {
			return t, nil
		}
	}
	buf := make([]byte, 32)
	if _, err := rand.Read(buf); err != nil {
		return "", err
	}
	token := hex.EncodeToString(buf)
	if err := os.WriteFile(tokenPath, []byte(token+"\n"), 0600); err != nil {
		return "", err
	}
	return token, nil
}

// guardAPI wraps a handler so only this computer's MCP server can call it:
// the request must carry the token, be JSON (a web page cannot send that
// without a CORS preflight, which the bridge never answers) and name this
// computer as its host (no DNS rebinding).
func guardAPI(token string, next http.HandlerFunc) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		host, _, err := net.SplitHostPort(r.Host)
		if err != nil {
			host = r.Host
		}
		if host != "localhost" && host != "127.0.0.1" && host != "::1" {
			http.Error(w, "Forbidden host", http.StatusForbidden)
			return
		}
		got := strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
		if subtle.ConstantTimeCompare([]byte(got), []byte(token)) != 1 {
			http.Error(w, "Missing or wrong token", http.StatusUnauthorized)
			return
		}
		if ct, _, _ := mime.ParseMediaType(r.Header.Get("Content-Type")); ct != "application/json" {
			http.Error(w, "Content-Type must be application/json", http.StatusUnsupportedMediaType)
			return
		}
		next(w, r)
	}
}

// safeName turns a name chosen by someone else (a sender's file name, a chat
// JID) into one plain file name: no folders, no leading dots, no control
// characters. It never returns "", "." or "..".
func safeName(name, fallback string) string {
	name = strings.ReplaceAll(name, "\\", "/")
	name = filepath.Base(name)
	name = strings.Map(func(r rune) rune {
		if r < 0x20 || r == 0x7f || r == '/' || r == ':' {
			return '_'
		}
		return r
	}, name)
	name = strings.TrimLeft(strings.TrimSpace(name), ".")
	if len(name) > 200 {
		ext := filepath.Ext(name)
		if len(ext) > 20 {
			ext = ""
		}
		name = name[:200-len(ext)] + ext
	}
	if name == "" {
		return fallback
	}
	return name
}

// insideDir reports whether path is dir itself or inside it.
func insideDir(dir, path string) bool {
	rel, err := filepath.Rel(dir, path)
	return err == nil && rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator)) && !filepath.IsAbs(rel)
}

// mediaRoots are the folders files may be sent from. WHATSAPP_MEDIA_ROOTS
// (a PATH-style list) replaces the default: the usual user folders and the
// temporary folders.
func mediaRoots() []string {
	var roots []string
	if env := os.Getenv("WHATSAPP_MEDIA_ROOTS"); env != "" {
		roots = filepath.SplitList(env)
	} else {
		if home, err := os.UserHomeDir(); err == nil {
			for _, d := range []string{"Downloads", "Desktop", "Documents", "Pictures", "Movies", "Videos", "Music"} {
				roots = append(roots, filepath.Join(home, d))
			}
		}
		roots = append(roots, os.TempDir())
		if runtime.GOOS != "windows" {
			roots = append(roots, "/tmp")
		}
	}
	var out []string
	for _, r := range roots {
		if r = strings.TrimSpace(r); r == "" {
			continue
		}
		if abs, err := filepath.Abs(r); err == nil {
			if real, err := filepath.EvalSymlinks(abs); err == nil {
				abs = real
			}
			out = append(out, abs)
		}
	}
	return out
}

// checkSendPath refuses to send a file outside the media roots, inside the
// bridge's own store (the login and every message), or that is not a
// regular file. It returns the resolved path to read.
func checkSendPath(path string) (string, error) {
	abs, err := filepath.Abs(path)
	if err != nil {
		return "", err
	}
	real, err := filepath.EvalSymlinks(abs)
	if err != nil {
		return "", fmt.Errorf("file not found: %s", path)
	}
	info, err := os.Stat(real)
	if err != nil || !info.Mode().IsRegular() {
		return "", fmt.Errorf("not a regular file: %s", path)
	}
	if store, err := filepath.Abs(storeDir); err == nil {
		if s, err := filepath.EvalSymlinks(store); err == nil {
			store = s
		}
		if insideDir(store, real) {
			return "", fmt.Errorf("refusing to send a file from the bridge's store folder")
		}
	}
	roots := mediaRoots()
	for _, root := range roots {
		if insideDir(root, real) {
			return real, nil
		}
	}
	return "", fmt.Errorf("refusing to send %s: files can only be sent from %s (set WHATSAPP_MEDIA_ROOTS to change this)", path, strings.Join(roots, ", "))
}

func mustAbs(path string) string {
	if abs, err := filepath.Abs(path); err == nil {
		return abs
	}
	return path
}

func fileExists(path string) bool {
	info, err := os.Stat(path)
	return err == nil && info.Mode().IsRegular()
}
