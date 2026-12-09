//! Devices (#134): pair the owner's machines and run lane checks on them.
//!
//! Two sides, both in every `ponsd`:
//!
//! - **The host** (the machine with the repos, e.g. an always-on Mac mini)
//!   makes one-time join codes ([`device_code`]), accepts joins
//!   ([`accept_join`], behind `POST /v1/devices/join`), keeps the device
//!   list and routing rules (`pons_core::devices`), polls devices' health
//!   ([`poll_all`]) and, when a repo's rule picks an online device, runs the
//!   lane's command checks there ([`run_on_device`], called by
//!   [`crate::test`]).
//! - **The device** joins with a code ([`device_join`]) and serves the
//!   runner endpoints (`/v1/device/*` in ponsd): a scratch git repo per
//!   host repo that the host pushes the exact commit into, and jobs that
//!   check it out and run the commands ([`runner_start`], [`runner_poll`]).
//!
//! Only the owner drives this: joining needs a code the owner made on the
//! host (single use, ten minutes); the host's token on the device is
//! admin-scoped and only good for the runner endpoints; the runner only
//! checks out commits the host pushed into its scratch repo (it never
//! fetches); and nothing here is reachable by agents except reading the
//! list (the MCP tools that change anything need a person's click).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use pons_core::devices::{
    self, Connection, Device, DeviceInfo, DeviceRun, DeviceState, JoinCode, JoinedHost, Routes,
};
use pons_core::project::CheckSpec;
use pons_core::remote::{self, PURPOSE_DEVICE_RUNNER, Scope};
use pons_core::{CheckResult, CheckStatus};
use pons_engine::CheckPlan;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// How long a health probe may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// A poll older than this isn't trusted; probe again.
const STATE_FRESH_SECS: i64 = 90;
/// How much log one poll returns at most.
const POLL_CHUNK: u64 = 256 * 1024;
/// How long finished jobs are kept on a device.
const JOB_KEEP: Duration = Duration::from_secs(3600);

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

/// One JSON call. Returns the status and body.
fn call(
    url: &str,
    token: Option<&str>,
    path: &str,
    body: Option<&Value>,
    timeout: Duration,
) -> Result<(u16, Value), String> {
    let agent = agent(timeout);
    let full = format!("{url}{path}");
    let auth = token.map(|t| format!("Bearer {t}"));
    let result = match body {
        Some(body) => {
            let mut req = agent.post(&full).header("Content-Type", "application/json");
            if let Some(a) = &auth {
                req = req.header("Authorization", a);
            }
            req.send(body.to_string())
        }
        None => {
            let mut req = agent.get(&full);
            if let Some(a) = &auth {
                req = req.header("Authorization", a);
            }
            req.call()
        }
    };
    let mut response = result.map_err(|e| format!("couldn't reach {url}: {e}"))?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("reading the reply from {url}: {e}"))?;
    let value = serde_json::from_str(&text)
        .unwrap_or_else(|_| json!({ "error": "the reply wasn't JSON (is this a Pons device?)" }));
    Ok((status, value))
}

fn reply_error(url: &str, status: u16, body: &Value) -> String {
    let detail = body["error"].as_str().unwrap_or("no detail");
    format!("{url} answered {status}: {detail}")
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// This machine's name for others (hostname, cleaned up for a token name).
pub fn host_name() -> String {
    let name: String = DeviceInfo::detect()
        .hostname
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let name = name.trim_matches('-').to_owned();
    if name.is_empty() {
        "pons-host".into()
    } else {
        name
    }
}

/// This machine's ponsd URL for others: `url` if given, else what remote
/// access reports (the MagicDNS URL in Tailscale mode).
async fn own_url(url: Option<String>, what: &str) -> Result<String, String> {
    if let Some(url) = url {
        return devices::normalize_device_url(&url).map_err(err);
    }
    let status = crate::remote_access::status().await?;
    let url = status.url.ok_or_else(|| {
        format!(
            "{what}: this machine's ponsd isn't serving the tailnet yet. Run `pons daemon serve-remote --tailscale` (and make sure Tailscale is signed in), or pass --url"
        )
    })?;
    devices::normalize_device_url(&url).map_err(err)
}

// ---------------------------------------------------------------------------
// Host side: join codes and joins.

/// A join code to show the owner (as text and a QR code).
#[derive(Debug, Clone, Serialize)]
pub struct JoinCodeView {
    /// `pons://device?url=...&token=...&host=...`; works once.
    pub code: String,
    /// The host URL inside it.
    pub url: String,
    pub host: String,
    /// Unix seconds.
    pub expires_at: i64,
    /// What to run on the new machine.
    pub command: String,
}

/// Make a one-time join code for a new device (valid ten minutes).
pub async fn device_code(url: Option<String>) -> Result<JoinCodeView, String> {
    let url = own_url(url, "can't make a join code").await?;
    let (token, expires_at) = devices::create_join().map_err(err)?;
    let host = host_name();
    let code = JoinCode {
        url: url.clone(),
        token,
        host: host.clone(),
    }
    .encode();
    Ok(JoinCodeView {
        command: format!("pons device join '{code}'"),
        code,
        url,
        host,
        expires_at,
    })
}

/// What a joining device sends the host (`POST /v1/devices/join`, with the
/// join token as the bearer).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    /// The name it would like (the owner can rename it).
    pub name: String,
    /// Its ponsd URL on the tailnet.
    pub url: String,
    /// The token the host will use to call it (admin scope, runner purpose).
    pub token: String,
    pub info: DeviceInfo,
}

/// Accept a join on the host: use up the join token, check the device
/// answers with the token it sent, then save it.
pub fn accept_join(join_token: &str, request: JoinRequest) -> Result<Value, String> {
    devices::consume_join(join_token, devices::now()).map_err(err)?;
    let url = devices::normalize_device_url(&request.url).map_err(err)?;
    let name = if devices::validate_device_name(&request.name).is_ok() {
        request.name.clone()
    } else {
        "device".to_owned()
    };
    // The device must answer at the URL it gave, with the token it gave.
    let info = match call(
        &url,
        Some(&request.token),
        "/v1/device/info",
        None,
        PROBE_TIMEOUT,
    ) {
        Ok((200, body)) => serde_json::from_value::<DeviceInfo>(body["info"].clone())
            .unwrap_or_else(|_| request.info.clone()),
        Ok((status, body)) => {
            return Err(format!(
                "the device didn't accept its own token: {}",
                reply_error(&url, status, &body)
            ));
        }
        Err(e) => return Err(format!("the host can't reach the device: {e}")),
    };
    let device = devices::add_device(
        Device {
            id: String::new(),
            name,
            connection: Connection::Ponsd,
            url,
            ssh: None,
            shell: None,
            labels: Vec::new(),
            info,
            added_at: devices::now(),
        },
        Some(&request.token),
    )
    .map_err(err)?;
    mark_online(&device);
    Ok(json!({ "name": device.name, "host": host_name() }))
}

fn mark_online(device: &Device) {
    let mut state = devices::read_state();
    state.insert(
        device.id.clone(),
        DeviceState {
            online: true,
            checked_at: devices::now(),
            last_seen: Some(devices::now()),
            error: None,
        },
    );
    let _ = devices::write_state(&state);
}

/// Add an SSH machine: connect with the owner's ssh setup (BatchMode, no
/// prompts), detect what it is (sh or PowerShell, os, arch, cpus, memory,
/// tools) and save it. Nothing is saved if it can't be reached.
pub fn device_add_ssh(target: &str, name: Option<String>) -> Result<Device, String> {
    let target = target.trim();
    devices::validate_ssh_target(target).map_err(err)?;
    let (info, shell) = crate::devices_ssh::detect(target)?;
    let name = name.unwrap_or_else(|| {
        let base: String = info
            .hostname
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let base = base.trim_matches('-').to_owned();
        if base.is_empty() || devices::validate_device_name(&base).is_err() {
            "machine".to_owned()
        } else {
            base
        }
    });
    let device = devices::add_device(
        Device {
            id: String::new(),
            name,
            connection: Connection::Ssh,
            url: String::new(),
            ssh: Some(target.to_owned()),
            shell: Some(shell.as_str().to_owned()),
            labels: Vec::new(),
            info,
            added_at: devices::now(),
        },
        None,
    )
    .map_err(err)?;
    mark_online(&device);
    Ok(device)
}

// ---------------------------------------------------------------------------
// Device side: joining.

/// What `pons device join` did.
#[derive(Debug, Clone, Serialize)]
pub struct Joined {
    pub host: String,
    pub host_url: String,
    /// The name the host gave this device.
    pub name: String,
    /// This device's URL, as the host will call it.
    pub url: String,
}

/// Join a host as a device: make the token the host will use here (admin
/// scope, accepted only on the runner endpoints), send it with this
/// machine's URL and labels, and remember the host. Nothing is kept if the
/// host refuses.
pub async fn device_join(
    code: &str,
    name: Option<String>,
    url: Option<String>,
) -> Result<Joined, String> {
    let code = JoinCode::parse(code).map_err(err)?;
    let url = own_url(url, "can't join").await?;
    let info = DeviceInfo::detect();
    let name = name.unwrap_or_else(host_name);
    devices::validate_device_name(&name).map_err(err)?;
    let token_name = format!(
        "host-{}",
        if code.host.is_empty() {
            "pons".to_owned()
        } else {
            code.host
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' {
                        c
                    } else {
                        '-'
                    }
                })
                .take(50)
                .collect()
        }
    );
    let created = remote::create_token_with(&token_name, Scope::Admin, Some(PURPOSE_DEVICE_RUNNER))
        .map_err(err)?;
    let request = JoinRequest {
        name,
        url: url.clone(),
        token: created.token.clone(),
        info,
    };
    let host_url = code.url.clone();
    let join_token = code.token.clone();
    let body = serde_json::to_value(&request).map_err(err)?;
    let result = tokio::task::spawn_blocking(move || {
        call(
            &host_url,
            Some(&join_token),
            "/v1/devices/join",
            Some(&body),
            Duration::from_secs(30),
        )
    })
    .await
    .map_err(err)?;
    let reply = match result {
        Ok((200, body)) if body["error"].is_null() => body,
        Ok((status, body)) => {
            let _ = remote::revoke_token(&created.record.id);
            return Err(format!(
                "the host refused: {}",
                reply_error(&code.url, status, &body)
            ));
        }
        Err(e) => {
            let _ = remote::revoke_token(&created.record.id);
            return Err(e);
        }
    };
    let host = reply["host"].as_str().unwrap_or(&code.host).to_owned();
    devices::record_joined(JoinedHost {
        host: host.clone(),
        url: code.url.clone(),
        token_id: created.record.id.clone(),
        joined_at: devices::now(),
    })
    .map_err(err)?;
    Ok(Joined {
        host,
        host_url: code.url,
        name: reply["name"].as_str().unwrap_or("").to_owned(),
        url,
    })
}

// ---------------------------------------------------------------------------
// Host side: the list, health, editing.

/// A device as the list shows it: stored fields, all labels, health and
/// its latest run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceView {
    pub name: String,
    /// `ponsd` (paired over the tailnet) or `ssh`.
    pub connection: Connection,
    /// A ponsd device's URL (empty for SSH).
    pub url: String,
    /// An SSH machine's target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<String>,
    /// Automatic labels then the owner's.
    pub labels: Vec<String>,
    /// Just the owner's labels.
    pub owner_labels: Vec<String>,
    pub info: DeviceInfo,
    pub added_at: i64,
    pub online: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The newest check run on it (running or finished).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<DeviceRun>,
}

/// Everything the devices screens show.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceList {
    pub devices: Vec<DeviceView>,
    /// Routing rules, keyed by repo root.
    pub routes: std::collections::BTreeMap<String, Routes>,
    /// On a machine that joined a host: which hosts.
    pub joined: Vec<JoinedHost>,
    /// Recent runs on any device, newest first.
    pub runs: Vec<DeviceRun>,
}

/// Probe one device: `/v1/device/info` with its token (also refreshes its
/// labels).
fn probe(device: &Device) -> DeviceState {
    let now = devices::now();
    if device.connection == Connection::Ssh {
        return match crate::devices_ssh::ping(device.ssh.as_deref().unwrap_or_default()) {
            Ok(()) => DeviceState {
                online: true,
                checked_at: now,
                last_seen: Some(now),
                error: None,
            },
            Err(e) => DeviceState {
                online: false,
                checked_at: now,
                last_seen: None,
                error: Some(e),
            },
        };
    }
    let token = match devices::device_token(device) {
        Ok(t) => t,
        Err(e) => {
            return DeviceState {
                online: false,
                checked_at: now,
                last_seen: None,
                error: Some(e.to_string()),
            };
        }
    };
    match call(
        &device.url,
        Some(&token.0),
        "/v1/device/info",
        None,
        PROBE_TIMEOUT,
    ) {
        Ok((200, body)) => {
            if let Ok(info) = serde_json::from_value::<DeviceInfo>(body["info"].clone()) {
                let _ = devices::update_info(&device.id, &info);
            }
            DeviceState {
                online: true,
                checked_at: now,
                last_seen: Some(now),
                error: None,
            }
        }
        Ok((status, body)) => DeviceState {
            online: false,
            checked_at: now,
            last_seen: None,
            error: Some(reply_error(&device.url, status, &body)),
        },
        Err(e) => DeviceState {
            online: false,
            checked_at: now,
            last_seen: None,
            error: Some(e),
        },
    }
}

/// Poll every device (in parallel) and save the result. ponsd does this
/// every 30 seconds; lists probe themselves when the saved poll is stale.
pub fn poll_all() -> Result<std::collections::BTreeMap<String, DeviceState>, String> {
    let list = devices::devices().map_err(err)?;
    let old = devices::read_state();
    let handles: Vec<_> = list
        .into_iter()
        .map(|d| std::thread::spawn(move || (d.id.clone(), probe(&d))))
        .collect();
    let mut state = std::collections::BTreeMap::new();
    for h in handles {
        if let Ok((id, mut s)) = h.join() {
            if s.last_seen.is_none() {
                s.last_seen = old.get(&id).and_then(|o| o.last_seen);
            }
            state.insert(id, s);
        }
    }
    devices::write_state(&state).map_err(err)?;
    Ok(state)
}

fn fresh_state() -> std::collections::BTreeMap<String, DeviceState> {
    let state = devices::read_state();
    let list = devices::devices().unwrap_or_default();
    let now = devices::now();
    let stale = list.iter().any(|d| {
        state
            .get(&d.id)
            .is_none_or(|s| now - s.checked_at > STATE_FRESH_SECS)
    });
    if stale {
        poll_all().unwrap_or(state)
    } else {
        state
    }
}

/// The devices list. `probe` polls every device now instead of using the
/// last poll (when it's fresh).
pub fn device_list(probe_now: bool) -> Result<DeviceList, String> {
    let state = if probe_now {
        poll_all()?
    } else {
        fresh_state()
    };
    let runs = devices::runs();
    let devices = devices::devices()
        .map_err(err)?
        .into_iter()
        .map(|d| {
            let s = state.get(&d.id).cloned().unwrap_or_default();
            DeviceView {
                labels: d.all_labels(),
                owner_labels: d.labels.clone(),
                last_run: runs.iter().find(|r| r.device == d.name).cloned(),
                name: d.name,
                connection: d.connection,
                url: d.url,
                ssh: d.ssh,
                info: d.info,
                added_at: d.added_at,
                online: s.online,
                last_seen: s.last_seen,
                error: s.error,
            }
        })
        .collect();
    Ok(DeviceList {
        devices,
        routes: devices::all_routes().map_err(err)?,
        joined: devices::joined_hosts().map_err(err)?,
        runs,
    })
}

/// Forget a device; also asks it to revoke the host's token (best effort:
/// an offline device keeps a token nobody holds any more).
pub fn device_remove(name: &str) -> Result<Value, String> {
    let device = devices::device(name).map_err(err)?;
    let told = match devices::device_token(&device) {
        _ if device.connection == Connection::Ssh => false,
        Ok(token) => matches!(
            call(
                &device.url,
                Some(&token.0),
                "/v1/device/leave",
                Some(&json!({})),
                PROBE_TIMEOUT,
            ),
            Ok((200, _))
        ),
        Err(_) => false,
    };
    let removed = devices::remove_device(name).map_err(err)?;
    Ok(json!({ "removed": removed.name, "device_revoked_token": told }))
}

pub fn device_rename(name: &str, new_name: &str) -> Result<Device, String> {
    devices::rename_device(name, new_name).map_err(err)
}

pub fn device_label(name: &str, add: &[String], remove: &[String]) -> Result<Device, String> {
    // `shared` keeps a machine out of all the others (L117), so a run mustn't
    // be able to take it off.
    if pons_core::peers::is_shared(add) || pons_core::peers::is_shared(remove) {
        crate::chat::approvals::refuse_owner_only_in_runs("which machines are shared")?;
    }
    devices::label_device(name, add, remove).map_err(err)
}

/// A repo's routing rules; with `set`, replace the targets for `kind`
/// (`checks`); with `clear`, remove them.
pub fn device_route(
    repo: &Path,
    kind: &str,
    set: Option<Vec<String>>,
    clear: bool,
) -> Result<Value, String> {
    let root = pons_engine::find_root(repo).map_err(err)?;
    let routes = match (set, clear) {
        (_, true) => devices::set_routes(&root, kind, &[]).map_err(err)?,
        (Some(targets), false) => devices::set_routes(&root, kind, &targets).map_err(err)?,
        (None, false) => devices::routes(&root).map_err(err)?,
    };
    Ok(json!({ "repo": root, "routes": routes }))
}

// ---------------------------------------------------------------------------
// Host side: running checks on a device.

/// Where a repo's checks should run now.
pub struct RouteDecision {
    pub device: Option<Device>,
    /// Why (absent when the repo has no rule).
    pub why: Option<String>,
}

/// Apply the repo's checks rule, probing only the devices it names.
pub fn route_checks(root: &Path) -> RouteDecision {
    let routes = devices::routes(root).unwrap_or_default();
    if routes.checks.is_empty() {
        return RouteDecision {
            device: None,
            why: None,
        };
    }
    let list = devices::devices().unwrap_or_default();
    let state = devices::read_state();
    let now = devices::now();
    let probed: Mutex<HashMap<String, bool>> = Mutex::new(HashMap::new());
    let online = |d: &Device| {
        if let Some(&known) = probed.lock().expect("probe cache").get(&d.id) {
            return known;
        }
        // A recent poll that saw it online is enough; anything else, ask.
        let up = match state.get(&d.id) {
            Some(s) if s.online && now - s.checked_at <= 30 => true,
            _ => probe(d).online,
        };
        probed.lock().expect("probe cache").insert(d.id.clone(), up);
        up
    };
    let (device, why) = devices::select(&routes.checks, &list, &online);
    RouteDecision {
        device: device.cloned(),
        why: Some(why),
    }
}

/// What the runner on a device reports for one check.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceCheckResult {
    pub name: String,
    pub status: CheckStatus,
    pub summary: String,
    pub output: String,
    pub duration_ms: u64,
}

/// What the host asks a device to run (`POST /v1/device/run`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRequest {
    /// The host's key for the repo (see `pons_core::devices::repo_key`).
    pub repo_key: String,
    /// The exact commit, already pushed into the device's scratch repo.
    pub commit_id: String,
    pub lane: String,
    pub change_id: String,
    pub intent: String,
    /// Command checks only.
    pub checks: Vec<CheckSpec>,
}

/// A device's job, as polled (`GET /v1/device/jobs/<id>?since=N`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobView {
    pub id: String,
    /// `running` or `done`.
    pub state: String,
    /// Log bytes from `since` on (at most 256 KB per poll).
    pub log: String,
    /// The offset to ask from next.
    pub next: u64,
    #[serde(default)]
    pub results: Vec<DeviceCheckResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Whether the device ran the checks in its sandbox (its own setting;
    /// older devices don't say).
    #[serde(default)]
    pub sandboxed: bool,
}

/// Something that wants a remote run's log as it comes.
pub type LogSink = Arc<dyn Fn(&str) + Send + Sync>;

/// `git push` the commit into the device's scratch repo for this host repo.
/// The token goes to git as a header scoped to the device's URL, through
/// `GIT_CONFIG_*` variables: never in a command line, `.git/config` or log.
fn push_commit(
    device: &Device,
    token: &str,
    root: &Path,
    key: &str,
    commit: &str,
) -> Result<(), String> {
    let url = format!("{}/v1/device/git/{key}", device.url);
    let out = pons_platform::git::command()
        .args([
            "push",
            "--quiet",
            "--force",
            "--no-verify",
            &url,
            &format!("{commit}:refs/pons/check"),
        ])
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("http.{}/.extraHeader", device.url),
        )
        .env(
            "GIT_CONFIG_VALUE_0",
            format!("Authorization: Bearer {token}"),
        )
        .output()
        .map_err(|e| format!("running git push: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "sending the change to {} failed: {}",
            device.name,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Why a remote run didn't produce results.
pub enum RemoteFailure {
    /// Nothing ran on the device; running locally instead is safe.
    NotStarted(String),
    /// The device started and then went away.
    Lost(String),
}

/// Run the plan's command checks on a device and turn what it reports into
/// the lane's check results (tester `device:<name>`): over its ponsd (push
/// the commit, start a job, poll it) or over ssh (bundle the commit, run
/// each check). Log text goes to `on_log` as it arrives. Also says whether
/// the device ran them in a sandbox: over ssh, never.
pub fn run_on_device(
    device: &Device,
    plan: &CheckPlan,
    checks: &[CheckSpec],
    on_log: Option<&LogSink>,
) -> Result<(Vec<CheckResult>, bool), RemoteFailure> {
    let key = devices::repo_key(&host_name(), &plan.root);
    let mut run = DeviceRun {
        id: devices::new_id(),
        device: device.name.clone(),
        repo: plan.root.to_string_lossy().into_owned(),
        lane: plan.lane.clone(),
        commit_id: plan.commit_id.clone(),
        state: "running".into(),
        summary: format!("{} check(s)", checks.len()),
        started_at: devices::now(),
        finished_at: None,
    };
    let _ = devices::record_run(&run);
    let outcome = match device.connection {
        Connection::Ponsd => ponsd_job(device, plan, checks, on_log, &key),
        Connection::Ssh => ssh_job(device, plan, checks, on_log, &key),
    };
    let (reported, error, sandboxed) = match outcome {
        Ok(r) => r,
        Err(failure) => {
            run.state = "error".into();
            run.summary = match &failure {
                RemoteFailure::NotStarted(e) => format!("didn't start: {e}"),
                RemoteFailure::Lost(e) => e.clone(),
            };
            run.finished_at = Some(devices::now());
            let _ = devices::record_run(&run);
            return Err(failure);
        }
    };
    let now = devices::now();
    let tester = format!("device:{}", device.name);
    let results: Vec<CheckResult> = checks
        .iter()
        .map(|spec| {
            let r = reported.iter().find(|r| r.name == spec.name);
            CheckResult {
                lane: plan.lane.clone(),
                change_id: plan.change_id.clone(),
                commit_id: plan.commit_id.clone(),
                tree_id: plan.tree_id.clone(),
                parent_id: plan.parent_id.clone(),
                name: spec.name.clone(),
                kind: spec.kind().to_owned(),
                status: r.map(|r| r.status).unwrap_or(CheckStatus::Error),
                summary: match r {
                    Some(r) => format!("{} on {}", r.summary, device.name),
                    None => error
                        .clone()
                        .unwrap_or_else(|| format!("{} didn't run it", device.name)),
                },
                output: r.map(|r| r.output.clone()).unwrap_or_default(),
                tester: tester.clone(),
                duration_ms: r.map(|r| r.duration_ms).unwrap_or(0),
                created_at: now,
            }
        })
        .collect();
    run.state = if results.iter().all(|r| r.status == CheckStatus::Pass) {
        "pass".into()
    } else if results.iter().any(|r| r.status == CheckStatus::Fail) {
        "fail".into()
    } else {
        "error".into()
    };
    run.summary = results
        .iter()
        .map(|r| format!("{} {}", r.name, r.status.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    run.finished_at = Some(now);
    let _ = devices::record_run(&run);
    Ok((results, sandboxed))
}

/// What a device reported, an error from it, and whether it was sandboxed.
type JobOutcome = Result<(Vec<DeviceCheckResult>, Option<String>, bool), RemoteFailure>;

fn ssh_job(
    device: &Device,
    plan: &CheckPlan,
    checks: &[CheckSpec],
    on_log: Option<&LogSink>,
    key: &str,
) -> JobOutcome {
    crate::devices_ssh::ship(device, &plan.root, key, &plan.commit_id)
        .map_err(RemoteFailure::NotStarted)?;
    let env = crate::devices_ssh::RunEnv {
        lane: &plan.lane,
        change_id: &plan.change_id,
        intent: &plan.intent,
    };
    match crate::devices_ssh::run_checks(device, key, &plan.commit_id, checks, &env, on_log) {
        Ok(results) => Ok((results, None, false)),
        Err(e) => Ok((Vec::new(), Some(e), false)),
    }
}

fn ponsd_job(
    device: &Device,
    plan: &CheckPlan,
    checks: &[CheckSpec],
    on_log: Option<&LogSink>,
    key: &str,
) -> JobOutcome {
    let token =
        devices::device_token(device).map_err(|e| RemoteFailure::NotStarted(e.to_string()))?;
    push_commit(device, &token.0, &plan.root, key, &plan.commit_id)
        .map_err(RemoteFailure::NotStarted)?;
    let request = RunRequest {
        repo_key: key.to_owned(),
        commit_id: plan.commit_id.clone(),
        lane: plan.lane.clone(),
        change_id: plan.change_id.clone(),
        intent: plan.intent.clone(),
        checks: checks.to_vec(),
    };
    let body = serde_json::to_value(&request).expect("run request serializes");
    let job = match call(
        &device.url,
        Some(&token.0),
        "/v1/device/run",
        Some(&body),
        Duration::from_secs(30),
    ) {
        Ok((200, body)) => match body["job"].as_str() {
            Some(job) => job.to_owned(),
            None => {
                return Err(RemoteFailure::NotStarted(
                    body["error"].as_str().unwrap_or("no job id").to_owned(),
                ));
            }
        },
        Ok((status, body)) => {
            return Err(RemoteFailure::NotStarted(reply_error(
                &device.url,
                status,
                &body,
            )));
        }
        Err(e) => return Err(RemoteFailure::NotStarted(e)),
    };
    let budget: Duration =
        checks.iter().map(CheckSpec::timeout).sum::<Duration>() + Duration::from_secs(300);
    let deadline = Instant::now() + budget;
    let mut since = 0u64;
    let mut failing_since: Option<Instant> = None;
    loop {
        if Instant::now() > deadline {
            return Err(RemoteFailure::Lost(format!(
                "{} didn't finish within {}s",
                device.name,
                budget.as_secs()
            )));
        }
        match call(
            &device.url,
            Some(&token.0),
            &format!("/v1/device/jobs/{job}?since={since}"),
            None,
            Duration::from_secs(30),
        ) {
            Ok((200, body)) => {
                failing_since = None;
                let view = serde_json::from_value::<JobView>(body).map_err(|e| {
                    RemoteFailure::Lost(format!("bad reply from {}: {e}", device.name))
                })?;
                if !view.log.is_empty()
                    && let Some(sink) = on_log
                {
                    sink(&view.log);
                }
                since = view.next;
                if view.state == "done" {
                    return Ok((view.results, view.error, view.sandboxed));
                }
            }
            Ok((status, body)) => {
                return Err(RemoteFailure::Lost(reply_error(&device.url, status, &body)));
            }
            Err(e) => {
                // Ride out a short network blip.
                let first = *failing_since.get_or_insert_with(Instant::now);
                if first.elapsed() > Duration::from_secs(60) {
                    return Err(RemoteFailure::Lost(format!(
                        "lost contact with {}: {e}",
                        device.name
                    )));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

/// One finished check run with where it ran: the hook for posting results
/// elsewhere (GitHub check runs, #135). ponsd emits it on `/v1/events` as
/// `{"type": "check", "run": ...}` whenever results are recorded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CheckRun {
    pub repo: PathBuf,
    pub lane: String,
    pub change_id: String,
    pub commit_id: String,
    pub tree_id: String,
    pub parent_id: String,
    /// The device the command checks ran on; `None`: this machine.
    pub device: Option<String>,
    pub passed: bool,
    pub results: Vec<CheckResult>,
}

impl CheckRun {
    pub fn new(plan: &CheckPlan, results: &[CheckResult], device: Option<String>) -> CheckRun {
        CheckRun {
            repo: plan.root.clone(),
            lane: plan.lane.clone(),
            change_id: plan.change_id.clone(),
            commit_id: plan.commit_id.clone(),
            tree_id: plan.tree_id.clone(),
            parent_id: plan.parent_id.clone(),
            device,
            passed: !results.is_empty() && results.iter().all(|r| r.status == CheckStatus::Pass),
            results: results.to_vec(),
        }
    }
}

// ---------------------------------------------------------------------------
// Device side: the runner.

/// `GET /v1/device/info`.
pub fn runner_info() -> Value {
    json!({ "info": DeviceInfo::detect() })
}

/// The scratch repo for a host repo, created on first use: a plain git repo
/// with no remotes (the runner never fetches; the host pushes into it).
pub fn runner_repo(repo_key: &str) -> Result<PathBuf, String> {
    if !devices::valid_repo_key(repo_key) {
        return Err(format!("bad repo key {repo_key:?}"));
    }
    let checkout = devices::work_dir(repo_key).join("checkout");
    if !checkout.join(".git").exists() {
        std::fs::create_dir_all(&checkout)
            .map_err(|e| format!("creating {}: {e}", checkout.display()))?;
        git(&checkout, &["init", "--quiet"])?;
        // Pushes land in refs/pons/*; let them update a checked-out repo.
        git(
            &checkout,
            &["config", "receive.denyCurrentBranch", "ignore"],
        )?;
        git(&checkout, &["config", "gc.auto", "0"])?;
    }
    Ok(checkout)
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = pons_platform::git::command()
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("running git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

struct Job {
    log: PathBuf,
    done: bool,
    results: Vec<DeviceCheckResult>,
    error: Option<String>,
    finished: Option<Instant>,
    sandboxed: bool,
}

fn jobs() -> &'static Mutex<HashMap<String, Job>> {
    static JOBS: OnceLock<Mutex<HashMap<String, Job>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// One lock per repo key: a repo's checkout runs one job at a time.
fn repo_lock(key: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .expect("repo locks")
        .entry(key.to_owned())
        .or_default()
        .clone()
}

fn is_hex_id(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Start a job (`POST /v1/device/run`): checks the request, then runs it on
/// a thread. Only commits already in the scratch repo (pushed by the host)
/// can run.
pub fn runner_start(request: RunRequest) -> Result<String, String> {
    let checkout = runner_repo(&request.repo_key)?;
    if !is_hex_id(&request.commit_id) {
        return Err("commit_id must be a full commit id".into());
    }
    if request.checks.is_empty() {
        return Err("no checks to run".into());
    }
    if let Some(spec) = request.checks.iter().find(|c| c.run.is_none()) {
        return Err(format!(
            "check {:?} isn't a command check; devices run only command checks",
            spec.name
        ));
    }
    git(
        &checkout,
        &[
            "cat-file",
            "-e",
            &format!("{}^{{commit}}", request.commit_id),
        ],
    )
    .map_err(|_| {
        "that commit isn't in this device's scratch repo; the host pushes it before running"
            .to_owned()
    })?;
    // Drop finished jobs past their keep time.
    {
        let mut all = jobs().lock().expect("jobs");
        all.retain(|_, j| {
            let keep = j.finished.is_none_or(|f| f.elapsed() < JOB_KEEP);
            if !keep {
                let _ = std::fs::remove_file(&j.log);
            }
            keep
        });
    }
    let id = devices::new_id();
    let work = devices::work_dir(&request.repo_key);
    let log_dir = work.join("jobs");
    std::fs::create_dir_all(&log_dir)
        .map_err(|e| format!("creating {}: {e}", log_dir.display()))?;
    let log = log_dir.join(format!("{id}.log"));
    pons_platform::private::create(&log).map_err(|e| format!("creating {}: {e}", log.display()))?;
    jobs().lock().expect("jobs").insert(
        id.clone(),
        Job {
            log: log.clone(),
            done: false,
            results: Vec::new(),
            error: None,
            finished: None,
            sandboxed: false,
        },
    );
    let job_id = id.clone();
    std::thread::spawn(move || {
        let outcome = run_job(&checkout, &work, &log, &request);
        let mut all = jobs().lock().expect("jobs");
        if let Some(job) = all.get_mut(&job_id) {
            match outcome {
                Ok((results, sandboxed)) => {
                    job.results = results;
                    job.sandboxed = sandboxed;
                }
                Err(e) => job.error = Some(e),
            }
            job.done = true;
            job.finished = Some(Instant::now());
        }
    });
    Ok(id)
}

fn append(log: &Path, text: &str) {
    use std::io::Write;
    if let Ok(mut f) = pons_platform::private::append(log) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// Run a host's checks in the checkout. Also says whether they ran in the
/// sandbox (this machine's setting).
fn run_job(
    checkout: &Path,
    work: &Path,
    log: &Path,
    request: &RunRequest,
) -> Result<(Vec<DeviceCheckResult>, bool), String> {
    let lock = repo_lock(&request.repo_key);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    let short = &request.commit_id[..12.min(request.commit_id.len())];
    append(log, &format!("pons: checking out {short}\n"));
    // Same checkout every run, so ignored build output (target/,
    // node_modules/) stays as a cache; untracked files from the last run go.
    git(
        checkout,
        &[
            "checkout",
            "--quiet",
            "--force",
            "--detach",
            &request.commit_id,
        ],
    )?;
    git(checkout, &["clean", "-ffdq"])?;
    let cache = work.join("cache");
    let _ = std::fs::create_dir_all(&cache);
    // A host's checks run its code: in the sandbox, when agents' runs are
    // here. They can change the checkout and the cache.
    let sandbox = crate::sandbox::for_checks(checkout, &cache)?;
    if sandbox.is_some() {
        append(log, "pons: in the sandbox\n");
    }
    let mut results = Vec::new();
    for spec in &request.checks {
        append(log, &format!("\npons: ── {} ──\n", spec.name));
        let env = vec![
            ("PONS_CHECK".to_owned(), spec.name.clone()),
            ("PONS_LANE".to_owned(), request.lane.clone()),
            ("PONS_CHANGE".to_owned(), request.change_id.clone()),
            ("PONS_INTENT".to_owned(), request.intent.clone()),
            ("PONS_DEVICE".to_owned(), "1".to_owned()),
            (
                "PONS_DEVICE_CACHE".to_owned(),
                cache.to_string_lossy().into_owned(),
            ),
        ];
        let started = Instant::now();
        let (status, summary, output) =
            pons_engine::run_command_check(checkout, spec, &env, log, sandbox.as_ref());
        append(
            log,
            &format!("pons: {} {} ({summary})\n", spec.name, status.as_str()),
        );
        results.push(DeviceCheckResult {
            name: spec.name.clone(),
            status,
            summary,
            output,
            duration_ms: started.elapsed().as_millis() as u64,
        });
    }
    Ok((results, sandbox.is_some()))
}

/// Poll a job (`GET /v1/device/jobs/<id>?since=N`).
pub fn runner_poll(id: &str, since: u64) -> Result<JobView, String> {
    let all = jobs().lock().expect("jobs");
    let job = all.get(id).ok_or_else(|| format!("no job {id:?}"))?;
    let bytes = std::fs::read(&job.log).unwrap_or_default();
    let start = (since as usize).min(bytes.len());
    let end = (start + POLL_CHUNK as usize).min(bytes.len());
    // Only report "done" once the whole log was handed out.
    let done = job.done && end == bytes.len();
    Ok(JobView {
        id: id.to_owned(),
        state: if done { "done" } else { "running" }.into(),
        log: String::from_utf8_lossy(&bytes[start..end]).into_owned(),
        next: end as u64,
        results: if done {
            job.results.clone()
        } else {
            Vec::new()
        },
        error: if done { job.error.clone() } else { None },
        sandboxed: done && job.sandboxed,
    })
}

/// The host removed this device (`POST /v1/device/leave`): revoke the token
/// it called with and forget the host.
pub fn runner_leave(token_id: &str) -> Result<Value, String> {
    let revoked = remote::revoke_token(token_id).map_err(err)?;
    let _ = devices::forget_joined(token_id);
    Ok(json!({ "revoked": revoked.id }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_ids() {
        assert!(is_hex_id(&"a".repeat(40)));
        assert!(!is_hex_id("HEAD"));
        assert!(!is_hex_id(&"g".repeat(40)));
    }
}
