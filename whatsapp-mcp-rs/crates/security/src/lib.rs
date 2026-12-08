//! Security rules for the WhatsApp MCP server, ported from the Go bridge
//! (`whatsapp-bridge/security.go`, `presence.go`, `voice.go`).
//!
//! The Go bridge also had `guardAPI` (a token, a localhost host check and a
//! JSON content type on every HTTP request) and the token file it reads. They
//! are not ported: the Rust version is one process with no HTTP server, so
//! there is no API for another program or a web page to call.
//!
//! The rules read no environment and no current folder by themselves: the
//! caller passes [`Paths`] and a [`Policy`] (usually [`Policy::from_env`]).

mod names;
#[cfg(feature = "native-voice")]
mod native_voice;
mod policy;
mod send_file;
mod sys;
mod voice;

pub use names::{MAX_NAME_BYTES, inside_dir, safe_name};
#[cfg(feature = "native-voice")]
pub use native_voice::to_voice_note;
pub use policy::{Policy, check_recipient, online_allowed};
pub use send_file::{MAX_SEND_BYTES, make_private, media_roots, open_send_file};
pub use voice::convert_to_voice;

use std::path::PathBuf;

/// The folders the rules protect or allow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Holds the WhatsApp login, the message database and downloaded media.
    /// Nothing inside it is ever sent.
    pub store_dir: PathBuf,
    /// The one folder files are sent from unless `WHATSAPP_MEDIA_ROOTS` says
    /// otherwise. The agent copies a file here, then sends it.
    pub outbox_dir: PathBuf,
}
