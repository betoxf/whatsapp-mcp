package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

func TestConvertToVoice(t *testing.T) {
	if _, err := exec.LookPath("ffmpeg"); err != nil {
		t.Skip("ffmpeg not installed")
	}
	dir := t.TempDir()
	t.Chdir(dir)
	os.MkdirAll(storeDir, 0700)

	mp3 := filepath.Join(dir, "tone.mp3")
	if out, err := exec.Command("ffmpeg", "-loglevel", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=2", mp3).CombinedOutput(); err != nil {
		t.Fatalf("making a test tone: %v %s", err, out)
	}
	data, _ := os.ReadFile(mp3)
	ogg, err := convertToVoice(data)
	if err != nil {
		t.Fatalf("mp3 not converted: %v", err)
	}
	if string(ogg[:4]) != "OggS" {
		t.Fatal("output is not Ogg")
	}
	if secs, _, err := analyzeOggOpus(ogg); err != nil || secs < 2 || secs > 3 {
		t.Errorf("duration %d s, err %v; want about 2 s", secs, err)
	}

	// A playlist must not make ffmpeg read another file
	secret := filepath.Join(dir, "secret.wav")
	exec.Command("ffmpeg", "-loglevel", "error", "-f", "lavfi", "-i", "sine=duration=1", secret).Run()
	for _, playlist := range []string{
		"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n" + secret + "\n#EXT-X-ENDLIST\n",
		"ffconcat version 1.0\nfile '" + secret + "'\n",
	} {
		if _, err := convertToVoice([]byte(playlist)); err == nil {
			t.Errorf("playlist converted, so ffmpeg read another file: %q", playlist[:12])
		}
	}
	if entries, _ := os.ReadDir(storeDir); len(entries) != 0 {
		t.Errorf("temporary files left in the store: %d", len(entries))
	}
}
