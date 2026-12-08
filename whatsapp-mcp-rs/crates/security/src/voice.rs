//! Turning audio into a WhatsApp voice note with ffmpeg (voice.go).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

use crate::Paths;

/// Audio and video containers ffmpeg may read when making a voice message.
/// Playlist and concat formats (hls, concat, ...) are left out: they make
/// ffmpeg open other files named inside the input.
const VOICE_INPUT_FORMATS: &str =
    "mp3,ogg,wav,flac,aac,mov,mp4,m4a,matroska,webm,caf,aiff,w64,amr,asf";

/// How long one conversion may run.
const CONVERT_TIMEOUT: Duration = Duration::from_secs(120);

/// Turns audio already read (and checked, see [`crate::open_send_file`]) into
/// an Ogg Opus voice message. ffmpeg reads only a private copy in a temporary
/// folder inside the store, may only open local files, and may only read the
/// container formats above. The folder is removed afterwards.
pub fn convert_to_voice(paths: &Paths, data: &[u8]) -> Result<Vec<u8>> {
    let ffmpeg = find_program("ffmpeg").ok_or_else(|| {
        anyhow!(
            "ffmpeg is needed to send this file as a voice message; install it, or send an .ogg Opus file"
        )
    })?;
    // tempfile makes the folder 0700 on Unix
    let dir = tempfile::Builder::new()
        .prefix("voice-")
        .tempdir_in(&paths.store_dir)
        .context("cannot make a temporary folder in the store")?;
    let input = dir.path().join("input");
    let output = dir.path().join("voice.ogg");
    let log_path = dir.path().join("ffmpeg.log");
    private_file(&input)?.write_all(data)?;
    let log = private_file(&log_path)?;

    let mut child = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error"])
        .args(["-protocol_whitelist", "file"])
        .args(["-format_whitelist", VOICE_INPUT_FORMATS])
        .arg("-i")
        .arg(&input)
        .args(["-vn", "-map_metadata", "-1"])
        .args(["-c:a", "libopus", "-b:a", "32k", "-ar", "48000", "-ac", "1"])
        .args(["-application", "voip", "-f", "ogg"])
        .arg(&output)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()
        .context("could not start ffmpeg")?;

    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > CONVERT_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            bail!("could not convert the audio: ffmpeg took longer than 2 minutes");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !status.success() {
        let msg = fs::read_to_string(&log_path).unwrap_or_default();
        bail!("could not convert the audio: {}", msg.trim());
    }
    Ok(fs::read(&output)?)
}

fn private_file(path: &Path) -> std::io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Finds a program on PATH like Go's `exec.LookPath`, ignoring relative PATH
/// entries so a program in the current folder is never picked up.
fn find_program(name: &str) -> Option<PathBuf> {
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&file))
        .find(|p| is_executable(p))
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    meta.is_file()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Seconds of audio in an Ogg Opus file: the last granule position minus
    /// the pre-skip, at 48 kHz. (A test-only stand-in for the bridge's
    /// `analyzeOggOpus`, which belongs with message sending.)
    pub(crate) fn ogg_opus_seconds(data: &[u8]) -> Option<f64> {
        let (mut i, mut last, mut pre_skip) = (0usize, 0u64, 0u64);
        while i + 27 <= data.len() {
            if &data[i..i + 4] != b"OggS" {
                return None;
            }
            let granule = u64::from_le_bytes(data[i + 6..i + 14].try_into().ok()?);
            let segments = data[i + 26] as usize;
            let table = data.get(i + 27..i + 27 + segments)?;
            let body = i + 27 + segments;
            let size: usize = table.iter().map(|&b| b as usize).sum();
            let page = data.get(body..body + size)?;
            if page.starts_with(b"OpusHead") && page.len() >= 12 {
                pre_skip = u16::from_le_bytes([page[10], page[11]]) as u64;
            }
            if granule != 0 && granule != u64::MAX {
                last = granule;
            }
            i = body + size;
        }
        Some(last.saturating_sub(pre_skip) as f64 / 48000.0)
    }

    fn ffmpeg_tone(out: &Path, args: &str) -> bool {
        Command::new("ffmpeg")
            .args(["-loglevel", "error", "-f", "lavfi", "-i", args])
            .arg(out)
            .status()
            .is_ok_and(|s| s.success())
    }

    #[test]
    fn convert_to_voice_with_ffmpeg() {
        if find_program("ffmpeg").is_none() {
            eprintln!("ffmpeg not installed: skipped");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let paths = Paths {
            store_dir: dir.join("store"),
            outbox_dir: dir.join("outbox"),
        };
        fs::create_dir_all(&paths.store_dir).unwrap();

        let mp3 = dir.join("tone.mp3");
        assert!(
            ffmpeg_tone(&mp3, "sine=frequency=440:duration=2"),
            "making a test tone"
        );
        let ogg = convert_to_voice(&paths, &fs::read(&mp3).unwrap()).expect("mp3 not converted");
        assert_eq!(&ogg[..4], b"OggS", "output is not Ogg");
        let secs = ogg_opus_seconds(&ogg).expect("unreadable Ogg");
        assert!(
            (1.9..=3.0).contains(&secs),
            "duration {secs} s; want about 2 s"
        );

        // A playlist must not make ffmpeg read another file
        let secret = dir.join("secret.wav");
        assert!(ffmpeg_tone(&secret, "sine=duration=1"));
        let secret = secret.display();
        for playlist in [
            format!("#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n{secret}\n#EXT-X-ENDLIST\n"),
            format!("ffconcat version 1.0\nfile '{secret}'\n"),
        ] {
            assert!(
                convert_to_voice(&paths, playlist.as_bytes()).is_err(),
                "playlist converted, so ffmpeg read another file: {:?}",
                &playlist[..12]
            );
        }
        let left = fs::read_dir(&paths.store_dir).unwrap().count();
        assert_eq!(left, 0, "temporary files left in the store");
    }

    #[test]
    fn missing_store_is_an_error_not_a_panic() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths {
            store_dir: tmp.path().join("missing"),
            outbox_dir: tmp.path().join("outbox"),
        };
        assert!(convert_to_voice(&paths, b"x").is_err());
    }
}
