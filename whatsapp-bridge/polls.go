package main

// Sending polls, optionally with a picture for each option. WhatsApp polls
// have no pictures of their own, so each picture goes first with its option's
// name as the caption, then the poll with the same names.

import (
	"encoding/json"
	"fmt"
	"net/http"
	"path/filepath"
	"strings"

	"go.mau.fi/whatsmeow"
)

const maxPollOptions = 12

type PollRequest struct {
	Recipient string   `json:"recipient"`
	Question  string   `json:"question"`
	Options   []string `json:"options"`
	Multiple  bool     `json:"multiple,omitempty"` // let people pick more than one
	Images    []string `json:"images,omitempty"`   // one per option, "" for an option without one
}

type PollResponse struct {
	Success  bool     `json:"success"`
	Message  string   `json:"message"`
	ID       string   `json:"id,omitempty"`
	ImageIDs []string `json:"image_ids,omitempty"`
}

var pollImageTypes = map[string]bool{".jpg": true, ".jpeg": true, ".png": true, ".gif": true, ".webp": true}

// pollLabels checks a poll and returns the option names voters will see:
// numbered when there are pictures, so each caption points at its option.
func pollLabels(question string, options, images []string) ([]string, error) {
	if strings.TrimSpace(question) == "" {
		return nil, fmt.Errorf("a poll needs a question")
	}
	if len(options) < 2 || len(options) > maxPollOptions {
		return nil, fmt.Errorf("a poll needs 2 to %d options, not %d", maxPollOptions, len(options))
	}
	if len(images) > 0 && len(images) != len(options) {
		return nil, fmt.Errorf("give one picture per option (%d options, %d pictures); use an empty path for an option without one", len(options), len(images))
	}
	numbered := false
	for i, path := range images {
		if path == "" {
			continue
		}
		if !pollImageTypes[strings.ToLower(filepath.Ext(path))] {
			return nil, fmt.Errorf("picture %d is not a JPG, PNG, GIF or WebP image: %s", i+1, path)
		}
		numbered = true
	}
	seen := map[string]bool{}
	labels := make([]string, len(options))
	for i, option := range options {
		label := strings.TrimSpace(option)
		if label == "" {
			return nil, fmt.Errorf("option %d is empty", i+1)
		}
		if seen[strings.ToLower(label)] {
			return nil, fmt.Errorf("two options are the same: %q", label)
		}
		seen[strings.ToLower(label)] = true
		if numbered {
			label = fmt.Sprintf("%d. %s", i+1, label)
		}
		labels[i] = label
	}
	return labels, nil
}

func sendPoll(client *whatsmeow.Client, store *MessageStore, req PollRequest) PollResponse {
	fail := func(format string, args ...any) PollResponse {
		return PollResponse{Message: fmt.Sprintf(format, args...)}
	}
	labels, err := pollLabels(req.Question, req.Options, req.Images)
	if err != nil {
		return fail("%v", err)
	}
	if !client.IsConnected() {
		return fail("Not connected to WhatsApp")
	}
	to, err := parseRecipient(req.Recipient)
	if err != nil {
		return fail("%v", err)
	}
	// Check every picture before sending anything, so a bad path does not
	// leave half a poll in the chat
	for i, path := range req.Images {
		if path == "" {
			continue
		}
		if _, err := openSendFile(path); err != nil {
			return fail("picture %d: %v", i+1, err)
		}
	}
	var imageIDs []string
	for i, path := range req.Images {
		if path == "" {
			continue
		}
		ok, msg, id := sendWhatsAppMessage(client, store, req.Recipient, labels[i], path, false)
		if !ok {
			return PollResponse{ImageIDs: imageIDs, Message: fmt.Sprintf(
				"picture %d was not sent (%s); %d pictures before it were sent, the poll was not", i+1, msg, len(imageIDs))}
		}
		imageIDs = append(imageIDs, id)
	}
	picks := 1
	if req.Multiple {
		picks = 0 // any number
	}
	id, err := sendAndSave(client, store, to, client.BuildPollCreation(strings.TrimSpace(req.Question), labels, picks))
	if err != nil {
		return PollResponse{ImageIDs: imageIDs, Message: fmt.Sprintf(
			"the poll was not sent (%v); %d pictures were sent", err, len(imageIDs))}
	}
	sent := fmt.Sprintf("Poll sent to %s", req.Recipient)
	if len(imageIDs) > 0 {
		sent += fmt.Sprintf(" after %d pictures", len(imageIDs))
	}
	return PollResponse{Success: true, Message: sent, ID: id, ImageIDs: imageIDs}
}

func pollHandler(client *whatsmeow.Client, store *MessageStore) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost {
			http.Error(w, "Method not allowed", http.StatusMethodNotAllowed)
			return
		}
		var req PollRequest
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			http.Error(w, "Invalid request format", http.StatusBadRequest)
			return
		}
		if req.Recipient == "" {
			http.Error(w, "Recipient is required", http.StatusBadRequest)
			return
		}
		resp := sendPoll(client, store, req)
		w.Header().Set("Content-Type", "application/json")
		if !resp.Success {
			w.WriteHeader(http.StatusInternalServerError)
		}
		json.NewEncoder(w).Encode(resp)
	}
}
