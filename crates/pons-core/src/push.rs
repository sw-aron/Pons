//! Phone push notifications (#26): which phones get pushes, what a push
//! says, and how often.
//!
//! - `~/.pons/push-devices.toml` (or `$PONS_HOME/push-devices.toml`, mode
//!   0600): one entry per phone that turned pushes on. A phone registers its
//!   Expo push token over the remote transport (`POST /v1/op/push_register`)
//!   with its device token; the entry remembers which device token did, so
//!   revoking that token (`pons remote token revoke`) stops its pushes too.
//! - [`push_text`]: the title and body of a push for a [`Notification`].
//!   Pushes go through Apple, Google and Expo, so they never carry code,
//!   file contents, command lines, error output or anything a check printed:
//!   only the kind of event, the project and lane names, and numbers.
//! - [`RateLimiter`]: at most a few pushes per phone per minute; the rest
//!   are counted and summed up in one push when the minute is over.
//!
//! Sending (the Expo push API) lives in `ponsd` (`apps/daemon/src/push.rs`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::notify::{Notification, NotifyKind};
use crate::registry::pons_home;
use crate::remote::{RemoteError, TokenRecord, read_toml, write_private};

/// A phone that gets pushes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushDevice {
    /// Short public id (to remove it).
    pub id: String,
    /// `ExponentPushToken[...]`. Not a credential: it only lets someone
    /// send this phone a notification through Expo, but it's kept private
    /// anyway and never shown in full.
    pub expo_token: String,
    /// `ios` or `android`, as the phone says.
    #[serde(default)]
    pub platform: Option<String>,
    /// The id of the device token that registered it.
    pub token_id: String,
    /// That token's name, e.g. `phone`.
    pub token_name: String,
    /// Unix seconds.
    pub created_at: i64,
}

impl PushDevice {
    /// The Expo token with the middle hidden, for lists.
    pub fn masked(&self) -> String {
        mask(&self.expo_token)
    }
}

/// What lists show: everything but the full Expo token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushDeviceView {
    pub id: String,
    pub platform: Option<String>,
    pub token_id: String,
    pub token_name: String,
    pub created_at: i64,
    /// e.g. `ExponentPushToken[abcd…wxyz]`.
    pub expo_token: String,
}

impl From<&PushDevice> for PushDeviceView {
    fn from(d: &PushDevice) -> Self {
        PushDeviceView {
            id: d.id.clone(),
            platform: d.platform.clone(),
            token_id: d.token_id.clone(),
            token_name: d.token_name.clone(),
            created_at: d.created_at,
            expo_token: d.masked(),
        }
    }
}

fn mask(token: &str) -> String {
    let inner = token
        .strip_prefix("ExponentPushToken[")
        .or_else(|| token.strip_prefix("ExpoPushToken["))
        .and_then(|t| t.strip_suffix(']'));
    match inner {
        Some(inner) if inner.len() > 8 => format!(
            "ExponentPushToken[{}…{}]",
            &inner[..4],
            &inner[inner.len() - 4..]
        ),
        _ => "ExponentPushToken[…]".to_owned(),
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DeviceFile {
    #[serde(default, rename = "device")]
    devices: Vec<PushDevice>,
}

pub fn devices_path() -> PathBuf {
    pons_home().join("push-devices.toml")
}

/// Whether `token` looks like an Expo push token
/// (`ExponentPushToken[...]` or `ExpoPushToken[...]`, at most 200 chars,
/// printable ASCII inside the brackets).
pub fn valid_expo_token(token: &str) -> bool {
    let inner = token
        .strip_prefix("ExponentPushToken[")
        .or_else(|| token.strip_prefix("ExpoPushToken["))
        .and_then(|t| t.strip_suffix(']'));
    match inner {
        Some(inner) => {
            !inner.is_empty()
                && token.len() <= 200
                && inner
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        }
        None => false,
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn new_id(taken: &[PushDevice]) -> String {
    // Not a secret, just unique: time and pid mixed, re-rolled on collision.
    let mut seed = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0) as u64)
        ^ ((std::process::id() as u64) << 32);
    loop {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let id = format!("{:08x}", (seed >> 32) as u32);
        if !taken.iter().any(|d| d.id == id) {
            return id;
        }
    }
}

/// Every registered phone, at `path`.
pub fn list_at(path: &Path) -> Result<Vec<PushDevice>, RemoteError> {
    Ok(read_toml::<DeviceFile>(path)?.devices)
}

fn write_at(path: &Path, devices: Vec<PushDevice>) -> Result<(), RemoteError> {
    let text = toml::to_string(&DeviceFile { devices }).expect("device file serializes");
    write_private(path, &text)
}

/// Register (or re-register) a phone's Expo push token for the device token
/// `by`. The same Expo token registered again moves to `by` (one entry per
/// phone).
pub fn register_at(
    path: &Path,
    by: &TokenRecord,
    expo_token: &str,
    platform: Option<&str>,
) -> Result<PushDevice, RemoteError> {
    let expo_token = expo_token.trim();
    if !valid_expo_token(expo_token) {
        return Err(RemoteError::Invalid(
            "not an Expo push token (expected ExponentPushToken[...])".into(),
        ));
    }
    let platform = platform
        .map(str::trim)
        .filter(|p| matches!(*p, "ios" | "android" | "web"))
        .map(str::to_owned);
    let mut devices = list_at(path)?;
    let device = match devices.iter_mut().find(|d| d.expo_token == expo_token) {
        Some(existing) => {
            existing.token_id = by.id.clone();
            existing.token_name = by.name.clone();
            existing.platform = platform.or(existing.platform.take());
            existing.clone()
        }
        None => {
            let device = PushDevice {
                id: new_id(&devices),
                expo_token: expo_token.to_owned(),
                platform,
                token_id: by.id.clone(),
                token_name: by.name.clone(),
                created_at: now_secs(),
            };
            devices.push(device.clone());
            device
        }
    };
    write_at(path, devices)?;
    Ok(device)
}

/// Remove phones whose Expo token is `expo_token`, or whose id is it.
/// With `only_token_id`, only entries that device token registered (a
/// phone can turn off its own pushes, not someone else's). Returns how many
/// were removed.
pub fn unregister_at(
    path: &Path,
    expo_token_or_id: &str,
    only_token_id: Option<&str>,
) -> Result<usize, RemoteError> {
    let devices = list_at(path)?;
    let before = devices.len();
    let kept: Vec<PushDevice> = devices
        .into_iter()
        .filter(|d| {
            let matches = d.expo_token == expo_token_or_id || d.id == expo_token_or_id;
            let mine = only_token_id.is_none_or(|t| d.token_id == t);
            !(matches && mine)
        })
        .collect();
    let removed = before - kept.len();
    if removed > 0 {
        write_at(path, kept)?;
    }
    Ok(removed)
}

pub fn list_devices() -> Result<Vec<PushDevice>, RemoteError> {
    list_at(&devices_path())
}

pub fn register(
    by: &TokenRecord,
    expo_token: &str,
    platform: Option<&str>,
) -> Result<PushDevice, RemoteError> {
    register_at(&devices_path(), by, expo_token, platform)
}

pub fn unregister(
    expo_token_or_id: &str,
    only_token_id: Option<&str>,
) -> Result<usize, RemoteError> {
    unregister_at(&devices_path(), expo_token_or_id, only_token_id)
}

/// Keep the token name on a device token's phones in step after a rename
/// (#146).
pub fn rename_token_at(path: &Path, token_id: &str, name: &str) -> Result<(), RemoteError> {
    let mut devices = list_at(path)?;
    let mut changed = false;
    for d in devices.iter_mut().filter(|d| d.token_id == token_id) {
        d.token_name = name.to_owned();
        changed = true;
    }
    if changed {
        write_at(path, devices)?;
    }
    Ok(())
}

pub fn rename_token(token_id: &str, name: &str) -> Result<(), RemoteError> {
    rename_token_at(&devices_path(), token_id, name)
}

/// Forget every phone a device token registered (removing the device,
/// #146). Returns how many.
pub fn unregister_token(token_id: &str) -> Result<usize, RemoteError> {
    let path = devices_path();
    let devices = list_at(&path)?;
    let before = devices.len();
    let kept: Vec<PushDevice> = devices
        .into_iter()
        .filter(|d| d.token_id != token_id)
        .collect();
    let removed = before - kept.len();
    if removed > 0 {
        write_at(&path, kept)?;
    }
    Ok(removed)
}

/// The phones that should get pushes: registered by a token that still
/// exists. A revoked token's phones get nothing (and are dropped from the
/// file the next time it's written).
pub fn active(devices: Vec<PushDevice>, tokens: &[TokenRecord]) -> Vec<PushDevice> {
    devices
        .into_iter()
        .filter(|d| tokens.iter().any(|t| t.id == d.token_id))
        .collect()
}

/// [`active`] phones from the files.
pub fn active_devices() -> Result<Vec<PushDevice>, RemoteError> {
    let tokens = crate::remote::list_tokens()?;
    Ok(active(list_devices()?, &tokens))
}

// ---------------------------------------------------------------------------
// What a push says

/// A push, before it's addressed to a phone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushMessage {
    pub kind: NotifyKind,
    pub title: String,
    pub body: String,
    /// The repo root (the app opens the project).
    pub repo: String,
    pub repo_name: String,
    pub lane: Option<String>,
}

/// Longest title and body sent.
const MAX_TITLE: usize = 80;
const MAX_BODY: usize = 140;

fn clip(text: &str, max: usize) -> String {
    let one_line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let one_line = one_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        let mut s: String = one_line.chars().take(max - 1).collect();
        s.push('…');
        s
    }
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {one}s")
    }
}

/// The push for a notification. Only names and numbers: lane and project
/// names, the agent's exit status, cost and duration. Check names, protected
/// paths, queue errors and lane intents stay on the host (the app shows them
/// once it's open).
pub fn push_text(n: &Notification) -> PushMessage {
    let lane = n.lane.clone().unwrap_or_default();
    let (title, body) = match n.kind {
        // derive's title ("Agent finished in fix-login") and body
        // ("claude finished · $0.42 · 6 min") are names and numbers already.
        NotifyKind::AgentFinished => (n.title.clone(), n.body.clone()),
        NotifyKind::ChecksFailed => (
            format!("Checks failed in {lane}"),
            "Open Pons to see which checks failed.".to_owned(),
        ),
        NotifyKind::ApprovalNeeded => {
            let files = n
                .body
                .strip_prefix("Protected: ")
                .map(|list| list.split(", ").filter(|s| !s.is_empty()).count())
                .unwrap_or(0);
            (
                format!("Approval needed for {lane}"),
                if files > 0 {
                    format!(
                        "It changes {}. Approve or deny in Pons.",
                        plural(files, "protected file")
                    )
                } else {
                    "It changes protected files. Approve or deny in Pons.".to_owned()
                },
            )
        }
        NotifyKind::LaneReady => (
            format!("{lane} is ready to land"),
            "Checks pass and nothing blocks it.".to_owned(),
        ),
        NotifyKind::Landed => (format!("{lane} landed"), "It's on trunk.".to_owned()),
        NotifyKind::QueueFailed => (
            format!("The queue couldn't land {lane}"),
            "Open Pons to see why.".to_owned(),
        ),
        // derive's title ("Task t2 done") is an id and a status; the body is
        // the task's goal, which stays on the host like lane intents.
        NotifyKind::TaskStatus => (n.title.clone(), "Open Pons to see the task.".to_owned()),
        NotifyKind::ChatReply | NotifyKind::ChatApproval => (n.title.clone(), n.body.clone()),
        // The title is check, branch and lane names (`TrunkAlert::title`);
        // the body quotes commit titles, which stay on the host.
        NotifyKind::TrunkRed => (
            n.title.clone(),
            "Open Pons to see the suspects and revert.".to_owned(),
        ),
        // derive's title names the two lanes; the files stay on the host.
        NotifyKind::LanesOverlap => (
            n.title.clone(),
            "Whichever lands second will conflict. Open Pons to see where.".to_owned(),
        ),
        // The guard's title is sizes only; its body can name commands.
        NotifyKind::DiskSpace => (n.title.clone(), "Open Pons to see what can go.".to_owned()),
    };
    PushMessage {
        kind: n.kind,
        // Not about a repo (the disk guard): no repo name in front.
        title: clip(
            &if n.repo_name.is_empty() {
                title
            } else {
                format!("{}: {title}", n.repo_name)
            },
            MAX_TITLE,
        ),
        body: clip(&body, MAX_BODY),
        repo: n.repo.clone(),
        repo_name: n.repo_name.clone(),
        lane: n.lane.clone(),
    }
}

/// The notification for a main-chat turn that ended (`turn_end`). The
/// reply's text isn't included: it can quote code.
pub fn chat_turn_notification(
    repo: &str,
    repo_name: &str,
    failed: bool,
    stopped: bool,
) -> Option<Notification> {
    if stopped {
        // The person stopped it; they know.
        return None;
    }
    Some(Notification {
        completion_id: None,
        kind: NotifyKind::ChatReply,
        repo: repo.to_owned(),
        repo_name: repo_name.to_owned(),
        lane: None,
        title: if failed {
            "The chat's turn failed".to_owned()
        } else {
            "The chat replied".to_owned()
        },
        body: if failed {
            "Open the chat to see what happened.".to_owned()
        } else {
            "Open the chat to read it.".to_owned()
        },
    })
}

/// The notification for a chat or agent approval request. Only the tool's
/// name, never its input (a command line or a file's contents).
pub fn chat_approval_notification(
    repo: &str,
    repo_name: &str,
    category: &str,
    tool: &str,
    requester: &str,
    lane: Option<&str>,
) -> Notification {
    let who = match (requester, lane) {
        ("agent", Some(lane)) => format!("The agent in {lane}"),
        _ => "The chat".to_owned(),
    };
    let tool = tool.strip_prefix("mcp__pons__").unwrap_or(tool);
    let tool: String = tool
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .take(40)
        .collect();
    let title = match category {
        "protected_paths" => format!("{who} wants to land protected files"),
        "secrets" => format!("{who} wants to land what look like secrets"),
        "question" => format!("{who} has a question"),
        _ => format!("{who} wants to use {tool}"),
    };
    Notification {
        completion_id: None,
        kind: NotifyKind::ChatApproval,
        repo: repo.to_owned(),
        repo_name: repo_name.to_owned(),
        lane: lane.map(str::to_owned),
        title,
        body: if category == "question" {
            "Answer it in Pons.".to_owned()
        } else {
            "Allow or deny it in Pons.".to_owned()
        },
    }
}

// ---------------------------------------------------------------------------
// Rate limiting

/// Pushes per phone per window before they're held back.
pub const PUSHES_PER_WINDOW: u32 = 6;
pub const PUSH_WINDOW: Duration = Duration::from_secs(60);

/// At most `limit` pushes per key (a phone) per window. Pushes over the
/// limit are counted; [`RateLimiter::due_summaries`] returns those counts
/// once their window is over, for one "N more updates" push each.
#[derive(Debug)]
pub struct RateLimiter {
    limit: u32,
    window: Duration,
    keys: HashMap<String, Slot>,
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    start: Instant,
    sent: u32,
    held: u32,
}

impl Default for RateLimiter {
    fn default() -> Self {
        RateLimiter::new(PUSHES_PER_WINDOW, PUSH_WINDOW)
    }
}

impl RateLimiter {
    pub fn new(limit: u32, window: Duration) -> Self {
        RateLimiter {
            limit,
            window,
            keys: HashMap::new(),
        }
    }

    /// Whether a push to `key` may go now (and count it).
    pub fn allow(&mut self, key: &str, now: Instant) -> bool {
        let window = self.window;
        let slot = self.keys.entry(key.to_owned()).or_insert(Slot {
            start: now,
            sent: 0,
            held: 0,
        });
        if now.duration_since(slot.start) >= window && slot.held == 0 {
            *slot = Slot {
                start: now,
                sent: 0,
                held: 0,
            };
        }
        if slot.sent < self.limit && now.duration_since(slot.start) < window {
            slot.sent += 1;
            true
        } else {
            slot.held += 1;
            false
        }
    }

    /// Keys whose window is over with pushes held back, and how many. Their
    /// windows restart, with the summary counted as the first push.
    pub fn due_summaries(&mut self, now: Instant) -> Vec<(String, u32)> {
        let mut out = Vec::new();
        for (key, slot) in &mut self.keys {
            if slot.held > 0 && now.duration_since(slot.start) >= self.window {
                out.push((key.clone(), slot.held));
                *slot = Slot {
                    start: now,
                    sent: 1,
                    held: 0,
                };
            }
        }
        out.sort();
        self.keys
            .retain(|_, s| s.held > 0 || now.duration_since(s.start) < self.window);
        out
    }

    /// When the next summary is due, if any are pending.
    pub fn next_due(&self) -> Option<Instant> {
        self.keys
            .values()
            .filter(|s| s.held > 0)
            .map(|s| s.start + self.window)
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::Scope;

    fn token(id: &str, name: &str) -> TokenRecord {
        TokenRecord {
            id: id.into(),
            name: name.into(),
            scope: Scope::Write,
            hash: String::new(),
            created_at: 0,
            purpose: None,
            node: None,
        }
    }

    const EXPO: &str = "ExponentPushToken[xxxxxxxxxxxxxxxxxxxxxx]";

    #[test]
    fn expo_tokens_are_checked() {
        assert!(valid_expo_token(EXPO));
        assert!(valid_expo_token("ExpoPushToken[abc-DEF_123]"));
        assert!(!valid_expo_token("ExponentPushToken[]"));
        assert!(!valid_expo_token("ExponentPushToken[a b]"));
        assert!(!valid_expo_token("pons_abc"));
        assert!(!valid_expo_token("ExponentPushToken[abc"));
        assert!(!valid_expo_token(&format!(
            "ExponentPushToken[{}]",
            "a".repeat(300)
        )));
    }

    #[test]
    fn register_reregister_unregister() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("push-devices.toml");
        let phone = token("t1", "phone");
        let ipad = token("t2", "ipad");

        let a = register_at(&path, &phone, EXPO, Some("ios")).unwrap();
        assert_eq!(a.token_name, "phone");
        assert_eq!(a.platform.as_deref(), Some("ios"));
        assert!(register_at(&path, &phone, "nope", None).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // The same phone registering again with another token moves it.
        let b = register_at(&path, &ipad, EXPO, None).unwrap();
        assert_eq!(b.id, a.id);
        assert_eq!(b.token_id, "t2");
        assert_eq!(b.platform.as_deref(), Some("ios"));
        assert_eq!(list_at(&path).unwrap().len(), 1);

        // Only the token that registered it may remove it.
        assert_eq!(unregister_at(&path, EXPO, Some("t1")).unwrap(), 0);
        assert_eq!(unregister_at(&path, EXPO, Some("t2")).unwrap(), 1);
        assert!(list_at(&path).unwrap().is_empty());

        // By id, from the host.
        let c = register_at(&path, &phone, EXPO, None).unwrap();
        assert_eq!(unregister_at(&path, &c.id, None).unwrap(), 1);
    }

    #[test]
    fn revoked_tokens_get_no_pushes_and_lists_mask_tokens() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("push-devices.toml");
        register_at(&path, &token("t1", "phone"), EXPO, None).unwrap();
        let devices = list_at(&path).unwrap();
        assert_eq!(active(devices.clone(), &[token("t1", "phone")]).len(), 1);
        assert!(active(devices.clone(), &[token("t9", "other")]).is_empty());
        let view = PushDeviceView::from(&devices[0]);
        assert_eq!(view.expo_token, "ExponentPushToken[xxxx…xxxx]");
        assert!(!serde_json::to_string(&view).unwrap().contains(EXPO));
    }

    fn note(kind: NotifyKind, title: &str, body: &str) -> Notification {
        Notification {
            completion_id: None,
            kind,
            repo: "/src/app".into(),
            repo_name: "app".into(),
            lane: Some("fix".into()),
            title: title.into(),
            body: body.into(),
        }
    }

    #[test]
    fn pushes_carry_no_code_or_output() {
        let m = push_text(&note(
            NotifyKind::ChecksFailed,
            "Checks failed in fix",
            "tests failed: AWS_SECRET=abc123 in src/main.rs",
        ));
        assert_eq!(m.title, "app: Checks failed in fix");
        assert!(!m.body.contains("AWS_SECRET"));
        let m = push_text(&note(
            NotifyKind::QueueFailed,
            "Queue failed",
            "conflict in fn main() { secret }",
        ));
        assert!(!m.body.contains("secret"));
        let m = push_text(&note(
            NotifyKind::ApprovalNeeded,
            "Approval needed for fix",
            "Protected: .github/workflows/ci.yml, infra/main.tf",
        ));
        assert_eq!(
            m.body,
            "It changes 2 protected files. Approve or deny in Pons."
        );
        let m = push_text(&note(
            NotifyKind::AgentFinished,
            "Agent finished in fix",
            "claude finished · $0.42 · 6 min",
        ));
        assert_eq!(m.body, "claude finished · $0.42 · 6 min");
        let long = push_text(&note(NotifyKind::Landed, &"x".repeat(500), ""));
        assert!(long.title.chars().count() <= MAX_TITLE);

        let a = chat_approval_notification("/src/app", "app", "tool", "Bash", "agent", Some("fix"));
        assert_eq!(a.title, "The agent in fix wants to use Bash");
        let a = chat_approval_notification(
            "/src/app",
            "app",
            "tool",
            "mcp__pons__pons_land",
            "chat",
            None,
        );
        assert_eq!(a.title, "The chat wants to use pons_land");
        // A question (#157): never the questions themselves.
        let q = chat_approval_notification(
            "/src/app",
            "app",
            "question",
            "AskUserQuestion",
            "chat",
            None,
        );
        assert_eq!(q.title, "The chat has a question");
        assert_eq!(q.body, "Answer it in Pons.");
        let q = chat_approval_notification(
            "/src/app",
            "app",
            "question",
            "AskUserQuestion",
            "agent",
            Some("fix"),
        );
        assert_eq!(q.title, "The agent in fix has a question");
        assert!(chat_turn_notification("/src/app", "app", false, true).is_none());
        assert_eq!(
            chat_turn_notification("/src/app", "app", false, false)
                .unwrap()
                .kind,
            NotifyKind::ChatReply
        );
    }

    #[test]
    fn rate_limiter_holds_back_and_summarises() {
        let mut r = RateLimiter::new(2, Duration::from_secs(60));
        let t0 = Instant::now();
        assert!(r.allow("a", t0));
        assert!(r.allow("a", t0));
        assert!(!r.allow("a", t0 + Duration::from_secs(1)));
        assert!(!r.allow("a", t0 + Duration::from_secs(2)));
        assert!(r.allow("b", t0), "limits are per phone");
        assert_eq!(r.next_due(), Some(t0 + Duration::from_secs(60)));
        assert!(r.due_summaries(t0 + Duration::from_secs(30)).is_empty());
        let due = r.due_summaries(t0 + Duration::from_secs(61));
        assert_eq!(due, vec![("a".to_owned(), 2)]);
        // The summary counts as the first push of the new window.
        assert!(r.allow("a", t0 + Duration::from_secs(62)));
        assert!(!r.allow("a", t0 + Duration::from_secs(63)));
        // A quiet key's window just restarts.
        assert!(r.allow("b", t0 + Duration::from_secs(200)));
    }
}
