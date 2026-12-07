//! Per-user permissions for remote callers of `ponsd`.
//!
//! `~/.pons/permissions.toml` (or `$PONS_HOME/permissions.toml`, mode 0600)
//! maps principals to roles, globally and per repo:
//!
//! ```toml
//! [users]
//! phone = "maintainer"                 # a device token's name
//! "email:alice@example.com" = "owner"  # a Cloudflare Access identity
//! "*" = "viewer"                       # everyone without an entry
//!
//! [repo."/Users/me/src/app"]
//! phone = "contributor"
//! ```
//!
//! A remote request is allowed when the action's role is at most the
//! effective role: the principal's role capped by the device token's scope
//! (`read` = viewer, `write` = maintainer, `admin` = owner). The local OS user
//! (the Unix socket, the CLI, MCP on the host) is always `owner`.
//!
//! Without a matching entry (and no `*`), a principal is `owner`, so the token
//! scope alone decides, as before permissions existed. ponsd re-reads the file
//! on every request, so changes take effect at once.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::ParseError;
use crate::registry::pons_home;
use crate::remote::{RemoteError, Scope, read_toml, validate_name, write_private};

/// What a principal may do. Ordered: each role includes the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Reads only.
    Viewer,
    /// Lanes, snapshots, notes, issues, and agents in scoped lanes.
    Contributor,
    /// Also landing, checks, the queue, fetch/push/publish, any agent.
    Maintainer,
    /// Also approvals, settings, secrets and tokens.
    Owner,
}

impl Role {
    pub const ALL: [Role; 4] = [
        Role::Viewer,
        Role::Contributor,
        Role::Maintainer,
        Role::Owner,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Contributor => "contributor",
            Role::Maintainer => "maintainer",
            Role::Owner => "owner",
        }
    }

    /// The highest role a token with `scope` can act as.
    pub fn cap(scope: Scope) -> Role {
        match scope {
            Scope::Read => Role::Viewer,
            Scope::Write => Role::Maintainer,
            Scope::Admin => Role::Owner,
        }
    }

    /// The token scope needed to act as this role.
    pub fn scope(self) -> Scope {
        match self {
            Role::Viewer => Scope::Read,
            Role::Contributor | Role::Maintainer => Scope::Write,
            Role::Owner => Scope::Admin,
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Role {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Role::ALL
            .into_iter()
            .find(|r| r.as_str() == s)
            .ok_or_else(|| {
                ParseError(format!(
                    "unknown role {s:?} (expected viewer, contributor, maintainer or owner)"
                ))
            })
    }
}

/// Kinds of things a principal can do. Every remote request and op maps to
/// one (`pons_api::Request::action`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    /// Anything that changes nothing.
    Read,
    /// Lanes, snapshots, sync, scopes, notes, undo, issues and comments.
    Write,
    /// Start or stop a coding agent. Below maintainer, only Claude Code in a
    /// scoped lane (see `agent_start_allowed`).
    AgentStart,
    /// Land, run checks, the landing queue.
    Land,
    /// Fetch, push, adopt, publish pull requests, apply issue syncs.
    Publish,
    /// Approve changes to protected paths.
    Approve,
    /// Authority, lane-clone and other repo settings; `init`.
    Settings,
    /// Manage brokered secrets and their grants.
    Secrets,
    /// Manage device tokens and permissions.
    Tokens,
    /// Run shell commands on the host as its user (`!` commands in a chat).
    Shell,
}

impl Action {
    pub const ALL: [Action; 10] = [
        Action::Read,
        Action::Write,
        Action::AgentStart,
        Action::Land,
        Action::Publish,
        Action::Approve,
        Action::Settings,
        Action::Secrets,
        Action::Tokens,
        Action::Shell,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Action::Read => "read",
            Action::Write => "write",
            Action::AgentStart => "agent-start",
            Action::Land => "land",
            Action::Publish => "publish",
            Action::Approve => "approve",
            Action::Settings => "settings",
            Action::Secrets => "secrets",
            Action::Tokens => "tokens",
            Action::Shell => "shell",
        }
    }

    /// The lowest role allowed to do this.
    pub fn min_role(self) -> Role {
        match self {
            Action::Read => Role::Viewer,
            Action::Write | Action::AgentStart => Role::Contributor,
            Action::Land | Action::Publish => Role::Maintainer,
            Action::Approve
            | Action::Settings
            | Action::Secrets
            | Action::Tokens
            | Action::Shell => Role::Owner,
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Action {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.replace('_', "-");
        Action::ALL
            .into_iter()
            .find(|a| a.as_str() == s)
            .ok_or_else(|| {
                let names: Vec<&str> = Action::ALL.iter().map(|a| a.as_str()).collect();
                ParseError(format!(
                    "unknown action {s:?} (expected one of {})",
                    names.join(", ")
                ))
            })
    }
}

/// Who is asking.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Principal {
    /// The OS user running ponsd: the Unix socket, the CLI and MCP on the host.
    Local,
    /// A device token, by name.
    Token(String),
    /// A Cloudflare Access identity (lowercased email from a verified JWT).
    Email(String),
    /// `*`: everyone without an entry of their own.
    Everyone,
}

impl Principal {
    /// The name recorded as `human:<name>` for this principal's actions.
    pub fn actor_name(&self) -> String {
        match self {
            Principal::Local => "local".to_owned(),
            Principal::Token(name) | Principal::Email(name) => name.clone(),
            Principal::Everyone => "*".to_owned(),
        }
    }
}

/// `local`, `*`, `email:<addr>`, or a token name (bare or `token:<name>`;
/// a token literally named "local" is `token:local`).
impl fmt::Display for Principal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Principal::Local => f.write_str("local"),
            Principal::Everyone => f.write_str("*"),
            Principal::Email(e) => write!(f, "email:{e}"),
            Principal::Token(n) if n == "local" => f.write_str("token:local"),
            Principal::Token(n) => f.write_str(n),
        }
    }
}

impl FromStr for Principal {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s == "local" {
            return Ok(Principal::Local);
        }
        if s == "*" {
            return Ok(Principal::Everyone);
        }
        if let Some(email) = s.strip_prefix("email:") {
            let email = email.trim().to_lowercase();
            let valid = email.len() <= 254
                && email.split_once('@').is_some_and(|(user, domain)| {
                    !user.is_empty() && !domain.is_empty() && !domain.contains('@')
                })
                && !email.chars().any(|c| c.is_whitespace() || c.is_control());
            return if valid {
                Ok(Principal::Email(email))
            } else {
                Err(ParseError(format!("{s:?} isn't email:<address>")))
            };
        }
        let name = s.strip_prefix("token:").unwrap_or(s);
        validate_name(name).map_err(|e| {
            ParseError(format!(
                "principal {s:?}: expected local, *, email:<address> or a token name ({e})"
            ))
        })?;
        Ok(Principal::Token(name.to_owned()))
    }
}

impl Serialize for Principal {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Principal {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// `~/.pons/permissions.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permissions {
    /// Roles everywhere.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub users: BTreeMap<Principal, Role>,
    /// Per-repo overrides, keyed by repo root.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub repo: BTreeMap<String, BTreeMap<Principal, Role>>,
}

/// Where a role came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleSource {
    pub role: Role,
    /// e.g. `repo /path: phone`, `users: *`, `local user`, `default`.
    pub from: String,
}

fn canonical(p: &Path) -> PathBuf {
    pons_platform::paths::canonicalize(p).unwrap_or_else(|_| p.to_owned())
}

impl Permissions {
    fn repo_entries(&self, repo: Option<&Path>) -> Option<(&String, &BTreeMap<Principal, Role>)> {
        let repo = canonical(repo?);
        self.repo
            .iter()
            .find(|(path, _)| canonical(Path::new(path)) == repo)
    }

    /// The principal's role in `repo` (None: not about one repo). Most
    /// specific first: the repo's entry, the global entry, the repo's `*`,
    /// the global `*`, then `owner` (the token scope alone decides).
    pub fn role(&self, principal: &Principal, repo: Option<&Path>) -> RoleSource {
        if *principal == Principal::Local {
            return RoleSource {
                role: Role::Owner,
                from: "local user (same-user trust boundary)".to_owned(),
            };
        }
        let in_repo = self.repo_entries(repo);
        let found = |who: &Principal| -> Option<RoleSource> {
            if let Some((path, entries)) = in_repo
                && let Some(role) = entries.get(who)
            {
                return Some(RoleSource {
                    role: *role,
                    from: format!("repo {path}: {who}"),
                });
            }
            None
        };
        let global = |who: &Principal| {
            self.users.get(who).map(|role| RoleSource {
                role: *role,
                from: format!("users: {who}"),
            })
        };
        found(principal)
            .or_else(|| global(principal))
            .or_else(|| found(&Principal::Everyone))
            .or_else(|| global(&Principal::Everyone))
            .unwrap_or(RoleSource {
                role: Role::Owner,
                from: "default (no entry: the token scope decides)".to_owned(),
            })
    }

    /// Whether `principal`, holding a token with `scope` (None: no token,
    /// i.e. local), may do `action` in `repo`.
    pub fn decide(
        &self,
        principal: &Principal,
        scope: Option<Scope>,
        repo: Option<&Path>,
        action: Action,
    ) -> Decision {
        let role = self.role(principal, repo);
        let effective = match scope {
            Some(scope) => role.role.min(Role::cap(scope)),
            None => role.role,
        };
        let needed = action.min_role();
        Decision {
            principal: principal.clone(),
            action,
            repo: repo.map(Path::to_path_buf),
            role: role.role,
            role_from: role.from,
            scope,
            effective,
            needed,
            allowed: effective >= needed,
        }
    }
}

/// The answer to "may this principal do this?".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub principal: Principal,
    pub action: Action,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<PathBuf>,
    /// The principal's role from permissions.toml.
    pub role: Role,
    pub role_from: String,
    /// The token's scope, the upper bound (None: local or not given).
    pub scope: Option<Scope>,
    /// min(role, the scope's cap).
    pub effective: Role,
    /// The lowest role allowed to do the action.
    pub needed: Role,
    pub allowed: bool,
}

impl Decision {
    /// Why the request was refused, for a 403 body.
    pub fn refusal(&self) -> String {
        let capped = match self.scope {
            Some(scope) if Role::cap(scope) < self.role => {
                format!(" (role {}, capped by a {scope} token)", self.role)
            }
            _ => String::new(),
        };
        format!(
            "{} needs {}; {} is {}{capped}",
            self.action, self.needed, self.principal, self.effective
        )
    }
}

/// Below maintainer, an agent may only be started as Claude Code in a scoped
/// lane: Claude's permission rules then limit its edits to the scope and it
/// gets no shell. Codex has no path-level write rules, and an unscoped agent
/// runs with full permissions, which amounts to shell access on the host.
pub fn agent_start_allowed(effective: Role, agent: &str, scope: &[String]) -> Result<(), String> {
    if effective >= Role::Maintainer {
        return Ok(());
    }
    if effective < Role::Contributor {
        return Err(format!(
            "starting agents needs contributor; this caller is {effective}"
        ));
    }
    if scope.is_empty() || agent != "claude" {
        return Err(
            "a contributor may only start claude in a scoped lane (pass `scope`); maintainers may start any agent"
                .to_owned(),
        );
    }
    Ok(())
}

pub fn permissions_path() -> PathBuf {
    pons_home().join("permissions.toml")
}

pub fn read_permissions() -> Result<Permissions, RemoteError> {
    read_toml(&permissions_path())
}

pub fn write_permissions(p: &Permissions) -> Result<(), RemoteError> {
    let text = toml::to_string(p).expect("permissions serialize");
    write_private(&permissions_path(), &text)
}

/// Set a principal's role, globally or (`repo`: a repo root) in one repo.
pub fn set_role(
    principal: &Principal,
    role: Role,
    repo: Option<&Path>,
) -> Result<Permissions, RemoteError> {
    if *principal == Principal::Local {
        return Err(RemoteError::Invalid(
            "the local user is always owner (anyone who can reach the Unix socket is already this OS user)"
                .to_owned(),
        ));
    }
    let mut p = read_permissions()?;
    match repo {
        None => {
            p.users.insert(principal.clone(), role);
        }
        Some(repo) => {
            let key = p
                .repo_entries(Some(repo))
                .map(|(k, _)| k.clone())
                .unwrap_or_else(|| canonical(repo).display().to_string());
            p.repo
                .entry(key)
                .or_default()
                .insert(principal.clone(), role);
        }
    }
    write_permissions(&p)?;
    Ok(p)
}

/// Remove a principal's entry, globally or in one repo. Errors when there
/// was none.
pub fn remove_role(principal: &Principal, repo: Option<&Path>) -> Result<Permissions, RemoteError> {
    let mut p = read_permissions()?;
    let removed = match repo {
        None => p.users.remove(principal).is_some(),
        Some(repo) => match p.repo_entries(Some(repo)).map(|(k, _)| k.clone()) {
            Some(key) => {
                let entries = p.repo.get_mut(&key).expect("found above");
                let removed = entries.remove(principal).is_some();
                if entries.is_empty() {
                    p.repo.remove(&key);
                }
                removed
            }
            None => false,
        },
    };
    if !removed {
        let where_ = repo
            .map(|r| format!(" in {}", r.display()))
            .unwrap_or_default();
        return Err(RemoteError::Invalid(format!(
            "{principal} has no entry{where_}"
        )));
    }
    write_permissions(&p)?;
    Ok(p)
}

/// Move a principal's entries (global and per repo) to another name, e.g.
/// when a device token is renamed (#146). Does nothing when it has none;
/// refuses when the new name already has entries of its own.
pub fn rename_principal(from: &Principal, to: &Principal) -> Result<(), RemoteError> {
    let mut p = read_permissions()?;
    let has = |entries: &BTreeMap<Principal, Role>, who: &Principal| entries.contains_key(who);
    if has(&p.users, to) || p.repo.values().any(|e| has(e, to)) {
        return Err(RemoteError::Invalid(format!(
            "{to} already has entries in permissions.toml; remove them first"
        )));
    }
    let mut changed = false;
    if let Some(role) = p.users.remove(from) {
        p.users.insert(to.clone(), role);
        changed = true;
    }
    for entries in p.repo.values_mut() {
        if let Some(role) = entries.remove(from) {
            entries.insert(to.clone(), role);
            changed = true;
        }
    }
    if changed {
        write_permissions(&p)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Principal {
        s.parse().unwrap()
    }

    #[test]
    fn principals_parse_and_print() {
        assert_eq!(p("local"), Principal::Local);
        assert_eq!(p("*"), Principal::Everyone);
        assert_eq!(p("phone"), Principal::Token("phone".into()));
        assert_eq!(p("token:phone"), Principal::Token("phone".into()));
        assert_eq!(p("token:local").to_string(), "token:local");
        assert_eq!(
            p("email:Alice@Example.com"),
            Principal::Email("alice@example.com".into())
        );
        assert_eq!(
            p("email:alice@example.com").to_string(),
            "email:alice@example.com"
        );
        assert!("email:nope".parse::<Principal>().is_err());
        assert!("a b".parse::<Principal>().is_err());
        assert!("human:x".parse::<Principal>().is_err());
    }

    #[test]
    fn roles_and_actions() {
        assert!(Role::Owner > Role::Maintainer && Role::Contributor > Role::Viewer);
        assert_eq!(Role::cap(Scope::Write), Role::Maintainer);
        assert_eq!(Role::Contributor.scope(), Scope::Write);
        assert_eq!("agent_start".parse::<Action>().unwrap(), Action::AgentStart);
        assert_eq!(Action::Land.min_role(), Role::Maintainer);
        assert_eq!(Action::Approve.min_role(), Role::Owner);
        assert!("fly".parse::<Action>().is_err());
    }

    #[test]
    fn resolution_and_caps() {
        let text = r#"
[users]
phone = "maintainer"
"email:alice@example.com" = "owner"
"*" = "viewer"

[repo."/srv/app"]
phone = "contributor"
"*" = "contributor"
"#;
        let perms: Permissions = toml::from_str(text).unwrap();
        let app = Some(Path::new("/srv/app"));
        assert_eq!(perms.role(&p("phone"), None).role, Role::Maintainer);
        assert_eq!(perms.role(&p("phone"), app).role, Role::Contributor);
        assert_eq!(perms.role(&p("laptop"), None).role, Role::Viewer);
        assert_eq!(perms.role(&p("laptop"), app).role, Role::Contributor);
        // A global entry beats a repo's `*`.
        assert_eq!(
            perms.role(&p("email:alice@example.com"), app).role,
            Role::Owner
        );
        assert_eq!(perms.role(&Principal::Local, app).role, Role::Owner);
        // No file: owner, so the token scope decides.
        assert_eq!(Permissions::default().role(&p("x"), None).role, Role::Owner);

        let d = perms.decide(&p("phone"), Some(Scope::Admin), None, Action::Land);
        assert!(d.allowed);
        let d = perms.decide(&p("phone"), Some(Scope::Admin), app, Action::Land);
        assert!(!d.allowed, "{d:?}");
        assert!(
            d.refusal().contains("land needs maintainer"),
            "{}",
            d.refusal()
        );
        // The token scope caps the role.
        let d = perms.decide(
            &p("email:alice@example.com"),
            Some(Scope::Write),
            None,
            Action::Approve,
        );
        assert!(!d.allowed);
        assert!(
            d.refusal().contains("capped by a write token"),
            "{}",
            d.refusal()
        );

        let back: Permissions = toml::from_str(&toml::to_string(&perms).unwrap()).unwrap();
        assert_eq!(back, perms);
    }

    #[test]
    fn contributor_agents_are_limited() {
        let scope = vec!["src/**".to_owned()];
        assert!(agent_start_allowed(Role::Maintainer, "codex", &[]).is_ok());
        assert!(agent_start_allowed(Role::Contributor, "claude", &scope).is_ok());
        assert!(agent_start_allowed(Role::Contributor, "claude", &[]).is_err());
        assert!(agent_start_allowed(Role::Contributor, "codex", &scope).is_err());
        assert!(agent_start_allowed(Role::Viewer, "claude", &scope).is_err());
    }

    #[test]
    fn bad_files_are_errors() {
        assert!(toml::from_str::<Permissions>("[users]\n\"a b\" = \"owner\"").is_err());
        assert!(toml::from_str::<Permissions>("[users]\nphone = \"root\"").is_err());
    }
}
