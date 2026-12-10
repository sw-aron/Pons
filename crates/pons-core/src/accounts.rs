//! Git accounts: several GitHub identities, one per repo.
//!
//! Each account has an id, a commit name and email, a GitHub login and host,
//! optionally an SSH key, and a token. The non-secret fields live in
//! `~/.pons/accounts.toml`; the token lives in the OS keychain through the
//! secrets broker's backend (keychain account `pons-account.<id>`), never in
//! a file, a log or a reply.
//!
//! A repo picks its account with `account = "<id>"` in `.pons/config.toml`
//! (per checkout, never committed). Without one it uses the default account
//! from `accounts.toml`; `account = "system"` (or no account at all) means
//! the global git and gh setup, exactly as before accounts existed.
//!
//! The account is used per invocation and never written to git config:
//! [`Credentials::git_command`] adds a one-shot credential helper (token in
//! the child's environment only) or `GIT_SSH_COMMAND`, and
//! [`Credentials::gh_env`] gives `GH_TOKEN` for the GitHub CLI.
//!
//! As with the broker, nothing here returns a token to a caller: the
//! [`Credentials`] type injects it into child processes and redacts it.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::broker::Backend;

/// `account = "system"`: use the global git/gh setup, ignore the default.
pub const SYSTEM: &str = "system";
pub const DEFAULT_HOST: &str = "github.com";
/// The OAuth app Pons signs in with by device flow. Pons doesn't ship one
/// yet (an owner has to register it); until then set `oauth_client_id` in
/// `accounts.toml` or `$PONS_GITHUB_CLIENT_ID`, or import from `gh`, or add
/// a token. Borrowing the GitHub CLI's client id would show "GitHub CLI" on
/// the consent screen, so Pons doesn't.
pub const DEFAULT_CLIENT_ID: Option<&str> = None;
/// What device-flow sign-in asks for: push and PRs (`repo`), workflow files,
/// org membership for permission checks, and the email for commits.
pub const OAUTH_SCOPES: &str = "repo workflow read:org user:email";
/// How long a push-permission answer is reused.
const PERMISSION_TTL: Duration = Duration::from_secs(5 * 60);

/// One git account (never its token).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Commit author and committer name.
    pub name: String,
    /// Commit author and committer email.
    pub email: String,
    /// GitHub login (`sw-aron`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    #[serde(default = "default_host")]
    pub host: String,
    /// Private key for SSH remotes (`~/` allowed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_key: Option<String>,
    /// Whether a token is in the keychain.
    #[serde(default)]
    pub has_token: bool,
    /// Unix seconds.
    #[serde(default)]
    pub created_at: i64,
}

fn default_host() -> String {
    DEFAULT_HOST.to_owned()
}

impl Account {
    /// `@login` when known, else the id.
    pub fn display(&self) -> String {
        match &self.login {
            Some(login) => format!("{} (@{login})", self.id),
            None => self.id.clone(),
        }
    }
}

#[derive(Default, Debug, Serialize, Deserialize)]
struct AccountsFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oauth_client_id: Option<String>,
    #[serde(default, rename = "account", skip_serializing_if = "Vec::is_empty")]
    accounts: Vec<Account>,
}

/// An account as listings show it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccountView {
    #[serde(flatten)]
    pub account: Account,
    pub default: bool,
}

/// Which account a repo uses, and why.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RepoAccount {
    /// What `.pons/config.toml` says (`None`: nothing, use the default).
    pub assigned: Option<String>,
    /// The account in effect (`None`: global git/gh).
    pub account: Option<Account>,
    /// "repo", "default" or "system".
    pub source: String,
    /// Who the repo's commits are authored as right now, and where that
    /// comes from (#179). Filled in by the engine; absent from replies of
    /// older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<CommitIdentity>,
}

/// The name and email a repo's commits use, and where they come from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitIdentity {
    pub name: String,
    pub email: String,
    /// "account" (a Pons git account), "repo-config" (the repo's own git
    /// config, `.git/config` or a file it includes), "global-config"
    /// (`~/.gitconfig`, `~/.config/git/config`), "system-config" (git's
    /// system or installation config), "command" (`GIT_CONFIG_PARAMETERS`
    /// in ponsd's environment) or "fallback" (git has none: `Pons
    /// <pons@localhost>`).
    pub source: String,
    /// The account id, or the config file the email (else name) came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

// ---------- the store ----------

/// `~/.pons/accounts.toml` (or under `$PONS_HOME`).
pub fn path() -> std::path::PathBuf {
    crate::registry::pons_home().join("accounts.toml")
}

fn read_file() -> Result<AccountsFile, String> {
    let path = path();
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AccountsFile::default()),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

fn write_file(file: &AccountsFile) -> Result<(), String> {
    let path = path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    let text = toml::to_string_pretty(file).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("toml.{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("writing {}: {e}", path.display()))
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Ids are `[a-z0-9._-]`, 1 to 64 characters, and not `system`.
pub fn check_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && !id.starts_with(['-', '.'])
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    if !ok {
        return Err(format!(
            "{id:?} isn't a valid account id: use lowercase letters, digits, '.', '_' or '-'"
        ));
    }
    if id == SYSTEM {
        return Err(format!(
            "{SYSTEM:?} is reserved (it means the global git setup)"
        ));
    }
    Ok(())
}

/// An id from a GitHub login: lowercased, other characters dropped.
pub fn id_from_login(login: &str) -> String {
    let id: String = login
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    if id.is_empty() || id == SYSTEM {
        format!("gh-{id}")
    } else {
        id
    }
}

fn keychain_name(id: &str) -> String {
    format!("pons-account.{id}")
}

/// Every account, in the order added, with which is the default.
pub fn list() -> Result<Vec<AccountView>, String> {
    let file = read_file()?;
    Ok(file
        .accounts
        .iter()
        .map(|a| AccountView {
            default: file.default.as_deref() == Some(a.id.as_str()),
            account: a.clone(),
        })
        .collect())
}

pub fn get(id: &str) -> Result<Account, String> {
    read_file()?
        .accounts
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| format!("no git account {id:?} (see `pons account list`)"))
}

pub fn default_id() -> Result<Option<String>, String> {
    Ok(read_file()?.default)
}

/// Add an account, or replace the one with the same id (keeping its
/// creation time and, without a new token, its token). With `token`, store
/// it in the keychain. The first account becomes the default.
pub fn add(mut account: Account, token: Option<&str>) -> Result<Account, String> {
    check_id(&account.id)?;
    if account.name.trim().is_empty() || account.email.trim().is_empty() {
        return Err("an account needs a commit name and email".into());
    }
    if account.host.trim().is_empty() {
        account.host = default_host();
    }
    let mut file = read_file()?;
    let old = file.accounts.iter().position(|a| a.id == account.id);
    if let Some(token) = token.map(str::trim).filter(|t| !t.is_empty()) {
        Backend::from_env()?.store(&keychain_name(&account.id), token)?;
        account.has_token = true;
    } else if let Some(i) = old {
        account.has_token = file.accounts[i].has_token;
    }
    match old {
        Some(i) => {
            account.created_at = file.accounts[i].created_at;
            file.accounts[i] = account.clone();
        }
        None => {
            if account.created_at == 0 {
                account.created_at = now();
            }
            file.accounts.push(account.clone());
        }
    }
    if file.default.is_none() {
        file.default = Some(account.id.clone());
    }
    write_file(&file)?;
    Ok(account)
}

/// Remove an account and its token. Repos assigned to it fall back to the
/// default (their config still names it, which `resolve` reports).
pub fn remove(id: &str) -> Result<bool, String> {
    let mut file = read_file()?;
    let before = file.accounts.len();
    file.accounts.retain(|a| a.id != id);
    if file.accounts.len() == before {
        return Ok(false);
    }
    if file.default.as_deref() == Some(id) {
        file.default = None;
    }
    write_file(&file)?;
    Backend::from_env()?.delete(&keychain_name(id))?;
    Ok(true)
}

/// Set (or with `None`, clear) the default account.
pub fn set_default(id: Option<&str>) -> Result<Option<String>, String> {
    let mut file = read_file()?;
    if let Some(id) = id
        && !file.accounts.iter().any(|a| a.id == id)
    {
        return Err(format!("no git account {id:?} (see `pons account list`)"));
    }
    file.default = id.map(str::to_owned);
    write_file(&file)?;
    Ok(file.default)
}

/// The OAuth client id device flow uses: `$PONS_GITHUB_CLIENT_ID`, else
/// `oauth_client_id` in `accounts.toml`, else [`DEFAULT_CLIENT_ID`].
pub fn client_id() -> Option<String> {
    std::env::var("PONS_GITHUB_CLIENT_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| read_file().ok().and_then(|f| f.oauth_client_id))
        .or_else(|| DEFAULT_CLIENT_ID.map(str::to_owned))
}

/// Remember the OAuth client id for device-flow sign-in.
pub fn set_client_id(client_id: Option<&str>) -> Result<(), String> {
    let mut file = read_file()?;
    file.oauth_client_id = client_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    write_file(&file)
}

/// The account a repo with `assigned` in its config uses.
pub fn resolve(assigned: Option<&str>) -> Result<RepoAccount, String> {
    let assigned = assigned.map(str::to_owned);
    let (account, source) = match assigned.as_deref() {
        Some(SYSTEM) => (None, "system"),
        Some(id) => (Some(get(id)?), "repo"),
        None => {
            let file = read_file()?;
            let default = file
                .default
                .as_deref()
                .and_then(|d| file.accounts.iter().find(|a| a.id == d).cloned());
            match default {
                Some(a) => (Some(a), "default"),
                None => (None, "system"),
            }
        }
    };
    Ok(RepoAccount {
        assigned,
        account,
        source: source.to_owned(),
        identity: None,
    })
}

/// [`resolve`] for the repo at `root`, reading its `.pons/config.toml`.
pub fn resolve_for_root(root: &Path) -> Result<RepoAccount, String> {
    let assigned = crate::config::RepoConfig::load(&root.join(crate::PONS_DIR).join("config.toml"))
        .ok()
        .and_then(|c| c.account);
    resolve(assigned.as_deref())
}

// ---------- credentials ----------

/// An account with its token loaded, for injecting into child processes.
/// There is no getter for the token.
pub struct Credentials {
    account: Account,
    token: Option<String>,
    /// The token is a GitHub App installation token (#135), not the
    /// account's own.
    app: bool,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("account", &self.account.id)
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .field("app", &self.app)
            .finish()
    }
}

/// The credential helper `git -c credential.helper=...` runs: answers `get`
/// for the account's host only, from the child's environment.
const CREDENTIAL_HELPER: &str = r#"!f() { test "$1" = get || return 0; ok=; while read -r l && [ -n "$l" ]; do [ "$l" = "host=$PONS_GIT_HOST" ] && ok=1; done; [ -n "$ok" ] && printf 'username=%s\npassword=%s\n' "$PONS_GIT_USERNAME" "$PONS_GIT_TOKEN"; return 0; }; f"#;

impl Credentials {
    /// Load `account`'s token from the keychain (if it has one).
    pub fn load(account: &Account) -> Result<Self, String> {
        let token = if account.has_token {
            Backend::from_env()?
                .fetch(&keychain_name(&account.id))?
                .filter(|t| !t.is_empty())
        } else {
            None
        };
        Ok(Self {
            account: account.clone(),
            token,
            app: false,
        })
    }

    /// The credentials the repo at `root` uses: a GitHub App installation
    /// token when the app covers its remote, else its account's (`None`
    /// for the global setup).
    pub fn for_root(root: &Path) -> Result<Option<Self>, String> {
        Ok(Self::with_app_for_root(Self::author_for_root(root)?, root))
    }

    /// The credentials that author work on GitHub for the repo at `root`:
    /// its git account's (`None` for the global setup, i.e. gh's own
    /// login), never the GitHub App's. GitHub credits a squash merge to the
    /// pull request's author, so `pons publish` opens and merges pull
    /// requests with these (L105).
    pub fn author_for_root(root: &Path) -> Result<Option<Self>, String> {
        match resolve_for_root(root)?.account {
            Some(account) => Ok(Some(Self::load(&account)?)),
            None => Ok(None),
        }
    }

    /// `base`, or an installation token for the repo at `root`'s remote
    /// when the GitHub App is set up and installed there. Any failure
    /// (offline, not installed) keeps `base`.
    pub fn with_app_for_root(base: Option<Self>, root: &Path) -> Option<Self> {
        if !matches!(crate::github_app::load(), Ok(Some(_))) {
            return base;
        }
        match crate::github_app::remote_url_for_root(root) {
            Some(url) => Self::with_app(base, &url),
            None => base,
        }
    }

    /// [`Self::with_app_for_root`] for a known remote URL.
    pub fn with_app(base: Option<Self>, remote_url: &str) -> Option<Self> {
        let Some(token) = crate::github_app::token_for_remote(http(), remote_url) else {
            return base;
        };
        let host = remote_repo(remote_url)
            .map(|(h, _, _)| h)
            .unwrap_or_else(default_host);
        let mut account = base.map(|b| b.account).unwrap_or_else(|| Account {
            id: "github-app".into(),
            label: Some("Pons GitHub App".into()),
            name: String::new(),
            email: String::new(),
            login: None,
            host: host.clone(),
            ssh_key: None,
            has_token: true,
            created_at: 0,
        });
        account.host = host;
        Some(Self {
            account,
            token: Some(token.token),
            app: true,
        })
    }

    /// Whether the token is a GitHub App installation token.
    pub fn is_app(&self) -> bool {
        self.app
    }

    #[cfg(test)]
    pub(crate) fn with_token(account: Account, token: Option<&str>) -> Self {
        Self {
            account,
            token: token.map(str::to_owned),
            app: false,
        }
    }

    pub fn account(&self) -> &Account {
        &self.account
    }

    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    /// `-c` options that go before git's subcommand.
    pub fn git_config_args(&self) -> Vec<String> {
        if self.token.is_none() {
            return Vec::new();
        }
        vec![
            "-c".into(),
            // An empty value clears helpers from global/system config.
            "credential.helper=".into(),
            "-c".into(),
            format!("credential.helper={CREDENTIAL_HELPER}"),
        ]
    }

    /// Environment for git: the token for the helper, or the SSH key.
    pub fn git_env(&self) -> Vec<(String, String)> {
        let mut env = vec![("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned())];
        if let Some(token) = &self.token {
            env.push(("PONS_GIT_HOST".into(), self.account.host.clone()));
            let username = match &self.account.login {
                // Installation tokens authenticate as `x-access-token`.
                Some(login) if !self.app => login.clone(),
                _ => "x-access-token".into(),
            };
            env.push(("PONS_GIT_USERNAME".into(), username));
            env.push(("PONS_GIT_TOKEN".into(), token.clone()));
        }
        if let Some(key) = &self.account.ssh_key {
            env.push((
                "GIT_SSH_COMMAND".into(),
                format!(
                    "ssh -i {} -o IdentitiesOnly=yes",
                    shell_quote(&expand_home(key))
                ),
            ));
        }
        env
    }

    /// `git` with this account's credentials; add the subcommand after.
    pub fn git_command(&self) -> Command {
        let mut cmd = pons_platform::git::command();
        cmd.args(self.git_config_args());
        cmd.envs(self.git_env());
        cmd
    }

    /// Environment for `gh`: the token as `GH_TOKEN` (`GH_ENTERPRISE_TOKEN`
    /// and `GH_HOST` on other hosts). Empty without a token.
    pub fn gh_env(&self) -> Vec<(String, String)> {
        let Some(token) = &self.token else {
            return Vec::new();
        };
        if self.account.host == DEFAULT_HOST {
            vec![("GH_TOKEN".into(), token.clone())]
        } else {
            vec![
                ("GH_HOST".into(), self.account.host.clone()),
                ("GH_ENTERPRISE_TOKEN".into(), token.clone()),
            ]
        }
    }

    /// `text` with the token replaced by `[redacted]`.
    pub fn redact(&self, text: &str) -> String {
        match &self.token {
            Some(t) if t.len() >= 4 => text.replace(t.as_str(), "[redacted]"),
            _ => text.to_owned(),
        }
    }
}

/// `git` with `creds` if there are any, else plain `git`.
pub fn git_command(creds: Option<&Credentials>) -> Command {
    match creds {
        Some(c) => c.git_command(),
        None => pons_platform::git::command(),
    }
}

fn expand_home(path: &str) -> String {
    match path.strip_prefix("~/") {
        Some(rest) => pons_platform::home_dir()
            .map(|h| format!("{}/{rest}", pons_platform::paths::to_slash(&h)))
            .unwrap_or_else(|| path.to_owned()),
        None => path.to_owned(),
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

// ---------- GitHub over HTTP ----------

/// A reply: the status and the body, whatever the status.
#[derive(Clone, Debug)]
pub struct HttpReply {
    pub status: u16,
    pub body: String,
}

/// The HTTP Pons talks to GitHub with, so tests can fake it.
pub trait Http: Send + Sync {
    fn get(&self, url: &str, token: Option<&str>) -> Result<HttpReply, String>;
    fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<HttpReply, String>;
    /// Any method with an optional JSON body and bearer token (the GitHub
    /// App's JWT or an installation token).
    fn send(
        &self,
        method: &str,
        url: &str,
        token: Option<&str>,
        json_body: Option<&str>,
    ) -> Result<HttpReply, String> {
        let _ = (token, json_body);
        Err(format!("{method} {url}: not supported by this client"))
    }
}

/// The real client (ureq, rustls).
pub struct UreqHttp {
    agent: ureq::Agent,
}

impl Default for UreqHttp {
    fn default() -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .http_status_as_error(false)
            .build()
            .into();
        Self { agent }
    }
}

impl Http for UreqHttp {
    fn get(&self, url: &str, token: Option<&str>) -> Result<HttpReply, String> {
        forbid_in_tests(url)?;
        let mut req = self
            .agent
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "pons");
        if let Some(token) = token {
            req = req.header("Authorization", &format!("Bearer {token}"));
        }
        let mut res = req.call().map_err(|e| format!("GET {url}: {e}"))?;
        let status = res.status().as_u16();
        let body = res
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("GET {url}: {e}"))?;
        Ok(HttpReply { status, body })
    }

    fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<HttpReply, String> {
        forbid_in_tests(url)?;
        let mut res = self
            .agent
            .post(url)
            .header("Accept", "application/json")
            .header("User-Agent", "pons")
            .send_form(form.iter().copied())
            .map_err(|e| format!("POST {url}: {e}"))?;
        let status = res.status().as_u16();
        let body = res
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("POST {url}: {e}"))?;
        Ok(HttpReply { status, body })
    }

    fn send(
        &self,
        method: &str,
        url: &str,
        token: Option<&str>,
        json_body: Option<&str>,
    ) -> Result<HttpReply, String> {
        forbid_in_tests(url)?;
        let auth = token.map(|t| format!("Bearer {t}"));
        let body = json_body.unwrap_or("");
        let fail = |e: ureq::Error| format!("{method} {url}: {e}");
        macro_rules! headers {
            ($req:expr) => {{
                let mut req = $req
                    .header("Accept", "application/vnd.github+json")
                    .header("X-GitHub-Api-Version", "2022-11-28")
                    .header("User-Agent", "pons");
                if let Some(auth) = &auth {
                    req = req.header("Authorization", auth);
                }
                req
            }};
        }
        let mut res = match method {
            "GET" => headers!(self.agent.get(url)).call(),
            "DELETE" => headers!(self.agent.delete(url)).call(),
            "POST" => headers!(self.agent.post(url))
                .header("Content-Type", "application/json")
                .send(body),
            "PATCH" => headers!(self.agent.patch(url))
                .header("Content-Type", "application/json")
                .send(body),
            "PUT" => headers!(self.agent.put(url))
                .header("Content-Type", "application/json")
                .send(body),
            other => return Err(format!("unsupported method {other}")),
        }
        .map_err(fail)?;
        let status = res.status().as_u16();
        let body = res.body_mut().read_to_string().map_err(fail)?;
        Ok(HttpReply { status, body })
    }
}

/// Under the test kit (`PONS_TEST_FORBID_REAL_AGENTS`), the real client
/// refuses anything but loopback, so a test that forgets its fake fails
/// instead of reaching GitHub.
fn forbid_in_tests(url: &str) -> Result<(), String> {
    if std::env::var_os("PONS_TEST_FORBID_REAL_AGENTS").is_none() {
        return Ok(());
    }
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', ':']).next().unwrap_or_default();
    if matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        Ok(())
    } else {
        Err(format!("tests never reach the network ({url})"))
    }
}

/// The process-wide real client.
pub fn http() -> &'static UreqHttp {
    static HTTP: std::sync::OnceLock<UreqHttp> = std::sync::OnceLock::new();
    HTTP.get_or_init(UreqHttp::default)
}

pub(crate) fn api_base(host: &str) -> String {
    if host == DEFAULT_HOST {
        "https://api.github.com".into()
    } else {
        format!("https://{host}/api/v3")
    }
}

fn json(reply: &HttpReply, what: &str) -> Result<Value, String> {
    serde_json::from_str(&reply.body).map_err(|e| format!("reading {what}: {e}"))
}

/// Who a token belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubUser {
    pub login: String,
    pub name: Option<String>,
    pub email: String,
}

/// `GET /user` (and `/user/emails` when the profile hides the email; the
/// noreply address when that fails too).
pub fn github_user(http: &dyn Http, host: &str, token: &str) -> Result<GithubUser, String> {
    let base = api_base(host);
    let reply = http.get(&format!("{base}/user"), Some(token))?;
    if reply.status == 401 {
        return Err(format!("{host} rejected the token (401)"));
    }
    if reply.status != 200 {
        return Err(format!("{host} answered {} to GET /user", reply.status));
    }
    let user = json(&reply, "GET /user")?;
    let login = user["login"]
        .as_str()
        .ok_or("GET /user has no login")?
        .to_owned();
    let name = user["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut email = user["email"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if email.is_none()
        && let Ok(reply) = http.get(&format!("{base}/user/emails"), Some(token))
        && reply.status == 200
        && let Ok(Value::Array(list)) = json(&reply, "GET /user/emails")
    {
        email = list
            .iter()
            .find(|e| e["primary"].as_bool() == Some(true))
            .and_then(|e| e["email"].as_str())
            .map(str::to_owned);
    }
    let email = email.unwrap_or_else(|| match user["id"].as_u64() {
        Some(id) => format!("{id}+{login}@users.noreply.{host}"),
        None => format!("{login}@users.noreply.{host}"),
    });
    Ok(GithubUser { login, name, email })
}

/// What to call an account made from a token.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NewAccount {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub ssh_key: Option<String>,
    /// Overrides for the commit identity GitHub reports.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}

/// Store an account for `token`, filling login, name and email from GitHub.
pub fn add_with_token(http: &dyn Http, token: &str, new: &NewAccount) -> Result<Account, String> {
    let host = new.host.clone().unwrap_or_else(default_host);
    let user = github_user(http, &host, token)?;
    let id = new.id.clone().unwrap_or_else(|| id_from_login(&user.login));
    let account = Account {
        id,
        label: new.label.clone(),
        name: new
            .name
            .clone()
            .or(user.name)
            .unwrap_or_else(|| user.login.clone()),
        email: new.email.clone().unwrap_or(user.email),
        login: Some(user.login),
        host,
        ssh_key: new.ssh_key.clone(),
        has_token: false,
        created_at: 0,
    };
    add(account, Some(token))
}

// ---------- device flow ----------

/// What to show the person signing in.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LoginStart {
    /// Pass to [`login_poll`]. Not GitHub's device code, which stays here.
    pub login_id: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    /// Seconds to wait between polls.
    pub interval: u64,
}

/// Where a sign-in stands.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LoginPoll {
    /// "pending", "done", "expired" or "denied".
    pub status: String,
    #[serde(default)]
    pub account: Option<Account>,
    pub interval: u64,
}

struct PendingLogin {
    host: String,
    client_id: String,
    device_code: String,
    interval: u64,
    expires: Instant,
    new: NewAccount,
}

fn logins() -> &'static Mutex<HashMap<String, PendingLogin>> {
    static LOGINS: std::sync::OnceLock<Mutex<HashMap<String, PendingLogin>>> =
        std::sync::OnceLock::new();
    LOGINS.get_or_init(Default::default)
}

fn random_id() -> String {
    use sha2::Digest as _;
    let mut h = sha2::Sha256::new();
    h.update(now().to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    h.update(format!("{:?}", Instant::now()).as_bytes());
    let x = 0u8;
    h.update(format!("{:p}", &x).as_bytes());
    h.finalize()
        .iter()
        .take(12)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 32 random hex characters from the OS's secure random source (for
/// one-time states and nonces).
pub(crate) fn random_token() -> String {
    use ring::rand::SecureRandom as _;
    let mut bytes = [0u8; 16];
    if ring::rand::SystemRandom::new().fill(&mut bytes).is_err() {
        return random_id();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Start GitHub's device flow. `client_id` falls back to [`client_id`].
pub fn login_start(
    http: &dyn Http,
    client: Option<&str>,
    new: NewAccount,
) -> Result<LoginStart, String> {
    let client_id = client
        .map(str::to_owned)
        .or_else(client_id)
        .ok_or(
            "signing in needs a GitHub OAuth app's client id: register one (Settings › Developer settings › OAuth Apps, enable device flow) and pass --client-id, or set oauth_client_id in ~/.pons/accounts.toml; or use `pons account import-gh` or `pons account add --token-stdin`",
        )?;
    let host = new.host.clone().unwrap_or_else(default_host);
    let reply = http.post_form(
        &format!("https://{host}/login/device/code"),
        &[("client_id", &client_id), ("scope", OAUTH_SCOPES)],
    )?;
    let v = json(&reply, "the device code reply")?;
    if reply.status != 200 || v.get("error").is_some() {
        return Err(format!(
            "{host} refused device sign-in: {}",
            v["error_description"]
                .as_str()
                .or(v["error"].as_str())
                .unwrap_or(&reply.body)
        ));
    }
    let field = |k: &str| {
        v[k].as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("the device code reply has no {k}"))
    };
    let start = LoginStart {
        login_id: random_id(),
        user_code: field("user_code")?,
        verification_uri: field("verification_uri")?,
        expires_in: v["expires_in"].as_u64().unwrap_or(900),
        interval: v["interval"].as_u64().unwrap_or(5),
    };
    let mut map = logins().lock().map_err(|e| e.to_string())?;
    map.retain(|_, p| p.expires > Instant::now());
    map.insert(
        start.login_id.clone(),
        PendingLogin {
            host,
            client_id,
            device_code: field("device_code")?,
            interval: start.interval,
            expires: Instant::now() + Duration::from_secs(start.expires_in),
            new,
        },
    );
    Ok(start)
}

/// Ask GitHub once whether the person finished signing in. On success the
/// account is stored (token in the keychain) and returned.
pub fn login_poll(http: &dyn Http, login_id: &str) -> Result<LoginPoll, String> {
    let (host, client_id, device_code, interval, expired, new) = {
        let map = logins().lock().map_err(|e| e.to_string())?;
        let p = map
            .get(login_id)
            .ok_or_else(|| format!("no sign-in {login_id:?} in progress"))?;
        (
            p.host.clone(),
            p.client_id.clone(),
            p.device_code.clone(),
            p.interval,
            p.expires <= Instant::now(),
            p.new.clone(),
        )
    };
    let finish = |status: &str, account: Option<Account>, interval: u64| {
        if status != "pending"
            && let Ok(mut map) = logins().lock()
        {
            map.remove(login_id);
        }
        Ok(LoginPoll {
            status: status.into(),
            account,
            interval,
        })
    };
    if expired {
        return finish("expired", None, interval);
    }
    let reply = http.post_form(
        &format!("https://{host}/login/oauth/access_token"),
        &[
            ("client_id", &client_id),
            ("device_code", &device_code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ],
    )?;
    let v = json(&reply, "the sign-in reply")?;
    if let Some(token) = v["access_token"].as_str() {
        let mut new = new;
        new.host = Some(host);
        let account = add_with_token(http, token, &new)?;
        return finish("done", Some(account), interval);
    }
    match v["error"].as_str().unwrap_or("") {
        "authorization_pending" => finish("pending", None, interval),
        "slow_down" => {
            let interval = v["interval"].as_u64().unwrap_or(interval + 5);
            if let Ok(mut map) = logins().lock()
                && let Some(p) = map.get_mut(login_id)
            {
                p.interval = interval;
            }
            finish("pending", None, interval)
        }
        "expired_token" => finish("expired", None, interval),
        "access_denied" => finish("denied", None, interval),
        other => {
            let _ = finish("failed", None, interval);
            Err(format!(
                "sign-in failed: {}",
                v["error_description"].as_str().unwrap_or(other)
            ))
        }
    }
}

// ---------- the GitHub CLI ----------

fn gh_program() -> String {
    std::env::var("PONS_GH")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "gh".to_owned())
}

/// Accounts `gh` is logged into on `host` (`gh auth status`).
pub fn gh_logins(host: Option<&str>) -> Result<Vec<String>, String> {
    gh_logins_with(&gh_program(), host.unwrap_or(DEFAULT_HOST))
}

fn gh_logins_with(program: &str, host: &str) -> Result<Vec<String>, String> {
    let out = Command::new(program)
        .args(["auth", "status", "--hostname", host])
        .env("GH_PROMPT_DISABLED", "1")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("running {program}: {e}"))?;
    // Older gh prints to stderr, newer to stdout.
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(parse_gh_status(&text))
}

fn parse_gh_status(text: &str) -> Vec<String> {
    let mut logins = Vec::new();
    for line in text.lines() {
        // "✓ Logged in to github.com account sw-aron (keyring)"
        // "✓ Logged in to github.com as sw-aron (oauth_token)" (older)
        let Some((_, rest)) = line.split_once("Logged in to ") else {
            continue;
        };
        let mut words = rest.split_whitespace().skip(1);
        let login = match words.next() {
            Some("account") | Some("as") => words.next(),
            _ => None,
        };
        if let Some(login) = login {
            let login = login.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
            if !login.is_empty() && !logins.iter().any(|l| l == login) {
                logins.push(login.to_owned());
            }
        }
    }
    logins
}

/// Copy a `gh` login's token into a Pons account.
pub fn import_gh(http: &dyn Http, user: Option<&str>, new: NewAccount) -> Result<Account, String> {
    import_gh_with(http, &gh_program(), user, new)
}

fn import_gh_with(
    http: &dyn Http,
    program: &str,
    user: Option<&str>,
    new: NewAccount,
) -> Result<Account, String> {
    let host = new.host.clone().unwrap_or_else(default_host);
    let mut cmd = Command::new(program);
    cmd.args(["auth", "token", "--hostname", &host]);
    if let Some(user) = user {
        cmd.args(["--user", user]);
    }
    let out = cmd
        .env("GH_PROMPT_DISABLED", "1")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("running {program}: {e}"))?;
    let token = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || token.is_empty() {
        let stderr = String::from_utf8_lossy(&out.stderr).replace(&token, "[redacted]");
        return Err(format!(
            "`gh auth token` has no token for {}{host}: {}",
            user.map(|u| format!("{u} on ")).unwrap_or_default(),
            stderr.trim()
        ));
    }
    let mut new = new;
    new.host = Some(host);
    let account = add_with_token(http, &token, &new)?;
    if let Some(user) = user
        && account.login.as_deref() != Some(user)
    {
        return Err(format!(
            "gh gave a token for {:?}, not {user:?}",
            account.login
        ));
    }
    Ok(account)
}

// ---------- push permission ----------

/// `(host, owner, repo)` of a remote URL with a host (https, ssh, scp-like).
/// Local paths and `file://` give `None`.
pub fn remote_repo(url: &str) -> Option<(String, String, String)> {
    let url = url.trim().trim_end_matches('/');
    if cfg!(windows) && pons_platform::paths::is_drive_path(url) {
        return None;
    }
    let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if scheme == "file" {
            return None;
        }
        let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
        let (host, path) = rest.split_once('/')?;
        (host.split(':').next().unwrap_or(host), path)
    } else {
        let (user_host, path) = url.split_once(':')?;
        if user_host.contains('/') || user_host.is_empty() {
            return None;
        }
        (user_host.rsplit('@').next().unwrap_or(user_host), path)
    };
    let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() != 2 || host.is_empty() {
        return None;
    }
    let name = parts.pop()?.trim_end_matches(".git").to_owned();
    let owner = parts.pop()?.to_owned();
    let host = host.trim_start_matches("www.").to_ascii_lowercase();
    (!name.is_empty()).then_some((host, owner, name))
}

type PermissionCache = HashMap<(String, String), (Instant, Result<(), String>)>;

fn permission_cache() -> &'static Mutex<PermissionCache> {
    static CACHE: std::sync::OnceLock<Mutex<PermissionCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Before pushing to `remote_url` as `creds`' account: error if GitHub
/// says the account can't push there (no write permission, or can't see the
/// repo). Skipped (Ok) when the remote isn't on the account's host, the
/// account has no token, or GitHub can't be reached. Answers are cached for
/// a few minutes.
pub fn check_push(http: &dyn Http, creds: &Credentials, remote_url: &str) -> Result<(), String> {
    let Some((host, owner, name)) = remote_repo(remote_url) else {
        return Ok(());
    };
    let account = creds.account();
    // An installation token exists only for repos the app is installed on,
    // with contents: write.
    if creds.app {
        return Ok(());
    }
    let Some(token) = creds.token.as_deref() else {
        return Ok(());
    };
    if host != account.host {
        return Ok(());
    }
    let key = (account.id.clone(), format!("{host}/{owner}/{name}"));
    if let Ok(cache) = permission_cache().lock()
        && let Some((at, answer)) = cache.get(&key)
        && at.elapsed() < PERMISSION_TTL
    {
        return answer.clone();
    }
    let who = account.display();
    let reply = match http.get(
        &format!("{}/repos/{owner}/{name}", api_base(&host)),
        Some(token),
    ) {
        Ok(r) => r,
        // Offline or GitHub down: let git try and report its own error.
        Err(_) => return Ok(()),
    };
    let answer = match reply.status {
        200 => {
            let v = json(&reply, "the repository")?;
            if v["permissions"]["push"].as_bool() == Some(false) {
                Err(format!(
                    "git account {who} can't push to {owner}/{name} on {host}: it has no write access. Ask for access, or pick another account with `pons account use <id>`"
                ))
            } else {
                Ok(())
            }
        }
        401 => Err(format!(
            "{host} rejected the token of git account {who} (401); sign in again with `pons account login --id {}`",
            account.id
        )),
        403 | 404 => Err(format!(
            "git account {who} can't see {owner}/{name} on {host} ({}): it may be private to another account. Pick another with `pons account use <id>`",
            reply.status
        )),
        _ => return Ok(()),
    };
    if let Ok(mut cache) = permission_cache().lock() {
        cache.insert(key, (Instant::now(), answer.clone()));
    }
    answer
}

/// [`check_push`] for the repo at `root` and its remote URL, with the real
/// HTTP client. Ok when the repo uses the global setup.
pub fn check_push_for_root(root: &Path, remote_url: &str) -> Result<(), String> {
    match Credentials::for_root(root)? {
        Some(creds) => check_push(http(), &creds, remote_url),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    /// Tests share `$PONS_HOME` and `$PONS_SECRET_BACKEND`; one at a time.
    pub(crate) use crate::TEST_ENV as ENV;

    struct Home {
        _dir: tempfile::TempDir,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    fn home() -> Home {
        let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let secrets = dir.path().join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();
        // SAFETY: tests touching the environment hold ENV.
        unsafe {
            std::env::set_var("PONS_HOME", dir.path());
            std::env::set_var("PONS_SECRET_BACKEND", format!("file:{}", secrets.display()));
            std::env::remove_var("PONS_GITHUB_CLIENT_ID");
        }
        Home {
            _dir: dir,
            _guard: guard,
        }
    }

    fn account(id: &str) -> Account {
        Account {
            id: id.into(),
            label: None,
            name: format!("{id} name"),
            email: format!("{id}@example.com"),
            login: Some(format!("{id}-gh")),
            host: DEFAULT_HOST.into(),
            ssh_key: None,
            has_token: false,
            created_at: 0,
        }
    }

    /// Answers by URL; records what was asked.
    #[derive(Default)]
    struct FakeHttp {
        replies: StdMutex<Vec<(String, u16, String)>>,
        seen: StdMutex<Vec<(String, Option<String>)>>,
    }

    impl FakeHttp {
        fn on(self, url: &str, status: u16, body: &str) -> Self {
            self.replies
                .lock()
                .unwrap()
                .push((url.into(), status, body.into()));
            self
        }
        fn answer(&self, url: &str) -> Result<HttpReply, String> {
            let mut replies = self.replies.lock().unwrap();
            let i = replies
                .iter()
                .position(|(u, _, _)| u == url)
                .ok_or_else(|| format!("unexpected request to {url}"))?;
            // The last reply for a URL repeats; earlier ones are used once.
            let (_, status, body) = if replies.iter().filter(|(u, _, _)| u == url).count() > 1 {
                replies.remove(i)
            } else {
                replies[i].clone()
            };
            Ok(HttpReply { status, body })
        }
        fn count(&self, url: &str) -> usize {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .filter(|(u, _)| u == url)
                .count()
        }
    }

    impl Http for FakeHttp {
        fn get(&self, url: &str, token: Option<&str>) -> Result<HttpReply, String> {
            self.seen
                .lock()
                .unwrap()
                .push((url.into(), token.map(str::to_owned)));
            self.answer(url)
        }
        fn post_form(&self, url: &str, _form: &[(&str, &str)]) -> Result<HttpReply, String> {
            self.seen.lock().unwrap().push((url.into(), None));
            self.answer(url)
        }
    }

    #[test]
    fn store_round_trip_default_and_tokens_stay_out_of_the_file() {
        let _home = home();
        assert!(list().unwrap().is_empty());
        add(account("personal"), Some("ghp_personaltoken123")).unwrap();
        add(account("work"), None).unwrap();
        let all = list().unwrap();
        assert_eq!(all.len(), 2);
        assert!(all[0].default, "the first account is the default");
        assert!(all[0].account.has_token);
        assert!(!all[1].account.has_token);
        let text = std::fs::read_to_string(path()).unwrap();
        assert!(!text.contains("ghp_personaltoken123"), "{text}");
        assert!(text.contains("[[account]]"), "{text}");

        set_default(Some("work")).unwrap();
        assert_eq!(default_id().unwrap().as_deref(), Some("work"));
        assert!(set_default(Some("nope")).is_err());

        // Re-adding keeps the token.
        let mut renamed = account("personal");
        renamed.name = "New Name".into();
        let again = add(renamed, None).unwrap();
        assert!(again.has_token);
        assert_eq!(get("personal").unwrap().name, "New Name");

        assert!(remove("work").unwrap());
        assert!(!remove("work").unwrap());
        assert_eq!(
            default_id().unwrap(),
            None,
            "removing the default clears it"
        );
        assert!(check_id("system").is_err());
        assert!(check_id("Bad Id").is_err());
        assert!(check_id("work.acme-1").is_ok());
    }

    #[test]
    fn resolution_per_repo() {
        let _home = home();
        assert_eq!(resolve(None).unwrap().source, "system");
        assert!(resolve(None).unwrap().account.is_none());
        add(account("personal"), None).unwrap();
        add(account("work"), None).unwrap();
        let r = resolve(None).unwrap();
        assert_eq!(r.source, "default");
        assert_eq!(r.account.unwrap().id, "personal");
        let r = resolve(Some("work")).unwrap();
        assert_eq!(r.source, "repo");
        assert_eq!(r.account.unwrap().id, "work");
        let r = resolve(Some(SYSTEM)).unwrap();
        assert!(r.account.is_none());
        assert!(
            resolve(Some("gone"))
                .unwrap_err()
                .contains("no git account")
        );

        // From a repo's config file.
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join(".pons")).unwrap();
        let mut config = crate::config::RepoConfig::new("r".into(), "main".into());
        config.account = Some("work".into());
        config.save(&repo.path().join(".pons/config.toml")).unwrap();
        assert_eq!(
            resolve_for_root(repo.path()).unwrap().account.unwrap().id,
            "work"
        );
    }

    #[test]
    fn git_and_gh_env_carry_the_token_and_redact_it() {
        let mut a = account("work");
        a.ssh_key = Some("/keys/work key".into());
        let creds = Credentials::with_token(a.clone(), Some("ghp_secretsecret"));
        let args = creds.git_config_args();
        assert_eq!(
            args[0..2],
            ["-c".to_owned(), "credential.helper=".to_owned()]
        );
        assert!(
            !args.join(" ").contains("ghp_secretsecret"),
            "token only in env"
        );
        let env: HashMap<_, _> = creds.git_env().into_iter().collect();
        assert_eq!(env["PONS_GIT_TOKEN"], "ghp_secretsecret");
        assert_eq!(env["PONS_GIT_USERNAME"], "work-gh");
        assert_eq!(env["GIT_TERMINAL_PROMPT"], "0");
        assert_eq!(
            env["GIT_SSH_COMMAND"],
            "ssh -i '/keys/work key' -o IdentitiesOnly=yes"
        );
        assert_eq!(
            creds.gh_env(),
            vec![("GH_TOKEN".to_owned(), "ghp_secretsecret".to_owned())]
        );
        assert_eq!(
            creds.redact("remote: bad ghp_secretsecret!"),
            "remote: bad [redacted]!"
        );
        assert!(!format!("{creds:?}").contains("ghp_secretsecret"));

        let mut ghe = a;
        ghe.host = "ghe.acme.com".into();
        let creds = Credentials::with_token(ghe, Some("tok_enterprise"));
        let env: HashMap<_, _> = creds.gh_env().into_iter().collect();
        assert_eq!(env["GH_HOST"], "ghe.acme.com");
        assert_eq!(env["GH_ENTERPRISE_TOKEN"], "tok_enterprise");

        let none = Credentials::with_token(account("x"), None);
        assert!(none.git_config_args().is_empty());
        assert!(none.gh_env().is_empty());
    }

    /// The helper really answers git, for the account's host only.
    #[test]
    fn credential_helper_answers_git_for_its_host() {
        let creds = Credentials::with_token(account("work"), Some("ghp_helpertoken"));
        let fill = |host: &str| {
            let mut cmd = creds.git_command();
            cmd.args(["credential", "fill"])
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_ASKPASS", "")
                .env("SSH_ASKPASS", "")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn().unwrap();
            use std::io::Write as _;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(format!("protocol=https\nhost={host}\n\n").as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let out = fill("github.com");
        assert!(out.contains("username=work-gh"), "{out}");
        assert!(out.contains("password=ghp_helpertoken"), "{out}");
        let other = fill("evil.example.com");
        assert!(!other.contains("ghp_helpertoken"), "{other}");
    }

    #[test]
    fn remote_urls() {
        let gh = |o: &str, r: &str| Some(("github.com".into(), o.into(), r.into()));
        assert_eq!(
            remote_repo("https://github.com/sw-aron/Pons.git"),
            gh("sw-aron", "Pons")
        );
        assert_eq!(
            remote_repo("git@github.com:sw-aron/Pons.git"),
            gh("sw-aron", "Pons")
        );
        assert_eq!(
            remote_repo("ssh://git@github.com/sw-aron/Pons"),
            gh("sw-aron", "Pons")
        );
        assert_eq!(remote_repo("https://x:y@www.github.com/a/b/"), gh("a", "b"));
        assert_eq!(remote_repo("/tmp/origin.git"), None);
        #[cfg(windows)]
        assert_eq!(remote_repo("C:/me/origin.git"), None);
        // On Unix a single-letter SSH host still means a remote.
        #[cfg(unix)]
        assert_eq!(
            remote_repo("C:/me/origin.git"),
            Some(("c".into(), "me".into(), "origin".into()))
        );
        assert_eq!(remote_repo("file:///tmp/a/b.git"), None);
        assert_eq!(remote_repo("../a/b"), None);
    }

    #[test]
    fn push_permission_is_checked_and_cached() {
        let creds = Credentials::with_token(account("perm-work"), Some("tok_permission"));
        let url = "https://api.github.com/repos/acme/app";
        let http = FakeHttp::default().on(url, 200, r#"{"permissions":{"push":false}}"#);
        let e = check_push(&http, &creds, "git@github.com:acme/app.git").unwrap_err();
        assert!(e.contains("perm-work (@perm-work-gh)"), "{e}");
        assert!(e.contains("acme/app"), "{e}");
        // Cached: no second request.
        assert!(check_push(&http, &creds, "https://github.com/acme/app").is_err());
        assert_eq!(http.count(url), 1);
        assert_eq!(
            http.seen.lock().unwrap()[0].1.as_deref(),
            Some("tok_permission")
        );

        let creds = Credentials::with_token(account("perm-ok"), Some("tok_ok"));
        let http = FakeHttp::default()
            .on(url, 200, r#"{"permissions":{"push":true}}"#)
            .on("https://api.github.com/repos/acme/secret", 404, "{}");
        assert!(check_push(&http, &creds, "https://github.com/acme/app").is_ok());
        let e = check_push(&http, &creds, "https://github.com/acme/secret").unwrap_err();
        assert!(e.contains("can't see acme/secret"), "{e}");
        // Not GitHub, or another host: nothing asked.
        assert!(check_push(&http, &creds, "/tmp/origin.git").is_ok());
        assert!(check_push(&http, &creds, "https://gitlab.com/a/b").is_ok());
        // No token: can't ask, don't block.
        let bare = Credentials::with_token(account("perm-none"), None);
        assert!(check_push(&http, &bare, "https://github.com/acme/secret").is_ok());
    }

    #[test]
    fn device_flow_signs_in_and_stores_the_account() {
        let _home = home();
        let http = FakeHttp::default()
            .on(
                "https://github.com/login/device/code",
                200,
                r#"{"device_code":"dev123","user_code":"ABCD-1234","verification_uri":"https://github.com/login/device","expires_in":900,"interval":5}"#,
            )
            .on(
                "https://github.com/login/oauth/access_token",
                200,
                r#"{"error":"authorization_pending"}"#,
            )
            .on(
                "https://github.com/login/oauth/access_token",
                200,
                r#"{"access_token":"gho_devicetoken","token_type":"bearer"}"#,
            )
            .on(
                "https://api.github.com/user",
                200,
                r#"{"login":"Work-Me","name":"Work Me","email":null,"id":42}"#,
            )
            .on(
                "https://api.github.com/user/emails",
                200,
                r#"[{"email":"other@x.com","primary":false},{"email":"me@work.com","primary":true}]"#,
            );
        assert!(
            login_start(&http, None, NewAccount::default()).is_err(),
            "no client id"
        );
        let start = login_start(&http, Some("client-1"), NewAccount::default()).unwrap();
        assert_eq!(start.user_code, "ABCD-1234");
        assert_ne!(start.login_id, "dev123", "the device code stays here");
        let poll = login_poll(&http, &start.login_id).unwrap();
        assert_eq!(poll.status, "pending");
        let poll = login_poll(&http, &start.login_id).unwrap();
        assert_eq!(poll.status, "done");
        let account = poll.account.unwrap();
        assert_eq!(account.id, "work-me");
        assert_eq!(account.login.as_deref(), Some("Work-Me"));
        assert_eq!(account.email, "me@work.com");
        assert!(account.has_token);
        assert!(
            !serde_json::to_string(&poll.interval)
                .unwrap()
                .contains("gho_")
        );
        assert!(login_poll(&http, &start.login_id).is_err(), "finished");
        let creds = Credentials::load(&get("work-me").unwrap()).unwrap();
        assert_eq!(creds.gh_env()[0].1, "gho_devicetoken");
    }

    #[test]
    fn gh_status_parsing_and_import() {
        let text = "github.com\n  ✓ Logged in to github.com account sw-aron (keyring)\n  - Active account: true\n\n  ✓ Logged in to github.com account work-person (keyring)\n  ✓ Logged in to github.com as old-style (oauth_token)\n";
        assert_eq!(
            parse_gh_status(text),
            vec!["sw-aron", "work-person", "old-style"]
        );
        if cfg!(windows) {
            return; // The fake below is an `sh` script.
        }

        let _home = home();
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("gh");
        std::fs::write(
            &fake,
            "#!/bin/sh\nif [ \"$1 $2\" = \"auth token\" ]; then echo ghp_fromgh_$6; exit 0; fi\necho '✓ Logged in to github.com account sw-aron (keyring)' >&2\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let program = fake.to_str().unwrap();
        assert_eq!(
            gh_logins_with(program, "github.com").unwrap(),
            vec!["sw-aron"]
        );
        let http = FakeHttp::default().on(
            "https://api.github.com/user",
            200,
            r#"{"login":"sw-aron","name":"Aron","email":"a@x.com"}"#,
        );
        let account =
            import_gh_with(&http, program, Some("sw-aron"), NewAccount::default()).unwrap();
        assert_eq!(account.id, "sw-aron");
        assert_eq!(
            http.seen.lock().unwrap()[0].1.as_deref(),
            Some("ghp_fromgh_sw-aron")
        );
        let creds = Credentials::load(&account).unwrap();
        assert_eq!(creds.gh_env()[0].1, "ghp_fromgh_sw-aron");
    }
}
