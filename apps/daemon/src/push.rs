//! Phone pushes (#26): send notifications to the phones registered in
//! `~/.pons/push-devices.toml` (`pons_core::push`) through the Expo push API.
//!
//! - What's pushed: every notification the watcher finds (`agent_finished`,
//!   `approval_needed`, ...), main-chat turns ending (`chat_reply`) and chat
//!   or agent approval requests (`chat_approval`), each only if its switch in
//!   `pons notify` is on. Text comes from `pons_core::push::push_text`, which
//!   keeps code, paths and output out of pushes.
//! - Where: `https://exp.host/--/api/v2/push/send` (`$PONS_EXPO_PUSH_URL`
//!   overrides, for tests; only `https://` or `http://` on loopback). Basic
//!   Expo push needs no secret; if the Expo project turns on "enhanced push
//!   security", put its access token in `$PONS_EXPO_ACCESS_TOKEN`.
//! - How often: [`pons_core::push::RateLimiter`], per phone; held-back pushes
//!   become one "N more updates" push.
//! - Phones Expo says are gone (`DeviceNotRegistered`) are removed.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use pons_core::notify::{Notification, NotifyKind};
use pons_core::push::{PushDevice, PushMessage, RateLimiter};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::log;

pub const EXPO_PUSH_URL: &str = "https://exp.host/--/api/v2/push/send";
/// The Expo API takes at most 100 messages per request.
const BATCH: usize = 100;

static QUEUE: OnceLock<mpsc::UnboundedSender<Job>> = OnceLock::new();

enum Job {
    /// Push to every active phone.
    Broadcast(Notification),
    /// A test push to the phones one device token registered.
    Test {
        token_id: String,
        reply: tokio::sync::oneshot::Sender<Result<usize, String>>,
    },
}

/// Whether any phone wants pushes (the watcher polls for them even with
/// nobody on `/v1/events`).
pub fn has_devices() -> bool {
    pons_core::push::active_devices().is_ok_and(|d| !d.is_empty())
}

/// Start the sender. Call once, from the runtime.
pub fn start() {
    let (tx, rx) = mpsc::unbounded_channel();
    if QUEUE.set(tx).is_ok() {
        tokio::spawn(run(rx, Sender::from_env()));
    }
}

/// Push a notification, if its kind is switched on.
pub fn notify(notification: Notification) {
    let on = pons_core::notify::read_settings()
        .map(|s| s.enabled(notification.kind))
        .unwrap_or(true);
    if !on {
        return;
    }
    if let Some(queue) = QUEUE.get() {
        let _ = queue.send(Job::Broadcast(notification));
    }
}

/// Send a test push to the phones `token_id` registered. Returns how many
/// were sent.
pub async fn test(token_id: &str) -> Result<usize, String> {
    let queue = QUEUE.get().ok_or("push sender isn't running")?;
    let (reply, rx) = tokio::sync::oneshot::channel();
    queue
        .send(Job::Test {
            token_id: token_id.to_owned(),
            reply,
        })
        .map_err(|_| "push sender stopped".to_owned())?;
    rx.await.map_err(|_| "push sender stopped".to_owned())?
}

fn repo_name(repo: &str) -> String {
    std::path::Path::new(repo)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| repo.to_owned())
}

/// Look at a daemon event (`events::emit`) for something to push: a main
/// chat turn ending, or an approval request.
pub fn observe(event: &Value) {
    if QUEUE.get().is_none() || event["type"] != "chat" {
        return;
    }
    if let Some(n) = chat_notification(event) {
        notify(n);
    }
}

/// The push-worthy notification in a `chat` event, if any.
pub fn chat_notification(event: &Value) -> Option<Notification> {
    let repo = event["repo"].as_str()?;
    // The general chat (L112): phones open it by its reserved id.
    let (repo, name) = if pons_api::chat::general::is_general(std::path::Path::new(repo)) {
        (pons_api::chat::general::GENERAL_ID, "General".to_owned())
    } else {
        (repo, repo_name(repo))
    };
    match event["event"].as_str()? {
        "entry" if event["entry"]["kind"] == "turn_end" => {
            let entry = &event["entry"];
            let stopped = entry["stopped"].as_bool().unwrap_or(false);
            let failed = entry["error"].as_str().is_some_and(|e| !e.is_empty())
                || entry["exit_code"].as_i64().is_some_and(|c| c != 0);
            pons_core::push::chat_turn_notification(repo, &name, failed, stopped)
        }
        "approval_request" => {
            let a = &event["approval"];
            Some(pons_core::push::chat_approval_notification(
                repo,
                &name,
                a["category"].as_str().unwrap_or("tool"),
                a["tool"].as_str().unwrap_or("a tool"),
                a["requester"].as_str().unwrap_or("chat"),
                a["lane"].as_str(),
            ))
        }
        _ => None,
    }
}

/// One Expo push message for a phone.
pub fn expo_message(to: &str, m: &PushMessage) -> Value {
    json!({
        "to": to,
        "title": m.title,
        "body": m.body,
        "sound": "default",
        "priority": if matches!(m.kind, NotifyKind::ApprovalNeeded | NotifyKind::ChatApproval) { "high" } else { "default" },
        // What the app opens when the push is tapped. No secrets: names only.
        "data": {
            "kind": m.kind.as_str(),
            "repo": m.repo,
            "repo_name": m.repo_name,
            "lane": m.lane,
        },
        // Android: one channel per kind, so people can mute them separately.
        "channelId": m.kind.as_str(),
        "categoryId": if matches!(m.kind, NotifyKind::ApprovalNeeded | NotifyKind::ChatApproval) { Value::from("approval") } else { Value::Null },
    })
}

fn summary_message(to: &str, held: u32) -> Value {
    json!({
        "to": to,
        "title": "Pons",
        "body": format!("{held} more update{} while you were away. Open Pons to catch up.", if held == 1 { "" } else { "s" }),
        "sound": Value::Null,
        "data": { "kind": "summary" },
    })
}

/// A ticket from Expo for one message.
#[derive(Debug, PartialEq)]
pub enum Ticket {
    Ok,
    /// The phone uninstalled the app or turned pushes off: forget it.
    Gone,
    Error(String),
}

pub struct Sender {
    url: String,
    access_token: Option<String>,
    agent: ureq::Agent,
}

/// `https://` anywhere, `http://` only on loopback (tests).
pub fn check_url(url: &str) -> Result<(), String> {
    if url.starts_with("https://") {
        return Ok(());
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let host = rest.split(['/', '?']).next().unwrap_or_default();
        let host = host
            .rsplit_once(':')
            .map(|(h, _)| h)
            .unwrap_or(host)
            .trim_matches(['[', ']']);
        if host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        {
            return Ok(());
        }
    }
    Err(format!(
        "push URL {url:?} must be https:// (or http:// on loopback)"
    ))
}

impl Sender {
    pub fn new(url: String, access_token: Option<String>) -> Sender {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .http_status_as_error(false)
            .build()
            .into();
        Sender {
            url,
            access_token,
            agent,
        }
    }

    fn from_env() -> Sender {
        let mut url = std::env::var("PONS_EXPO_PUSH_URL").unwrap_or_else(|_| EXPO_PUSH_URL.into());
        if let Err(e) = check_url(&url) {
            log(&format!("push: {e}; using {EXPO_PUSH_URL}"));
            url = EXPO_PUSH_URL.into();
        }
        let token = std::env::var("PONS_EXPO_ACCESS_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty());
        Sender::new(url, token)
    }

    /// POST up to 100 messages; one ticket per message, in order. Blocking.
    pub fn send(&self, messages: &[Value]) -> Result<Vec<Ticket>, String> {
        let mut request = self
            .agent
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json");
        if let Some(token) = &self.access_token {
            request = request.header("Authorization", &format!("Bearer {token}"));
        }
        let mut response = request
            .send(Value::from(messages.to_vec()).to_string())
            .map_err(|e| format!("sending pushes: {e}"))?;
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("reading Expo's reply: {e}"))?;
        if !(200..300).contains(&status) {
            return Err(format!("Expo replied {status}: {}", first_line(&text)));
        }
        let reply: Value =
            serde_json::from_str(&text).map_err(|e| format!("Expo's reply isn't JSON: {e}"))?;
        let data = reply["data"]
            .as_array()
            .ok_or_else(|| format!("Expo's reply has no data: {}", first_line(&text)))?;
        Ok(data
            .iter()
            .map(|t| match t["status"].as_str() {
                Some("ok") => Ticket::Ok,
                _ if t["details"]["error"] == "DeviceNotRegistered" => Ticket::Gone,
                _ => Ticket::Error(
                    t["message"]
                        .as_str()
                        .or(t["details"]["error"].as_str())
                        .unwrap_or("unknown error")
                        .to_owned(),
                ),
            })
            .collect())
    }
}

fn first_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect()
}

/// Send `messages` (each with its phone) in batches; forget phones Expo
/// says are gone. Returns how many were accepted. Blocking.
pub fn deliver(sender: &Sender, messages: Vec<(PushDevice, Value)>) -> usize {
    let mut accepted = 0;
    for chunk in messages.chunks(BATCH) {
        let bodies: Vec<Value> = chunk.iter().map(|(_, m)| m.clone()).collect();
        match sender.send(&bodies) {
            Ok(tickets) => {
                for ((device, _), ticket) in chunk.iter().zip(tickets) {
                    match ticket {
                        Ticket::Ok => accepted += 1,
                        Ticket::Gone => {
                            log(&format!(
                                "push: {} ({}) is no longer registered with Expo; removing it",
                                device.id, device.token_name
                            ));
                            if let Err(e) = pons_core::push::unregister(&device.expo_token, None) {
                                log(&format!("push: removing {}: {e}", device.id));
                            }
                        }
                        Ticket::Error(e) => {
                            log(&format!("push: to {} failed: {e}", device.id));
                        }
                    }
                }
            }
            Err(e) => log(&format!("push: {e}")),
        }
    }
    accepted
}

async fn run(mut rx: mpsc::UnboundedReceiver<Job>, sender: Sender) {
    let sender = std::sync::Arc::new(sender);
    let mut limiter = RateLimiter::default();
    loop {
        let due = limiter.next_due();
        let job = tokio::select! {
            job = rx.recv() => match job {
                Some(job) => Some(job),
                None => return,
            },
            _ = async {
                match due {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            } => None,
        };
        let devices = match pons_core::push::active_devices() {
            Ok(d) => d,
            Err(e) => {
                log(&format!("push: reading devices: {e}"));
                Vec::new()
            }
        };
        let now = Instant::now();
        let mut out: Vec<(PushDevice, Value)> = Vec::new();
        let mut test_reply = None;
        match job {
            Some(Job::Broadcast(n)) => {
                let message = pons_core::push::push_text(&n);
                for device in &devices {
                    if limiter.allow(&device.id, now) {
                        out.push((device.clone(), expo_message(&device.expo_token, &message)));
                    }
                }
            }
            Some(Job::Test { token_id, reply }) => {
                let mut sample = pons_core::notify::sample(NotifyKind::AgentFinished);
                sample.title = "Pons test push".into();
                sample.body = "Pushes from this host reach this phone.".into();
                let message = PushMessage {
                    kind: NotifyKind::AgentFinished,
                    title: sample.title,
                    body: sample.body,
                    repo: String::new(),
                    repo_name: String::new(),
                    lane: None,
                };
                let mine: Vec<&PushDevice> =
                    devices.iter().filter(|d| d.token_id == token_id).collect();
                if mine.is_empty() {
                    let _ = reply.send(Err(
                        "this device hasn't turned on pushes (push_register)".into()
                    ));
                    continue;
                }
                for device in mine {
                    out.push((device.clone(), expo_message(&device.expo_token, &message)));
                }
                test_reply = Some(reply);
            }
            None => {}
        }
        for (id, held) in limiter.due_summaries(now) {
            if let Some(device) = devices.iter().find(|d| d.id == id) {
                out.push((device.clone(), summary_message(&device.expo_token, held)));
            }
        }
        if out.is_empty() {
            continue;
        }
        let sender = sender.clone();
        let accepted = tokio::task::spawn_blocking(move || deliver(&sender, out))
            .await
            .unwrap_or(0);
        if let Some(reply) = test_reply {
            let _ = reply.send(if accepted > 0 {
                Ok(accepted)
            } else {
                Err("Expo didn't accept the push (see ponsd's log)".into())
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc as std_mpsc;

    /// A one-shot HTTP server: answers one request with `reply` and hands
    /// back the request's headers and body.
    fn mock_expo(reply: &'static str) -> (String, std_mpsc::Receiver<(String, String)>) {
        mock_http("200 OK", reply)
    }

    /// [`mock_expo`] with any status. It reads the whole request before
    /// replying, so closing never resets a connection with unread data.
    fn mock_http(
        status: &'static str,
        reply: &'static str,
    ) -> (String, std_mpsc::Receiver<(String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/--/api/v2/push/send",
            listener.local_addr().unwrap()
        );
        let (tx, rx) = std_mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                head.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let mut stream = stream;
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
            tx.send((head, String::from_utf8(body).unwrap())).unwrap();
        });
        (url, rx)
    }

    fn message(kind: NotifyKind) -> PushMessage {
        pons_core::push::push_text(&Notification {
            completion_id: None,
            kind,
            repo: "/src/app".into(),
            repo_name: "app".into(),
            lane: Some("fix".into()),
            title: "Agent finished in fix".into(),
            body: "claude finished · $0.10".into(),
        })
    }

    #[test]
    fn sends_a_batch_and_reads_tickets() {
        let (url, rx) = mock_expo(
            r#"{"data":[{"status":"ok","id":"a"},{"status":"error","message":"\"ExponentPushToken[b]\" is not a registered push notification recipient","details":{"error":"DeviceNotRegistered"}},{"status":"error","message":"too big","details":{"error":"MessageTooBig"}}]}"#,
        );
        let sender = Sender::new(url, Some("expo-access".into()));
        let m = message(NotifyKind::AgentFinished);
        let tickets = sender
            .send(&[
                expo_message("ExponentPushToken[a]", &m),
                expo_message("ExponentPushToken[b]", &m),
                expo_message("ExponentPushToken[c]", &m),
            ])
            .unwrap();
        assert_eq!(
            tickets,
            vec![Ticket::Ok, Ticket::Gone, Ticket::Error("too big".into())]
        );
        let (head, body) = rx.recv().unwrap();
        assert!(head.starts_with("POST /--/api/v2/push/send"));
        assert!(
            head.to_ascii_lowercase()
                .contains("authorization: bearer expo-access")
        );
        let sent: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(sent.as_array().unwrap().len(), 3);
        assert_eq!(sent[0]["to"], "ExponentPushToken[a]");
        assert_eq!(sent[0]["title"], "app: Agent finished in fix");
        assert_eq!(sent[0]["data"]["kind"], "agent_finished");
        assert_eq!(sent[0]["data"]["lane"], "fix");
    }

    #[test]
    fn http_errors_are_reported() {
        let (url, _request) = mock_http("429 Too Many Requests", "rate limited");
        let err = Sender::new(url, None)
            .send(&[expo_message(
                "ExponentPushToken[a]",
                &message(NotifyKind::Landed),
            )])
            .unwrap_err();
        assert!(err.contains("429"), "{err}");
    }

    #[test]
    fn only_https_or_loopback() {
        assert!(check_url(EXPO_PUSH_URL).is_ok());
        assert!(check_url("http://127.0.0.1:9/x").is_ok());
        assert!(check_url("http://localhost/x").is_ok());
        assert!(check_url("http://[::1]:8/x").is_ok());
        assert!(check_url("http://evil.example/x").is_err());
        assert!(check_url("ftp://x").is_err());
    }

    #[test]
    fn chat_events_become_pushes_without_their_text() {
        let end = json!({
            "type": "chat", "event": "entry", "repo": "/src/app",
            "entry": { "kind": "turn_end", "exit_code": 0, "stopped": false, "result": "here's the secret: hunter2" },
        });
        let n = chat_notification(&end).unwrap();
        assert_eq!(n.kind, NotifyKind::ChatReply);
        assert_eq!(n.repo_name, "app");
        assert!(!format!("{n:?}").contains("hunter2"));

        let stopped = json!({
            "type": "chat", "event": "entry", "repo": "/src/app",
            "entry": { "kind": "turn_end", "stopped": true },
        });
        assert!(chat_notification(&stopped).is_none());
        let text = json!({
            "type": "chat", "event": "entry", "repo": "/src/app",
            "entry": { "kind": "assistant", "text": "hi" },
        });
        assert!(chat_notification(&text).is_none());

        let ask = json!({
            "type": "chat", "event": "approval_request", "repo": "/src/app",
            "approval": { "category": "tool", "tool": "Bash", "requester": "agent", "lane": "fix",
                          "input": { "command": "curl -H 'Authorization: x' ..." }, "summary": "Run curl -H ..." },
        });
        let n = chat_notification(&ask).unwrap();
        assert_eq!(n.kind, NotifyKind::ChatApproval);
        assert_eq!(n.title, "The agent in fix wants to use Bash");
        assert!(!format!("{n:?}").contains("curl"));
        let m = expo_message("ExponentPushToken[a]", &pons_core::push::push_text(&n));
        assert_eq!(m["priority"], "high");
        assert_eq!(m["categoryId"], "approval");
    }

    /// The general chat's pushes (L112) name it, and open it by its id.
    #[test]
    fn general_chat_pushes_open_the_general_chat() {
        let ws = pons_api::chat::general::dir();
        let end = json!({
            "type": "chat", "event": "entry", "repo": ws.to_string_lossy(),
            "entry": { "kind": "turn_end", "exit_code": 0, "stopped": false },
        });
        let n = chat_notification(&end).unwrap();
        assert_eq!(n.repo, pons_api::chat::general::GENERAL_ID);
        assert_eq!(n.repo_name, "General");
    }
}
