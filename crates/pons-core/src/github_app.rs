//! The Pons GitHub App (#135): one-click creation, installation tokens,
//! check runs and webhook events.
//!
//! **Creation** uses GitHub's app manifest flow: Pons serves a tiny page on
//! a short-lived loopback listener that POSTs a prefilled manifest to
//! `https://github.com/settings/apps/new` (or an organization's), GitHub
//! redirects back to the listener with a one-time `code`, and Pons trades it
//! at `POST /app-manifests/{code}/conversions` for the app's id, slug,
//! private key, webhook secret and client secret.
//!
//! **Storage.** The non-secret fields (id, slug, name, owner, client id,
//! host, trusted senders) live in `~/.pons/github-app.toml`. The private
//! key, webhook secret and client secret go to the OS keychain through the
//! secrets broker's backend under `pons-github-app.*` (outside the broker's
//! metadata, so they can't be listed, granted or injected), never to a file,
//! a log or a reply. Nothing in this module returns them to a caller.
//!
//! **Tokens.** For a repo whose GitHub remote is covered by an installation,
//! [`installation_token`] mints a short-lived installation token scoped to
//! that one repo (cached until five minutes before it expires), which
//! [`crate::accounts::Credentials`] then uses instead of the personal token.
//!
//! **Trust.** The repo may be public, so anyone can open issues, comment or
//! press "Re-run" on GitHub. Events are verified (`X-Hub-Signature-256`)
//! first, then their `sender` is compared with the owner stored at setup
//! (and an owner-managed allowlist, empty by default). Only trusted senders
//! can cause code to run (a check re-run); anyone else's events are at most
//! synced as data. See [`classify_event`].

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::accounts::{DEFAULT_HOST, Http, HttpReply, remote_repo};
use crate::broker::Backend;

/// What the app asks for. Contents (push over HTTPS), issues (sync and
/// comments), pull requests (PR mode), checks (posting Pons results),
/// metadata (required) and actions (reading CI).
pub const PERMISSIONS: &[(&str, &str)] = &[
    ("contents", "write"),
    ("issues", "write"),
    ("pull_requests", "write"),
    ("checks", "write"),
    ("metadata", "read"),
    ("actions", "read"),
];
/// The webhook events the app subscribes to.
pub const EVENTS: &[&str] = &[
    "issues",
    "issue_comment",
    "pull_request",
    "check_run",
    "check_suite",
    "push",
];
/// The route on ponsd's remote listener that receives webhooks.
pub const WEBHOOK_PATH: &str = "/v1/github/webhook";
/// A webhook URL that goes nowhere, for apps made before Pons is reachable
/// from the internet (deliveries fail harmlessly until it's set).
pub const PLACEHOLDER_WEBHOOK_URL: &str = "https://pons.invalid/v1/github/webhook";
/// Default seconds between issue-sync polls when webhooks aren't arriving.
pub const DEFAULT_POLL_SECS: u64 = 300;
/// How long an installation lookup (repo → installation) is reused.
const LOOKUP_TTL: Duration = Duration::from_secs(5 * 60);
/// Renew an installation token when less than this is left.
const TOKEN_MARGIN: i64 = 5 * 60;
/// How long the loopback listener for app creation waits.
const SETUP_TTL: Duration = Duration::from_secs(15 * 60);
/// Max bytes of a check's output put in a check run's text.
const CHECK_TEXT_LIMIT: usize = 60 * 1024;

// ---------- config ----------

/// Someone whose events may run code (re-run checks), by GitHub user id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedSender {
    pub id: u64,
    pub login: String,
}

/// The app as Pons knows it (never its secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    pub id: u64,
    pub slug: String,
    pub name: String,
    #[serde(default = "default_host")]
    pub host: String,
    /// The account that owns the app (the person, or the organization).
    pub owner_login: String,
    pub owner_id: u64,
    /// "User" or "Organization".
    #[serde(default = "user_type")]
    pub owner_type: String,
    #[serde(default)]
    pub html_url: String,
    /// The OAuth client id (public; the client secret is in the keychain).
    #[serde(default)]
    pub client_id: String,
    /// Where GitHub delivers webhooks (`None`: the placeholder; Pons polls).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    /// Owner-managed allowlist of other senders whose events may run code.
    /// Empty by default. For an organization-owned app this is how the
    /// owner's own user account gets trusted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted: Vec<TrustedSender>,
    /// Seconds between issue-sync polls when webhooks aren't arriving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_secs: Option<u64>,
    /// Unix seconds.
    #[serde(default)]
    pub created_at: i64,
}

fn default_host() -> String {
    DEFAULT_HOST.to_owned()
}

fn user_type() -> String {
    "User".to_owned()
}

impl AppConfig {
    /// Whether `sender_id` (an event's `sender.id`) may cause code to run:
    /// the owning user, or someone on the allowlist. An organization's own
    /// id never sends events, so an org-owned app trusts only the list.
    pub fn trusts(&self, sender_id: u64) -> bool {
        (self.owner_type == "User" && sender_id == self.owner_id)
            || self.trusted.iter().any(|t| t.id == sender_id)
    }

    /// `https://github.com/apps/<slug>/installations/new`.
    pub fn install_url(&self) -> String {
        format!("https://{}/apps/{}/installations/new", self.host, self.slug)
    }

    /// The app's settings page on GitHub (where it's deleted for good).
    pub fn settings_url(&self) -> String {
        if self.owner_type == "Organization" {
            format!(
                "https://{}/organizations/{}/settings/apps/{}",
                self.host, self.owner_login, self.slug
            )
        } else {
            format!("https://{}/settings/apps/{}", self.host, self.slug)
        }
    }

    pub fn poll_interval(&self) -> Duration {
        Duration::from_secs(self.poll_secs.unwrap_or(DEFAULT_POLL_SECS).max(30))
    }
}

/// `~/.pons/github-app.toml` (or under `$PONS_HOME`).
pub fn path() -> PathBuf {
    crate::registry::pons_home().join("github-app.toml")
}

/// The configured app, if any.
pub fn load() -> Result<Option<AppConfig>, String> {
    let path = path();
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text)
            .map(Some)
            .map_err(|e| format!("parsing {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

/// The configured app, or an error saying how to make one.
pub fn require() -> Result<AppConfig, String> {
    load()?.ok_or_else(|| {
        "no Pons GitHub App yet: create one in Settings › GitHub App, or run `pons github-app create`"
            .to_owned()
    })
}

pub fn save(app: &AppConfig) -> Result<(), String> {
    let path = path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    let text = toml::to_string_pretty(app).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("toml.{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("writing {}: {e}", path.display()))?;
    clear_caches();
    Ok(())
}

/// Forget the app: delete the config and its keychain items. The app itself
/// stays on GitHub until deleted there ([`AppConfig::settings_url`]).
pub fn remove() -> Result<bool, String> {
    let had = load()?.is_some();
    let backend = Backend::from_env()?;
    for secret in Secret::ALL {
        delete_secret(&backend, secret)?;
    }
    let _ = std::fs::remove_file(activity_path());
    match std::fs::remove_file(path()) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("removing {}: {e}", path().display())),
    }
    clear_caches();
    Ok(had)
}

// ---------- secrets ----------

/// The app's secrets, kept only in the keychain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Secret {
    PrivateKey,
    WebhookSecret,
    ClientSecret,
}

impl Secret {
    const ALL: [Secret; 3] = [
        Secret::PrivateKey,
        Secret::WebhookSecret,
        Secret::ClientSecret,
    ];

    fn keychain_name(self) -> &'static str {
        match self {
            Secret::PrivateKey => "pons-github-app.private-key",
            Secret::WebhookSecret => "pons-github-app.webhook-secret",
            Secret::ClientSecret => "pons-github-app.client-secret",
        }
    }
}

/// Keychain items are written through `security -i`, one line each, so a
/// long value (the private key) is split into parts of this many bytes.
const CHUNK: usize = 1000;

fn store_secret(backend: &Backend, secret: Secret, value: &str) -> Result<(), String> {
    delete_secret(backend, secret)?;
    let name = secret.keychain_name();
    if value.len() <= CHUNK {
        return backend.store(name, value);
    }
    // Only ASCII values are split (a PEM key is), so parts stay UTF-8.
    if !value.is_ascii() {
        return Err(format!("{name} is too long for the keychain"));
    }
    let parts: Vec<&str> = (0..value.len())
        .step_by(CHUNK)
        .map(|i| &value[i..(i + CHUNK).min(value.len())])
        .collect();
    for (i, part) in parts.iter().enumerate() {
        backend.store(&format!("{name}.{i}"), part)?;
    }
    backend.store(name, &format!("pons-parts:{}", parts.len()))
}

fn fetch_secret(backend: &Backend, secret: Secret) -> Result<Option<String>, String> {
    let name = secret.keychain_name();
    let Some(value) = backend.fetch(name)? else {
        return Ok(None);
    };
    let Some(n) = value.strip_prefix("pons-parts:") else {
        return Ok(Some(value));
    };
    let n: usize = n
        .trim()
        .parse()
        .map_err(|_| format!("{name} in the keychain is damaged"))?;
    let mut out = String::new();
    for i in 0..n {
        out.push_str(
            &backend
                .fetch(&format!("{name}.{i}"))?
                .ok_or_else(|| format!("{name} in the keychain is missing part {i}"))?,
        );
    }
    Ok(Some(out))
}

fn delete_secret(backend: &Backend, secret: Secret) -> Result<(), String> {
    let name = secret.keychain_name();
    if let Some(value) = backend.fetch(name)?
        && let Some(n) = value.strip_prefix("pons-parts:")
    {
        for i in 0..n.trim().parse::<usize>().unwrap_or(0) {
            backend.delete(&format!("{name}.{i}"))?;
        }
    }
    backend.delete(name)
}

fn has_secret(secret: Secret) -> bool {
    Backend::from_env()
        .and_then(|b| b.fetch(secret.keychain_name()))
        .map(|v| v.is_some_and(|v| !v.is_empty()))
        .unwrap_or(false)
}

fn private_key() -> Result<String, String> {
    fetch_secret(&Backend::from_env()?, Secret::PrivateKey)?.ok_or_else(|| {
        "the GitHub App's private key isn't in the keychain; remove the app in Pons and create it again".to_owned()
    })
}

/// The webhook secret, cached for the process (ponsd checks every
/// delivery). `None` when there is none.
pub fn webhook_secret() -> Result<Option<String>, String> {
    static CACHE: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().map_err(|e| e.to_string())?;
    if let Some((at, value)) = cache.as_ref()
        && at.elapsed() < LOOKUP_TTL
    {
        return Ok(value.clone());
    }
    let value =
        fetch_secret(&Backend::from_env()?, Secret::WebhookSecret)?.filter(|s| !s.is_empty());
    *cache = Some((Instant::now(), value.clone()));
    Ok(value)
}

// ---------- status ----------

/// Which secrets are present (never their values).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SecretsPresent {
    pub private_key: bool,
    pub webhook_secret: bool,
    pub client_secret: bool,
}

/// Recent activity, kept in `~/.pons/github-app-state.json` so every
/// process (ponsd, the CLI, the app) sees it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Activity {
    /// The last check runs posted (or the error).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check_post: Option<ActivityEntry>,
    /// The last verified webhook delivery and what Pons did with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_webhook: Option<ActivityEntry>,
    /// The last issue-sync poll (when webhooks aren't arriving).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_poll: Option<ActivityEntry>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ActivityEntry {
    /// Unix seconds.
    pub at: i64,
    pub ok: bool,
    pub detail: String,
}

fn activity_path() -> PathBuf {
    crate::registry::pons_home().join("github-app-state.json")
}

pub fn activity() -> Activity {
    std::fs::read_to_string(activity_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn update_activity(f: impl FnOnce(&mut Activity)) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock();
    let mut a = activity();
    f(&mut a);
    let path = activity_path();
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    if let Ok(text) = serde_json::to_string_pretty(&a)
        && std::fs::write(&tmp, text).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn entry(ok: bool, detail: String) -> ActivityEntry {
    ActivityEntry {
        at: now(),
        ok,
        detail,
    }
}

/// Remember how posting check runs for `commit` went.
pub fn record_check_post(root: &Path, commit: &str, result: Result<usize, String>) {
    let repo = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let short = &commit[..commit.len().min(8)];
    let e = match result {
        Ok(n) => entry(
            true,
            format!("{repo} {short}: {} posted", plural(n, "check run")),
        ),
        Err(err) => entry(false, format!("{repo} {short}: {err}")),
    };
    update_activity(|a| a.last_check_post = Some(e));
}

/// Remember a verified webhook delivery.
pub fn record_webhook(event: &str, action: &EventAction) {
    let detail = match action {
        EventAction::IssueSync { repo } => format!("{event}: synced issues of {repo}"),
        EventAction::RerunCheck { repo, lane, .. } => {
            format!("{event}: re-running checks of lane {lane} in {repo}")
        }
        EventAction::Ignore { reason } => format!("{event}: ignored ({reason})"),
    };
    update_activity(|a| a.last_webhook = Some(entry(true, detail)));
}

/// Remember an issue-sync poll.
pub fn record_poll(ok: bool, detail: String) {
    update_activity(|a| a.last_poll = Some(entry(ok, detail)));
}

/// Whether a verified webhook arrived in the last `within`.
pub fn webhooks_recent(within: Duration) -> bool {
    activity()
        .last_webhook
        .is_some_and(|e| now() - e.at < within.as_secs() as i64)
}

/// What `pons github-app status` shows. No secrets.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppStatus {
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<AppConfig>,
    pub secrets: SecretsPresent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_url: Option<String>,
    /// Whether some sender's events can run code (re-run checks): false for
    /// an organization-owned app with an empty allowlist.
    pub trusted_sender: bool,
    /// Webhooks are on (a real URL is set) or Pons polls.
    pub events: String,
    #[serde(default)]
    pub activity: Activity,
}

pub fn status() -> Result<AppStatus, String> {
    let app = load()?;
    let secrets = if app.is_some() {
        SecretsPresent {
            private_key: has_secret(Secret::PrivateKey),
            webhook_secret: has_secret(Secret::WebhookSecret),
            client_secret: has_secret(Secret::ClientSecret),
        }
    } else {
        SecretsPresent::default()
    };
    Ok(AppStatus {
        configured: app.is_some(),
        install_url: app.as_ref().map(AppConfig::install_url),
        settings_url: app.as_ref().map(AppConfig::settings_url),
        trusted_sender: app
            .as_ref()
            .is_some_and(|a| a.owner_type == "User" || !a.trusted.is_empty()),
        events: match app.as_ref().and_then(|a| a.webhook_url.as_deref()) {
            Some(_) => "webhook".into(),
            None => "poll".into(),
        },
        activity: if app.is_some() {
            activity()
        } else {
            Activity::default()
        },
        app,
        secrets,
    })
}

// ---------- the manifest flow ----------

/// The manifest GitHub's "new app" page takes.
pub fn manifest(name: &str, redirect_url: &str, webhook_url: Option<&str>) -> Value {
    let permissions: serde_json::Map<String, Value> = PERMISSIONS
        .iter()
        .map(|(k, v)| ((*k).to_owned(), Value::from(*v)))
        .collect();
    json!({
        "name": name,
        "url": "https://github.com/sw-aron/Pons",
        "description": "Pons: source control for agents. Syncs issues, opens pull requests, pushes landings and posts Pons check results.",
        "public": false,
        "redirect_url": redirect_url,
        "hook_attributes": {
            "url": webhook_url.unwrap_or(PLACEHOLDER_WEBHOOK_URL),
            "active": true,
        },
        "default_permissions": permissions,
        "default_events": EVENTS,
    })
}

/// Where the manifest is POSTed: the person's apps, or an organization's.
pub fn creation_url(host: &str, org: Option<&str>, state: &str) -> String {
    match org {
        Some(org) => format!("https://{host}/organizations/{org}/settings/apps/new?state={state}"),
        None => format!("https://{host}/settings/apps/new?state={state}"),
    }
}

/// The page the loopback listener serves: posts the manifest to GitHub as
/// soon as it loads (GitHub only takes the manifest as a form POST).
pub fn manifest_page(action: &str, manifest: &Value) -> String {
    let value = html_escape(&manifest.to_string());
    let action = html_escape(action);
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Create the Pons GitHub App</title>
<style>body{{font:15px -apple-system,system-ui,sans-serif;margin:15vh auto;max-width:28rem;color:#222}}button{{font:inherit;padding:.5rem 1rem}}</style></head>
<body><p>Opening GitHub to create the Pons GitHub App…</p>
<form id="f" method="post" action="{action}"><input type="hidden" name="manifest" value="{value}"><button type="submit">Continue to GitHub</button></form>
<script>document.getElementById("f").submit()</script></body></html>"#
    )
}

fn done_page(title: &str, body: &str) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>{t}</title>
<style>body{{font:15px -apple-system,system-ui,sans-serif;margin:15vh auto;max-width:28rem;color:#222}}</style></head>
<body><h2>{t}</h2><p>{b}</p></body></html>"#,
        t = html_escape(title),
        b = html_escape(body)
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&#39;")
}

/// Trade the manifest flow's `code` for the app, store its secrets in the
/// keychain and its other fields in `github-app.toml`.
pub fn convert_manifest(http: &dyn Http, host: &str, code: &str) -> Result<AppConfig, String> {
    if code.is_empty()
        || !code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("GitHub sent back an unexpected code".into());
    }
    let url = format!("{}/app-manifests/{code}/conversions", api_base(host));
    let reply = http.send("POST", &url, None, Some("{}"))?;
    if reply.status != 201 && reply.status != 200 {
        return Err(format!(
            "GitHub refused to finish creating the app ({}): {}",
            reply.status,
            message(&reply)
        ));
    }
    let v = parse(&reply, "the new app")?;
    let pem = v["pem"]
        .as_str()
        .ok_or("GitHub's reply has no private key")?;
    let app = AppConfig {
        id: v["id"].as_u64().ok_or("GitHub's reply has no app id")?,
        slug: str_field(&v, "slug")?,
        name: str_field(&v, "name")?,
        host: host.to_owned(),
        owner_login: v["owner"]["login"]
            .as_str()
            .ok_or("GitHub's reply has no owner")?
            .to_owned(),
        owner_id: v["owner"]["id"]
            .as_u64()
            .ok_or("GitHub's reply has no owner id")?,
        owner_type: v["owner"]["type"].as_str().unwrap_or("User").to_owned(),
        html_url: v["html_url"].as_str().unwrap_or_default().to_owned(),
        client_id: v["client_id"].as_str().unwrap_or_default().to_owned(),
        webhook_url: None,
        trusted: Vec::new(),
        poll_secs: None,
        created_at: now(),
    };
    let backend = Backend::from_env()?;
    store_secret(&backend, Secret::PrivateKey, pem)?;
    if let Some(s) = v["webhook_secret"].as_str().filter(|s| !s.is_empty()) {
        store_secret(&backend, Secret::WebhookSecret, s)?;
    }
    if let Some(s) = v["client_secret"].as_str().filter(|s| !s.is_empty()) {
        store_secret(&backend, Secret::ClientSecret, s)?;
    }
    save(&app)?;
    Ok(app)
}

/// What creating the app takes.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SetupOptions {
    /// Create it under this organization instead of the person's account.
    #[serde(default)]
    pub org: Option<String>,
    /// The app's name on GitHub (unique there, at most 34 characters);
    /// default "Pons <6 random hex>".
    #[serde(default)]
    pub name: Option<String>,
    /// A public URL that reaches ponsd's `/v1/github/webhook`, if any.
    #[serde(default)]
    pub webhook_url: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
}

/// Open this in the browser to create the app.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetupStart {
    pub setup_id: String,
    /// A loopback URL that forwards the manifest to GitHub.
    pub url: String,
    pub expires_in: u64,
}

/// Where creating the app stands.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetupPoll {
    /// "pending", "done", "failed" or "expired".
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<AppConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

struct Setup {
    expires: Instant,
    result: Option<Result<AppConfig, String>>,
}

fn setups() -> &'static Mutex<HashMap<String, Setup>> {
    static SETUPS: OnceLock<Mutex<HashMap<String, Setup>>> = OnceLock::new();
    SETUPS.get_or_init(Default::default)
}

/// Start creating the app: listen on a random loopback port for GitHub's
/// redirect and return the URL to open. Poll with [`setup_poll`] from the
/// same process. The listener stops after the redirect or 15 minutes.
pub fn setup_start(http: Arc<dyn Http>, opts: SetupOptions) -> Result<SetupStart, String> {
    if load()?.is_some() {
        return Err("a Pons GitHub App is already set up; remove it first".into());
    }
    if let Some(org) = &opts.org
        && (org.is_empty() || !org.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    {
        return Err(format!("{org:?} isn't a GitHub organization name"));
    }
    if let Some(url) = &opts.webhook_url {
        check_webhook_url(url)?;
    }
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| format!("listening on loopback: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let setup_id = crate::accounts::random_token();
    let state = crate::accounts::random_token();
    let nonce = crate::accounts::random_token();
    let host = opts.host.clone().unwrap_or_else(default_host);
    // App names are unique across GitHub and at most 34 characters. A
    // random suffix keeps the default unique without sending GitHub
    // anything about this machine; the owner can rename it on GitHub's page.
    let name: String = opts
        .name
        .clone()
        .unwrap_or_else(|| format!("Pons {}", &crate::accounts::random_token()[..6]))
        .chars()
        .take(34)
        .collect();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let page = manifest_page(
        &creation_url(&host, opts.org.as_deref(), &state),
        &manifest(&name, &redirect, opts.webhook_url.as_deref()),
    );
    {
        let mut map = setups().lock().map_err(|e| e.to_string())?;
        map.retain(|_, s| s.expires > Instant::now() || s.result.is_some());
        map.insert(
            setup_id.clone(),
            Setup {
                expires: Instant::now() + SETUP_TTL,
                result: None,
            },
        );
    }
    let id = setup_id.clone();
    let nonce2 = nonce.clone();
    let webhook_url = opts.webhook_url.clone();
    std::thread::spawn(move || {
        serve_setup(
            listener,
            &id,
            &nonce,
            &state,
            &page,
            &host,
            webhook_url,
            &*http,
        )
    });
    Ok(SetupStart {
        url: format!("http://127.0.0.1:{port}/start?k={nonce2}"),
        setup_id,
        expires_in: SETUP_TTL.as_secs(),
    })
}

#[allow(clippy::too_many_arguments)]
fn serve_setup(
    listener: TcpListener,
    setup_id: &str,
    nonce: &str,
    state: &str,
    page: &str,
    host: &str,
    webhook_url: Option<String>,
    http: &dyn Http,
) {
    let deadline = Instant::now() + SETUP_TTL;
    let _ = listener.set_nonblocking(true);
    let finish = |result: Result<AppConfig, String>| {
        if let Ok(mut map) = setups().lock()
            && let Some(s) = map.get_mut(setup_id)
        {
            s.result = Some(result);
        }
    };
    while Instant::now() < deadline {
        let (stream, _) = match listener.accept() {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(_) => continue,
        };
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let Some((path, query)) = read_request_line(&stream) else {
            continue;
        };
        match path.as_str() {
            "/start" if query_param(&query, "k").as_deref() == Some(nonce) => {
                respond(stream, 200, page);
            }
            "/callback" => {
                if query_param(&query, "state").as_deref() != Some(state) {
                    respond(
                        stream,
                        400,
                        &done_page("That link isn't from this setup", "Start again from Pons."),
                    );
                    continue;
                }
                let Some(code) = query_param(&query, "code") else {
                    respond(
                        stream,
                        400,
                        &done_page("GitHub sent no code", "Start again from Pons."),
                    );
                    continue;
                };
                let result = convert_manifest(http, host, &code).and_then(|mut app| {
                    if let Some(url) = webhook_url.clone() {
                        app.webhook_url = Some(url);
                        save(&app)?;
                    }
                    Ok(app)
                });
                match &result {
                    Ok(app) => respond(
                        stream,
                        200,
                        &done_page(
                            &format!("Created {}", app.name),
                            "Go back to Pons and press Install to choose the repositories it can use. You can close this tab.",
                        ),
                    ),
                    Err(e) => respond(stream, 500, &done_page("Creating the app failed", e)),
                }
                finish(result);
                return;
            }
            _ => respond(stream, 404, &done_page("Not found", "")),
        }
    }
}

fn read_request_line(stream: &TcpStream) -> Option<(String, String)> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    // Drain the headers so the browser sees a clean reply.
    let mut header = String::new();
    while reader.read_line(&mut header).ok()? > 2 {
        header.clear();
    }
    let target = line.split_whitespace().nth(1)?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    Some((path.to_owned(), query.to_owned()))
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| percent_decode(v))
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn respond(mut stream: TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Error",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
    let mut sink = [0u8; 64];
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = stream.read(&mut sink);
}

/// Ask once whether the app was created.
pub fn setup_poll(setup_id: &str) -> Result<SetupPoll, String> {
    let mut map = setups().lock().map_err(|e| e.to_string())?;
    let setup = map
        .get(setup_id)
        .ok_or_else(|| format!("no GitHub App setup {setup_id:?} in progress"))?;
    let poll = match &setup.result {
        Some(Ok(app)) => SetupPoll {
            status: "done".into(),
            app: Some(app.clone()),
            error: None,
        },
        Some(Err(e)) => SetupPoll {
            status: "failed".into(),
            app: None,
            error: Some(e.clone()),
        },
        None if setup.expires <= Instant::now() => SetupPoll {
            status: "expired".into(),
            app: None,
            error: None,
        },
        None => SetupPoll {
            status: "pending".into(),
            app: None,
            error: None,
        },
    };
    if poll.status != "pending" {
        map.remove(setup_id);
    }
    Ok(poll)
}

/// A webhook URL must be `https://` (GitHub delivers over the internet).
pub fn check_webhook_url(url: &str) -> Result<(), String> {
    if !url.starts_with("https://") || url.len() < 12 || url.contains(char::is_whitespace) {
        return Err(format!(
            "{url:?} isn't a webhook URL: use the public https:// address that reaches ponsd's {WEBHOOK_PATH}"
        ));
    }
    Ok(())
}

/// Point the app's webhook at `url` (`PATCH /app/hook/config`), or with
/// `None` back at the placeholder (Pons then polls).
pub fn set_webhook_url(http: &dyn Http, url: Option<&str>) -> Result<AppConfig, String> {
    let mut app = require()?;
    if let Some(url) = url {
        check_webhook_url(url)?;
    }
    let jwt = app_jwt(&app, now())?;
    let body = json!({
        "url": url.unwrap_or(PLACEHOLDER_WEBHOOK_URL),
        "content_type": "json",
        "insecure_ssl": "0",
    });
    let reply = http.send(
        "PATCH",
        &format!("{}/app/hook/config", api_base(&app.host)),
        Some(&jwt),
        Some(&body.to_string()),
    )?;
    if reply.status != 200 {
        return Err(format!(
            "GitHub refused the webhook URL ({}): {}",
            reply.status,
            message(&reply)
        ));
    }
    app.webhook_url = url.map(str::to_owned);
    save(&app)?;
    Ok(app)
}

// ---------- trust ----------

/// Add `login` to the senders whose events may run code (looked up for
/// its stable id; logins can be renamed and reused).
pub fn trust(http: &dyn Http, login: &str) -> Result<AppConfig, String> {
    let mut app = require()?;
    if login.is_empty() || !login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(format!("{login:?} isn't a GitHub login"));
    }
    let reply = http.get(&format!("{}/users/{login}", api_base(&app.host)), None)?;
    if reply.status != 200 {
        return Err(format!("GitHub has no user {login:?} ({})", reply.status));
    }
    let v = parse(&reply, "the user")?;
    let id = v["id"].as_u64().ok_or("GitHub's user reply has no id")?;
    let login = v["login"].as_str().unwrap_or(login).to_owned();
    app.trusted.retain(|t| t.id != id);
    app.trusted.push(TrustedSender { id, login });
    save(&app)?;
    Ok(app)
}

/// Remove `login` (or a numeric id) from the allowlist.
pub fn untrust(login: &str) -> Result<AppConfig, String> {
    let mut app = require()?;
    let before = app.trusted.len();
    app.trusted
        .retain(|t| !t.login.eq_ignore_ascii_case(login) && t.id.to_string() != login);
    if app.trusted.len() == before {
        return Err(format!("{login:?} isn't on the list"));
    }
    save(&app)?;
    Ok(app)
}

// ---------- JWT ----------

/// A JWT for the app itself (RS256, 9 minutes, issued a minute ago for
/// clock drift), signed with the private key from the keychain.
pub fn app_jwt(app: &AppConfig, now: i64) -> Result<String, String> {
    sign_jwt(app.id, &private_key()?, now)
}

/// Sign `{iat, exp, iss}` with a PEM RSA key (PKCS#1 as GitHub gives it,
/// or PKCS#8).
pub fn sign_jwt(app_id: u64, pem: &str, now: i64) -> Result<String, String> {
    use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
    let der = pem_der(pem)?;
    let key = if pem.contains("BEGIN RSA PRIVATE KEY") {
        RsaKeyPair::from_der(&der)
    } else {
        RsaKeyPair::from_pkcs8(&der)
    }
    .map_err(|e| format!("the GitHub App's private key can't be used: {e}"))?;
    let header = b64url(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = b64url(
        json!({"iat": now - 60, "exp": now + 9 * 60, "iss": app_id.to_string()})
            .to_string()
            .as_bytes(),
    );
    let message = format!("{header}.{claims}");
    let mut sig = vec![0u8; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        message.as_bytes(),
        &mut sig,
    )
    .map_err(|_| "signing the GitHub App's JWT failed".to_owned())?;
    Ok(format!("{message}.{}", b64url(&sig)))
}

fn pem_der(pem: &str) -> Result<Vec<u8>, String> {
    let body: String = pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .flat_map(|l| l.trim().chars())
        .collect();
    b64_decode(&body).ok_or_else(|| "the GitHub App's private key isn't PEM".to_owned())
}

fn b64url(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        let chars = chunk.len() + 1;
        for i in 0..chars {
            out.push(ABC[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn b64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0;
    for c in input.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

// ---------- installations ----------

/// One installation of the app, with the repos it can reach.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Installation {
    pub id: u64,
    /// The account it's installed on.
    pub account: String,
    /// "User" or "Organization".
    pub account_type: String,
    /// "all" or "selected".
    pub repository_selection: String,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub suspended: bool,
    /// `owner/name` of every repo it reaches (empty if listing failed).
    #[serde(default)]
    pub repos: Vec<String>,
}

/// Every installation (`GET /app/installations`) and its repos.
pub fn installations(http: &dyn Http) -> Result<Vec<Installation>, String> {
    let app = require()?;
    let jwt = app_jwt(&app, now())?;
    let base = api_base(&app.host);
    let reply = http.get(
        &format!("{base}/app/installations?per_page=100"),
        Some(&jwt),
    )?;
    if reply.status != 200 {
        return Err(format!(
            "listing the app's installations failed ({}): {}",
            reply.status,
            message(&reply)
        ));
    }
    let list = parse(&reply, "the installations")?;
    let mut out = Vec::new();
    for i in list.as_array().into_iter().flatten() {
        let Some(id) = i["id"].as_u64() else { continue };
        let mut inst = Installation {
            id,
            account: i["account"]["login"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            account_type: i["account"]["type"].as_str().unwrap_or("User").to_owned(),
            repository_selection: i["repository_selection"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            html_url: i["html_url"].as_str().unwrap_or_default().to_owned(),
            suspended: !i["suspended_at"].is_null(),
            repos: Vec::new(),
        };
        if !inst.suspended
            && let Ok(token) = mint(http, &app, &jwt, id, None)
        {
            let reply = http.get(
                &format!("{base}/installation/repositories?per_page=100"),
                Some(&token.token),
            )?;
            if reply.status == 200
                && let Ok(v) = parse(&reply, "the installation's repositories")
            {
                inst.repos = v["repositories"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| r["full_name"].as_str().map(str::to_owned))
                    .collect();
            }
        }
        out.push(inst);
    }
    Ok(out)
}

type LookupCache = HashMap<String, (Instant, Option<u64>)>;

fn lookup_cache() -> &'static Mutex<LookupCache> {
    static CACHE: OnceLock<Mutex<LookupCache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// A repo's installation id (`GET /repos/{owner}/{repo}/installation`),
/// `None` when the app isn't installed there. Cached for five minutes.
pub fn installation_for(
    http: &dyn Http,
    app: &AppConfig,
    owner: &str,
    repo: &str,
) -> Result<Option<u64>, String> {
    let key = format!("{owner}/{repo}").to_ascii_lowercase();
    if let Ok(cache) = lookup_cache().lock()
        && let Some((at, id)) = cache.get(&key)
        && at.elapsed() < LOOKUP_TTL
    {
        return Ok(*id);
    }
    let jwt = app_jwt(app, now())?;
    let reply = http.get(
        &format!("{}/repos/{owner}/{repo}/installation", api_base(&app.host)),
        Some(&jwt),
    )?;
    let id = match reply.status {
        200 => parse(&reply, "the installation")?["id"].as_u64(),
        404 => None,
        status => {
            return Err(format!(
                "looking up the app's installation on {owner}/{repo} failed ({status})"
            ));
        }
    };
    if let Ok(mut cache) = lookup_cache().lock() {
        cache.insert(key, (Instant::now(), id));
    }
    Ok(id)
}

/// A short-lived installation token. No `Debug` that shows it.
#[derive(Clone)]
pub struct InstallationToken {
    pub(crate) token: String,
    /// Unix seconds.
    pub expires_at: i64,
    pub installation_id: u64,
}

impl std::fmt::Debug for InstallationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstallationToken")
            .field("token", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field("installation_id", &self.installation_id)
            .finish()
    }
}

type TokenCache = HashMap<String, InstallationToken>;

fn token_cache() -> &'static Mutex<TokenCache> {
    static CACHE: OnceLock<Mutex<TokenCache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn clear_caches() {
    if let Ok(mut c) = token_cache().lock() {
        c.clear();
    }
    if let Ok(mut c) = lookup_cache().lock() {
        c.clear();
    }
}

fn mint(
    http: &dyn Http,
    app: &AppConfig,
    jwt: &str,
    installation_id: u64,
    repo: Option<&str>,
) -> Result<InstallationToken, String> {
    let body = match repo {
        Some(repo) => json!({ "repositories": [repo] }).to_string(),
        None => "{}".to_owned(),
    };
    let reply = http.send(
        "POST",
        &format!(
            "{}/app/installations/{installation_id}/access_tokens",
            api_base(&app.host)
        ),
        Some(jwt),
        Some(&body),
    )?;
    if reply.status != 201 && reply.status != 200 {
        return Err(format!(
            "GitHub refused an installation token ({}): {}",
            reply.status,
            message(&reply)
        ));
    }
    let v = parse(&reply, "the installation token")?;
    Ok(InstallationToken {
        token: v["token"]
            .as_str()
            .ok_or("GitHub's reply has no token")?
            .to_owned(),
        expires_at: v["expires_at"]
            .as_str()
            .and_then(crate::issues::parse_time)
            .unwrap_or_else(|| now() + 50 * 60),
        installation_id,
    })
}

/// An installation token for `owner/repo`, scoped to that repo, when the
/// app is set up and installed there; `None` otherwise. Tokens are reused
/// until five minutes before they expire.
pub fn installation_token(
    http: &dyn Http,
    owner: &str,
    repo: &str,
) -> Result<Option<InstallationToken>, String> {
    let Some(app) = load()? else {
        return Ok(None);
    };
    let key = format!("{owner}/{repo}").to_ascii_lowercase();
    if let Ok(cache) = token_cache().lock()
        && let Some(t) = cache.get(&key)
        && t.expires_at - TOKEN_MARGIN > now()
    {
        return Ok(Some(t.clone()));
    }
    let Some(installation) = installation_for(http, &app, owner, repo)? else {
        return Ok(None);
    };
    let jwt = app_jwt(&app, now())?;
    let token = mint(http, &app, &jwt, installation, Some(repo))?;
    if let Ok(mut cache) = token_cache().lock() {
        cache.insert(key, token.clone());
    }
    Ok(Some(token))
}

/// [`installation_token`] for a git remote URL on the app's host; `None`
/// for other hosts, non-GitHub remotes, or on any error (the caller falls
/// back to the personal token).
pub fn token_for_remote(http: &dyn Http, remote_url: &str) -> Option<InstallationToken> {
    let app = load().ok()??;
    let (host, owner, repo) = remote_repo(remote_url)?;
    if host != app.host {
        return None;
    }
    installation_token(http, &owner, &repo).ok().flatten()
}

/// Whether the app covers a remote, without minting a token.
pub fn covers_remote(http: &dyn Http, remote_url: &str) -> Option<u64> {
    let app = load().ok()??;
    let (host, owner, repo) = remote_repo(remote_url)?;
    if host != app.host {
        return None;
    }
    installation_for(http, &app, &owner, &repo).ok().flatten()
}

/// The URL of the git remote trunk syncs with (the configured remote, else
/// `origin`, else the first), read from git config.
pub fn remote_url_for_root(root: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["config", "--get-regexp", r"^remote\..*\.url$"])
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let remotes: Vec<(String, String)> = text
        .lines()
        .filter_map(|line| {
            let (key, url) = line.split_once(' ')?;
            let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
            Some((name.to_owned(), url.trim().to_owned()))
        })
        .collect();
    let configured =
        crate::config::RepoConfig::load(&root.join(crate::PONS_DIR).join("config.toml"))
            .ok()
            .and_then(|c| c.remote);
    let pick = |name: &str| {
        remotes
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, u)| u.clone())
    };
    configured
        .as_deref()
        .and_then(pick)
        .or_else(|| pick("origin"))
        .or_else(|| remotes.first().map(|(_, u)| u.clone()))
}

// ---------- check runs ----------

/// One check's result, as posted to GitHub. Local checks fill `device`
/// with this machine's name; checks run on other devices (#134) fill in
/// theirs, and are grouped into their own check run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckReport {
    pub name: String,
    /// "pass", "fail" or "error".
    pub status: String,
    pub summary: String,
    #[serde(default)]
    pub output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// The lane the results came from, so a re-run knows what to test.
    #[serde(default)]
    pub lane: String,
}

impl CheckReport {
    pub fn from_result(r: &crate::types::CheckResult, device: Option<String>) -> Self {
        Self {
            name: r.name.clone(),
            status: r.status.as_str().to_owned(),
            summary: r.summary.clone(),
            output: r.output.clone(),
            device,
            lane: r.lane.clone(),
        }
    }
}

/// A check run to create on GitHub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    pub name: String,
    /// "success" or "failure".
    pub conclusion: String,
    pub title: String,
    pub summary: String,
    pub text: String,
    /// `pons:<lane>`: what a re-run tests.
    pub external_id: String,
}

/// `pons test (<device>)`, or `pons test` without one.
pub fn check_run_name(device: Option<&str>) -> String {
    match device.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => format!("pons test ({d})"),
        None => "pons test".to_owned(),
    }
}

/// One check run per device, failing if any of its checks didn't pass.
pub fn check_runs(reports: &[CheckReport]) -> Vec<CheckRun> {
    let mut devices: Vec<Option<String>> = Vec::new();
    for r in reports {
        if !devices.contains(&r.device) {
            devices.push(r.device.clone());
        }
    }
    devices
        .into_iter()
        .map(|device| {
            let mine: Vec<&CheckReport> = reports.iter().filter(|r| r.device == device).collect();
            let failed: Vec<&str> = mine
                .iter()
                .filter(|r| r.status != "pass")
                .map(|r| r.name.as_str())
                .collect();
            let lane = mine.first().map(|r| r.lane.clone()).unwrap_or_default();
            let summary = mine
                .iter()
                .map(|r| {
                    let mark = if r.status == "pass" { "✓" } else { "✗" };
                    format!("- {mark} **{}** ({}): {}", r.name, r.status, r.summary)
                })
                .collect::<Vec<_>>()
                .join("\n");
            let mut text = String::new();
            for r in &mine {
                if r.output.trim().is_empty() {
                    continue;
                }
                text.push_str(&format!(
                    "### {}\n\n```\n{}\n```\n\n",
                    r.name,
                    r.output.trim()
                ));
            }
            if text.len() > CHECK_TEXT_LIMIT {
                let mut cut = text.len() - CHECK_TEXT_LIMIT;
                while !text.is_char_boundary(cut) {
                    cut += 1;
                }
                text = format!("…\n{}", &text[cut..]);
            }
            CheckRun {
                name: check_run_name(device.as_deref()),
                conclusion: if failed.is_empty() {
                    "success"
                } else {
                    "failure"
                }
                .into(),
                title: if failed.is_empty() {
                    format!("{} passed", plural(mine.len(), "check"))
                } else {
                    format!(
                        "{} failed: {}",
                        plural(failed.len(), "check"),
                        failed.join(", ")
                    )
                },
                summary,
                text,
                external_id: format!("pons:{lane}"),
            }
        })
        .collect()
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// Create `run` on `head_sha` (`POST /repos/{owner}/{repo}/check-runs`)
/// with an installation token. Returns the check run's id.
pub fn post_check_run(
    http: &dyn Http,
    token: &InstallationToken,
    host: &str,
    owner: &str,
    repo: &str,
    head_sha: &str,
    run: &CheckRun,
) -> Result<u64, String> {
    let body = json!({
        "name": run.name,
        "head_sha": head_sha,
        "status": "completed",
        "conclusion": run.conclusion,
        "external_id": run.external_id,
        "completed_at": crate::issues::format_time(now()),
        "output": { "title": run.title, "summary": run.summary, "text": run.text },
    });
    let reply = http.send(
        "POST",
        &format!("{}/repos/{owner}/{repo}/check-runs", api_base(host)),
        Some(&token.token),
        Some(&body.to_string()),
    )?;
    if reply.status != 201 && reply.status != 200 {
        return Err(format!(
            "GitHub refused the check run ({}): {}",
            reply.status,
            message(&reply)
        ));
    }
    parse(&reply, "the check run")?["id"]
        .as_u64()
        .ok_or_else(|| "GitHub's check run reply has no id".to_owned())
}

/// Post `reports` as check runs on `head_sha` of the repo at `remote_url`,
/// when the app covers it. `Ok(0)` when it doesn't (nothing to do).
pub fn post_reports(
    http: &dyn Http,
    remote_url: &str,
    head_sha: &str,
    reports: &[CheckReport],
) -> Result<usize, String> {
    if reports.is_empty() {
        return Ok(0);
    }
    let Some(app) = load()? else { return Ok(0) };
    let Some((host, owner, repo)) = remote_repo(remote_url) else {
        return Ok(0);
    };
    if host != app.host {
        return Ok(0);
    }
    let Some(token) = installation_token(http, &owner, &repo)? else {
        return Ok(0);
    };
    let runs = check_runs(reports);
    for run in &runs {
        post_check_run(http, &token, &host, &owner, &repo, head_sha, run)?;
    }
    Ok(runs.len())
}

/// This machine's name for check runs: `$PONS_DEVICE_NAME`, else the
/// macOS computer name, else the host name.
pub fn local_device_name() -> Option<String> {
    if let Ok(name) = std::env::var("PONS_DEVICE_NAME")
        && !name.trim().is_empty()
    {
        return Some(name.trim().to_owned());
    }
    let run = |cmd: &str, args: &[&str]| {
        std::process::Command::new(cmd)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    if cfg!(target_os = "macos")
        && let Some(name) = run("scutil", &["--get", "ComputerName"])
    {
        return Some(name);
    }
    run("hostname", &[]).map(|h| h.split('.').next().unwrap_or(&h).to_owned())
}

// ---------- webhooks ----------

/// Check `X-Hub-Signature-256` (`sha256=<hex HMAC of the body>`) in
/// constant time.
pub fn verify_signature(secret: &str, body: &[u8], header: Option<&str>) -> bool {
    let Some(hex) = header.and_then(|h| h.trim().strip_prefix("sha256=")) else {
        return false;
    };
    let Some(tag) = hex_decode(hex) else {
        return false;
    };
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    ring::hmac::verify(&key, body, &tag).is_ok()
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// What a verified webhook delivery asks Pons to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum EventAction {
    /// Sync the repo's issues (data only; any sender may cause it).
    IssueSync { repo: String },
    /// Re-run a lane's checks and post them on `head_sha` (runs code, so
    /// only for trusted senders, on Pons's own check runs, never forks).
    RerunCheck {
        repo: String,
        lane: String,
        head_sha: String,
        check_run_id: u64,
    },
    /// Nothing to do, and why.
    Ignore { reason: String },
}

fn ignore(reason: impl Into<String>) -> EventAction {
    EventAction::Ignore {
        reason: reason.into(),
    }
}

/// Decide what a delivery (already signature-checked) means. Pure, so the
/// trust rules are tested without a network:
/// - issues and comments (anyone's) only ever sync issues as data;
/// - a `check_run` "Re-run" runs code, so it's honored only when the
///   sender is the stored owner or on the allowlist (by numeric id, never
///   by login alone), the check run is this app's, it names a Pons lane,
///   and no pull request it belongs to comes from a fork;
/// - pull requests, pushes and everything else are ignored (Pons never
///   runs checks for them).
pub fn classify_event(app: &AppConfig, event: &str, payload: &Value) -> EventAction {
    let repo = payload["repository"]["full_name"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let sender = payload["sender"]["id"].as_u64();
    match event {
        "ping" => ignore("ping"),
        "issues" | "issue_comment" if !repo.is_empty() => EventAction::IssueSync { repo },
        "check_run" => {
            if payload["action"].as_str() != Some("rerequested") {
                return ignore("check run event other than a re-run");
            }
            let Some(sender) = sender else {
                return ignore("re-run without a sender");
            };
            if !app.trusts(sender) {
                return ignore(format!(
                    "re-run requested by {} ({sender}), who isn't the owner or on the allowlist",
                    payload["sender"]["login"].as_str().unwrap_or("someone")
                ));
            }
            let run = &payload["check_run"];
            if run["app"]["id"].as_u64() != Some(app.id) {
                return ignore("re-run of another app's check run");
            }
            if is_fork_payload(payload) {
                return ignore("re-run on a pull request from a fork");
            }
            let Some(lane) = run["external_id"]
                .as_str()
                .and_then(|e| e.strip_prefix("pons:"))
                .filter(|l| !l.is_empty())
            else {
                return ignore("re-run of a check run without a Pons lane");
            };
            let (Some(head_sha), Some(id)) = (run["head_sha"].as_str(), run["id"].as_u64()) else {
                return ignore("re-run without a commit");
            };
            EventAction::RerunCheck {
                repo,
                lane: lane.to_owned(),
                head_sha: head_sha.to_owned(),
                check_run_id: id,
            }
        }
        "pull_request" if is_fork_payload(payload) => ignore("pull request from a fork"),
        "pull_request" => ignore("pull requests are published by Pons; nothing to do"),
        "check_suite" => ignore("check suites: re-run single Pons check runs instead"),
        "push" => ignore("pushes are fetched by Pons itself"),
        other => ignore(format!("event {other:?} isn't handled")),
    }
}

/// Whether the payload's pull request (or any of a check run's) has its
/// head in another repository.
fn is_fork_payload(payload: &Value) -> bool {
    let fork = |pr: &Value| {
        if pr.is_null() {
            return false;
        }
        match (
            pr["head"]["repo"]["id"].as_u64(),
            pr["base"]["repo"]["id"].as_u64(),
        ) {
            (Some(head), Some(base)) => head != base,
            // A head repo that's gone or unknown counts as a fork.
            _ => true,
        }
    };
    let run = &payload["check_run"];
    fork(&payload["pull_request"])
        || [&run["pull_requests"], &run["check_suite"]["pull_requests"]]
            .iter()
            .flat_map(|prs| prs.as_array().into_iter().flatten())
            .any(fork)
}

// ---------- helpers ----------

pub(crate) fn api_base(host: &str) -> String {
    crate::accounts::api_base(host)
}

fn parse(reply: &HttpReply, what: &str) -> Result<Value, String> {
    serde_json::from_str(&reply.body).map_err(|e| format!("reading {what}: {e}"))
}

fn str_field(v: &Value, k: &str) -> Result<String, String> {
    v[k].as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("GitHub's reply has no {k}"))
}

fn message(reply: &HttpReply) -> String {
    serde_json::from_str::<Value>(&reply.body)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| reply.body.chars().take(200).collect())
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
