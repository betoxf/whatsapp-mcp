//! One program for WhatsApp in your MCP client: it keeps the WhatsApp
//! connection, saves messages to messages.db and answers MCP tool calls on
//! stdin/stdout.
//!
//!     whatsapp-mcp link [--phone 15551234567]   link this computer (once)
//!     whatsapp-mcp phone-deletes [--apply]      deletes from your phone found by the first full sync
//!     whatsapp-mcp                              run as an MCP server
//!
//! Stdout carries only MCP messages; logs go to store/whatsapp-mcp.log.

mod relay;
mod tools;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use rmcp::{ServiceExt, transport::stdio};
use tokio::sync::{RwLock, mpsc};
use wa_client::{ClientConfig, LinkCode, WaClient};
use wa_security::{Paths, Policy, make_private};
use wa_store::Store;

/// Where everything lives: `--store DIR`, else WHATSAPP_STORE_DIR, else a
/// `store` folder next to the program.
fn store_dir(args: &[String]) -> Result<PathBuf> {
    if let Some(i) = args.iter().position(|a| a == "--store") {
        return args.get(i + 1).map(PathBuf::from).context("--store needs a folder");
    }
    if let Some(dir) = std::env::var_os("WHATSAPP_STORE_DIR") {
        return Ok(PathBuf::from(dir));
    }
    // Through a link on the PATH, the folder of the program itself
    let exe = std::env::current_exe()?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    Ok(exe.parent().unwrap_or(Path::new(".")).join("store"))
}

fn init_logging(store: &Path) -> Result<()> {
    std::fs::create_dir_all(store)?;
    make_private(store)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(store.join("whatsapp-mcp.log"))?;
    let filter = tracing_subscriber::EnvFilter::try_from_env("WHATSAPP_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(file))
        .init();
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let store = store_dir(&args)?;
    init_logging(&store)?;
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    if args.get(1).map(String::as_str) == Some("link") {
        let phone = args.iter().position(|a| a == "--phone").and_then(|i| args.get(i + 1)).cloned();
        return runtime.block_on(link(&store, phone));
    }
    if args.get(1).map(String::as_str) == Some("phone-deletes") {
        return phone_deletes(&store, args.iter().any(|a| a == "--apply"));
    }
    runtime.block_on(serve(store))
}

fn messages_db(store_dir: &Path) -> PathBuf {
    std::env::var_os("WHATSAPP_MESSAGES_DB").map(PathBuf::from).unwrap_or_else(|| store_dir.join("messages.db"))
}

/// Deletes and clears you did on your phone before this computer was linked
/// (or before this version) wait, because they may be old: this says how much
/// they would remove, and `--apply` carries them out.
fn phone_deletes(store_dir: &Path, apply: bool) -> Result<()> {
    let store = Store::open(messages_db(store_dir))?;
    let (messages, chats) = store.pending_deletes()?;
    if !apply {
        eprintln!("Deletes from your phone waiting: {messages} messages in {chats} chats. Run with --apply to remove them.");
        return Ok(());
    }
    let n = store.apply_pending_deletes()?;
    eprintln!("Removed {n} messages.");
    Ok(())
}

/// Shows the codes on the terminal (stderr) until the phone accepts one.
async fn link(store: &Path, phone: Option<String>) -> Result<()> {
    let cfg = ClientConfig { store_dir: store.to_path_buf() };
    eprintln!("Linking this computer to WhatsApp. On your phone: WhatsApp > Linked devices > Link a device.");
    wa_client::link(&cfg, phone, |code| match code {
        LinkCode::Qr { code, valid_secs } => {
            match qrcode::QrCode::new(code.as_bytes()) {
                Ok(qr) => {
                    let image = qr.render::<qrcode::render::unicode::Dense1x2>().quiet_zone(true).build();
                    eprintln!("\nScan this QR code (valid {valid_secs} s):\n{image}");
                }
                Err(_) => eprintln!("\nQR code (valid {valid_secs} s): {code}"),
            }
        }
        LinkCode::PairCode { code, valid_secs } => {
            eprintln!(
                "\nOr choose \"Link with phone number instead\" and type: {code}   (valid {valid_secs} s)"
            );
        }
    })
    .await?;
    eprintln!("Linked. Add `whatsapp-mcp` to your MCP client; it connects when it starts.");
    Ok(())
}

pub struct App {
    /// Where events are written
    pub store: Arc<Store>,
    /// Where tools read; WHATSAPP_READ_DB points it at another messages.db, read-only
    pub reads: Arc<Store>,
    pub client: RwLock<Option<WaClient>>,
    /// Why there is no client, for tools that need one
    pub client_error: RwLock<String>,
    pub paths: Paths,
    pub policy: Policy,
    /// Set in the copy holding the connection, which does the others' calls
    pub relay: std::sync::Mutex<Option<relay::Listening>>,
}

/// What a copy says before it knows whether it holds the connection
pub const STILL_CONNECTING: &str = "WhatsApp is still connecting; try again in a moment.";

/// How often a copy waiting for the connection checks whether it is free
const LOCK_POLL: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a copy that could not connect waits before trying again
const CONNECT_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

/// Waits for the lock, connects and offers the relay. A copy that cannot
/// connect lets the lock go, so it never blocks the others, and tries again.
async fn hold_connection(app: Arc<App>, store_dir: PathBuf, tx: mpsc::Sender<wa_types::StoreEvent>) {
    let lock_path = store_dir.join("connection.lock");
    let mut last_failure = String::new();
    loop {
        let lock = match std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path) {
            Ok(f) => f,
            Err(e) => {
                *app.client_error.write().await = format!("could not open {}: {e}", lock_path.display());
                return;
            }
        };
        let mut waiting = false;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    if !waiting {
                        tracing::info!(pid = std::process::id(), "another copy holds the WhatsApp connection; waiting for it");
                        *app.client_error.write().await = relay::NO_HOLDER.into();
                        waiting = true;
                    }
                    tokio::time::sleep(LOCK_POLL).await;
                }
                Err(std::fs::TryLockError::Error(e)) => {
                    *app.client_error.write().await = format!("could not lock {}: {e}", lock_path.display());
                    return;
                }
            }
        }
        let cfg = ClientConfig { store_dir: store_dir.clone() };
        match WaClient::connect(&cfg, tx.clone()).await {
            Ok(client) => {
                // Held for as long as this copy runs
                std::mem::forget(lock);
                *app.client.write().await = Some(client);
                tracing::info!(pid = std::process::id(), "connected to WhatsApp");
                let tools = tools::Tools::for_relay(app.clone());
                let handler: relay::Handler = Arc::new(move |tool, args| {
                    let tools = tools.clone();
                    Box::pin(async move { tools.relayed(&tool, args).await })
                });
                match relay::serve(&store_dir, handler).await {
                    Ok(listening) => *app.relay.lock().unwrap() = Some(listening),
                    Err(e) => tracing::warn!("other sessions cannot send through this one: {e}"),
                }
                return;
            }
            Err(e) => {
                let why = format!("{e}. Run `whatsapp-mcp link` in a terminal, then restart the MCP server.");
                if why != last_failure {
                    tracing::warn!(pid = std::process::id(), "not connected: {e}");
                    last_failure = why.clone();
                }
                *app.client_error.write().await = why;
                // Let another copy (or a later try here) have it
                drop(lock);
                tokio::time::sleep(CONNECT_RETRY).await;
            }
        }
    }
}

async fn serve(store_dir: PathBuf) -> Result<()> {
    // WHATSAPP_MESSAGES_DB keeps the history in another messages.db (the Go
    // bridge's, say); never run both programs on one database at once
    let db_path = messages_db(&store_dir);
    let store = Arc::new(Store::open(&db_path)?);
    let reads = match std::env::var_os("WHATSAPP_READ_DB") {
        Some(path) => Arc::new(Store::open_read_only(path)?),
        None => store.clone(),
    };
    let outbox_dir = store_dir.parent().unwrap_or(Path::new(".")).join("outbox");
    let app = Arc::new(App {
        store: store.clone(),
        reads,
        client: RwLock::new(None),
        client_error: RwLock::new(STILL_CONNECTING.into()),
        paths: Paths { store_dir: store_dir.clone(), outbox_dir },
        policy: Policy::from_env(),
        relay: std::sync::Mutex::new(None),
    });

    // Every WhatsApp event is saved in arrival order
    let (tx, mut rx) = mpsc::channel(4096);
    let writer = store.clone();
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            if let Err(e) = writer.apply(&event) {
                tracing::warn!("could not save an event: {e}");
            }
        }
    });

    // Connect in the background so the MCP client gets its tools at once.
    // Every Claude session starts its own copy, but one WhatsApp login can
    // only be connected once: the first copy holds a lock and connects; the
    // others read the database, pass the calls that need the connection to the
    // holder (see relay.rs), and take over when the holder exits.
    let connecting = app.clone();
    tokio::spawn(async move { hold_connection(connecting, store_dir, tx).await });

    let server = tools::Tools::new(app.clone()).serve(stdio()).await?;
    server.waiting().await?;
    app.relay.lock().unwrap().take();
    if let Some(client) = app.client.write().await.take() {
        client.shutdown().await;
    }
    Ok(())
}
