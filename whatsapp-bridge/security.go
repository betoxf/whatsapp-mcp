package main

import (
	"crypto/rand"
	"crypto/subtle"
	"encoding/hex"
	"fmt"
	"io"
	"io/fs"
	"mime"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"unicode"
	"unicode/utf8"
)

// storeDir holds the WhatsApp login, the message database and downloaded media.
const storeDir = "store"

// outboxDir is the one folder files are sent from unless WHATSAPP_MEDIA_ROOTS
// says otherwise. The agent copies a file here, then sends it.
const outboxDir = "outbox"

// maxSendBytes caps what is read into memory for one send.
const maxSendBytes = 256 << 20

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
			if err := os.Chmod(tokenPath, 0600); err != nil {
				return "", fmt.Errorf("cannot make %s private: %v", tokenPath, err)
			}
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

// makePrivate makes the store folder and everything in it readable only by
// this user: it holds the login keys and every message.
func makePrivate(dir string) error {
	return filepath.WalkDir(dir, func(path string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if d.Type()&fs.ModeSymlink != 0 {
			return nil
		}
		mode := os.FileMode(0600)
		if d.IsDir() {
			mode = 0700
		}
		return os.Chmod(path, mode)
	})
}

// guardAPI wraps a handler so only this computer's MCP server can call it:
// the request must carry the token, name this computer as its host (no DNS
// rebinding) and, when it has a body, be JSON (a web page cannot send that
// without a CORS preflight, which the bridge never answers).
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
		if r.Method != http.MethodGet {
			if ct, _, _ := mime.ParseMediaType(r.Header.Get("Content-Type")); ct != "application/json" {
				http.Error(w, "Content-Type must be application/json", http.StatusUnsupportedMediaType)
				return
			}
		}
		r.Body = http.MaxBytesReader(w, r.Body, 1<<20)
		next(w, r)
	}
}

// maxNameBytes keeps a saved file name (with the message ID in front) well
// under the 255-byte limit of most file systems.
const maxNameBytes = 150

// safeName turns a name chosen by someone else (a sender's file name, a chat
// JID) into one plain file name: no folders, no leading dots, no control or
// invisible formatting characters (such as right-to-left overrides), cut on a
// character boundary. It never returns "", "." or "..".
func safeName(name, fallback string) string {
	name = strings.ReplaceAll(name, "\\", "/")
	name = filepath.Base(name)
	name = strings.Map(func(r rune) rune {
		switch {
		case r == utf8.RuneError, r == '/', r == ':':
			return '_'
		case unicode.IsControl(r):
			return '_'
		case unicode.Is(unicode.Cf, r): // bidi overrides, zero-width characters
			return -1
		}
		return r
	}, name)
	name = strings.TrimLeft(strings.TrimSpace(name), ".")
	if len(name) > maxNameBytes {
		ext := filepath.Ext(name)
		if len(ext) > 20 {
			ext = ""
		}
		name = truncateUTF8(name[:len(name)-len(ext)], maxNameBytes-len(ext)) + ext
	}
	if name == "" || name == "." || name == ".." {
		return fallback
	}
	return name
}

func truncateUTF8(s string, n int) string {
	if len(s) <= n {
		return s
	}
	for n > 0 && !utf8.RuneStart(s[n]) {
		n--
	}
	return s[:n]
}

// insideDir reports whether path is dir itself or inside it (by name).
func insideDir(dir, path string) bool {
	rel, err := filepath.Rel(dir, path)
	return err == nil && rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator)) && !filepath.IsAbs(rel)
}

// underDir reports whether path is dirInfo's folder or inside it, comparing
// folders by identity instead of by name, so letter case (macOS, Windows),
// other spellings and links to the folder cannot get around it.
func underDir(dirInfo os.FileInfo, path string) bool {
	for p := path; ; {
		if info, err := os.Stat(p); err == nil && os.SameFile(info, dirInfo) {
			return true
		}
		parent := filepath.Dir(p)
		if parent == p {
			return false
		}
		p = parent
	}
}

// mediaRoots are the folders files may be sent from: the bridge's outbox, or
// the PATH-style list in WHATSAPP_MEDIA_ROOTS.
func mediaRoots() []string {
	roots := []string{outboxDir}
	if env := os.Getenv("WHATSAPP_MEDIA_ROOTS"); env != "" {
		roots = filepath.SplitList(env)
	}
	var out []string
	for _, r := range roots {
		if r = strings.TrimSpace(r); r == "" {
			continue
		}
		if abs, err := filepath.Abs(r); err == nil {
			out = append(out, abs)
		}
	}
	return out
}

// openSendFile opens a file the agent asked to send and checks the file that
// was actually opened, so swapping a link between the check and the read does
// not help. It refuses files outside the media roots, anything inside the
// bridge's store (the login and every message), files with more than one
// hard link, folders and devices, and files over maxSendBytes.
func openSendFile(path string) ([]byte, error) {
	if runtime.GOOS == "windows" && (strings.HasPrefix(path, `\\`) || strings.HasPrefix(path, "//")) {
		return nil, fmt.Errorf("refusing to send from a network path: %s", path)
	}
	f, err := os.Open(path)
	if err != nil {
		return nil, fmt.Errorf("file not found: %s", path)
	}
	defer f.Close()

	info, err := f.Stat()
	if err != nil || !info.Mode().IsRegular() {
		return nil, fmt.Errorf("not a regular file: %s", path)
	}
	if hardLinks(info) > 1 {
		return nil, fmt.Errorf("refusing to send a file with more than one hard link: %s", path)
	}
	if info.Size() > maxSendBytes {
		return nil, fmt.Errorf("file is larger than %d MB: %s", maxSendBytes>>20, path)
	}

	// Where the opened file really is, not where the path said it was
	real, err := openedPath(f)
	if err != nil {
		if real, err = filepath.EvalSymlinks(path); err != nil {
			return nil, fmt.Errorf("file not found: %s", path)
		}
	}
	real = mustAbs(real)
	if now, err := os.Stat(real); err != nil || !os.SameFile(now, info) {
		return nil, fmt.Errorf("file changed while it was being sent: %s", path)
	}

	if storeInfo, err := os.Stat(storeDir); err == nil && underDir(storeInfo, real) {
		return nil, fmt.Errorf("refusing to send a file from the bridge's store folder")
	}
	roots := mediaRoots()
	allowed := false
	for _, root := range roots {
		if rootInfo, err := os.Stat(root); err == nil && rootInfo.IsDir() && underDir(rootInfo, real) {
			allowed = true
			break
		}
	}
	if !allowed {
		return nil, fmt.Errorf("refusing to send %s: copy it into %s first (WHATSAPP_MEDIA_ROOTS changes which folders are allowed)", path, strings.Join(roots, ", "))
	}

	data, err := io.ReadAll(io.LimitReader(f, maxSendBytes+1))
	if err != nil {
		return nil, fmt.Errorf("error reading %s: %v", path, err)
	}
	if len(data) > maxSendBytes {
		return nil, fmt.Errorf("file is larger than %d MB: %s", maxSendBytes>>20, path)
	}
	return data, nil
}

// checkRecipient refuses recipients an agent should never reach on its own:
// your Status (it goes to every contact), broadcast lists, channels and bots.
// WHATSAPP_READ_ONLY=1 refuses every send; WHATSAPP_ALLOWED_RECIPIENTS (a
// comma-separated list of phone numbers or JIDs) limits sends to that list.
func checkRecipient(user, server string) error {
	if v := strings.ToLower(os.Getenv("WHATSAPP_READ_ONLY")); v == "1" || v == "true" || v == "yes" {
		return fmt.Errorf("sending is turned off (WHATSAPP_READ_ONLY)")
	}
	switch server {
	case "broadcast", "newsletter", "bot":
		return fmt.Errorf("refusing to send to %s@%s: Status, broadcast lists, channels and bots are not allowed", user, server)
	}
	if list := strings.TrimSpace(os.Getenv("WHATSAPP_ALLOWED_RECIPIENTS")); list != "" {
		jid := user + "@" + server
		for _, item := range strings.Split(list, ",") {
			item = strings.TrimPrefix(strings.TrimSpace(item), "+")
			if item != "" && (item == jid || (!strings.Contains(item, "@") && item == user)) {
				return nil
			}
		}
		return fmt.Errorf("refusing to send to %s: not in WHATSAPP_ALLOWED_RECIPIENTS", jid)
	}
	return nil
}

func mustAbs(path string) string {
	if abs, err := filepath.Abs(path); err == nil {
		return abs
	}
	return path
}

func fileExists(path string) bool {
	info, err := os.Lstat(path)
	return err == nil && info.Mode().IsRegular()
}
