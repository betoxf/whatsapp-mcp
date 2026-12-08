package main

import (
	"context"
	"database/sql"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"math"
	"math/rand"
	"mime"
	"net/http"
	"os"
	"os/signal"
	"path/filepath"
	"reflect"
	"strings"
	"syscall"
	"time"

	_ "github.com/mattn/go-sqlite3"
	"github.com/mdp/qrterminal"

	"bytes"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/appstate"
	waProto "go.mau.fi/whatsmeow/binary/proto"
	"go.mau.fi/whatsmeow/store/sqlstore"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
	waLog "go.mau.fi/whatsmeow/util/log"
	"google.golang.org/protobuf/proto"
)

// Message represents a chat message for our client
type Message struct {
	Time      time.Time
	Sender    string
	Content   string
	IsFromMe  bool
	MediaType string
	Filename  string
}

// Get messages from a chat
func (store *MessageStore) GetMessages(chatJID string, limit int) ([]Message, error) {
	rows, err := store.db.Query(
		"SELECT sender, content, timestamp, is_from_me, media_type, filename FROM messages WHERE chat_jid = ? ORDER BY timestamp DESC LIMIT ?",
		chatJID, limit,
	)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var messages []Message
	for rows.Next() {
		var msg Message
		var timestamp time.Time
		err := rows.Scan(&msg.Sender, &msg.Content, &timestamp, &msg.IsFromMe, &msg.MediaType, &msg.Filename)
		if err != nil {
			return nil, err
		}
		msg.Time = timestamp
		messages = append(messages, msg)
	}

	return messages, nil
}

// Get all chats
func (store *MessageStore) GetChats() (map[string]time.Time, error) {
	rows, err := store.db.Query("SELECT jid, last_message_time FROM chats ORDER BY last_message_time DESC")
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	chats := make(map[string]time.Time)
	for rows.Next() {
		var jid string
		var lastMessageTime time.Time
		err := rows.Scan(&jid, &lastMessageTime)
		if err != nil {
			return nil, err
		}
		chats[jid] = lastMessageTime
	}

	return chats, nil
}

// Extract text content from a message
func extractTextContent(msg *waProto.Message) string {
	if msg == nil {
		return ""
	}

	// Try to get text content
	if text := msg.GetConversation(); text != "" {
		return text
	} else if extendedText := msg.GetExtendedTextMessage(); extendedText != nil {
		return extendedText.GetText()
	}

	// Media sent with words: the words are the caption
	if img := msg.GetImageMessage(); img != nil {
		return img.GetCaption()
	} else if vid := msg.GetVideoMessage(); vid != nil {
		return vid.GetCaption()
	} else if doc := msg.GetDocumentMessage(); doc != nil {
		return doc.GetCaption()
	} else if dwc := msg.GetDocumentWithCaptionMessage(); dwc != nil {
		return extractTextContent(dwc.GetMessage())
	}

	// Messages with no text of their own, written out so they are not lost
	if loc := msg.GetLocationMessage(); loc != nil {
		return strings.TrimSpace(fmt.Sprintf("[location] %.6f,%.6f %s %s",
			loc.GetDegreesLatitude(), loc.GetDegreesLongitude(), loc.GetName(), loc.GetAddress()))
	} else if live := msg.GetLiveLocationMessage(); live != nil {
		return strings.TrimSpace(fmt.Sprintf("[live location] %.6f,%.6f %s",
			live.GetDegreesLatitude(), live.GetDegreesLongitude(), live.GetCaption()))
	} else if contact := msg.GetContactMessage(); contact != nil {
		return "[contact] " + contact.GetDisplayName()
	} else if contacts := msg.GetContactsArrayMessage(); contacts != nil {
		names := make([]string, 0, len(contacts.GetContacts()))
		for _, c := range contacts.GetContacts() {
			names = append(names, c.GetDisplayName())
		}
		return "[contacts] " + strings.Join(names, ", ")
	}
	for _, poll := range []*waProto.PollCreationMessage{
		msg.GetPollCreationMessage(), msg.GetPollCreationMessageV2(), msg.GetPollCreationMessageV3(),
	} {
		if poll != nil {
			options := make([]string, 0, len(poll.GetOptions()))
			for _, o := range poll.GetOptions() {
				options = append(options, o.GetOptionName())
			}
			return "[poll] " + poll.GetName() + ": " + strings.Join(options, " / ")
		}
	}

	return ""
}

// SendMessageResponse represents the response for the send message API
type SendMessageResponse struct {
	Success bool   `json:"success"`
	Message string `json:"message"`
	ID      string `json:"id,omitempty"` // the sent message's ID
}

// SendMessageRequest represents the request body for the send message API
type SendMessageRequest struct {
	Recipient string `json:"recipient"`
	Message   string `json:"message"`
	MediaPath string `json:"media_path,omitempty"`
	Voice     bool   `json:"voice,omitempty"` // send audio as a voice message
}

// exitNotLinked is the exit code when WhatsApp is not linked (or was logged
// out); the MCP server turns it into a "scan the QR code" message.
const exitNotLinked = 3

// Function to send a WhatsApp message
func sendWhatsAppMessage(client *whatsmeow.Client, messageStore *MessageStore, recipient string, message string, mediaPath string, voice bool) (bool, string, string) {
	if !client.IsConnected() {
		return false, "Not connected to WhatsApp", ""
	}

	recipientJID, err := parseRecipient(recipient)
	if err != nil {
		return false, err.Error(), ""
	}

	msg := &waProto.Message{}

	// Check if we have media to send
	if mediaPath != "" {
		// Read media file, only from the allowed folders
		mediaData, err := openSendFile(mediaPath)
		if err != nil {
			return false, err.Error(), ""
		}

		// Determine media type and mime type based on file extension
		fileExt := strings.ToLower(strings.TrimPrefix(filepath.Ext(mediaPath), "."))
		if voice && fileExt != "ogg" {
			if mediaData, err = convertToVoice(mediaData); err != nil {
				return false, err.Error(), ""
			}
			fileExt = "ogg"
		}
		var mediaType whatsmeow.MediaType
		var mimeType string

		// Handle different media types
		switch fileExt {
		// Image types
		case "jpg", "jpeg":
			mediaType = whatsmeow.MediaImage
			mimeType = "image/jpeg"
		case "png":
			mediaType = whatsmeow.MediaImage
			mimeType = "image/png"
		case "gif":
			mediaType = whatsmeow.MediaImage
			mimeType = "image/gif"
		case "webp":
			mediaType = whatsmeow.MediaImage
			mimeType = "image/webp"

		// Audio types
		case "ogg":
			mediaType = whatsmeow.MediaAudio
			mimeType = "audio/ogg; codecs=opus"

		// Video types
		case "mp4":
			mediaType = whatsmeow.MediaVideo
			mimeType = "video/mp4"
		case "avi":
			mediaType = whatsmeow.MediaVideo
			mimeType = "video/avi"
		case "mov":
			mediaType = whatsmeow.MediaVideo
			mimeType = "video/quicktime"

		// Document types (for any other file type)
		default:
			mediaType = whatsmeow.MediaDocument
			mimeType = mime.TypeByExtension(filepath.Ext(mediaPath))
			if mimeType == "" {
				mimeType = "application/octet-stream"
			}
		}

		// Upload media to WhatsApp servers
		resp, err := client.Upload(context.Background(), mediaData, mediaType)
		if err != nil {
			return false, fmt.Sprintf("Error uploading media: %v", err), ""
		}

		// Create the appropriate message type based on media type
		switch mediaType {
		case whatsmeow.MediaImage:
			msg.ImageMessage = &waProto.ImageMessage{
				Caption:       proto.String(message),
				Mimetype:      proto.String(mimeType),
				URL:           &resp.URL,
				DirectPath:    &resp.DirectPath,
				MediaKey:      resp.MediaKey,
				FileEncSHA256: resp.FileEncSHA256,
				FileSHA256:    resp.FileSHA256,
				FileLength:    &resp.FileLength,
			}
		case whatsmeow.MediaAudio:
			// Handle ogg audio files
			var seconds uint32 = 30 // Default fallback
			var waveform []byte = nil

			// Try to analyze the ogg file
			if strings.Contains(mimeType, "ogg") {
				analyzedSeconds, analyzedWaveform, err := analyzeOggOpus(mediaData)
				if err == nil {
					seconds = analyzedSeconds
					waveform = analyzedWaveform
				} else {
					return false, fmt.Sprintf("Failed to analyze Ogg Opus file: %v", err), ""
				}
			} else {
				fmt.Printf("Not an Ogg Opus file: %s\n", mimeType)
			}

			msg.AudioMessage = &waProto.AudioMessage{
				Mimetype:      proto.String(mimeType),
				URL:           &resp.URL,
				DirectPath:    &resp.DirectPath,
				MediaKey:      resp.MediaKey,
				FileEncSHA256: resp.FileEncSHA256,
				FileSHA256:    resp.FileSHA256,
				FileLength:    &resp.FileLength,
				Seconds:       proto.Uint32(seconds),
				PTT:           proto.Bool(true),
				Waveform:      waveform,
			}
		case whatsmeow.MediaVideo:
			msg.VideoMessage = &waProto.VideoMessage{
				Caption:       proto.String(message),
				Mimetype:      proto.String(mimeType),
				URL:           &resp.URL,
				DirectPath:    &resp.DirectPath,
				MediaKey:      resp.MediaKey,
				FileEncSHA256: resp.FileEncSHA256,
				FileSHA256:    resp.FileSHA256,
				FileLength:    &resp.FileLength,
			}
		case whatsmeow.MediaDocument:
			msg.DocumentMessage = &waProto.DocumentMessage{
				Title:         proto.String(filepath.Base(mediaPath)),
				FileName:      proto.String(filepath.Base(mediaPath)),
				Caption:       proto.String(message),
				Mimetype:      proto.String(mimeType),
				URL:           &resp.URL,
				DirectPath:    &resp.DirectPath,
				MediaKey:      resp.MediaKey,
				FileEncSHA256: resp.FileEncSHA256,
				FileSHA256:    resp.FileSHA256,
				FileLength:    &resp.FileLength,
			}
		}
	} else {
		msg.Conversation = proto.String(message)
	}

	id, err := sendAndSave(client, messageStore, recipientJID, msg)
	if err != nil {
		return false, fmt.Sprintf("Error sending message: %v", err), ""
	}
	return true, fmt.Sprintf("Message sent to %s", recipient), id
}

// parseRecipient turns a phone number or JID into a JID we may send to.
func parseRecipient(recipient string) (types.JID, error) {
	recipientJID := types.JID{User: recipient, Server: types.DefaultUserServer}
	if strings.Contains(recipient, "@") {
		var err error
		if recipientJID, err = types.ParseJID(recipient); err != nil {
			return types.JID{}, fmt.Errorf("Error parsing JID: %v", err)
		}
	}
	if err := checkRecipient(recipientJID.User, recipientJID.Server); err != nil {
		return types.JID{}, err
	}
	return recipientJID, nil
}

// sendAndSave sends a message and saves it: WhatsApp does not echo our own
// sends back, so it would be missing from every chat.
func sendAndSave(client *whatsmeow.Client, messageStore *MessageStore, to types.JID, msg *waProto.Message) (string, error) {
	resp, err := client.SendMessage(context.Background(), to, msg)
	if err != nil {
		return "", err
	}
	sent := &events.Message{
		Info: types.MessageInfo{
			MessageSource: types.MessageSource{
				Chat:     to,
				Sender:   client.Store.GetJID().ToNonAD(),
				IsFromMe: true,
				IsGroup:  to.Server == types.GroupServer,
			},
			ID:        resp.ID,
			Timestamp: resp.Timestamp,
		},
		Message: msg,
	}
	storeEvent(client, messageStore, sent, nil, waLog.Noop)
	return resp.ID, nil
}

// Extract media info from a message
func extractMediaInfo(msg *waProto.Message) (mediaType string, filename string, url string, mediaKey []byte, fileSHA256 []byte, fileEncSHA256 []byte, fileLength uint64) {
	if msg == nil {
		return "", "", "", nil, nil, nil, 0
	}

	// Check for image message
	if img := msg.GetImageMessage(); img != nil {
		return "image", "image_" + time.Now().Format("20060102_150405") + ".jpg",
			img.GetURL(), img.GetMediaKey(), img.GetFileSHA256(), img.GetFileEncSHA256(), img.GetFileLength()
	}

	// Check for video message (a round video note is a video too)
	vid := msg.GetVideoMessage()
	if vid == nil {
		vid = msg.GetPtvMessage()
	}
	if vid != nil {
		return "video", "video_" + time.Now().Format("20060102_150405") + ".mp4",
			vid.GetURL(), vid.GetMediaKey(), vid.GetFileSHA256(), vid.GetFileEncSHA256(), vid.GetFileLength()
	}

	// Check for audio message
	if aud := msg.GetAudioMessage(); aud != nil {
		return "audio", "audio_" + time.Now().Format("20060102_150405") + ".ogg",
			aud.GetURL(), aud.GetMediaKey(), aud.GetFileSHA256(), aud.GetFileEncSHA256(), aud.GetFileLength()
	}

	// Check for sticker message
	if st := msg.GetStickerMessage(); st != nil {
		return "sticker", "sticker.webp",
			st.GetURL(), st.GetMediaKey(), st.GetFileSHA256(), st.GetFileEncSHA256(), st.GetFileLength()
	}

	// Check for document message
	if doc := msg.GetDocumentMessage(); doc != nil {
		filename := doc.GetFileName()
		if filename == "" {
			filename = "document_" + time.Now().Format("20060102_150405")
		}
		return "document", filename,
			doc.GetURL(), doc.GetMediaKey(), doc.GetFileSHA256(), doc.GetFileEncSHA256(), doc.GetFileLength()
	}

	return "", "", "", nil, nil, nil, 0
}

// noteDisappearing keeps a chat's disappearing-messages timer, from the
// setting message or from the timer every message carries.
func noteDisappearing(store *MessageStore, evt *events.Message) {
	if pm := evt.Message.GetProtocolMessage(); pm != nil && pm.GetType() == waProto.ProtocolMessage_EPHEMERAL_SETTING {
		store.SetDisappearing(evt.Info.Chat, pm.GetEphemeralExpiration())
	} else if ci := contextInfo(evt.Message); ci != nil && ci.GetExpiration() > 0 {
		store.SetDisappearing(evt.Info.Chat, ci.GetExpiration())
	}
}

// mediaLength is how long a voice note, audio or video lasts, and whether
// the audio is a voice note (recorded in the chat) rather than a sent file.
func mediaLength(msg *waProto.Message) (seconds uint32, voiceNote bool) {
	if aud := msg.GetAudioMessage(); aud != nil {
		return aud.GetSeconds(), aud.GetPTT()
	}
	if vid := msg.GetVideoMessage(); vid != nil {
		return vid.GetSeconds(), false
	}
	if vid := msg.GetPtvMessage(); vid != nil {
		return vid.GetSeconds(), false
	}
	return 0, false
}

// storeEvent saves what a message event changes: a new message, an edit or
// a delete. Live messages, history sync and our own sends all go through here.
func storeEvent(client *whatsmeow.Client, messageStore *MessageStore, evt *events.Message, conversation interface{}, logger waLog.Logger) bool {
	change := eventChange(evt)
	if conversation == nil {
		noteDisappearing(messageStore, evt)
	}
	if change.Kind == changeNone {
		return false
	}
	if change.Kind == changeStore {
		noteAttention(&change.Row, evt.Message, myIDs(client))
		if names := pollOptions(evt.Message); names != nil {
			messageStore.SavePollOptions(change.Row.ID, change.Row.ChatJID, names)
		}
		if change.Row.FromMe {
			// Writing in a chat means you have read it
			messageStore.MarkReadUntil(evt.Info.Chat, change.Row.Time)
		}
	}
	chatJID := change.Row.ChatJID
	if change.Kind == changeStore {
		// The chat row comes first: messages point to it
		name := GetChatName(client, messageStore, evt.Info.Chat, chatJID, conversation, change.Row.Sender, logger)
		if err := messageStore.StoreChat(chatJID, name, change.Row.Time); err != nil {
			logger.Warnf("Failed to store chat %s: %v", chatJID, err)
			return false
		}
	}
	changed, err := messageStore.Apply(change)
	if err != nil {
		logger.Warnf("Failed to store message %s in %s: %v", change.Row.ID, chatJID, err)
		return false
	}
	return changed
}

// Handle regular incoming messages with media support
func handleMessage(client *whatsmeow.Client, messageStore *MessageStore, msg *events.Message, logger waLog.Logger) {
	if handlePollVote(client, messageStore, msg, logger) {
		return
	}
	if !storeEvent(client, messageStore, msg, nil, logger) {
		return
	}
	// Log that a message arrived, never what it says
	direction := "←"
	if msg.Info.IsFromMe {
		direction = "→"
	}
	fmt.Printf("[%s] %s %s: %s\n", msg.Info.Timestamp.Format("2006-01-02 15:04:05"), direction,
		msg.Info.Sender.User, describeChange(eventChange(msg)))
}

func describeChange(c msgChange) string {
	switch c.Kind {
	case changeEdit:
		return "edited a message"
	case changeRevoke:
		return "deleted a message"
	}
	if c.Row.MediaType != "" {
		return "[" + c.Row.MediaType + "]"
	}
	return fmt.Sprintf("text (%d characters)", len(c.Row.Content))
}

// DownloadMediaRequest represents the request body for the download media API
type DownloadMediaRequest struct {
	MessageID string `json:"message_id"`
	ChatJID   string `json:"chat_jid"`
}

// DownloadMediaResponse represents the response for the download media API
type DownloadMediaResponse struct {
	Success  bool   `json:"success"`
	Message  string `json:"message"`
	Filename string `json:"filename,omitempty"`
	Path     string `json:"path,omitempty"`
}

// Store additional media info in the database
func (store *MessageStore) StoreMediaInfo(id, chatJID, url string, mediaKey, fileSHA256, fileEncSHA256 []byte, fileLength uint64) error {
	_, err := store.db.Exec(
		"UPDATE messages SET url = ?, media_key = ?, file_sha256 = ?, file_enc_sha256 = ?, file_length = ? WHERE id = ? AND chat_jid = ?",
		url, mediaKey, fileSHA256, fileEncSHA256, fileLength, id, chatJID,
	)
	return err
}

// Get media info from the database
func (store *MessageStore) GetMediaInfo(id, chatJID string) (string, string, string, []byte, []byte, []byte, uint64, error) {
	var mediaType, filename, url string
	var mediaKey, fileSHA256, fileEncSHA256 []byte
	var fileLength uint64

	err := store.db.QueryRow(
		"SELECT media_type, filename, url, media_key, file_sha256, file_enc_sha256, file_length FROM messages WHERE id = ? AND chat_jid = ?",
		id, chatJID,
	).Scan(&mediaType, &filename, &url, &mediaKey, &fileSHA256, &fileEncSHA256, &fileLength)

	return mediaType, filename, url, mediaKey, fileSHA256, fileEncSHA256, fileLength, err
}

// MediaDownloader implements the whatsmeow.DownloadableMessage interface
type MediaDownloader struct {
	URL           string
	DirectPath    string
	MediaKey      []byte
	FileLength    uint64
	FileSHA256    []byte
	FileEncSHA256 []byte
	MediaType     whatsmeow.MediaType
}

// GetDirectPath implements the DownloadableMessage interface
func (d *MediaDownloader) GetDirectPath() string {
	return d.DirectPath
}

// GetURL implements the DownloadableMessage interface
func (d *MediaDownloader) GetURL() string {
	return d.URL
}

// GetMediaKey implements the DownloadableMessage interface
func (d *MediaDownloader) GetMediaKey() []byte {
	return d.MediaKey
}

// GetFileLength implements the DownloadableMessage interface
func (d *MediaDownloader) GetFileLength() uint64 {
	return d.FileLength
}

// GetFileSHA256 implements the DownloadableMessage interface
func (d *MediaDownloader) GetFileSHA256() []byte {
	return d.FileSHA256
}

// GetFileEncSHA256 implements the DownloadableMessage interface
func (d *MediaDownloader) GetFileEncSHA256() []byte {
	return d.FileEncSHA256
}

// GetMediaType implements the DownloadableMessage interface
func (d *MediaDownloader) GetMediaType() whatsmeow.MediaType {
	return d.MediaType
}

// Function to download media from a message
func downloadMedia(client *whatsmeow.Client, messageStore *MessageStore, messageID, chatJID string) (bool, string, string, string, error) {
	// Query the database for the message
	var mediaType, filename, url string
	var mediaKey, fileSHA256, fileEncSHA256 []byte
	var fileLength uint64
	var err error

	// First, check if we already have this file
	chatDir := filepath.Join(storeDir, safeName(strings.ReplaceAll(chatJID, ":", "_"), "chat"))
	localPath := ""

	// Get media info from the database
	mediaType, filename, url, mediaKey, fileSHA256, fileEncSHA256, fileLength, err = messageStore.GetMediaInfo(messageID, chatJID)

	if err != nil {
		// Try to get basic info if extended info isn't available
		err = messageStore.db.QueryRow(
			"SELECT media_type, filename FROM messages WHERE id = ? AND chat_jid = ?",
			messageID, chatJID,
		).Scan(&mediaType, &filename)

		if err != nil {
			return false, "", "", "", fmt.Errorf("failed to find message: %v", err)
		}
	}

	// Check if this is a media message
	if mediaType == "" {
		return false, "", "", "", fmt.Errorf("not a media message")
	}

	// Create directory for the chat if it doesn't exist
	if err := os.MkdirAll(chatDir, 0700); err != nil {
		return false, "", "", "", fmt.Errorf("failed to create chat directory: %v", err)
	}

	// The sender chooses the file name: keep only a plain name, and start it
	// with the message ID so two files with the same name never collide
	legacyName := safeName(filename, mediaType) // how older versions named it
	filename = safeName(messageID, "message") + "_" + legacyName
	localPath = filepath.Join(chatDir, filename)
	if store, err := filepath.Abs(storeDir); err != nil || !insideDir(store, mustAbs(localPath)) {
		return false, "", "", "", fmt.Errorf("refusing to save media outside the store folder")
	}

	// Get absolute path
	absPath, err := filepath.Abs(localPath)
	if err != nil {
		return false, "", "", "", fmt.Errorf("failed to get absolute path: %v", err)
	}

	// Check if file already exists
	if _, err := os.Stat(localPath); err == nil {
		// File exists, return it
		return true, mediaType, filename, absPath, nil
	}

	// If we don't have all the media info we need, we can't download
	if url == "" || len(mediaKey) == 0 || len(fileSHA256) == 0 || len(fileEncSHA256) == 0 || fileLength == 0 {
		return false, "", "", "", fmt.Errorf("incomplete media information for download")
	}

	fmt.Printf("Attempting to download media for message %s in chat %s...\n", messageID, chatJID)

	// Extract direct path from URL
	directPath := extractDirectPathFromURL(url)

	// Create a downloader that implements DownloadableMessage
	var waMediaType whatsmeow.MediaType
	switch mediaType {
	case "image", "sticker":
		waMediaType = whatsmeow.MediaImage
	case "video":
		waMediaType = whatsmeow.MediaVideo
	case "audio":
		waMediaType = whatsmeow.MediaAudio
	case "document":
		waMediaType = whatsmeow.MediaDocument
	default:
		return false, "", "", "", fmt.Errorf("unsupported media type: %s", mediaType)
	}

	downloader := &MediaDownloader{
		URL:           url,
		DirectPath:    directPath,
		MediaKey:      mediaKey,
		FileLength:    fileLength,
		FileSHA256:    fileSHA256,
		FileEncSHA256: fileEncSHA256,
		MediaType:     waMediaType,
	}

	// Download the media using whatsmeow client
	mediaData, err := client.Download(context.Background(), downloader)
	if err != nil {
		// WhatsApp drops old media; a copy saved by an older version may still be here
		if legacy := filepath.Join(chatDir, legacyName); fileExists(legacy) {
			return true, mediaType, legacyName, mustAbs(legacy), nil
		}
		return false, "", "", "", fmt.Errorf("failed to download media: %v", err)
	}

	// Save the downloaded media to file
	if err := os.WriteFile(localPath, mediaData, 0600); err != nil {
		return false, "", "", "", fmt.Errorf("failed to save media file: %v", err)
	}

	fmt.Printf("Successfully downloaded %s media to %s (%d bytes)\n", mediaType, absPath, len(mediaData))
	return true, mediaType, filename, absPath, nil
}

// Extract direct path from a WhatsApp media URL
func extractDirectPathFromURL(url string) string {
	// The direct path is typically in the URL, we need to extract it
	// Example URL: https://mmg.whatsapp.net/v/t62.7118-24/13812002_698058036224062_3424455886509161511_n.enc?ccb=11-4&oh=...

	// Find the path part after the domain
	parts := strings.SplitN(url, ".net/", 2)
	if len(parts) < 2 {
		return url // Return original URL if parsing fails
	}

	// Keep the query string: it carries the oh/oe auth tokens the CDN checks,
	// and stripping it makes current WhatsApp media servers return 403.
	return "/" + parts[1]
}

// Start a REST API server to expose the WhatsApp client functionality
func startRESTServer(client *whatsmeow.Client, messageStore *MessageStore, watch *presenceWatch, look *lookups, port int, token string) {
	// Lets the MCP server check it is talking to this bridge, and whether
	// WhatsApp is connected
	http.HandleFunc("/api/health", guardAPI(token, func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		json.NewEncoder(w).Encode(map[string]any{
			"ok":        true,
			"pid":       os.Getpid(),
			"connected": client.IsConnected(),
			"logged_in": client.IsLoggedIn(),
			"events":    stats.snapshot(), // per kind: [received, rows changed]
		})
	}))

	// Live lookups, cached for 10 minutes: GET /api/group?jid=, /api/person?jid=, /api/blocklist
	lookup := func(fetch func(types.JID) (any, error), needJID bool) http.HandlerFunc {
		return guardAPI(token, func(w http.ResponseWriter, r *http.Request) {
			var jid types.JID
			if needJID {
				var err error
				if jid, err = types.ParseJID(r.URL.Query().Get("jid")); err != nil || jid.User == "" {
					http.Error(w, "Invalid JID", http.StatusBadRequest)
					return
				}
			}
			val, err := fetch(jid)
			if err != nil {
				http.Error(w, err.Error(), http.StatusBadGateway)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			json.NewEncoder(w).Encode(val)
		})
	}
	http.HandleFunc("/api/group", lookup(look.Group, true))
	http.HandleFunc("/api/person", lookup(look.Person, true))
	http.HandleFunc("/api/blocklist", lookup(func(types.JID) (any, error) { return look.Blocklist() }, false))

	// Deletes from your phone found by the one-time full read: GET says how
	// much they would remove, POST applies them
	http.HandleFunc("/api/phone-deletes", guardAPI(token, func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		if r.Method == http.MethodPost {
			n, err := messageStore.ApplyPendingDeletes()
			if err != nil {
				http.Error(w, err.Error(), http.StatusInternalServerError)
				return
			}
			json.NewEncoder(w).Encode(map[string]any{"deleted_messages": n})
			return
		}
		msgs, chats, err := messageStore.PendingDeletes()
		if err != nil {
			http.Error(w, err.Error(), http.StatusInternalServerError)
			return
		}
		json.NewEncoder(w).Encode(map[string]any{"messages": msgs, "chats": chats})
	}))

	// Typing and online status while waiting for an answer (see presence.go).
	// POST {"jids": [...], "seconds": n} starts or extends a watch; GET
	// ?jid=...&jid=... says what is known now.
	http.HandleFunc("/api/watch", guardAPI(token, func(w http.ResponseWriter, r *http.Request) {
		var raw []string
		var seconds int
		switch r.Method {
		case http.MethodGet:
			raw = r.URL.Query()["jid"]
		case http.MethodPost:
			var req struct {
				JIDs    []string `json:"jids"`
				Seconds int      `json:"seconds"`
			}
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				http.Error(w, "Invalid request format", http.StatusBadRequest)
				return
			}
			raw, seconds = req.JIDs, req.Seconds
		default:
			http.Error(w, "Method not allowed", http.StatusMethodNotAllowed)
			return
		}
		var jids []types.JID
		for _, s := range raw {
			jid, err := types.ParseJID(s)
			if err != nil || jid.User == "" {
				http.Error(w, "Invalid JID", http.StatusBadRequest)
				return
			}
			jids = append(jids, jid)
		}
		if len(jids) == 0 || len(jids) > 4 {
			http.Error(w, "Give one to four JIDs", http.StatusBadRequest)
			return
		}
		if r.Method == http.MethodPost {
			if err := watch.Watch(jids, time.Duration(seconds)*time.Second); err != nil {
				http.Error(w, err.Error(), http.StatusForbidden)
				return
			}
		}
		w.Header().Set("Content-Type", "application/json")
		json.NewEncoder(w).Encode(watch.Status(jids))
	}))

	// Handler for sending messages
	http.HandleFunc("/api/send", guardAPI(token, func(w http.ResponseWriter, r *http.Request) {
		// Only allow POST requests
		if r.Method != http.MethodPost {
			http.Error(w, "Method not allowed", http.StatusMethodNotAllowed)
			return
		}

		// Parse the request body
		var req SendMessageRequest
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			http.Error(w, "Invalid request format", http.StatusBadRequest)
			return
		}

		// Validate request
		if req.Recipient == "" {
			http.Error(w, "Recipient is required", http.StatusBadRequest)
			return
		}

		if req.Message == "" && req.MediaPath == "" {
			http.Error(w, "Message or media path is required", http.StatusBadRequest)
			return
		}

		// Send the message
		success, message, id := sendWhatsAppMessage(client, messageStore, req.Recipient, req.Message, req.MediaPath, req.Voice)
		fmt.Println("Send request finished, success:", success)
		// Set response headers
		w.Header().Set("Content-Type", "application/json")

		// Set appropriate status code
		if !success {
			w.WriteHeader(http.StatusInternalServerError)
		}

		// Send response
		json.NewEncoder(w).Encode(SendMessageResponse{
			Success: success,
			Message: message,
			ID:      id,
		})
	}))

	// Handler for sending polls
	http.HandleFunc("/api/poll", guardAPI(token, pollHandler(client, messageStore)))

	// Handler for downloading media
	http.HandleFunc("/api/download", guardAPI(token, func(w http.ResponseWriter, r *http.Request) {
		// Only allow POST requests
		if r.Method != http.MethodPost {
			http.Error(w, "Method not allowed", http.StatusMethodNotAllowed)
			return
		}

		// Parse the request body
		var req DownloadMediaRequest
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			http.Error(w, "Invalid request format", http.StatusBadRequest)
			return
		}

		// Validate request
		if req.MessageID == "" || req.ChatJID == "" {
			http.Error(w, "Message ID and Chat JID are required", http.StatusBadRequest)
			return
		}

		// Download the media
		success, mediaType, filename, path, err := downloadMedia(client, messageStore, req.MessageID, req.ChatJID)

		// Set response headers
		w.Header().Set("Content-Type", "application/json")

		// Handle download result
		if !success || err != nil {
			errMsg := "Unknown error"
			if err != nil {
				errMsg = err.Error()
			}

			w.WriteHeader(http.StatusInternalServerError)
			json.NewEncoder(w).Encode(DownloadMediaResponse{
				Success: false,
				Message: fmt.Sprintf("Failed to download media: %s", errMsg),
			})
			return
		}

		// Send successful response
		json.NewEncoder(w).Encode(DownloadMediaResponse{
			Success:  true,
			Message:  fmt.Sprintf("Successfully downloaded %s media", mediaType),
			Filename: filename,
			Path:     path,
		})
	}))

	// Start the server
	serverAddr := fmt.Sprintf("127.0.0.1:%d", port)
	fmt.Printf("Starting REST API server on %s...\n", serverAddr)

	server := &http.Server{
		Addr:              serverAddr,
		ReadHeaderTimeout: 10 * time.Second,
		ReadTimeout:       30 * time.Second,
		IdleTimeout:       60 * time.Second,
		MaxHeaderBytes:    16 << 10,
	}

	// Run server in a goroutine so it doesn't block
	go func() {
		if err := server.ListenAndServe(); err != nil {
			fmt.Printf("REST API server error: %v\n", err)
		}
	}()
}

func main() {
	// Set up logger
	logger := waLog.Stdout("Client", "INFO", true)
	logger.Infof("Starting WhatsApp client...")

	// Create database connection for storing session data
	dbLog := waLog.Stdout("Database", "INFO", true)

	// Create directory for database if it doesn't exist
	if err := os.MkdirAll(storeDir, 0700); err != nil {
		logger.Errorf("Failed to create store directory: %v", err)
		return
	}
	// The store holds the login and every message: keep it private
	if err := makePrivate(storeDir); err != nil {
		logger.Errorf("Failed to make the store folder private: %v", err)
		return
	}
	if err := os.MkdirAll(outboxDir, 0700); err != nil {
		logger.Errorf("Failed to create the outbox folder: %v", err)
		return
	}
	port := 8080
	if p := os.Getenv("WHATSAPP_BRIDGE_PORT"); p != "" {
		if _, err := fmt.Sscanf(p, "%d", &port); err != nil || port < 1 || port > 65535 {
			logger.Errorf("WHATSAPP_BRIDGE_PORT must be a port number, got %q", p)
			return
		}
	}

	apiToken, err := loadOrCreateToken()
	if err != nil {
		logger.Errorf("Failed to create the API token: %v", err)
		return
	}

	container, err := sqlstore.New(context.Background(), "sqlite3", "file:store/whatsapp.db?_foreign_keys=on", dbLog)
	if err != nil {
		logger.Errorf("Failed to connect to database: %v", err)
		return
	}

	// Get device store - This contains session information
	deviceStore, err := container.GetFirstDevice(context.Background())
	if err != nil {
		if err == sql.ErrNoRows {
			// No device exists, create one
			deviceStore = container.NewDevice()
			logger.Infof("Created new device")
		} else {
			logger.Errorf("Failed to get device: %v", err)
			return
		}
	}

	// Create client instance
	client := whatsmeow.NewClient(deviceStore, logger)
	if client == nil {
		logger.Errorf("Failed to create WhatsApp client")
		return
	}

	// Initialize message store
	messageStore, err := NewMessageStore()
	if err != nil {
		logger.Errorf("Failed to initialize message store: %v", err)
		return
	}
	defer messageStore.Close()

	// The one-time read of chat settings must produce events, or the mute,
	// archive and pin of existing chats would never be saved
	client.EmitAppStateEventsOnFullSync = true

	// Typing and online status, only while a wait asks for it
	watch := newPresenceWatch(client, logger)
	look := newLookups(client)

	// Names are copied from what whatsmeow knows, a moment after it learns more
	names := &contactSyncer{client: client, store: messageStore, logger: logger}

	// Setup event handling for messages and history sync
	client.AddEventHandler(func(evt interface{}) {
		switch v := evt.(type) {
		case *events.Message:
			// Process regular messages
			handleMessage(client, messageStore, v, logger)

		case *events.HistorySync:
			// Process history sync events
			handleHistorySync(client, messageStore, v, logger)
			names.Kick()

		case *events.Contact, *events.PushName, *events.BusinessName:
			names.Kick()

		case *events.Connected:
			logger.Infof("Connected to WhatsApp")
			names.Kick()
			go func() {
				syncSettingsOnce(client, messageStore, logger, "chat_state_synced",
					appstate.WAPatchRegularHigh, appstate.WAPatchRegularLow)
				// Stars, read marks, labels and deletes, for databases from
				// before they were kept; old deletes wait in pending_deletes
				syncSettingsOnce(client, messageStore, logger, "phone_state_synced",
					appstate.WAPatchRegularHigh, appstate.WAPatchRegularLow, appstate.WAPatchRegular)
			}()

		case *events.Mute, *events.Archive, *events.Pin, *events.AppStateSyncComplete, *events.Receipt:
			handleAttentionEvent(client, messageStore, v, logger)

		case *events.ChatPresence, *events.Presence:
			watch.Handle(v)

		case *events.MarkChatAsRead, *events.Star, *events.DeleteForMe, *events.ClearChat, *events.DeleteChat,
			*events.LabelEdit, *events.LabelAssociationChat:
			handlePhoneStateEvent(messageStore, v, logger)

		case *events.CallOffer, *events.CallOfferNotice, *events.CallAccept, *events.CallReject, *events.CallTerminate:
			handleCallEvent(messageStore, v, logger)

		case *events.GroupInfo:
			handleGroupInfo(messageStore, v, logger)

		case *events.JoinedGroup:
			messageStore.db.Exec("INSERT INTO group_changes VALUES (?, ?, '', 'you joined', ?)",
				v.JID.String(), dbTime(time.Now()), v.Reason)
			stats.note("group_change", 1)

		case *events.UndecryptableMessage:
			n, err := messageStore.SaveUndecryptable(v)
			stats.note("undecryptable", n)
			if err != nil {
				logger.Warnf("Failed to save an undecryptable message: %v", err)
			}

		case *events.LoggedOut:
			// Stop rather than answer from a stale database; the MCP server
			// tells the user to link again
			logger.Errorf("WhatsApp logged this device out. Run the bridge by hand and scan the QR code to link it again.")
			os.Exit(exitNotLinked)
		}
	})

	// Create channel to track connection success
	connected := make(chan bool, 1)

	// Connect to WhatsApp
	if client.Store.ID == nil {
		// Started by the MCP server with no one to scan a code: say so and stop
		if os.Getenv("WHATSAPP_BRIDGE_NO_QR") == "1" {
			fmt.Fprintln(os.Stderr, "WhatsApp is not linked. Run the bridge by hand once and scan the QR code.")
			os.Exit(exitNotLinked)
		}
		// No ID stored, this is a new client, need to pair with phone
		qrChan, _ := client.GetQRChannel(context.Background())
		err = client.Connect()
		if err != nil {
			logger.Errorf("Failed to connect: %v", err)
			return
		}

		// Print QR code for pairing with phone
		for evt := range qrChan {
			if evt.Event == "code" {
				fmt.Println("\nScan this QR code with your WhatsApp app:")
				qrterminal.GenerateHalfBlock(evt.Code, qrterminal.L, os.Stdout)
			} else if evt.Event == "success" {
				connected <- true
				break
			}
		}

		// Wait for connection
		select {
		case <-connected:
			fmt.Println("\nSuccessfully connected and authenticated!")
		case <-time.After(3 * time.Minute):
			logger.Errorf("Timeout waiting for QR code scan")
			return
		}
	} else {
		// Already logged in, just connect
		err = client.Connect()
		if err != nil {
			logger.Errorf("Failed to connect: %v", err)
			return
		}
		connected <- true
	}

	// Wait a moment for connection to stabilize
	time.Sleep(2 * time.Second)

	if !client.IsConnected() {
		logger.Errorf("Failed to establish stable connection")
		return
	}

	fmt.Println("\n✓ Connected to WhatsApp! Type 'help' for commands.")

	// Start REST API server
	startRESTServer(client, messageStore, watch, look, port, apiToken)

	// Create a channel to keep the main goroutine alive
	exitChan := make(chan os.Signal, 1)
	signal.Notify(exitChan, syscall.SIGINT, syscall.SIGTERM)

	fmt.Println("REST server is running. Press Ctrl+C to disconnect and exit.")

	// Wait for termination signal
	<-exitChan

	fmt.Println("Disconnecting...")
	// Disconnect client
	client.Disconnect()
}

// GetChatName determines the appropriate name for a chat based on JID and other info
func GetChatName(client *whatsmeow.Client, messageStore *MessageStore, jid types.JID, chatJID string, conversation interface{}, sender string, logger waLog.Logger) string {
	// First, check if chat already exists in database with a name
	var existingName string
	err := messageStore.db.QueryRow("SELECT name FROM chats WHERE jid = ?", chatJID).Scan(&existingName)
	if err == nil && existingName != "" && (jid.Server == "g.us" || !needsName(existingName, jid)) {
		// Chat exists with a real name, use that
		return existingName
	}

	// Need to determine chat name
	var name string

	if jid.Server == "g.us" {
		// This is a group chat

		// Use conversation data if provided (from history sync)
		if conversation != nil {
			// Extract name from conversation if available
			// This uses type assertions to handle different possible types
			var displayName, convName *string
			// Try to extract the fields we care about regardless of the exact type
			v := reflect.ValueOf(conversation)
			if v.Kind() == reflect.Ptr && !v.IsNil() {
				v = v.Elem()

				// Try to find DisplayName field
				if displayNameField := v.FieldByName("DisplayName"); displayNameField.IsValid() && displayNameField.Kind() == reflect.Ptr && !displayNameField.IsNil() {
					dn := displayNameField.Elem().String()
					displayName = &dn
				}

				// Try to find Name field
				if nameField := v.FieldByName("Name"); nameField.IsValid() && nameField.Kind() == reflect.Ptr && !nameField.IsNil() {
					n := nameField.Elem().String()
					convName = &n
				}
			}

			// Use the name we found
			if displayName != nil && *displayName != "" {
				name = *displayName
			} else if convName != nil && *convName != "" {
				name = *convName
			}
		}

		// If we didn't get a name, try group info
		if name == "" {
			groupInfo, err := client.GetGroupInfo(context.Background(), jid)
			if err == nil && groupInfo.Name != "" {
				name = groupInfo.Name
			} else {
				// Fallback name for groups
				name = fmt.Sprintf("Group %s", jid.User)
			}
		}

	} else {
		// One person: the best name for either of their two addresses, and
		// their number when there is none
		if n := contactName(client, jid); n.Name != "" {
			name = n.shown()
		} else {
			name = jid.User
		}
	}

	return name
}

// Handle history sync events
func handleHistorySync(client *whatsmeow.Client, messageStore *MessageStore, historySync *events.HistorySync, logger waLog.Logger) {
	fmt.Printf("Received history sync event with %d conversations\n", len(historySync.Data.Conversations))

	syncedCount := 0
	for _, conversation := range historySync.Data.Conversations {
		jid, err := types.ParseJID(conversation.GetID())
		if err != nil || conversation.GetID() == "" {
			logger.Warnf("Skipping a conversation with an unreadable JID: %v", err)
			continue
		}
		for _, msg := range conversation.GetMessages() {
			webMsg := msg.GetMessage()
			if webMsg == nil || webMsg.GetMessageTimestamp() == 0 {
				continue
			}
			// The same parsing whatsmeow uses for live messages: unwraps
			// disappearing, view-once and edited messages, and finds the sender
			evt, err := client.ParseWebMessage(jid, webMsg)
			if err != nil {
				continue
			}
			if storeEvent(client, messageStore, evt, conversation, logger) {
				syncedCount++
			}
			historyExtras(messageStore, jid, webMsg, client.Store.GetJID())
		}
	}

	fmt.Printf("History sync complete. Stored %d messages.\n", syncedCount)
}

// Request history sync from the server
func requestHistorySync(client *whatsmeow.Client) {
	if client == nil {
		fmt.Println("Client is not initialized. Cannot request history sync.")
		return
	}

	if !client.IsConnected() {
		fmt.Println("Client is not connected. Please ensure you are connected to WhatsApp first.")
		return
	}

	if client.Store.ID == nil {
		fmt.Println("Client is not logged in. Please scan the QR code first.")
		return
	}

	// Build and send a history sync request
	historyMsg := client.BuildHistorySyncRequest(nil, 100)
	if historyMsg == nil {
		fmt.Println("Failed to build history sync request.")
		return
	}

	_, err := client.SendMessage(context.Background(), types.JID{
		Server: "s.whatsapp.net",
		User:   "status",
	}, historyMsg)

	if err != nil {
		fmt.Printf("Failed to request history sync: %v\n", err)
	} else {
		fmt.Println("History sync requested. Waiting for server response...")
	}
}

// analyzeOggOpus tries to extract duration and generate a simple waveform from an Ogg Opus file
func analyzeOggOpus(data []byte) (duration uint32, waveform []byte, err error) {
	// Try to detect if this is a valid Ogg file by checking for the "OggS" signature
	// at the beginning of the file
	if len(data) < 4 || string(data[0:4]) != "OggS" {
		return 0, nil, fmt.Errorf("not a valid Ogg file (missing OggS signature)")
	}

	// Parse Ogg pages to find the last page with a valid granule position
	var lastGranule uint64
	var sampleRate uint32 = 48000 // Default Opus sample rate
	var preSkip uint16 = 0
	var foundOpusHead bool

	// Scan through the file looking for Ogg pages
	for i := 0; i < len(data); {
		// Check if we have enough data to read Ogg page header
		if i+27 >= len(data) {
			break
		}

		// Verify Ogg page signature
		if string(data[i:i+4]) != "OggS" {
			// Skip until next potential page
			i++
			continue
		}

		// Extract header fields
		granulePos := binary.LittleEndian.Uint64(data[i+6 : i+14])
		pageSeqNum := binary.LittleEndian.Uint32(data[i+18 : i+22])
		numSegments := int(data[i+26])

		// Extract segment table
		if i+27+numSegments >= len(data) {
			break
		}
		segmentTable := data[i+27 : i+27+numSegments]

		// Calculate page size
		pageSize := 27 + numSegments
		for _, segLen := range segmentTable {
			pageSize += int(segLen)
		}
		if i+pageSize > len(data) {
			break // truncated page
		}

		// Check if we're looking at an OpusHead packet (should be in first few pages)
		if !foundOpusHead && pageSeqNum <= 1 {
			// Look for "OpusHead" marker in this page
			pageData := data[i : i+pageSize]
			headPos := bytes.Index(pageData, []byte("OpusHead"))
			if headPos >= 0 && headPos+12 < len(pageData) {
				// Found OpusHead, extract sample rate and pre-skip
				// OpusHead format: Magic(8) + Version(1) + Channels(1) + PreSkip(2) + SampleRate(4) + ...
				headPos += 8 // Skip "OpusHead" marker
				// Version(1) Channels(1) PreSkip(2) InputSampleRate(4)
				if headPos+8 <= len(pageData) {
					preSkip = binary.LittleEndian.Uint16(pageData[headPos+2 : headPos+4])
					// Opus granule positions always count 48 kHz samples; the
					// header's rate is only the original input's
					sampleRate = 48000
					foundOpusHead = true
					fmt.Printf("Found OpusHead: sampleRate=%d, preSkip=%d\n", sampleRate, preSkip)
				}
			}
		}

		// Keep track of last valid granule position
		if granulePos != 0 {
			lastGranule = granulePos
		}

		// Move to next page
		i += pageSize
	}

	if !foundOpusHead {
		fmt.Println("Warning: OpusHead not found, using default values")
	}

	// Calculate duration based on granule position
	if lastGranule > 0 {
		// Formula for duration: (lastGranule - preSkip) / sampleRate
		samples := lastGranule
		if samples > uint64(preSkip) {
			samples -= uint64(preSkip)
		}
		durationSeconds := float64(samples) / float64(sampleRate)
		duration = uint32(math.Ceil(durationSeconds))
		fmt.Printf("Calculated Opus duration from granule: %f seconds (lastGranule=%d)\n",
			durationSeconds, lastGranule)
	} else {
		// Fallback to rough estimation if granule position not found
		fmt.Println("Warning: No valid granule position found, using estimation")
		durationEstimate := float64(len(data)) / 2000.0 // Very rough approximation
		duration = uint32(durationEstimate)
	}

	// Make sure we have a reasonable duration (at least 1 second, at most 300 seconds)
	if duration < 1 {
		duration = 1
	} else if duration > 300 {
		duration = 300
	}

	// Generate waveform
	waveform = placeholderWaveform(duration)

	fmt.Printf("Ogg Opus analysis: size=%d bytes, calculated duration=%d sec, waveform=%d bytes\n",
		len(data), duration, len(waveform))

	return duration, waveform, nil
}

// min returns the smaller of x or y
func min(x, y int) int {
	if x < y {
		return x
	}
	return y
}

// placeholderWaveform generates a synthetic waveform for WhatsApp voice messages
// that appears natural with some variability based on the duration
func placeholderWaveform(duration uint32) []byte {
	// WhatsApp expects a 64-byte waveform for voice messages
	const waveformLength = 64
	waveform := make([]byte, waveformLength)

	// Seed the random number generator for consistent results with the same duration
	rand.Seed(int64(duration))

	// Create a more natural looking waveform with some patterns and variability
	// rather than completely random values

	// Base amplitude and frequency - longer messages get faster frequency
	baseAmplitude := 35.0
	frequencyFactor := float64(min(int(duration), 120)) / 30.0

	for i := range waveform {
		// Position in the waveform (normalized 0-1)
		pos := float64(i) / float64(waveformLength)

		// Create a wave pattern with some randomness
		// Use multiple sine waves of different frequencies for more natural look
		val := baseAmplitude * math.Sin(pos*math.Pi*frequencyFactor*8)
		val += (baseAmplitude / 2) * math.Sin(pos*math.Pi*frequencyFactor*16)

		// Add some randomness to make it look more natural
		val += (rand.Float64() - 0.5) * 15

		// Add some fade-in and fade-out effects
		fadeInOut := math.Sin(pos * math.Pi)
		val = val * (0.7 + 0.3*fadeInOut)

		// Center around 50 (typical voice baseline)
		val = val + 50

		// Ensure values stay within WhatsApp's expected range (0-100)
		if val < 0 {
			val = 0
		} else if val > 100 {
			val = 100
		}

		waveform[i] = byte(val)
	}

	return waveform
}
