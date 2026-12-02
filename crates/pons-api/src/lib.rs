//! The Pons API: one request type shared by every surface.
//!
//! - The CLI builds a [`Request`] and calls [`dispatch`].
//! - [`dispatch`] sends it to `ponsd` over its Unix socket when the daemon is
//!   running, and otherwise runs it in-process with [`execute`].
//! - `ponsd` receives the same requests and runs them with [`execute`] on the
//!   single thread that owns each repo.
//! - The MCP server turns tool calls into the same requests.
//!
//! Wire format: newline-delimited JSON. Each line from the client is an
//! [`Envelope`]; each line back is a [`Reply`] with the same `id`.

use std::path::{Path, PathBuf};

use pons_core::{Actor, Provenance};
use pons_engine::PonsRepo;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// Bump when a change would break existing clients.
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Request {
    /// Health check; the reply has the daemon's version and protocol.
    Ping,
    /// All lanes with their live state.
    Lanes,
    /// One lane's live state.
    Status { lane: String },
    /// Create a lane from trunk.
    LaneNew {
        name: String,
        intent: String,
        /// `kind:name[@model]`, e.g. `agent:claude@claude-opus-5-5`.
        actor: String,
        thread: Option<String>,
    },
    /// Set the intent of a lane's current change.
    LaneDescribe { lane: String, intent: String },
    /// Remove a lane and delete its working copy.
    LaneRemove { lane: String },
    /// Record what's on disk; `lane: None` means the main checkout.
    Snapshot { lane: Option<String> },
    /// Move a lane (or the main checkout) onto the trunk tip.
    Sync { lane: Option<String> },
    /// Put a lane's change on trunk.
    Land { lane: String },
    /// Recent landings with provenance.
    Log { limit: usize },
}

impl Request {
    /// Whether the request changes the repo (used for logging and, later, permissions).
    pub fn is_write(&self) -> bool {
        !matches!(
            self,
            Request::Ping | Request::Lanes | Request::Status { .. } | Request::Log { .. }
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub id: u64,
    /// Any path inside the repo or one of its lanes. Ignored for `Ping`.
    pub repo: PathBuf,
    #[serde(flatten)]
    pub request: Request,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reply {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Run a request against an open repo. Errors are flattened to strings
/// because they cross process boundaries.
pub async fn execute(repo: &PonsRepo, request: Request) -> Result<Value, String> {
    fn json<T: Serialize>(value: T) -> Result<Value, String> {
        serde_json::to_value(value).map_err(|e| e.to_string())
    }
    let err = |e: pons_engine::Error| e.to_string();
    match request {
        Request::Ping => json(ping_info()),
        Request::Lanes => json(repo.lanes().await.map_err(err)?),
        Request::Status { lane } => json(repo.lane(&lane).await.map_err(err)?),
        Request::LaneNew {
            name,
            intent,
            actor,
            thread,
        } => {
            let actor: Actor = actor.parse().map_err(|e: pons_core::ParseError| e.0)?;
            json(
                repo.lane_new(&name, &intent, Provenance { actor, thread })
                    .await
                    .map_err(err)?,
            )
        }
        Request::LaneDescribe { lane, intent } => {
            json(repo.lane_describe(&lane, &intent).await.map_err(err)?)
        }
        Request::LaneRemove { lane } => {
            repo.lane_remove(&lane).await.map_err(err)?;
            json(serde_json::json!({ "removed": lane }))
        }
        Request::Snapshot { lane } => json(repo.snapshot(lane.as_deref()).await.map_err(err)?),
        Request::Sync { lane } => json(repo.sync(lane.as_deref()).await.map_err(err)?),
        Request::Land { lane } => json(repo.land(&lane).await.map_err(err)?),
        Request::Log { limit } => json(repo.recent_landings(limit).map_err(err)?),
    }
}

pub fn ping_info() -> Value {
    serde_json::json!({
        "name": "ponsd",
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": PROTOCOL_VERSION,
    })
}

/// Where the daemon listens: `$PONS_SOCKET`, else `~/.pons/ponsd.sock`.
pub fn socket_path() -> PathBuf {
    if let Some(path) = std::env::var_os("PONS_SOCKET") {
        return PathBuf::from(path);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".pons").join("ponsd.sock")
}

/// How `dispatch` chooses between the daemon and running in-process,
/// from `$PONS_DAEMON`: `auto` (default), `require` or `off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonMode {
    Auto,
    Require,
    Off,
}

impl DaemonMode {
    pub fn from_env() -> Self {
        match std::env::var("PONS_DAEMON").as_deref() {
            Ok("require") => DaemonMode::Require,
            Ok("off") => DaemonMode::Off,
            _ => DaemonMode::Auto,
        }
    }
}

/// A connection to `ponsd`.
pub struct Client {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
    next_id: u64,
}

impl Client {
    pub async fn connect(socket: &Path) -> std::io::Result<Self> {
        let stream = UnixStream::connect(socket).await?;
        let (read, writer) = stream.into_split();
        Ok(Self {
            reader: BufReader::new(read),
            writer,
            next_id: 1,
        })
    }

    pub async fn call(&mut self, repo: &Path, request: Request) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let envelope = Envelope {
            id,
            repo: repo.to_owned(),
            request,
        };
        let mut line = serde_json::to_string(&envelope).map_err(|e| e.to_string())?;
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("sending to ponsd: {e}"))?;
        let mut buf = String::new();
        let n = self
            .reader
            .read_line(&mut buf)
            .await
            .map_err(|e| format!("reading from ponsd: {e}"))?;
        if n == 0 {
            return Err("ponsd closed the connection".into());
        }
        let reply: Reply =
            serde_json::from_str(&buf).map_err(|e| format!("bad reply from ponsd: {e}"))?;
        if reply.id != id {
            return Err(format!(
                "ponsd replied to request {} instead of {id}",
                reply.id
            ));
        }
        match (reply.result, reply.error) {
            (_, Some(error)) => Err(error),
            (Some(result), None) => Ok(result),
            (None, None) => Ok(Value::Null),
        }
    }
}

/// Run a request through the daemon if it's running, otherwise in-process.
///
/// The in-process path runs on a dedicated thread with its own runtime, so
/// the returned future is `Send` (the engine's futures are not), which lets
/// async servers like the MCP handler call this freely.
pub async fn dispatch(repo: &Path, request: Request) -> Result<Value, String> {
    let mode = DaemonMode::from_env();
    if mode != DaemonMode::Off {
        match Client::connect(&socket_path()).await {
            Ok(mut client) => return client.call(repo, request).await,
            Err(e) if mode == DaemonMode::Require => {
                return Err(format!(
                    "ponsd isn't reachable at {} ({e}); start it with `ponsd` or `pons daemon install`",
                    socket_path().display()
                ));
            }
            Err(_) => {}
        }
    }
    run_local(repo.to_owned(), request).await
}

/// Run a request in-process on a dedicated thread.
pub async fn run_local(repo: PathBuf, request: Request) -> Result<Value, String> {
    let handle = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        runtime.block_on(async move {
            if request == Request::Ping {
                return Ok(ping_info());
            }
            let repo = PonsRepo::open(&repo).map_err(|e| e.to_string())?;
            execute(&repo, request).await
        })
    });
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(handle.join());
    });
    match rx.await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("pons engine thread panicked".into()),
        Err(_) => Err("pons engine thread vanished".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_wire_format_is_stable() {
        let envelope = Envelope {
            id: 7,
            repo: "/r".into(),
            request: Request::LaneNew {
                name: "a".into(),
                intent: "do it".into(),
                actor: "agent:claude".into(),
                thread: None,
            },
        };
        let text = serde_json::to_string(&envelope).unwrap();
        assert_eq!(
            text,
            r#"{"id":7,"repo":"/r","method":"lane_new","params":{"name":"a","intent":"do it","actor":"agent:claude","thread":null}}"#
        );
        let back: Envelope = serde_json::from_str(&text).unwrap();
        assert_eq!(back.request, envelope.request);

        let ping: Envelope =
            serde_json::from_str(r#"{"id":1,"repo":"/","method":"ping"}"#).unwrap();
        assert_eq!(ping.request, Request::Ping);
    }
}
