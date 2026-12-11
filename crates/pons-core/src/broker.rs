//! The secrets broker: agents get references to secrets, and Pons injects
//! the real values only into the processes it starts.
//!
//! Values live in the OS keychain (the macOS login keychain through the
//! `security` tool, the Secret Service through `secret-tool` on Linux, or
//! Windows Credential Manager), never in a Pons file. Pons keeps only metadata
//! in `~/.pons/secrets.toml`: each secret's name, description, scope (global
//! or a list of repos), created and rotated times, a version that rotation
//! bumps, and its grants.
//!
//! A grant names who gets a secret injected when Pons starts a process for
//! them: `agent:claude` (any model), `agent:claude@<model>`, `agent:codex`,
//! `lane:<name>`, or `all-agents`. A person running `pons secret run` gets
//! every secret in scope; an agent gets only what it was granted.
//!
//! There is deliberately no function here that hands a value to a caller
//! other than through an [`Injection`], which redacts as well as injects.
//!
//! `PONS_SECRET_BACKEND=file:<dir>` stores values as plain files in `<dir>`.
//! It is **insecure and only for tests** (CI has no keychain).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

mod split;
pub use split::MAX_VALUE_LEN;

/// The keychain service every Pons secret is stored under.
pub const SERVICE: &str = "pons";

/// Values shorter than this are never redacted or scanned for: replacing
/// every "1234" in a log would make it unreadable and mean nothing.
pub const MIN_REDACT_LEN: usize = 8;

/// One secret's metadata (never its value).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretMeta {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Available in every repo.
    #[serde(default)]
    pub global: bool,
    /// Repo roots it is available in (when not global).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds of the last `rotate` (or `set` over an existing value).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotated_at: Option<i64>,
    /// Starts at 1; every rotation adds one. Runs record the version they got.
    #[serde(default = "one")]
    pub version: u32,
    /// Selectors: `agent:<name>[@model]`, `lane:<name>`, `all-agents`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<String>,
}

fn one() -> u32 {
    1
}

impl SecretMeta {
    /// "global" or the repo paths, comma separated.
    pub fn scope_label(&self) -> String {
        if self.global {
            "global".to_owned()
        } else {
            self.repos.join(", ")
        }
    }

    /// Whether the secret is available in `repo` (None: outside any repo).
    pub fn in_scope(&self, repo: Option<&Path>) -> bool {
        if self.global {
            return true;
        }
        let Some(repo) = repo else {
            return false;
        };
        let repo = canonical(repo);
        self.repos.iter().any(|r| Path::new(r) == repo)
    }

    /// Whether a grant covers `who`. People are not matched here (see
    /// [`select`]); `lane:` grants match agents and people alike.
    pub fn granted_to(&self, who: &Who) -> bool {
        self.grants.iter().any(|g| selector_matches(g, who))
    }
}

/// Who a process is started for.
#[derive(Clone, Copy, Debug)]
pub struct Who<'a> {
    /// The actor, e.g. `agent:claude@claude-opus-5-5` or `human:aron`.
    pub actor: &'a str,
    /// The lane the process works in, if any.
    pub lane: Option<&'a str>,
}

impl Who<'_> {
    pub fn is_agent(&self) -> bool {
        !self.actor.starts_with("human:")
    }
}

fn selector_matches(selector: &str, who: &Who) -> bool {
    if selector == "all-agents" {
        return who.is_agent();
    }
    if let Some(lane) = selector.strip_prefix("lane:") {
        return who.lane == Some(lane);
    }
    if let Some(agent) = selector.strip_prefix("agent:") {
        let Some(actor) = who.actor.strip_prefix("agent:") else {
            return false;
        };
        if agent.contains('@') {
            return actor == agent;
        }
        return actor.split('@').next() == Some(agent);
    }
    false
}

/// Check a grant selector's form.
pub fn check_selector(selector: &str) -> Result<(), String> {
    let ok = selector == "all-agents"
        || selector
            .strip_prefix("agent:")
            .or_else(|| selector.strip_prefix("lane:"))
            .is_some_and(|rest| !rest.is_empty() && !rest.contains(char::is_whitespace));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid grant {selector:?}: use agent:<name> (e.g. agent:claude, agent:codex, agent:claude@<model>), lane:<name> or all-agents"
        ))
    }
}

/// Secret names are environment variable names.
pub fn check_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid secret name {name:?}: use an environment variable name (letters, digits and '_', not starting with a digit)"
        ))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SecretsFile {
    #[serde(default, rename = "secret")]
    secrets: Vec<SecretMeta>,
}

/// `~/.pons/secrets.toml` (or under `$PONS_HOME`).
pub fn metadata_path() -> PathBuf {
    crate::registry::pons_home().join("secrets.toml")
}

fn read_file() -> Result<SecretsFile, String> {
    let path = metadata_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SecretsFile::default()),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

fn write_file(file: &SecretsFile) -> Result<(), String> {
    let path = metadata_path();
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

fn canonical(path: &Path) -> PathBuf {
    pons_platform::paths::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// Every secret's metadata, sorted by name.
pub fn list() -> Result<Vec<SecretMeta>, String> {
    let mut secrets = read_file()?.secrets;
    secrets.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(secrets)
}

/// One secret's metadata.
pub fn get_meta(name: &str) -> Result<SecretMeta, String> {
    list()?
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| format!("no secret named {name:?} (see `pons secret list`)"))
}

/// Where `set` puts a secret.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SetScope {
    /// New secrets: global. Existing ones keep their scope.
    #[default]
    Keep,
    Global,
    /// Add this repo root to the secret's repos.
    Repo(PathBuf),
}

/// Store a value and its metadata. Setting an existing secret replaces its
/// value (a rotation: the version goes up) and widens its scope if asked.
pub fn set(
    name: &str,
    value: &str,
    scope: &SetScope,
    description: Option<&str>,
) -> Result<SecretMeta, String> {
    check_name(name)?;
    if value.is_empty() {
        return Err(format!("refusing to store an empty value for {name}"));
    }
    let backend = Backend::from_env()?;
    let mut file = read_file()?;
    backend.store(name, value)?;
    let now = now();
    let index = match file.secrets.iter().position(|s| s.name == name) {
        Some(i) => {
            let s = &mut file.secrets[i];
            s.version += 1;
            s.rotated_at = Some(now);
            i
        }
        None => {
            file.secrets.push(SecretMeta {
                name: name.to_owned(),
                description: None,
                global: matches!(scope, SetScope::Keep),
                repos: Vec::new(),
                created_at: now,
                rotated_at: None,
                version: 1,
                grants: Vec::new(),
            });
            file.secrets.len() - 1
        }
    };
    let s = &mut file.secrets[index];
    match scope {
        SetScope::Keep => {}
        SetScope::Global => {
            s.global = true;
            s.repos.clear();
        }
        SetScope::Repo(root) => {
            let root = canonical(root).to_string_lossy().into_owned();
            if !s.global && !s.repos.contains(&root) {
                s.repos.push(root);
            }
        }
    }
    if let Some(d) = description {
        s.description = Some(d.to_owned()).filter(|d| !d.trim().is_empty());
    }
    let meta = s.clone();
    write_file(&file)?;
    Ok(meta)
}

/// Replace an existing secret's value; runs started before keep the old one
/// and show as stale.
pub fn rotate(name: &str, value: &str) -> Result<SecretMeta, String> {
    get_meta(name)?;
    set(name, value, &SetScope::Keep, None)
}

/// Delete a secret's value and metadata. False if it didn't exist.
pub fn remove(name: &str) -> Result<bool, String> {
    let mut file = read_file()?;
    let before = file.secrets.len();
    file.secrets.retain(|s| s.name != name);
    if file.secrets.len() == before {
        return Ok(false);
    }
    Backend::from_env()?.delete(name)?;
    write_file(&file)?;
    Ok(true)
}

/// Add a grant. Granting twice is a no-op.
pub fn grant(name: &str, selector: &str) -> Result<SecretMeta, String> {
    check_selector(selector)?;
    update(name, |s| {
        if !s.grants.iter().any(|g| g == selector) {
            s.grants.push(selector.to_owned());
        }
    })
}

/// Remove a grant. New runs stop getting the secret at once.
pub fn revoke(name: &str, selector: &str) -> Result<SecretMeta, String> {
    let meta = get_meta(name)?;
    if !meta.grants.iter().any(|g| g == selector) {
        return Err(format!(
            "{name} has no grant {selector:?} (grants: {})",
            if meta.grants.is_empty() {
                "none".to_owned()
            } else {
                meta.grants.join(", ")
            }
        ));
    }
    update(name, |s| s.grants.retain(|g| g != selector))
}

fn update(name: &str, change: impl FnOnce(&mut SecretMeta)) -> Result<SecretMeta, String> {
    let mut file = read_file()?;
    let s = file
        .secrets
        .iter_mut()
        .find(|s| s.name == name)
        .ok_or_else(|| format!("no secret named {name:?} (see `pons secret list`)"))?;
    change(s);
    let meta = s.clone();
    write_file(&file)?;
    Ok(meta)
}

/// The secrets a process started for `who` in `repo` gets: everything in
/// scope for a person, what was granted for an agent.
pub fn select(repo: Option<&Path>, who: &Who) -> Result<Vec<SecretMeta>, String> {
    Ok(list()?
        .into_iter()
        .filter(|s| s.in_scope(repo) && (!who.is_agent() || s.granted_to(who)))
        .collect())
}

/// The secrets in scope for `repo` with one of `names`.
pub fn select_named(repo: Option<&Path>, names: &[String]) -> Result<Vec<SecretMeta>, String> {
    Ok(list()?
        .into_iter()
        .filter(|s| s.in_scope(repo) && names.contains(&s.name))
        .collect())
}

/// Every secret in scope for `repo`.
pub fn select_in_scope(repo: Option<&Path>) -> Result<Vec<SecretMeta>, String> {
    Ok(list()?.into_iter().filter(|s| s.in_scope(repo)).collect())
}

/// The value of secret `name`, for a bearer token `ponsd` sends on the
/// owner's behalf: an MCP connection's `Authorization` header (see
/// [`crate::mcp_connections::authorization`]). It stays in this crate; no
/// chat or agent process ever gets it.
pub(crate) fn fetch_for_header(name: &str) -> Result<Option<String>, String> {
    Backend::from_env()?.fetch(name)
}

/// A secret Pons injected, with its value.
#[derive(Clone)]
pub struct Injected {
    pub name: String,
    pub version: u32,
    value: String,
}

/// Name and version of an injected secret, kept with a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRef {
    pub name: String,
    pub version: u32,
}

/// Secret values ready to go into a process's environment, and to be
/// redacted from whatever that process prints.
#[derive(Clone, Default)]
pub struct Injection {
    vars: Vec<Injected>,
    /// Selected secrets whose value is missing from the keychain.
    pub missing: Vec<String>,
}

impl std::fmt::Debug for Injection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print values.
        f.debug_struct("Injection")
            .field("names", &self.names())
            .field("missing", &self.missing)
            .finish()
    }
}

impl Injection {
    /// Read the values of `secrets` from the keychain. Nothing is read when
    /// `secrets` is empty, so having no secrets needs no keychain.
    pub fn load(secrets: &[SecretMeta]) -> Result<Self, String> {
        let mut out = Injection::default();
        if secrets.is_empty() {
            return Ok(out);
        }
        let backend = Backend::from_env()?;
        for s in secrets {
            match backend.fetch(&s.name)? {
                Some(value) => out.vars.push(Injected {
                    name: s.name.clone(),
                    version: s.version,
                    value,
                }),
                None => out.missing.push(s.name.clone()),
            }
        }
        Ok(out)
    }

    pub fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }

    pub fn names(&self) -> Vec<String> {
        self.vars.iter().map(|v| v.name.clone()).collect()
    }

    pub fn refs(&self) -> Vec<SecretRef> {
        self.vars
            .iter()
            .map(|v| SecretRef {
                name: v.name.clone(),
                version: v.version,
            })
            .collect()
    }

    /// Set every value as an environment variable of `command`.
    pub fn apply(&self, command: &mut Command) {
        for v in &self.vars {
            command.env(&v.name, &v.value);
        }
    }

    /// Merge another injection (its values win for the same name).
    pub fn extend(&mut self, other: Injection) {
        for v in other.vars {
            self.vars.retain(|x| x.name != v.name);
            self.vars.push(v);
        }
        for m in other.missing {
            if !self.missing.contains(&m) {
                self.missing.push(m);
            }
        }
    }

    /// Replace every injected value in `text` with `[secret:NAME]`.
    pub fn redact(&self, text: &str) -> String {
        redact_with(
            text,
            self.vars
                .iter()
                .map(|v| (v.name.as_str(), v.value.as_str())),
        )
    }

    /// Whether `text` contains a value (or a line of one, see
    /// [`needles`]); returns the secret's name.
    pub fn find_in(&self, text: &str) -> Option<&str> {
        self.vars
            .iter()
            .find(|v| needles(&v.value).any(|n| text.contains(n)))
            .map(|v| v.name.as_str())
    }
}

/// What gives a value away in some text: the value itself and, for one of
/// several lines (a PEM key), each of its lines too (without a `\r`), since
/// a command may print only some of them. The value must be at least
/// [`MIN_REDACT_LEN`] bytes; its nonempty lines may be shorter (a PEM's
/// final body line often is). A PEM block's `-----BEGIN …-----`/
/// `-----END …-----` lines say nothing secret and are left.
fn needles(value: &str) -> impl Iterator<Item = &str> {
    let redact = value.len() >= MIN_REDACT_LEN;
    let lines = (redact && value.contains('\n')).then(|| {
        value.lines().map(|l| l.trim_end_matches('\r')).filter(|l| {
            let line = l.trim();
            !l.is_empty()
                && !((line.starts_with("-----BEGIN ") || line.starts_with("-----END "))
                    && line.ends_with("-----"))
        })
    });
    redact
        .then_some(value)
        .into_iter()
        .chain(lines.into_iter().flatten())
}

/// Replace each value (at least [`MIN_REDACT_LEN`] bytes) with `[secret:NAME]`,
/// longest first so a value containing another is replaced whole. A value
/// of several lines is also replaced line by line ([`needles`]).
pub fn redact_with<'a>(text: &str, values: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let mut pairs: Vec<(&str, &str)> = values
        .flat_map(|(name, value)| needles(value).map(move |n| (name, n)))
        .collect();
    if pairs.is_empty() {
        return text.to_owned();
    }
    pairs.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
    let mut out = text.to_owned();
    for (name, value) in pairs {
        if out.contains(value) {
            out = out.replace(value, &format!("[secret:{name}]"));
        }
    }
    out
}

/// Where values are kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    /// macOS login keychain through `security`.
    MacKeychain,
    /// Secret Service (GNOME Keyring, KWallet) through `secret-tool`.
    SecretTool,
    /// Windows Credential Manager.
    WindowsCredentials,
    /// Plain files in a directory. Insecure; for tests only.
    File(PathBuf),
}

impl Backend {
    /// `$PONS_SECRET_BACKEND` (`keychain` or `file:<dir>`), else the OS keychain.
    pub fn from_env() -> Result<Self, String> {
        match std::env::var("PONS_SECRET_BACKEND") {
            Ok(v) if v.starts_with("file:") => Ok(Backend::File(PathBuf::from(&v[5..]))),
            Ok(v) if v.is_empty() || v == "keychain" => Self::os(),
            Ok(other) => Err(format!(
                "PONS_SECRET_BACKEND={other:?} is not a backend (use \"keychain\", or \"file:<dir>\" in tests)"
            )),
            Err(_) => Self::os(),
        }
    }

    fn os() -> Result<Self, String> {
        if cfg!(target_os = "macos") {
            Ok(Backend::MacKeychain)
        } else if cfg!(target_os = "linux") {
            Ok(Backend::SecretTool)
        } else if cfg!(windows) {
            Ok(Backend::WindowsCredentials)
        } else {
            Err("no keychain backend for this OS: Pons stores secrets in the macOS keychain, the Linux Secret Service or Windows Credential Manager".into())
        }
    }

    pub fn label(&self) -> String {
        match self {
            Backend::MacKeychain => "macOS keychain".into(),
            Backend::SecretTool => "Secret Service (secret-tool)".into(),
            Backend::WindowsCredentials => "Windows Credential Manager".into(),
            Backend::File(dir) => format!("files in {} (insecure, tests only)", dir.display()),
        }
    }

    /// Store `value` as `name`, replacing what's there: in one keychain item
    /// if it fits, else in numbered parts ([`split`]). Errors never hold the
    /// value.
    pub(crate) fn store(&self, name: &str, value: &str) -> Result<(), String> {
        split::store(self, name, value).map_err(|e| without_value(&e, value))
    }

    /// The value stored as `name`, joined from its parts if it has them.
    pub(crate) fn fetch(&self, name: &str) -> Result<Option<String>, String> {
        split::fetch(self, name)
    }

    /// Delete `name` and all its parts (missing is fine).
    pub(crate) fn delete(&self, name: &str) -> Result<(), String> {
        split::delete(self, name)
    }

    /// The longest value one item holds, in bytes.
    fn item_max(&self, name: &str) -> usize {
        match self {
            Backend::MacKeychain => mac_keychain::room(SERVICE, name),
            Backend::SecretTool => usize::MAX,
            Backend::WindowsCredentials => WINDOWS_ITEM_MAX,
            Backend::File(_) => FILE_ITEM_MAX,
        }
    }

    fn store_item(&self, name: &str, value: &str) -> Result<(), String> {
        match self {
            Backend::MacKeychain => mac_keychain::store(SERVICE, name, value),
            Backend::SecretTool => {
                let label = format!("--label=pons:{name}");
                let out = run_with_stdin(
                    "secret-tool",
                    &["store", &label, "service", SERVICE, "account", name],
                    value,
                )?;
                if !out.status.success() {
                    return Err(format!(
                        "storing {name} with secret-tool failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
                Ok(())
            }
            Backend::WindowsCredentials => windows_credentials::store(name, value),
            Backend::File(dir) => {
                if dir.join(FAIL_STORE).exists() {
                    return Err(format!("storing {name}: failing on purpose ({FAIL_STORE})"));
                }
                std::fs::create_dir_all(dir)
                    .map_err(|e| format!("creating {}: {e}", dir.display()))?;
                let path = dir.join(&*file_name(name));
                pons_platform::private::write(&path, value)
                    .map_err(|e| format!("writing {}: {e}", path.display()))?;
                if dir.join(FAIL_STORE_AFTER).exists() {
                    return Err(format!(
                        "storing {name}: written, then failing on purpose ({FAIL_STORE_AFTER})"
                    ));
                }
                Ok(())
            }
        }
    }

    fn fetch_item(&self, name: &str) -> Result<Option<String>, String> {
        match self {
            Backend::MacKeychain => mac_keychain::fetch(SERVICE, name),
            Backend::SecretTool => {
                let out = run_with_stdin(
                    "secret-tool",
                    &["lookup", "service", SERVICE, "account", name],
                    "",
                )?;
                if !out.status.success() {
                    // secret-tool exits 1 with no output for a missing item.
                    if out.stderr.is_empty() {
                        return Ok(None);
                    }
                    return Err(format!(
                        "reading {name} with secret-tool failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
                Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
            }
            Backend::WindowsCredentials => windows_credentials::fetch(name),
            Backend::File(dir) => match std::fs::read_to_string(dir.join(&*file_name(name))) {
                Ok(v) => Ok(Some(v)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!("reading {name}: {e}")),
            },
        }
    }

    fn delete_item(&self, name: &str) -> Result<(), String> {
        match self {
            Backend::MacKeychain => mac_keychain::delete(SERVICE, name),
            Backend::SecretTool => secret_tool_delete("secret-tool", name),
            Backend::WindowsCredentials => windows_credentials::delete(name),
            Backend::File(dir) => {
                if dir.join(FAIL_DELETE).exists() {
                    return Err(format!(
                        "deleting {name}: failing on purpose ({FAIL_DELETE})"
                    ));
                }
                match std::fs::remove_file(dir.join(&*file_name(name))) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(format!("deleting {name}: {e}")),
                }
            }
        }
    }
}

impl split::Items for Backend {
    fn item_max(&self, account: &str) -> usize {
        Backend::item_max(self, account)
    }
    fn store_item(&self, account: &str, value: &str) -> Result<(), String> {
        Backend::store_item(self, account, value)
    }
    fn fetch_item(&self, account: &str) -> Result<Option<String>, String> {
        Backend::fetch_item(self, account)
    }
    fn delete_item(&self, account: &str) -> Result<(), String> {
        Backend::delete_item(self, account)
    }
}

/// The longest command line `security -i` reads, in bytes, without its line
/// break. A longer one is cut there and the rest run as another command,
/// which stores part of a value and echoes the rest in an error.
const MAC_LINE_MAX: usize = 4095;

/// The longest value a Windows credential holds (`CRED_MAX_CREDENTIAL_BLOB_SIZE`).
const WINDOWS_ITEM_MAX: usize = 2560;

/// The longest value one item of the file backend (tests only) holds: about
/// as much as the macOS keychain's, so tests split values where macOS does.
pub const FILE_ITEM_MAX: usize = 2000;

/// One macOS keychain item at a time, through `security`, under `service`
/// (always [`SERVICE`] but in a test that uses a throwaway one).
mod mac_keychain {
    use super::{MAC_LINE_MAX, parse_security_password, run_with_stdin};

    /// The `security -i` command that stores hex-encoded `hex` as `name`.
    fn add_command(service: &str, name: &str, hex: &str) -> String {
        format!("add-generic-password -U -s {service} -a {name} -l {service}:{name} -X {hex}")
    }

    /// The longest value one item under `name` takes through `security -i`:
    /// what's left of a line, hex encoded.
    pub fn room(service: &str, name: &str) -> usize {
        MAC_LINE_MAX.saturating_sub(add_command(service, name, "").len()) / 2
    }

    /// The `security -i` command that stores `value` as `name`, or why it
    /// can't (too long for one line; [`super::Backend::store`] splits values
    /// so that never happens). The error never holds the value.
    pub fn add_line(service: &str, name: &str, value: &str) -> Result<String, String> {
        let hex: String = value.bytes().map(|b| format!("{b:02x}")).collect();
        let line = add_command(service, name, &hex);
        if line.len() > MAC_LINE_MAX {
            return Err(format!(
                "storing {name} in the keychain failed: the value is {} bytes, and one keychain item takes at most {} \
                 (nothing was stored)",
                value.len(),
                room(service, name)
            ));
        }
        Ok(line + "\n")
    }

    pub fn store(service: &str, name: &str, value: &str) -> Result<(), String> {
        // The value goes in on stdin, hex encoded, so it is never in any
        // process's arguments.
        let line = add_line(service, name, value)?;
        let out = run_with_stdin("security", &["-i"], &line)?;
        if !out.status.success() || !out.stderr.is_empty() {
            return Err(format!(
                "storing {name} in the keychain failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(())
    }

    pub fn fetch(service: &str, name: &str) -> Result<Option<String>, String> {
        let out = run_with_stdin(
            "security",
            &["find-generic-password", "-s", service, "-a", name, "-g"],
            "",
        )?;
        if out.status.code() == Some(44) {
            return Ok(None);
        }
        if !out.status.success() {
            return Err(format!(
                "reading {name} from the keychain failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        parse_security_password(&String::from_utf8_lossy(&out.stderr))
            .map(Some)
            .ok_or_else(|| format!("could not read {name} from the keychain's reply"))
    }

    pub fn delete(service: &str, name: &str) -> Result<(), String> {
        let out = run_with_stdin(
            "security",
            &["delete-generic-password", "-s", service, "-a", name],
            "",
        )?;
        if out.status.success() || out.status.code() == Some(44) {
            Ok(())
        } else {
            Err(format!(
                "deleting {name} from the keychain failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
}

// The file backend (tests only) fails on purpose while one of these files is
// in its directory, so tests can see what Pons does when a keychain fails.
// Secret names and keychain accounts never start with a dot.
/// Stores fail and write nothing.
pub const FAIL_STORE: &str = ".pons-fail-store";
/// Stores write the value, then report a failure (an ambiguous outcome).
pub const FAIL_STORE_AFTER: &str = ".pons-fail-store-after";
/// Deletes fail and keep the value.
pub const FAIL_DELETE: &str = ".pons-fail-delete";

/// `secret-tool clear`, then a lookup to confirm the item is gone: `clear`'s
/// exit status alone (or its silence) isn't proof, and a failed delete must
/// be kept and retried, not taken for done. `program` is `secret-tool`
/// (another in tests). Errors never hold a value: the lookup's output (the
/// value, if it's still there) is dropped.
fn secret_tool_delete(program: &str, name: &str) -> Result<(), String> {
    let cleared = run_with_stdin(program, &["clear", "service", SERVICE, "account", name], "")?;
    let looked = run_with_stdin(
        program,
        &["lookup", "service", SERVICE, "account", name],
        "",
    )
    .map_err(|e| format!("deleting {name} with secret-tool: couldn't check it's gone ({e})"))?;
    // secret-tool exits 1 with no output for a missing item. Only that is
    // proof it's gone: a signal, another exit code or any output (a lookup
    // error) leaves the outcome unknown, so the delete is kept and retried.
    if looked.status.code() == Some(1) && looked.stdout.is_empty() && looked.stderr.is_empty() {
        return Ok(());
    }
    let why = if looked.status.success() {
        "it's still there".to_owned()
    } else {
        "couldn't check it's gone".to_owned()
    };
    let stderr = String::from_utf8_lossy(&cleared.stderr);
    Err(format!(
        "deleting {name} with secret-tool failed ({why}; clear exited {}){}",
        cleared
            .status
            .code()
            .map_or_else(|| "on a signal".to_owned(), |c| c.to_string()),
        if stderr.trim().is_empty() {
            String::new()
        } else {
            format!(": {}", stderr.trim())
        }
    ))
}

/// The file backend's file for a secret. Pons's own secrets have `:` in
/// their names, which on Windows would write a hidden stream of another file.
fn file_name(name: &str) -> std::borrow::Cow<'_, str> {
    if cfg!(windows) && name.contains(':') {
        return name.replace(':', "%3a").into();
    }
    name.into()
}

/// Secrets in Windows Credential Manager, as `pons/<name>~<hash>`: its names
/// ignore case and ours don't, so the hash keeps `KEY` and `key` apart.
#[cfg(windows)]
mod windows_credentials {
    use pons_platform::credentials;

    const _: () = assert!(super::WINDOWS_ITEM_MAX == credentials::MAX_LEN);

    fn target(name: &str) -> String {
        let hash = crate::remote::hash_token(name);
        format!("{}/{name}~{}", super::SERVICE, &hash[..8])
    }

    pub fn store(name: &str, value: &str) -> Result<(), String> {
        credentials::store(&target(name), name, value.as_bytes())
            .map_err(|e| format!("storing {name} in Windows Credential Manager failed: {e}"))
    }

    pub fn fetch(name: &str) -> Result<Option<String>, String> {
        let read = credentials::fetch(&target(name))
            .map_err(|e| format!("reading {name} from Windows Credential Manager failed: {e}"))?;
        read.map(|bytes| {
            String::from_utf8(bytes)
                .map_err(|_| format!("{name} in Windows Credential Manager isn't text"))
        })
        .transpose()
    }

    pub fn delete(name: &str) -> Result<(), String> {
        credentials::delete(&target(name))
            .map_err(|e| format!("deleting {name} from Windows Credential Manager failed: {e}"))
    }
}

#[cfg(not(windows))]
mod windows_credentials {
    fn unavailable<T>() -> Result<T, String> {
        Err("Windows Credential Manager is only on Windows".into())
    }

    pub fn store(_: &str, _: &str) -> Result<(), String> {
        unavailable()
    }

    pub fn fetch(_: &str) -> Result<Option<String>, String> {
        unavailable()
    }

    pub fn delete(_: &str) -> Result<(), String> {
        unavailable()
    }
}

/// Store a raw keychain item under Pons's service, outside the broker's
/// metadata (so it is never listed, granted or injected). For credentials
/// Pons itself uses, such as cloud host tokens (`crate::cloud`).
pub(crate) fn raw_store(account: &str, value: &str) -> Result<(), String> {
    Backend::from_env()?.store(account, value)
}

/// Read a raw keychain item stored by [`raw_store`].
pub(crate) fn raw_fetch(account: &str) -> Result<Option<String>, String> {
    Backend::from_env()?.fetch(account)
}

/// Delete a raw keychain item (missing is fine).
pub(crate) fn raw_delete(account: &str) -> Result<(), String> {
    Backend::from_env()?.delete(account)
}

// ---------- secrets the owner saves from a chat's request card (L120) ----------
//
// Each one is its own keychain item, under an account no other secret uses
// (`pasted:<id>-<random>`, see [`pasted_account`]), outside `secrets.toml`:
// it is never listed, granted or injected when an agent starts. Its record
// (name, reason, scope, expiry; never the value) is kept by
// `pons_api::chat::secrets`. Its value only ever leaves the keychain into an
// [`Injection`] for one command.

/// The prefix of every chat-saved secret's keychain account.
pub const PASTED_PREFIX: &str = "pasted:";

/// The shortest value a card accepts, in bytes: shorter ones would match
/// ordinary text, so a command's output couldn't be scrubbed of them.
pub const PASTED_MIN_LEN: usize = MIN_REDACT_LEN;

/// The longest value a card accepts, in bytes.
pub const PASTED_MAX_LEN: usize = 16 * 1024;

/// A value on its way from a masked field to the keychain. It is never
/// printed: `Debug` shows `(hidden)`. It serializes as the plain string only
/// so a fill can travel from the app to the computer whose keychain keeps it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretValue(String);

impl SecretValue {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value as it's kept: a one-line value without the line breaks a
    /// paste often brings at its end; a value of several lines (a PEM key)
    /// exactly as given, since some (OpenSSH private keys) need their last
    /// line break.
    fn trimmed(&self) -> &str {
        let one_line = self.0.trim_end_matches(['\n', '\r']);
        if one_line.contains('\n') {
            &self.0
        } else {
            one_line
        }
    }

    /// Why this value can't be saved from a card, or `None`. Never quotes it.
    pub fn problem(&self) -> Option<String> {
        let v = self.trimmed();
        if v.is_empty() {
            return Some("no value given".into());
        }
        if v.len() < PASTED_MIN_LEN {
            return Some(format!(
                "the value is shorter than {PASTED_MIN_LEN} characters: that short, it would match ordinary text, so Pons couldn't hide it in a command's output"
            ));
        }
        if v.len() > PASTED_MAX_LEN {
            return Some(format!(
                "the value is longer than {} KB",
                PASTED_MAX_LEN / 1024
            ));
        }
        if v.contains('\0') {
            return Some("the value contains a NUL character".into());
        }
        pem_problem(v)
    }
}

/// Why a value that looks like a PEM block (a private key, a certificate)
/// can't be right: its line breaks were lost on the way (a one-line field
/// drops them), or only part of it came (a terminal read one line). Never
/// quotes it.
fn pem_problem(v: &str) -> Option<String> {
    if !v.contains("-----BEGIN ") {
        return None;
    }
    if !v.contains('\n') {
        return Some(
            "that looks like a key or certificate whose line breaks were lost (it's all on one line); \
             paste it into the card's field as it is, or pipe the file to `pons secret fill` (… < key.pem)"
                .into(),
        );
    }
    if !v.contains("-----END ") {
        return Some(
            "that looks like only the start of a key or certificate (no -----END line); \
             paste all of it, or pipe the file to `pons secret fill` (… < key.pem)"
                .into(),
        );
    }
    None
}

impl std::fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretValue(hidden)")
    }
}

/// A fresh keychain account for chat-saved secret `id`: random, so a stale
/// record (or a store started over) can never name another value's item.
pub fn pasted_account(id: u64) -> Result<String, String> {
    let mut bytes = [0u8; 8];
    pons_platform::random(&mut bytes).map_err(|e| format!("no randomness: {e}"))?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{PASTED_PREFIX}{id}-{hex}"))
}

/// `text` with `value` (and its hex form, which `security -i` is given) cut
/// out: a keychain tool's error message must not carry the value.
fn without_value(text: &str, value: &str) -> String {
    if value.is_empty() {
        return text.to_owned();
    }
    let hex: String = value.bytes().map(|b| format!("{b:02x}")).collect();
    let upper = hex.to_uppercase();
    let mut out = text.to_owned();
    for v in [value, hex.as_str(), upper.as_str()] {
        if !v.is_empty() {
            out = out.replace(v, "[hidden]");
        }
    }
    out
}

fn check_pasted_account(account: &str) -> Result<(), String> {
    if account.starts_with(PASTED_PREFIX) {
        Ok(())
    } else {
        Err(format!("{account:?} isn't a chat-saved secret"))
    }
}

/// Store a value saved from a card under its own `account`. The error never
/// holds the value. Returns nothing about the value.
pub fn store_pasted(account: &str, value: &SecretValue) -> Result<(), String> {
    check_pasted_account(account)?;
    if let Some(problem) = value.problem() {
        return Err(problem);
    }
    let v = value.trimmed();
    Backend::from_env()?
        .store(account, v)
        .map_err(|e| without_value(&e, v))
}

/// Read a chat-saved secret into an injection as `name`, for one command.
/// `None` when the keychain no longer has it.
pub fn load_pasted(account: &str, name: &str) -> Result<Option<Injection>, String> {
    check_pasted_account(account)?;
    check_name(name)?;
    let Some(value) = Backend::from_env()?.fetch(account)? else {
        return Ok(None);
    };
    Ok(Some(Injection {
        vars: vec![Injected {
            name: name.to_owned(),
            version: 1,
            value,
        }],
        missing: Vec::new(),
    }))
}

/// Delete a chat-saved secret's value (missing is fine).
pub fn delete_pasted(account: &str) -> Result<(), String> {
    check_pasted_account(account)?;
    Backend::from_env()?.delete(account)
}

/// `password: "text"` or `password: 0x<HEX>  "escaped"` from `security -g`.
fn parse_security_password(stderr: &str) -> Option<String> {
    let line = stderr.lines().find(|l| l.starts_with("password:"))?;
    let rest = line["password:".len()..].trim_start();
    if rest.is_empty() {
        return Some(String::new());
    }
    if let Some(hex) = rest.strip_prefix("0x") {
        let hex: String = hex.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        let bytes: Option<Vec<u8>> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
            .collect();
        return String::from_utf8(bytes?).ok();
    }
    rest.strip_prefix('"')?.strip_suffix('"').map(str::to_owned)
}

fn run_with_stdin(
    program: &str,
    args: &[&str],
    input: &str,
) -> Result<std::process::Output, String> {
    use std::io::Write as _;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match program {
            "secret-tool" => format!(
                "secret-tool is not available ({e}): install libsecret-tools and run a Secret Service (GNOME Keyring or KWallet) to use Pons secrets"
            ),
            _ => format!("could not run {program}: {e}"),
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input.as_bytes())
            .map_err(|e| format!("writing to {program}: {e}"))?;
    }
    child
        .wait_with_output()
        .map_err(|e| format!("waiting for {program}: {e}"))
}

/// One `KEY=VALUE` line of a `.env` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvLine {
    /// 0-based line index.
    pub index: usize,
    pub key: String,
    pub value: String,
}

/// The `KEY=VALUE` assignments of a `.env` file (`export ` prefixes and
/// matching quotes removed; comments and blank lines skipped).
pub fn parse_env_file(text: &str) -> Vec<EnvLine> {
    text.lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let line = line.trim();
            if line.starts_with('#') {
                return None;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let (key, value) = line.split_once('=')?;
            let key = key.trim();
            check_name(key).ok()?;
            let mut value = value.trim();
            for q in ['"', '\''] {
                if value.len() >= 2 && value.starts_with(q) && value.ends_with(q) {
                    value = &value[1..value.len() - 1];
                }
            }
            Some(EnvLine {
                index,
                key: key.to_owned(),
                value: value.to_owned(),
            })
        })
        .collect()
}

/// What `import-env --replace` writes in place of a value.
pub fn env_reference(name: &str) -> String {
    format!("pons-secret:{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_backend_replaces_readable_files() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("KEY"), "a readable file").unwrap();
        let backend = Backend::File(tmp.path().to_owned());
        backend.store("KEY", "hush").unwrap();
        assert_eq!(backend.fetch("KEY").unwrap().as_deref(), Some("hush"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let meta = std::fs::metadata(tmp.path().join("KEY")).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn selectors_match_agents_and_lanes() {
        let claude = Who {
            actor: "agent:claude@claude-opus-5-5",
            lane: Some("pay"),
        };
        let human = Who {
            actor: "human:aron",
            lane: None,
        };
        assert!(selector_matches("agent:claude", &claude));
        assert!(selector_matches("agent:claude@claude-opus-5-5", &claude));
        assert!(!selector_matches("agent:claude@other", &claude));
        assert!(!selector_matches("agent:codex", &claude));
        assert!(selector_matches("lane:pay", &claude));
        assert!(!selector_matches("lane:other", &claude));
        assert!(selector_matches("all-agents", &claude));
        assert!(!selector_matches("all-agents", &human));
        assert!(!selector_matches("agent:claude", &human));
        assert!(check_selector("agent:claude").is_ok());
        assert!(check_selector("lane:x").is_ok());
        assert!(check_selector("claude").is_err());
        assert!(check_selector("agent:").is_err());
        assert!(check_name("STRIPE_KEY").is_ok());
        assert!(check_name("1X").is_err());
        assert!(check_name("A-B").is_err());
    }

    #[test]
    fn redacts_longest_value_first() {
        let text = "key=sk_live_abcdef123456 and sk_live_abcdef123456_extra and 1234";
        let out = redact_with(
            text,
            [
                ("SHORT", "1234"),
                ("KEY", "sk_live_abcdef123456"),
                ("LONG", "sk_live_abcdef123456_extra"),
            ]
            .into_iter(),
        );
        assert_eq!(out, "key=[secret:KEY] and [secret:LONG] and 1234");
    }

    #[test]
    fn card_values_never_print_and_stay_out_of_errors() {
        let value = SecretValue::new("sk_test_SYNTHETIC_0123\n");
        assert_eq!(format!("{value:?}"), "SecretValue(hidden)");
        assert_eq!(value.problem(), None);
        let short = SecretValue::new("1234567\n");
        let why = short.problem().unwrap();
        assert!(
            why.contains("8 characters") && !why.contains("1234567"),
            "{why}"
        );
        assert!(SecretValue::new("\n").problem().is_some());
        assert!(SecretValue::new("abcdefgh\0ij").problem().is_some());
        assert!(
            SecretValue::new("x".repeat(PASTED_MAX_LEN + 1))
                .problem()
                .is_some()
        );
        let hex = "sk_test_SYNTHETIC_0123"
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let err = format!("security: bad command -X {hex} (sk_test_SYNTHETIC_0123)");
        let clean = without_value(&err, "sk_test_SYNTHETIC_0123");
        assert!(
            !clean.contains(&hex) && !clean.contains("SYNTHETIC"),
            "{clean}"
        );
    }

    /// A synthetic PEM-shaped value (not a key), `lines` body lines long.
    fn fake_pem(lines: usize) -> String {
        let mut pem = String::from("-----BEGIN OPENSSH PRIVATE KEY-----\n");
        for i in 0..lines {
            pem.push_str(&format!("SYNTHETICbody{i:04}{}\n", "A".repeat(50)));
        }
        pem.push_str("-----END OPENSSH PRIVATE KEY-----\n");
        pem
    }

    /// A value of several lines is kept exactly, its last line break too
    /// (OpenSSH keys need it); a one-line value loses the ones a paste
    /// brings. Keys whose line breaks were lost, or only begun, are refused.
    #[test]
    fn multi_line_values_are_kept_exactly() {
        let pem = fake_pem(6);
        let value = SecretValue::new(pem.clone());
        assert_eq!(value.problem(), None);
        assert_eq!(value.trimmed(), pem, "kept as given");
        let crlf = SecretValue::new(pem.replace('\n', "\r\n"));
        assert_eq!(crlf.trimmed(), pem.replace('\n', "\r\n"));
        assert_eq!(
            SecretValue::new("sk_test_SYNTHETIC_0123\r\n").trimmed(),
            "sk_test_SYNTHETIC_0123"
        );

        let tmp = tempfile::tempdir().unwrap();
        let account = pasted_account(9).unwrap();
        let backend = Backend::File(tmp.path().to_owned());
        backend.store(&account, value.trimmed()).unwrap();
        assert_eq!(backend.fetch(&account).unwrap().as_deref(), Some(&*pem));

        // A one-line field joins the lines; a terminal reads only the first.
        for (mangled, says) in [
            (pem.replace('\n', ""), "line breaks were lost"),
            (pem.replace('\n', " "), "line breaks were lost"),
            (
                "-----BEGIN OPENSSH PRIVATE KEY-----\nSYNTHETICbody".to_owned(),
                "only the start",
            ),
        ] {
            let why = SecretValue::new(mangled).problem().unwrap();
            assert!(why.contains(says) && !why.contains("SYNTHETIC"), "{why}");
        }
        // The size limit counts the whole value.
        let big = SecretValue::new(fake_pem(PASTED_MAX_LEN / 60));
        assert!(big.problem().unwrap().contains("16 KB"));
    }

    /// `security -i` cuts a line at 4095 bytes and runs the rest as another
    /// command, echoing it: a value that long isn't sent at all, and the
    /// error says so without any of it.
    #[test]
    fn mac_keychain_lines_fit_or_nothing_is_sent() {
        let account = "pasted:12-0123456789abcdef";
        let fits = fake_pem(25);
        let line = mac_keychain::add_line(SERVICE, account, &fits).unwrap();
        assert!(line.len() <= MAC_LINE_MAX + 1 && line.ends_with('\n'));
        assert!(line.contains(" -X 2d2d2d2d2d424547494e20"), "hex encoded");
        assert!(!line.contains("SYNTHETIC"));

        let rsa4096_sized = fake_pem(50);
        assert!(rsa4096_sized.len() > 3000);
        let err = mac_keychain::add_line(SERVICE, account, &rsa4096_sized).unwrap_err();
        let hex: String = rsa4096_sized.bytes().map(|b| format!("{b:02x}")).collect();
        assert!(err.contains("nothing was stored"), "{err}");
        assert!(
            !err.contains("SYNTHETIC")
                && !err.contains(&hex[..64])
                && !err.contains(&hex[4000..4064]),
            "{err}"
        );
        // The limit it states is the real one.
        let room: usize = err
            .split("at most ")
            .nth(1)
            .and_then(|r| r.split(' ').next())
            .unwrap()
            .parse()
            .unwrap();
        assert!(mac_keychain::add_line(SERVICE, account, &"x".repeat(room)).is_ok());
        assert!(mac_keychain::add_line(SERVICE, account, &"x".repeat(room + 1)).is_err());
    }

    /// A command that prints only some lines of a multi-line secret has
    /// them scrubbed too, and a diff line holding one is found.
    #[test]
    fn multi_line_values_are_scrubbed_line_by_line() {
        let pem = fake_pem(3);
        let body: Vec<&str> = pem.lines().filter(|l| l.starts_with("SYNTH")).collect();
        let whole = redact_with(
            &format!("cat: {pem}done"),
            [("SSH_KEY", pem.as_str())].into_iter(),
        );
        assert_eq!(whole, "cat: [secret:SSH_KEY]done");
        let some = format!("debug: {}\r\ndebug: {}\n", body[0], body[2]);
        let out = redact_with(&some, [("SSH_KEY", pem.as_str())].into_iter());
        assert_eq!(out, "debug: [secret:SSH_KEY]\r\ndebug: [secret:SSH_KEY]\n");
        // The armor lines say nothing secret.
        let armor = "-----BEGIN OPENSSH PRIVATE KEY-----";
        assert_eq!(
            redact_with(armor, [("SSH_KEY", pem.as_str())].into_iter()),
            armor
        );
        let injection = Injection {
            vars: vec![Injected {
                name: "SSH_KEY".into(),
                version: 1,
                value: pem.clone(),
            }],
            missing: Vec::new(),
        };
        assert_eq!(injection.find_in(body[1]), Some("SSH_KEY"));
        assert_eq!(injection.find_in(armor), None);
        assert_eq!(injection.redact(body[1]), "[secret:SSH_KEY]");
    }

    #[test]
    fn only_pem_boundaries_are_exempt_from_line_redaction() {
        let value = "-----SYNTHETIC-secret-line\nsecond-SYNTHETIC-line\n";
        let line = value.lines().next().unwrap();
        assert_eq!(
            redact_with(line, [("KEY", value)].into_iter()),
            "[secret:KEY]"
        );
        let injection = Injection {
            vars: vec![Injected {
                name: "KEY".into(),
                version: 1,
                value: value.into(),
            }],
            missing: Vec::new(),
        };
        assert_eq!(injection.find_in(line), Some("KEY"));
    }

    #[test]
    fn short_lines_of_a_multiline_secret_are_also_hidden() {
        for value in [
            "-----BEGIN PRIVATE KEY-----\nSYNTHETIClongbody\nYQ==\n-----END PRIVATE KEY-----\n",
            "abcd\nefgh\n",
        ] {
            let injection = Injection {
                vars: vec![Injected {
                    name: "KEY".into(),
                    version: 1,
                    value: value.into(),
                }],
                missing: Vec::new(),
            };
            for line in value.lines().filter(|line| !line.starts_with("-----")) {
                assert_eq!(injection.redact(line), "[secret:KEY]");
                assert_eq!(injection.find_in(line), Some("KEY"));
            }
        }
        // A value shorter than the existing minimum is still ignored.
        assert_eq!(redact_with("ab", [("SHORT", "ab")].into_iter()), "ab");
    }

    #[test]
    fn card_values_have_accounts_of_their_own() {
        let tmp = tempfile::tempdir().unwrap();
        let backend = Backend::File(tmp.path().to_owned());
        let a = pasted_account(7).unwrap();
        let b = pasted_account(7).unwrap();
        assert!(a.starts_with("pasted:7-") && a != b, "{a} {b}");
        backend.store(&a, "sk_test_SYNTHETIC_0123").unwrap();
        assert!(check_pasted_account("STRIPE_KEY").is_err());
        assert!(check_pasted_account(&a).is_ok());
    }

    /// A `secret-tool` stand-in keeping one item in `dir/item`: `clear`
    /// fails while `dir/refuse` exists, and claims success without deleting
    /// while `dir/lie` exists. `lookup` is killed by a signal while
    /// `dir/lookup-signal` exists, exits 2 silently while `dir/lookup-exit2`
    /// exists, and reports an error while `dir/lookup-error` exists.
    #[cfg(unix)]
    fn fake_secret_tool(dir: &Path) -> String {
        let d = dir.display();
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\n\
clear) if [ -f '{d}/refuse' ]; then echo 'Cannot unlock the collection' >&2; exit 1; fi\n\
  if [ -f '{d}/lie' ]; then exit 0; fi\n  rm -f '{d}/item'; exit 0;;\n\
lookup) if [ -f '{d}/lookup-signal' ]; then kill -TERM $$; fi\n\
  if [ -f '{d}/lookup-exit2' ]; then exit 2; fi\n\
  if [ -f '{d}/lookup-error' ]; then echo 'Cannot unlock' >&2; exit 1; fi\n\
  if [ -f '{d}/item' ]; then cat '{d}/item'; exit 0; fi; exit 1;;\n\
esac\nexit 2\n"
        );
        let path = dir.join("secret-tool");
        std::fs::write(&path, script).unwrap();
        let ok = Command::new("chmod").arg("+x").arg(&path).status().unwrap();
        assert!(ok.success());
        path.display().to_string()
    }

    #[cfg(unix)]
    #[test]
    fn secret_tool_deletes_are_confirmed_not_assumed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let tool = fake_secret_tool(dir);
        let value = "sk_test_SYNTHETIC_0123";
        let item = dir.join("item");

        // clear fails: an error (never the value), and the item stays.
        std::fs::write(&item, value).unwrap();
        std::fs::write(dir.join("refuse"), "").unwrap();
        let err = secret_tool_delete(&tool, "pasted:1-ab").unwrap_err();
        assert!(
            err.contains("still there") && err.contains("exited 1"),
            "{err}"
        );
        assert!(
            err.contains("Cannot unlock") && !err.contains(value),
            "{err}"
        );
        assert!(item.exists());

        // clear says it worked but didn't: still an error.
        std::fs::remove_file(dir.join("refuse")).unwrap();
        std::fs::write(dir.join("lie"), "").unwrap();
        let err = secret_tool_delete(&tool, "pasted:1-ab").unwrap_err();
        assert!(err.contains("still there") && !err.contains(value), "{err}");

        // Retried once the keyring works: gone, and confirmed.
        std::fs::remove_file(dir.join("lie")).unwrap();
        secret_tool_delete(&tool, "pasted:1-ab").unwrap();
        assert!(!item.exists());

        // Already gone, even if clear complains: fine (missing is fine).
        std::fs::write(dir.join("refuse"), "").unwrap();
        secret_tool_delete(&tool, "pasted:1-ab").unwrap();
    }

    /// Only secret-tool's normal not-found result (exit 1, no output) proves
    /// an item is gone. An interrupted or failed lookup after a failed clear
    /// is unknown, so the delete stays an error and is retried later.
    #[cfg(unix)]
    #[test]
    fn interrupted_secret_tool_lookups_are_not_taken_for_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let tool = fake_secret_tool(dir);
        let value = "sk_test_SYNTHETIC_0456";
        let item = dir.join("item");
        std::fs::write(&item, value).unwrap();
        std::fs::write(dir.join("refuse"), "").unwrap();
        for mode in ["lookup-signal", "lookup-exit2", "lookup-error"] {
            std::fs::write(dir.join(mode), "").unwrap();
            let err = secret_tool_delete(&tool, "pasted:1-ab").unwrap_err();
            assert!(
                err.contains("couldn't check it's gone") && !err.contains(value),
                "{mode}: {err}"
            );
            assert!(item.exists(), "{mode}");
            std::fs::remove_file(dir.join(mode)).unwrap();
        }
        // The retry, once the keyring works, confirms it's gone.
        std::fs::remove_file(dir.join("refuse")).unwrap();
        secret_tool_delete(&tool, "pasted:1-ab").unwrap();
        assert!(!item.exists());
    }

    #[test]
    fn the_file_backend_fails_on_purpose_for_tests() {
        let tmp = tempfile::tempdir().unwrap();
        let backend = Backend::File(tmp.path().to_owned());
        std::fs::write(tmp.path().join(FAIL_STORE), "").unwrap();
        assert!(
            backend
                .store("pasted:1-a", "sk_test_SYNTHETIC_0123")
                .is_err()
        );
        assert_eq!(backend.fetch("pasted:1-a").unwrap(), None);
        std::fs::remove_file(tmp.path().join(FAIL_STORE)).unwrap();
        std::fs::write(tmp.path().join(FAIL_STORE_AFTER), "").unwrap();
        assert!(
            backend
                .store("pasted:1-a", "sk_test_SYNTHETIC_0123")
                .is_err()
        );
        assert!(
            backend.fetch("pasted:1-a").unwrap().is_some(),
            "written anyway"
        );
        std::fs::write(tmp.path().join(FAIL_DELETE), "").unwrap();
        assert!(backend.delete("pasted:1-a").is_err());
        assert!(backend.fetch("pasted:1-a").unwrap().is_some());
        std::fs::remove_file(tmp.path().join(FAIL_DELETE)).unwrap();
        backend.delete("pasted:1-a").unwrap();
        assert_eq!(backend.fetch("pasted:1-a").unwrap(), None);
    }

    #[test]
    fn parses_security_output() {
        assert_eq!(
            parse_security_password("password: \"plain\"q\"\n").as_deref(),
            Some("plain\"q")
        );
        assert_eq!(
            parse_security_password("password: 0x6C696E65310A6C69  \"line1\\012li\"\n").as_deref(),
            Some("line1\nli")
        );
    }

    #[test]
    fn parses_env_files() {
        let lines = parse_env_file("# c\nexport A=1\nB=\"two words\"\n\nnot a line\nC='x'\n");
        let keys: Vec<(&str, &str)> = lines
            .iter()
            .map(|l| (l.key.as_str(), l.value.as_str()))
            .collect();
        assert_eq!(keys, [("A", "1"), ("B", "two words"), ("C", "x")]);
        assert_eq!(lines[1].index, 2);
    }

    /// RSA-4096 sized keys (and longer values) are kept in parts on the file
    /// backend, which holds about as much per item as the macOS keychain;
    /// rotating and removing handle every part, and nothing but the parts
    /// holds any of the value.
    #[test]
    fn long_values_are_kept_in_parts_and_removed_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let backend = Backend::File(tmp.path().to_owned());
        let items = || -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(tmp.path())
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        };
        let rsa4096_sized = fake_pem(55);
        assert!(rsa4096_sized.len() > FILE_ITEM_MAX);
        let account = "pasted:12-0123456789abcdef";
        backend.store(account, &rsa4096_sized).unwrap();
        assert!(backend.fetch(account).unwrap().as_deref() == Some(&*rsa4096_sized));
        assert_eq!(
            items(),
            [
                account.to_owned(),
                format!("{account}#a1"),
                format!("{account}#a2")
            ]
        );
        let head = std::fs::read_to_string(tmp.path().join(&*file_name(account))).unwrap();
        assert!(!head.contains("SYNTHETIC") && head.starts_with("pons-split:"));

        // 8 KB, then a rotation to another long value, then a short one.
        let eight = fake_pem(8 * 1024 / 64);
        assert!(eight.len() >= 8 * 1024);
        backend.store("BIG_KEY", &eight).unwrap();
        assert!(backend.fetch("BIG_KEY").unwrap().as_deref() == Some(&*eight));
        let rotated = fake_pem(100).replace("SYNTHETICbody", "SYNTHETICnext");
        backend.store("BIG_KEY", &rotated).unwrap();
        assert!(backend.fetch("BIG_KEY").unwrap().as_deref() == Some(&*rotated));
        assert!(
            items().iter().all(|i| !i.starts_with("BIG_KEY#a")),
            "old parts gone"
        );
        backend.store("BIG_KEY", "sk_test_SYNTHETIC_short").unwrap();
        assert!(
            items().iter().all(|i| !i.starts_with("BIG_KEY#")),
            "no parts left"
        );

        backend.store("BIG_KEY", &eight).unwrap();
        backend.delete("BIG_KEY").unwrap();
        backend.delete(account).unwrap();
        assert!(items().is_empty(), "{:?}", items());

        // Absurd sizes: refused, nothing stored, nothing of it in the error.
        let huge = "SYNTHETIC".repeat(MAX_VALUE_LEN / 9 + 1);
        let err = backend.store("BIG_KEY", &huge).unwrap_err();
        assert!(
            err.contains("at most 64 KB") && !err.contains("SYNTHETIC"),
            "{err}"
        );
        assert!(items().is_empty());
    }

    /// A failing keychain mid-way through a split write keeps the earlier
    /// value whole, and its error holds none of either value.
    #[test]
    fn a_split_write_that_fails_keeps_the_earlier_value() {
        let tmp = tempfile::tempdir().unwrap();
        let backend = Backend::File(tmp.path().to_owned());
        let old = fake_pem(55);
        backend.store("KEY", &old).unwrap();
        std::fs::write(tmp.path().join(FAIL_STORE_AFTER), "").unwrap();
        let new = fake_pem(70).replace("SYNTHETICbody", "SYNTHETICnext");
        let err = backend.store("KEY", &new).unwrap_err();
        assert!(
            !err.contains("SYNTHETIC") && err.contains("earlier value"),
            "{err}"
        );
        std::fs::remove_file(tmp.path().join(FAIL_STORE_AFTER)).unwrap();
        assert!(backend.fetch("KEY").unwrap().as_deref() == Some(&*old));
        backend.store("KEY", &new).unwrap();
        assert!(backend.fetch("KEY").unwrap().as_deref() == Some(&*new));
        backend.delete("KEY").unwrap();
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    /// The macOS keychain itself, under a throwaway service (never `pons`,
    /// so the owner's items are never touched), cleaned up even on failure.
    /// Ignored by default since it uses the login keychain, which can be
    /// locked on a build machine: `cargo test -p pons-core -- --ignored
    /// mac_keychain_round_trips`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "uses the login keychain (a throwaway service); run with --ignored"]
    fn mac_keychain_round_trips_an_8_kb_value_in_parts() {
        struct Mac(String);
        impl split::Items for Mac {
            fn item_max(&self, account: &str) -> usize {
                mac_keychain::room(&self.0, account)
            }
            fn store_item(&self, account: &str, value: &str) -> Result<(), String> {
                mac_keychain::store(&self.0, account, value)
            }
            fn fetch_item(&self, account: &str) -> Result<Option<String>, String> {
                mac_keychain::fetch(&self.0, account)
            }
            fn delete_item(&self, account: &str) -> Result<(), String> {
                mac_keychain::delete(&self.0, account)
            }
        }
        /// Deletes every item the test may have made, however it ends.
        struct Cleanup<'a>(&'a Mac);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = split::delete(self.0, "KEY");
                for slot in ['a', 'b'] {
                    for i in 1..=8 {
                        let _ = mac_keychain::delete(&self.0.0, &format!("KEY#{slot}{i}"));
                    }
                }
                let _ = mac_keychain::delete(&self.0.0, "KEY");
            }
        }
        let mut random = [0u8; 6];
        pons_platform::random(&mut random).unwrap();
        let service = format!(
            "pons-test-l145-{}",
            random
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        assert_ne!(service, SERVICE);
        let mac = Mac(service);
        let _cleanup = Cleanup(&mac);

        let eight = fake_pem(8 * 1024 / 64);
        assert!(eight.len() >= 8 * 1024 && eight.len() > split::Items::item_max(&mac, "KEY"));
        split::store(&mac, "KEY", &eight).unwrap();
        let head = mac_keychain::fetch(&mac.0, "KEY").unwrap().unwrap();
        assert!(head.starts_with("pons-split:") && !head.contains("SYNTHETIC"));
        assert!(
            split::fetch(&mac, "KEY").unwrap().as_deref() == Some(&*eight),
            "8 KB differs"
        );

        let rotated = fake_pem(70).replace("SYNTHETICbody", "SYNTHETICnext");
        split::store(&mac, "KEY", &rotated).unwrap();
        assert!(
            split::fetch(&mac, "KEY").unwrap().as_deref() == Some(&*rotated),
            "rotated differs"
        );
        assert_eq!(
            mac_keychain::fetch(&mac.0, "KEY#a1").unwrap(),
            None,
            "old parts gone"
        );

        split::delete(&mac, "KEY").unwrap();
        assert_eq!(split::fetch(&mac, "KEY").unwrap(), None);
        for account in ["KEY", "KEY#a1", "KEY#b1"] {
            assert_eq!(
                mac_keychain::fetch(&mac.0, account).unwrap(),
                None,
                "{account}"
            );
        }
    }
}
