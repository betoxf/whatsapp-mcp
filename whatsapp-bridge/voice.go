package main

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"
)

// Audio and video containers ffmpeg may read when making a voice message.
// Playlist and concat formats (hls, concat, ...) are left out: they make
// ffmpeg open other files named inside the input.
const voiceInputFormats = "mp3,ogg,wav,flac,aac,mov,mp4,m4a,matroska,webm,caf,aiff,w64,amr,asf"

// convertToVoice turns audio already read (and checked) by the bridge into an
// Ogg Opus voice message. ffmpeg only sees a private copy in the store.
func convertToVoice(data []byte) ([]byte, error) {
	ffmpeg, err := exec.LookPath("ffmpeg")
	if err != nil {
		return nil, fmt.Errorf("ffmpeg is needed to send this file as a voice message; install it, or send an .ogg Opus file")
	}
	dir, err := os.MkdirTemp(storeDir, "voice-")
	if err != nil {
		return nil, err
	}
	defer os.RemoveAll(dir)
	in := filepath.Join(dir, "input")
	out := filepath.Join(dir, "voice.ogg")
	if err := os.WriteFile(in, data, 0600); err != nil {
		return nil, err
	}

	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Minute)
	defer cancel()
	cmd := exec.CommandContext(ctx, ffmpeg,
		"-nostdin", "-hide_banner", "-loglevel", "error",
		"-protocol_whitelist", "file",
		"-format_whitelist", voiceInputFormats,
		"-i", in,
		"-vn", "-map_metadata", "-1",
		"-c:a", "libopus", "-b:a", "32k", "-ar", "48000", "-ac", "1", "-application", "voip",
		"-f", "ogg", out)
	if msg, err := cmd.CombinedOutput(); err != nil {
		return nil, fmt.Errorf("could not convert the audio: %s", strings.TrimSpace(string(msg)))
	}
	return os.ReadFile(out)
}
