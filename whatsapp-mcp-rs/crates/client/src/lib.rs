//! The WhatsApp connection: link this computer as a device, connect with the
//! saved login, turn everything that arrives into `wa_types::StoreEvent`, and
//! send text, media and polls.
//!
//! Privacy: no read or played receipt is ever sent, and the account is shown
//! online only while a typing watch runs (`watch_presence`, which the server
//! allows only with WHATSAPP_ALLOW_ONLINE=1; it goes offline again when the
//! watch ends). `PresencePolicy::Manual` stops the library from announcing
//! `available` on connect and on push-name updates; only presence.rs calls
//! `presence().set_*`, and nothing calls `mark_as_read`, `mark_as_played` or
//! `set_force_active_delivery_receipts`. Delivery receipts still go out, as
//! `type="inactive"` (not shown as ticks), like the Go bridge's whatsmeow.
//!
//! Nothing here prints to stdout: it is the MCP JSON-RPC channel.

#![deny(clippy::print_stdout, clippy::print_stderr)]

pub mod convert;
mod lookups;
mod presence;
mod pump;

pub use lookups::{GroupDetails, GroupMember, PersonDetails};
pub use presence::{OnlineState, TypingState, WatchStatus};

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use tokio::sync::mpsc;
use wa_types::StoreEvent;
use whatsapp_rust::download::{DownloadLimits, DownloadParams, MediaType};
use whatsapp_rust::media::{self, AudioOptions, DocumentOptions, ImageOptions, VideoOptions};
use whatsapp_rust::pair_code::PairCodeOptions;
use whatsapp_rust::prelude::*;
use whatsapp_rust::upload::UploadOptions;
use whatsapp_rust::wacore::store::DevicePropsOverride;
use whatsapp_rust::wacore_binary::JidExt;
use whatsapp_rust::{PresencePolicy, Server};

pub use convert::OwnIds;

/// File name of the library's own database (login, keys, sessions).
pub const LIBRARY_DB: &str = "whatsapp.db";

/// How this device appears in the phone's Linked Devices list.
const DEVICE_NAME: &str = "WhatsApp MCP";

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Folder for the library's own `whatsapp.db`
    pub store_dir: PathBuf,
}

impl ClientConfig {
    pub fn library_db(&self) -> PathBuf {
        self.store_dir.join(LIBRARY_DB)
    }
}

/// A code to show the person linking this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkCode {
    /// Render as a QR code; scan it in WhatsApp > Linked Devices
    Qr { code: String, valid_secs: u64 },
    /// Type it in WhatsApp > Linked Devices > Link with phone number instead
    PairCode { code: String, valid_secs: u64 },
}

/// A message this computer sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub id: String,
    pub time: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
    /// An audio file
    Audio,
    /// Audio shown as a recorded voice message (should be Ogg Opus)
    VoiceNote,
    Document,
}

/// What a saved message row holds about its media: enough to download it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaRef {
    /// "image", "video", "audio", "document" or "sticker"
    pub media_type: String,
    pub url: String,
    pub media_key: Vec<u8>,
    pub file_sha256: Vec<u8>,
    pub file_enc_sha256: Vec<u8>,
    pub file_length: u64,
}

impl From<&wa_types::MessageRow> for MediaRef {
    fn from(r: &wa_types::MessageRow) -> Self {
        Self {
            media_type: r.media_type.clone(),
            url: r.url.clone(),
            media_key: r.media_key.clone(),
            file_sha256: r.file_sha256.clone(),
            file_enc_sha256: r.file_enc_sha256.clone(),
            file_length: r.file_length,
        }
    }
}

async fn open_store(cfg: &ClientConfig) -> Result<SqliteStore> {
    let path = cfg.library_db();
    let url = path.to_str().context("the store folder path is not valid UTF-8")?;
    SqliteStore::open(url).await.map_err(|e| anyhow!("could not open {}: {e}", path.display()))
}

async fn is_linked(store: &SqliteStore) -> Result<bool> {
    let devices = store.database().list_devices().await.map_err(|e| anyhow!("could not read the login: {e}"))?;
    Ok(devices.iter().any(|d| d.id == store.device_id() && d.linked))
}

#[cfg(unix)]
fn make_private_dir(dir: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
fn make_private_dir(dir: &std::path::Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    Ok(())
}

/// Only the digits of a phone number ("+1 555-0100" -> "15550100").
fn digits(phone: &str) -> String {
    phone.chars().filter(char::is_ascii_digit).collect()
}

/// Link this computer as a device: shows QR codes, and with a phone number
/// also a pair code. Returns once the phone accepts the link (or right away
/// when already linked).
///
/// It stops at the moment of linking, before the first login: the phone's
/// history and queued messages wait on the server for `WaClient::connect`,
/// which has somewhere to put them.
pub async fn link(
    cfg: &ClientConfig,
    phone: Option<String>,
    on_code: impl Fn(LinkCode) + Send + Sync + 'static,
) -> Result<()> {
    make_private_dir(&cfg.store_dir)?;
    let store = open_store(cfg).await?;
    if is_linked(&store).await? {
        log::info!("WhatsApp is already linked");
        return Ok(());
    }
    let on_code = Arc::new(on_code);
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<Result<()>>();

    let qr_code = on_code.clone();
    let pair_code = on_code.clone();
    let mut builder = Bot::builder()
        .with_backend(store)
        .with_presence_policy(PresencePolicy::Manual)
        .with_device_props(DevicePropsOverride::new().with_os(DEVICE_NAME))
        .on_qr_code(move |code, valid| {
            qr_code(LinkCode::Qr { code, valid_secs: valid.as_secs() });
            async {}
        })
        .on_pair_code(move |code, valid| {
            pair_code(LinkCode::PairCode { code, valid_secs: valid.as_secs() });
            async {}
        })
        .on_event_for(
            &[
                EventKind::PairSuccess,
                EventKind::PairError,
                EventKind::PairingQrCodesExhausted,
                EventKind::PairingCodeError,
                EventKind::QrScannedWithoutMultidevice,
                EventKind::LoggedOut,
                EventKind::ClientOutdated,
            ],
            move |event, _client| {
                let outcome = match &*event {
                    Event::PairSuccess(_) => Some(Ok(())),
                    Event::PairError(e) => Some(Err(anyhow!("linking failed: {}", e.error))),
                    Event::PairingQrCodesExhausted(_) => {
                        Some(Err(anyhow!("no code was scanned in time; try linking again")))
                    }
                    Event::PairingCodeError(e) => Some(Err(match e.backoff {
                        Some(wait) => anyhow!("WhatsApp refused the pair code; wait {}s before trying again", wait.as_secs()),
                        None => anyhow!("WhatsApp refused the pair code; try again later or scan the QR code"),
                    })),
                    Event::QrScannedWithoutMultidevice(_) => {
                        Some(Err(anyhow!("the phone needs multi-device (Linked Devices) to link")))
                    }
                    Event::LoggedOut(_) => Some(Err(anyhow!("WhatsApp refused the link"))),
                    Event::ClientOutdated(_) => Some(Err(anyhow!("WhatsApp says this client version is outdated"))),
                    _ => None,
                };
                if let Some(outcome) = outcome {
                    let _ = done_tx.send(outcome);
                }
                async {}
            },
        );
    if let Some(phone) = phone {
        let phone_number = digits(&phone);
        if phone_number.len() < 7 {
            bail!("give the phone number with its country code, digits only");
        }
        builder = builder.with_pair_code(PairCodeOptions { phone_number, ..Default::default() });
    }
    let bot = builder.build().await.map_err(|e| anyhow!("could not start WhatsApp: {e}"))?;
    let handle = bot.spawn();
    // QR codes run out after a few minutes and say so; this is a backstop
    let outcome = tokio::time::timeout(Duration::from_secs(10 * 60), done_rx.recv())
        .await
        .unwrap_or_else(|_| Some(Err(anyhow!("linking timed out"))))
        .unwrap_or_else(|| Err(anyhow!("WhatsApp stopped before linking")));
    let report = handle.shutdown().await;
    log::debug!("link session closed: {report:?}");
    outcome
}

pub(crate) struct Shared {
    pub(crate) client: Arc<Client>,
    pub(crate) backend: SqliteStore,
    pub(crate) events: mpsc::Sender<StoreEvent>,
    pub(crate) connected: AtomicBool,
    pub(crate) logged_out: AtomicBool,
    pub(crate) state: pump::State,
    pub(crate) store_dir: PathBuf,
}

impl Shared {
    /// Phone number and private ID user parts of this account.
    pub(crate) fn own_ids(&self) -> OwnIds {
        [self.client.pn(), self.client.lid()].into_iter().flatten().map(|j| j.user.to_string()).collect()
    }

    pub(crate) fn own_user(&self) -> String {
        self.client.pn().map(|j| j.user.to_string()).unwrap_or_default()
    }

    pub(crate) async fn emit(&self, event: StoreEvent) {
        if self.events.send(event).await.is_err() {
            log::warn!("the store stopped listening; an event was dropped");
        }
    }
}

/// Forwards every library event, in order, to the pump task. Runs inline on
/// the library's dispatch path, so it only queues.
struct Forwarder(mpsc::UnboundedSender<Arc<Event>>);

impl EventHandler for Forwarder {
    fn handle_event(&self, event: Arc<Event>) {
        let _ = self.0.send(event);
    }
}

/// How long a call waits for the connection to come back
const READY_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

pub struct WaClient {
    shared: Arc<Shared>,
    handle: Option<BotHandle>,
    pump: tokio::task::JoinHandle<()>,
}

impl WaClient {
    /// Connects with the saved login; every event becomes a `StoreEvent` on
    /// `events`. Errors, without connecting, when this computer is not linked.
    pub async fn connect(cfg: &ClientConfig, events: mpsc::Sender<StoreEvent>) -> Result<Self> {
        if !cfg.library_db().is_file() {
            bail!("WhatsApp is not linked: link this computer first");
        }
        let store = open_store(cfg).await?;
        if !is_linked(&store).await? {
            bail!("WhatsApp is not linked (or was logged out): link this computer first");
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let bot = Bot::builder()
            .with_backend(store.clone())
            .with_presence_policy(PresencePolicy::Manual)
            .with_event_handler(Forwarder(tx))
            .build()
            .await
            .map_err(|e| anyhow!("could not start WhatsApp: {e}"))?;
        let client = bot.client();
        // Belt and braces: the builder setting must survive whatever the
        // library does at build time
        client.set_presence_policy(PresencePolicy::Manual);
        let shared = Arc::new(Shared {
            client,
            backend: store,
            events,
            connected: AtomicBool::new(false),
            logged_out: AtomicBool::new(false),
            state: pump::State::default(),
            store_dir: cfg.store_dir.clone(),
        });
        let pump = tokio::spawn(pump::run(shared.clone(), rx));
        let handle = bot.spawn();
        Ok(Self { shared, handle: Some(handle), pump })
    }

    pub fn is_connected(&self) -> bool {
        let c = &self.shared.client;
        !self.shared.logged_out.load(Ordering::Relaxed) && c.is_socket_connected() && c.is_logged_in()
    }

    /// WhatsApp logged this device out; link again.
    pub fn is_logged_out(&self) -> bool {
        self.shared.logged_out.load(Ordering::Relaxed)
    }

    /// Phone number and private ID (LID) user parts of this account.
    pub fn own_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.shared.own_ids().into_iter().collect();
        ids.sort();
        ids
    }

    /// Waits a little for the connection: WhatsApp drops it now and then and
    /// the library reconnects within seconds, and a call made meanwhile should
    /// not fail for that
    async fn ready(&self) -> Result<()> {
        let until = std::time::Instant::now() + READY_WAIT;
        loop {
            if self.is_logged_out() {
                bail!("WhatsApp logged this device out; link it again");
            }
            if self.is_connected() {
                return Ok(());
            }
            if std::time::Instant::now() >= until {
                bail!("not connected to WhatsApp (waited {} s for it to reconnect)", READY_WAIT.as_secs());
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }

    /// A group's members, admins, description and settings, as the Go
    /// bridge's `/api/group` answered (asked at most every 10 minutes)
    pub async fn group_info(&self, group_jid: &str) -> Result<GroupDetails> {
        self.ready().await?;
        let jid: Jid = group_jid.parse().map_err(|_| anyhow!("invalid group JID"))?;
        if !jid.is_group() {
            bail!("not a group JID (it ends in @g.us)");
        }
        lookups::group(&self.shared, &jid).await
    }

    /// A person's about text, picture link, business name and whether you
    /// blocked them, as the Go bridge's `/api/person` answered
    pub async fn person_info(&self, jid: &str) -> Result<PersonDetails> {
        self.ready().await?;
        let jid: Jid = jid.parse().map_err(|_| anyhow!("invalid JID"))?;
        if jid.user.is_empty() || jid.is_group() {
            bail!("give a person's JID or phone number");
        }
        lookups::person(&self.shared, &jid.to_non_ad()).await
    }

    /// The people you blocked: one phone number (or private ID) each
    pub async fn blocked_numbers(&self) -> Result<Vec<String>> {
        self.ready().await?;
        lookups::blocked_numbers(&self.shared).await
    }

    /// Starts or extends a typing watch on 1 to 4 chats for `seconds`. This
    /// marks you online; the caller checks that the settings allow it.
    pub async fn watch_presence(&self, jids: &[String], seconds: u64) -> Result<()> {
        self.ready().await?;
        let parsed = parse_watch_jids(jids)?;
        presence::watch(&self.shared, &parsed, Duration::from_secs(seconds)).await
    }

    /// What is known now about typing and online status in these chats
    pub fn presence_status(&self, jids: &[String]) -> WatchStatus {
        presence::status(&self.shared.state.presence, jids)
    }

    pub async fn send_text(&self, to: &str, text: &str) -> Result<Sent> {
        self.ready().await?;
        let jid = parse_recipient(to)?;
        let message = wa::Message::text(text);
        let result = self.shared.client.send_message(jid, message).await.map_err(|e| anyhow!("send failed: {e}"))?;
        Ok(pump::note_sent(&self.shared, &result).await)
    }

    pub async fn send_media(
        &self,
        to: &str,
        bytes: Vec<u8>,
        file_name: &str,
        caption: &str,
        kind: MediaKind,
    ) -> Result<Sent> {
        self.ready().await?;
        let jid = parse_recipient(to)?;
        let mime = mime_for(file_name, kind);
        let caption = (!caption.is_empty()).then(|| caption.to_string());
        let media_type = match kind {
            MediaKind::Image => MediaType::Image,
            MediaKind::Video => MediaType::Video,
            MediaKind::Audio | MediaKind::VoiceNote => MediaType::Audio,
            MediaKind::Document => MediaType::Document,
        };
        let seconds = match kind {
            MediaKind::VoiceNote | MediaKind::Audio => ogg_opus_seconds(&bytes),
            _ => None,
        };
        let upload = self
            .shared
            .client
            .upload(bytes, media_type, UploadOptions::default())
            .await
            .map_err(|e| anyhow!("upload failed: {e}"))?;
        let message = match kind {
            MediaKind::Image => {
                let mut o = ImageOptions::default().with_mimetype(mime);
                o.caption = caption;
                media::image_message(upload, o)
            }
            MediaKind::Video => {
                let mut o = VideoOptions::default().with_mimetype(mime);
                o.caption = caption;
                media::video_message(upload, o)
            }
            MediaKind::Audio | MediaKind::VoiceNote => {
                let mut o = AudioOptions::default().with_mimetype(mime).with_ptt(kind == MediaKind::VoiceNote);
                o.duration_seconds = seconds;
                media::audio_message(upload, o)
            }
            MediaKind::Document => {
                let name = std::path::Path::new(file_name)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_string();
                let mut o = DocumentOptions::default().with_mimetype(mime).with_file_name(name.clone()).with_title(name);
                o.caption = caption;
                media::document_message(upload, o)
            }
        };
        let result = self.shared.client.send_message(jid, message).await.map_err(|e| anyhow!("send failed: {e}"))?;
        Ok(pump::note_sent(&self.shared, &result).await)
    }

    /// Sends a poll. `options` are the names voters see (number them first
    /// with `convert::poll_labels` when pictures go before the poll).
    pub async fn send_poll(&self, to: &str, question: &str, options: &[String], multiple: bool) -> Result<Sent> {
        let labels = convert::poll_labels(question, options, false)?;
        self.ready().await?;
        let jid = parse_recipient(to)?;
        let created = self
            .shared
            .client
            .polls()
            .create(jid, question.trim(), &labels, convert::selectable_count(multiple))
            .await
            .map_err(|e| anyhow!("the poll was not sent: {e}"))?;
        let (result, creator, secret) = created.into_parts();
        pump::remember_own_poll(&self.shared, &result, &creator, secret).await;
        Ok(pump::note_sent(&self.shared, &result).await)
    }

    /// Downloads and decrypts media from the fields saved in its message row.
    pub async fn download(&self, m: &MediaRef) -> Result<Vec<u8>> {
        if m.url.is_empty() || m.media_key.is_empty() || m.file_sha256.is_empty() || m.file_enc_sha256.is_empty() {
            bail!("incomplete media information for download");
        }
        let media_type = match m.media_type.as_str() {
            "image" | "sticker" => MediaType::Image,
            "video" => MediaType::Video,
            "audio" => MediaType::Audio,
            "document" => MediaType::Document,
            other => bail!("unsupported media type: {other:?}"),
        };
        let params = DownloadParams::encrypted(
            convert::direct_path_from_url(&m.url),
            &m.media_key,
            &m.file_sha256,
            &m.file_enc_sha256,
            m.file_length,
            media_type,
        )
        .map_err(|e| anyhow!("bad media information: {e}"))?;
        self.shared
            .client
            .download(&params, DownloadLimits::default())
            .await
            .map_err(|e| anyhow!("failed to download media: {e}"))
    }

    /// Closes the connection cleanly (keys are flushed to disk).
    pub async fn shutdown(mut self) {
        if let Some(handle) = self.handle.take() {
            let report = handle.shutdown().await;
            log::debug!("WhatsApp connection closed: {report:?}");
        }
        self.pump.abort();
    }
}

impl Drop for WaClient {
    fn drop(&mut self) {
        if let Some(handle) = &self.handle {
            handle.abort();
        }
        self.pump.abort();
    }
}

/// A phone number ("+1 555 0100") or a JID string as a JID we may send to.
fn parse_watch_jids(jids: &[String]) -> Result<Vec<Jid>> {
    if jids.is_empty() || jids.len() > 4 {
        bail!("give one to four JIDs");
    }
    jids.iter().map(|j| j.parse::<Jid>().ok().filter(|j| !j.user.is_empty()).ok_or_else(|| anyhow!("invalid JID"))).collect()
}

pub fn parse_recipient(to: &str) -> Result<Jid> {
    let to = to.trim();
    if to.contains('@') {
        let jid: Jid = to.parse().map_err(|e| anyhow!("not a valid JID {to:?}: {e}"))?;
        if jid.user.is_empty() {
            bail!("not a valid JID {to:?}");
        }
        return Ok(jid.to_non_ad());
    }
    let number = digits(to);
    if number.len() < 7 || number.len() > 15 {
        bail!("not a phone number: {to:?}");
    }
    Ok(Jid::new(number, Server::Pn))
}

fn mime_for(file_name: &str, kind: MediaKind) -> String {
    let ext = std::path::Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ogg" | "opus" => "audio/ogg; codecs=opus",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "avi" => "video/avi",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "zip" => "application/zip",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        _ => match kind {
            MediaKind::Image => "image/jpeg",
            MediaKind::Video => "video/mp4",
            MediaKind::Audio | MediaKind::VoiceNote => "audio/ogg; codecs=opus",
            MediaKind::Document => "application/octet-stream",
        },
    };
    mime.to_string()
}

/// How long an Ogg Opus file plays, in whole seconds (rounded up), from the
/// last page's granule position; None when it is not Ogg Opus.
pub fn ogg_opus_seconds(data: &[u8]) -> Option<u32> {
    if !data.starts_with(b"OggS") {
        return None;
    }
    let mut pre_skip = 0u64;
    let mut last_granule = 0u64;
    let mut i = 0usize;
    while i + 27 <= data.len() {
        if &data[i..i + 4] != b"OggS" {
            i += 1;
            continue;
        }
        let granule = u64::from_le_bytes(data[i + 6..i + 14].try_into().ok()?);
        let segments = data[i + 26] as usize;
        let table_end = i + 27 + segments;
        if table_end > data.len() {
            break;
        }
        let body: usize = data[i + 27..table_end].iter().map(|&b| b as usize).sum();
        let page_end = table_end + body;
        if page_end > data.len() {
            break;
        }
        let page = &data[table_end..page_end];
        if page.starts_with(b"OpusHead") && page.len() >= 12 {
            pre_skip = u16::from_le_bytes([page[10], page[11]]) as u64;
        }
        if granule != 0 && granule != u64::MAX {
            last_granule = granule;
        }
        i = page_end;
    }
    if last_granule == 0 {
        return None;
    }
    // Opus granule positions always count 48 kHz samples
    let samples = last_granule.saturating_sub(pre_skip);
    Some(samples.div_ceil(48_000).max(1) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipients() {
        assert_eq!(parse_recipient("+1 (555) 010-0123").unwrap().to_string(), "15550100123@s.whatsapp.net");
        assert_eq!(parse_recipient("123456789@g.us").unwrap().to_string(), "123456789@g.us");
        assert_eq!(parse_recipient("4567890@lid").unwrap().to_string(), "4567890@lid");
        assert!(parse_recipient("12").is_err());
        assert!(parse_recipient("@s.whatsapp.net").is_err());
    }

    #[test]
    fn mime_types() {
        assert_eq!(mime_for("a.PNG", MediaKind::Image), "image/png");
        assert_eq!(mime_for("note", MediaKind::VoiceNote), "audio/ogg; codecs=opus");
        assert_eq!(mime_for("x.unknown", MediaKind::Document), "application/octet-stream");
    }

    fn ogg_page(granule: u64, body: &[u8]) -> Vec<u8> {
        let mut p = b"OggS".to_vec();
        p.extend([0, 0]);
        p.extend(granule.to_le_bytes());
        p.extend([0u8; 12]);
        p.push(1);
        p.push(body.len() as u8);
        p.extend(body);
        p
    }

    #[test]
    fn ogg_duration() {
        let mut head = b"OpusHead".to_vec();
        head.extend([1, 1]);
        head.extend(312u16.to_le_bytes());
        head.extend([0u8; 7]);
        let mut file = ogg_page(0, &head);
        file.extend(ogg_page(48_000 * 3 + 312, b"audio"));
        assert_eq!(ogg_opus_seconds(&file), Some(3));
        file.extend(ogg_page(48_000 * 3 + 313, b"more"));
        assert_eq!(ogg_opus_seconds(&file), Some(4));
        assert_eq!(ogg_opus_seconds(b"not ogg"), None);
    }

    #[test]
    fn media_ref_from_row() {
        let row = wa_types::MessageRow { media_type: "image".into(), url: "u".into(), file_length: 3, ..Default::default() };
        let m = MediaRef::from(&row);
        assert_eq!((m.media_type.as_str(), m.url.as_str(), m.file_length), ("image", "u", 3));
    }

    #[test]
    fn digits_only() {
        assert_eq!(digits("+52 (55) 1234-5678"), "525512345678");
    }
}
