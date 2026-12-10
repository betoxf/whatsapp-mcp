//! Lets every Claude session send. One WhatsApp login can only be connected
//! once, so the copy holding the connection also does, for the other copies,
//! the tool calls that need it (sending, downloads, group and contact lookups).
//!
//! The holder listens on a loopback port and writes the port and a random
//! secret to `relay.json` in the store, which only you can read. Each call is
//! one connection: the holder first proves it knows the secret (so a stale file
//! pointing at someone else's port gets nothing), then the caller sends the
//! secret with its tool call and gets the tool's answer back.

use std::future::Future;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use rmcp::model::CallToolResult;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

pub const FILE: &str = "relay.json";
const PROTOCOL: u32 = 1;
const MAX_LINE: u64 = 1 << 20;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Long enough for a big download or a poll with twelve pictures
const CALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// How long a call waits for a copy to hold the connection: when the session
/// holding it ends, another copy takes over within a few seconds
const HOLDER_WAIT: Duration = Duration::from_secs(30);

/// What a copy without the connection says when no copy answered in time
pub const NO_HOLDER: &str = "No whatsapp-mcp holding the WhatsApp connection answered within 30 seconds. \
    If you just updated whatsapp-mcp, restart your Claude sessions so they all run the same version; \
    store/whatsapp-mcp.log says why the connection is down.";

/// Does a relayed tool call: (tool name, arguments) to the tool's answer
pub type Handler =
    Arc<dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = CallToolResult> + Send>> + Send + Sync>;

#[derive(Serialize, Deserialize)]
struct Address {
    version: u32,
    port: u16,
    token: String,
}

#[derive(Serialize, Deserialize)]
struct Request {
    version: u32,
    token: String,
    tool: String,
    arguments: Value,
}

#[derive(Debug, PartialEq)]
pub enum Error {
    /// No copy is offering the relay (none connected, or an older version holds the connection)
    NoHolder,
    Failed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NoHolder => f.write_str("no copy holding the connection answered"),
            Error::Failed(why) => f.write_str(why),
        }
    }
}

fn failed(why: impl std::fmt::Display) -> Error {
    Error::Failed(format!("the copy holding the connection did not answer: {why}"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What the holder says first, to show it knows the secret without giving it away
fn proof(token: &str) -> String {
    hex(&Sha256::digest(format!("whatsapp-mcp relay {PROTOCOL}\n{token}").as_bytes()))
}

fn new_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(hex(&bytes))
}

/// Writes the file readable only by you, replacing it in one step
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(&tmp)?, bytes)?;
    std::fs::rename(&tmp, path)
}

async fn read_line(reader: impl AsyncRead + Unpin) -> std::io::Result<String> {
    let mut line = String::new();
    BufReader::new(reader).take(MAX_LINE).read_line(&mut line).await?;
    Ok(line)
}

/// The holder's side; the file is removed when this is dropped
pub struct Listening {
    path: PathBuf,
    token: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.task.abort();
        // Only if no newer holder has replaced it
        let ours = std::fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Address>(&b).ok())
            .is_some_and(|a| a.token == self.token);
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Starts answering the other copies; call it once this copy is connected
pub async fn serve(store_dir: &Path, handler: Handler) -> std::io::Result<Listening> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let token = new_token()?;
    let address = Address { version: PROTOCOL, port: listener.local_addr()?.port(), token: token.clone() };
    let path = store_dir.join(FILE);
    write_private(&path, &serde_json::to_vec(&address)?)?;
    let secret = Arc::new(token.clone());
    let task = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else { continue };
            let (secret, handler) = (secret.clone(), handler.clone());
            tokio::spawn(async move {
                if let Err(e) = answer(socket, &secret, handler).await {
                    tracing::warn!("relay: {e}");
                }
            });
        }
    });
    Ok(Listening { path, token, task })
}

async fn answer(socket: TcpStream, secret: &str, handler: Handler) -> std::io::Result<()> {
    let (reader, mut writer) = socket.into_split();
    writer.write_all(format!("{}\n", proof(secret)).as_bytes()).await?;
    let line = tokio::time::timeout(CONNECT_TIMEOUT, read_line(reader)).await.map_err(std::io::Error::other)??;
    if line.is_empty() {
        // A status check: it only wanted the proof
        return Ok(());
    }
    let Ok(request) = serde_json::from_str::<Request>(&line) else {
        return Err(std::io::Error::other("a request that is not JSON"));
    };
    if request.token != secret {
        return Err(std::io::Error::other("a request with the wrong secret"));
    }
    let result = if request.version == PROTOCOL {
        tracing::info!("relay: doing {} for another session", request.tool);
        handler(request.tool, request.arguments).await
    } else {
        CallToolResult::error(vec![rmcp::model::ContentBlock::text(format!(
            "this whatsapp-mcp speaks relay version {PROTOCOL}, not {}; restart your Claude sessions so all run the same version",
            request.version
        ))])
    };
    let mut out = serde_json::to_string(&result)?;
    out.push('\n');
    writer.write_all(out.as_bytes()).await
}

/// Whether a copy holding the connection answers, proving it knows the secret
pub async fn holder_answers(store_dir: &Path) -> bool {
    let Some(address) = std::fs::read(store_dir.join(FILE)).ok().and_then(|b| serde_json::from_slice::<Address>(&b).ok())
    else {
        return false;
    };
    let Ok(Ok(mut socket)) =
        tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((Ipv4Addr::LOCALHOST, address.port))).await
    else {
        return false;
    };
    let mut greeting = vec![0u8; 65];
    let ok = matches!(tokio::time::timeout(CONNECT_TIMEOUT, socket.read_exact(&mut greeting)).await, Ok(Ok(_)))
        && greeting == format!("{}\n", proof(&address.token)).as_bytes();
    let _ = socket.shutdown().await;
    ok
}

/// Asks the copy holding the connection to do this tool call, waiting for one
/// while the connection changes hands. Only a call that was never sent is
/// tried again, so nothing is sent twice.
pub async fn call_waiting(store_dir: &Path, tool: &str, arguments: Value) -> Result<CallToolResult, Error> {
    call_waiting_for(store_dir, tool, arguments, HOLDER_WAIT).await
}

async fn call_waiting_for(store_dir: &Path, tool: &str, arguments: Value, wait: Duration) -> Result<CallToolResult, Error> {
    let until = tokio::time::Instant::now() + wait;
    loop {
        match call(store_dir, tool, arguments.clone()).await {
            Err(Error::NoHolder) if tokio::time::Instant::now() < until => {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            other => return other,
        }
    }
}

/// Asks the copy holding the connection to do this tool call
pub async fn call(store_dir: &Path, tool: &str, arguments: Value) -> Result<CallToolResult, Error> {
    let Ok(bytes) = std::fs::read(store_dir.join(FILE)) else {
        return Err(Error::NoHolder);
    };
    let address: Address = serde_json::from_slice(&bytes).map_err(|_| Error::NoHolder)?;
    let socket = match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((Ipv4Addr::LOCALHOST, address.port))).await {
        Ok(Ok(s)) => s,
        // Left behind by a copy that has ended
        _ => return Err(Error::NoHolder),
    };
    let (mut reader, mut writer) = socket.into_split();
    let mut greeting = vec![0u8; 65];
    match tokio::time::timeout(CONNECT_TIMEOUT, reader.read_exact(&mut greeting)).await {
        Ok(Ok(_)) if greeting == format!("{}\n", proof(&address.token)).as_bytes() => {}
        // Someone else's port now: send them nothing
        _ => return Err(Error::NoHolder),
    }
    let request = Request { version: PROTOCOL, token: address.token, tool: tool.into(), arguments };
    let mut line = serde_json::to_string(&request).map_err(failed)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await.map_err(failed)?;
    let answer = match tokio::time::timeout(CALL_TIMEOUT, read_line(reader)).await {
        Err(_) => return Err(failed(format!("no answer in {} minutes", CALL_TIMEOUT.as_secs() / 60))),
        Ok(Err(e)) => return Err(failed(e)),
        Ok(Ok(a)) => a,
    };
    if answer.is_empty() {
        return Err(failed("it closed the connection"));
    }
    serde_json::from_str(&answer).map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::ContentBlock;

    fn echo() -> Handler {
        Arc::new(|tool, args| {
            Box::pin(async move { CallToolResult::success(vec![ContentBlock::text(format!("{tool} {args}"))]) })
        })
    }

    fn text_of(r: &CallToolResult) -> String {
        r.content[0].as_text().map(|t| t.text.clone()).unwrap_or_default()
    }

    #[tokio::test]
    async fn a_call_reaches_the_holder_and_back() {
        let dir = tempfile::tempdir().unwrap();
        let _holder = serve(dir.path(), echo()).await.unwrap();
        let r = call(dir.path(), "send_message", serde_json::json!({"recipient": "1"})).await.unwrap();
        assert_eq!(text_of(&r), r#"send_message {"recipient":"1"}"#);
        assert_ne!(r.is_error, Some(true));
    }

    #[tokio::test]
    async fn a_call_waits_for_a_new_holder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let late = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(700)).await;
            let holder = serve(&path, echo()).await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(holder);
        });
        let r = call_waiting_for(dir.path(), "send_message", Value::Null, Duration::from_secs(5)).await.unwrap();
        assert_eq!(text_of(&r), "send_message null");
        late.abort();
    }

    #[tokio::test]
    async fn waiting_for_a_holder_gives_up() {
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let r = call_waiting_for(dir.path(), "send_message", Value::Null, Duration::from_secs(1)).await;
        assert_eq!(r.unwrap_err(), Error::NoHolder);
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[tokio::test]
    async fn a_status_check_sees_the_holder() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!holder_answers(dir.path()).await);
        let holder = serve(dir.path(), echo()).await.unwrap();
        assert!(holder_answers(dir.path()).await);
        drop(holder);
        assert!(!holder_answers(dir.path()).await);
    }

    #[tokio::test]
    async fn errors_come_back_as_errors() {
        let dir = tempfile::tempdir().unwrap();
        let handler: Handler =
            Arc::new(|_, _| Box::pin(async { CallToolResult::error(vec![ContentBlock::text("nope")]) }));
        let _holder = serve(dir.path(), handler).await.unwrap();
        let r = call(dir.path(), "send_message", Value::Null).await.unwrap();
        assert_eq!((text_of(&r).as_str(), r.is_error), ("nope", Some(true)));
    }

    #[tokio::test]
    async fn without_a_holder_it_says_so_at_once() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(call(dir.path(), "send_message", Value::Null).await.unwrap_err(), Error::NoHolder);
    }

    #[tokio::test]
    async fn a_file_left_by_an_ended_holder_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let holder = serve(dir.path(), echo()).await.unwrap();
        let stale = std::fs::read(dir.path().join(FILE)).unwrap();
        drop(holder);
        assert!(!dir.path().join(FILE).exists(), "the holder's file was left behind");
        std::fs::write(dir.path().join(FILE), stale).unwrap();
        assert_eq!(call(dir.path(), "send_message", Value::Null).await.unwrap_err(), Error::NoHolder);
    }

    #[tokio::test]
    async fn nothing_is_sent_to_a_port_that_cannot_prove_the_secret() {
        let dir = tempfile::tempdir().unwrap();
        let impostor = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = impostor.local_addr().unwrap().port();
        let address = Address { version: PROTOCOL, port, token: "secret".into() };
        std::fs::write(dir.path().join(FILE), serde_json::to_vec(&address).unwrap()).unwrap();
        let heard = tokio::spawn(async move {
            let (mut s, _) = impostor.accept().await.unwrap();
            s.write_all(&[b'0'; 64]).await.unwrap();
            s.write_all(b"\n").await.unwrap();
            let mut got = Vec::new();
            let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut got)).await;
            got
        });
        let r = call(dir.path(), "send_message", serde_json::json!({"message": "private"})).await;
        assert_eq!(r.unwrap_err(), Error::NoHolder);
        assert!(heard.await.unwrap().is_empty(), "the call was sent to a port that did not know the secret");
    }

    #[tokio::test]
    async fn the_wrong_secret_gets_no_answer() {
        let dir = tempfile::tempdir().unwrap();
        let _holder = serve(dir.path(), echo()).await.unwrap();
        let mut address: Address = serde_json::from_slice(&std::fs::read(dir.path().join(FILE)).unwrap()).unwrap();
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, address.port)).await.unwrap();
        let mut greeting = vec![0u8; 65];
        s.read_exact(&mut greeting).await.unwrap();
        address.token = "guess".into();
        let request = Request { version: PROTOCOL, token: address.token, tool: "send_message".into(), arguments: Value::Null };
        s.write_all(format!("{}\n", serde_json::to_string(&request).unwrap()).as_bytes()).await.unwrap();
        let mut rest = Vec::new();
        s.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty(), "a wrong secret got an answer");
    }

    #[tokio::test]
    async fn a_new_holder_keeps_its_file_when_an_old_one_ends() {
        let dir = tempfile::tempdir().unwrap();
        let old = serve(dir.path(), echo()).await.unwrap();
        let _new = serve(dir.path(), echo()).await.unwrap();
        drop(old);
        assert!(call(dir.path(), "send_message", Value::Null).await.is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_you_can_read_the_secret() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let _holder = serve(dir.path(), echo()).await.unwrap();
        let mode = std::fs::metadata(dir.path().join(FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
