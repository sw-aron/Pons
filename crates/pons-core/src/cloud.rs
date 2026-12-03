//! Cloud hosts this machine is connected to (the client side of the cloud
//! tier, #15): `~/.pons/cloud.toml` (or `$PONS_HOME/cloud.toml`) lists each
//! host's name, base URL and optional Cloudflare Access service-token client
//! id. The secrets (the host's device token and the Access client secret)
//! live in the OS keychain under Pons's service, as raw items outside the
//! secrets broker, so they are never listed, granted to agents or injected
//! into agent processes.
//!
//! Nothing here returns a secret to a caller outside Pons: the HTTP client
//! in `pons-api` reads them to build its own requests, and git gets them as
//! `http.<url>.extraHeader` through `GIT_CONFIG_*` environment variables on
//! the git processes Pons runs for fetch, push and clone ([`git_env`]), so
//! they never land in `.git/config`, a command line or a log.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::broker;
use crate::registry::pons_home;
use crate::remote::{RemoteError, read_toml, write_private};

/// The keychain account of a host's device token.
fn token_account(host: &str) -> String {
    format!("cloud:{host}:token")
}

/// The keychain account of a host's Cloudflare Access client secret.
fn cf_secret_account(host: &str) -> String {
    format!("cloud:{host}:cf-secret")
}

/// One connected host, as stored (no secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudHost {
    /// Short name, e.g. `cloud` (the default).
    pub name: String,
    /// Base URL, e.g. `https://pons.example.com` (no trailing slash).
    pub url: String,
    /// Cloudflare Access service token client id, when the host is behind
    /// Access with a service-token policy. Not a secret on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cf_client_id: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub added_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CloudFile {
    #[serde(default, rename = "host")]
    hosts: Vec<CloudHost>,
}

/// The default host name.
pub const DEFAULT_HOST: &str = "cloud";

pub fn config_path() -> PathBuf {
    pons_home().join("cloud.toml")
}

pub fn hosts() -> Result<Vec<CloudHost>, RemoteError> {
    Ok(read_toml::<CloudFile>(&config_path())?.hosts)
}

fn write_hosts(hosts: Vec<CloudHost>) -> Result<(), RemoteError> {
    let text = toml::to_string(&CloudFile { hosts }).expect("cloud config serializes");
    write_private(&config_path(), &text)
}

/// A host by name; with `None`, the only host (or the one named `cloud`).
pub fn host(name: Option<&str>) -> Result<CloudHost, RemoteError> {
    let hosts = hosts()?;
    match name {
        Some(name) => hosts.into_iter().find(|h| h.name == name).ok_or_else(|| {
            RemoteError::Invalid(format!(
                "no cloud host named {name:?} (see `pons cloud status`)"
            ))
        }),
        None => {
            if hosts.len() == 1 {
                return Ok(hosts.into_iter().next().expect("one host"));
            }
            if hosts.is_empty() {
                return Err(RemoteError::Invalid(
                    "not connected to a cloud host: run `pons cloud connect <url>`".into(),
                ));
            }
            hosts
                .into_iter()
                .find(|h| h.name == DEFAULT_HOST)
                .ok_or_else(|| {
                    RemoteError::Invalid(
                        "several cloud hosts are connected; pick one with --host".into(),
                    )
                })
        }
    }
}

/// Normalize and check a host's base URL: `https://`, or `http://` where
/// the network already encrypts and authenticates the connection: loopback
/// (tests, a tunnel on this machine) and the owner's tailnet (a MagicDNS
/// name under `.ts.net` or a Tailscale address; WireGuard carries it, see
/// apps/cloud's Tailscale mode). No path, query or userinfo.
pub fn normalize_url(url: &str) -> Result<String, RemoteError> {
    let url = url.trim().trim_end_matches('/');
    let bad = |why: &str| RemoteError::Invalid(format!("{url:?} isn't a usable host URL: {why}"));
    let rest = if let Some(rest) = url.strip_prefix("https://") {
        rest
    } else if let Some(rest) = url.strip_prefix("http://") {
        if !plain_http_ok(url_host(rest)) {
            return Err(bad(
                "use https:// (plain http is only allowed on localhost and on a tailnet: a .ts.net name or a Tailscale address)",
            ));
        }
        rest
    } else {
        return Err(bad("it must start with https://"));
    };
    if rest.is_empty() {
        return Err(bad("no host name"));
    }
    if rest.contains(['/', '?', '#', '@', ' ']) {
        return Err(bad("give only the base URL, like https://pons.example.com"));
    }
    Ok(url.to_owned())
}

/// The host part of `host[:port][/...]`, without IPv6 brackets.
pub(crate) fn url_host(rest: &str) -> &str {
    if let Some(v6) = rest.strip_prefix('[') {
        return v6.split(']').next().unwrap_or("");
    }
    rest.split([':', '/']).next().unwrap_or("")
}

/// Whether plain http is fine for this host: loopback, or on the tailnet.
pub(crate) fn plain_http_ok(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    if host == "localhost" {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return ip.is_loopback() || crate::tailscale::is_tailscale_ip(ip);
    }
    // `<machine>.<tailnet>.ts.net`: MagicDNS names only resolve inside the
    // tailnet, so traffic to them goes over WireGuard.
    host.strip_suffix(".ts.net")
        .is_some_and(|name| name.contains('.') && !name.starts_with('.'))
}

pub fn validate_host_name(name: &str) -> Result<(), RemoteError> {
    crate::remote::validate_name(name).map_err(|_| {
        RemoteError::Invalid(format!(
            "host name {name:?} must be 1-64 letters, digits, '-', '_' or '.'"
        ))
    })
}

/// Save a host and its secrets (replacing a host of the same name).
pub fn save_host(
    host: CloudHost,
    token: &str,
    cf_secret: Option<&str>,
) -> Result<CloudHost, RemoteError> {
    validate_host_name(&host.name)?;
    let mut host = host;
    host.url = normalize_url(&host.url)?;
    let token = token.trim();
    if token.is_empty() {
        return Err(RemoteError::Invalid("the device token is empty".into()));
    }
    broker::raw_store(&token_account(&host.name), token).map_err(RemoteError::Invalid)?;
    match cf_secret.map(str::trim).filter(|s| !s.is_empty()) {
        Some(secret) => broker::raw_store(&cf_secret_account(&host.name), secret)
            .map_err(RemoteError::Invalid)?,
        None => {
            let _ = broker::raw_delete(&cf_secret_account(&host.name));
        }
    }
    let mut hosts = hosts()?;
    hosts.retain(|h| h.name != host.name);
    hosts.push(host.clone());
    write_hosts(hosts)?;
    Ok(host)
}

/// Forget a host and delete its secrets. Returns whether it existed.
pub fn remove_host(name: &str) -> Result<bool, RemoteError> {
    let mut hosts = hosts()?;
    let before = hosts.len();
    hosts.retain(|h| h.name != name);
    let existed = hosts.len() != before;
    let _ = broker::raw_delete(&token_account(name));
    let _ = broker::raw_delete(&cf_secret_account(name));
    if existed {
        write_hosts(hosts)?;
    }
    Ok(existed)
}

/// The credentials for requests to a host. Kept inside Pons: it has no
/// `Serialize` or `Debug` that would print the values.
pub struct Credentials {
    pub token: String,
    pub cf: Option<(String, String)>,
}

impl Credentials {
    /// Request headers as (name, value) pairs.
    pub fn headers(&self) -> Vec<(String, String)> {
        let mut headers = vec![("Authorization".to_owned(), format!("Bearer {}", self.token))];
        if let Some((id, secret)) = &self.cf {
            headers.push(("CF-Access-Client-Id".to_owned(), id.clone()));
            headers.push(("CF-Access-Client-Secret".to_owned(), secret.clone()));
        }
        headers
    }
}

/// Read a host's credentials from the keychain.
pub fn credentials(host: &CloudHost) -> Result<Credentials, RemoteError> {
    let token = broker::raw_fetch(&token_account(&host.name))
        .map_err(RemoteError::Invalid)?
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            RemoteError::Invalid(format!(
                "no device token for cloud host {:?} in the keychain; run `pons cloud connect` again",
                host.name
            ))
        })?;
    let cf = match &host.cf_client_id {
        Some(id) => {
            let secret = broker::raw_fetch(&cf_secret_account(&host.name))
                .map_err(RemoteError::Invalid)?
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
            Some((id.clone(), secret))
        }
        None => None,
    };
    Ok(Credentials { token, cf })
}

/// The git URL of a repo on a host: `<url>/v1/git/<repo name>`.
pub fn git_url(host: &CloudHost, repo: &str) -> String {
    format!("{}/v1/git/{repo}", host.url)
}

/// The connected host a git remote URL points at, if any.
pub fn host_for_git_url(url: &str) -> Option<CloudHost> {
    let url = url.trim();
    hosts()
        .ok()?
        .into_iter()
        .find(|h| url.starts_with(&format!("{}/v1/git/", h.url)))
}

/// `GIT_CONFIG_*` variables that make git send a host's headers, scoped to
/// that host's URL, for a git process Pons runs.
pub fn git_env_for(host: &CloudHost) -> Result<Vec<(String, String)>, RemoteError> {
    let creds = credentials(host)?;
    let key = format!("http.{}/.extraHeader", host.url);
    let headers = creds.headers();
    let mut env = vec![("GIT_CONFIG_COUNT".to_owned(), headers.len().to_string())];
    for (i, (name, value)) in headers.into_iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{i}"), key.clone()));
        env.push((format!("GIT_CONFIG_VALUE_{i}"), format!("{name}: {value}")));
    }
    Ok(env)
}

/// The environment for a network git command (`fetch`, `push`) in `root`
/// against `remote`: the host's headers when the remote is a connected
/// cloud host, else nothing. A missing token is an error only for cloud
/// remotes; other remotes never touch the keychain.
pub fn git_env(root: &Path, remote: &str) -> Result<Vec<(String, String)>, RemoteError> {
    let out = std::process::Command::new("git")
        .args(["config", "--get", &format!("remote.{remote}.url")])
        .current_dir(root)
        .output();
    let url = match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_owned(),
        _ => return Ok(Vec::new()),
    };
    match host_for_git_url(&url) {
        Some(host) => git_env_for(&host),
        None => Ok(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            normalize_url("https://pons.example.com/").unwrap(),
            "https://pons.example.com"
        );
        assert_eq!(
            normalize_url("http://127.0.0.1:7878").unwrap(),
            "http://127.0.0.1:7878"
        );
        assert!(normalize_url("http://pons.example.com").is_err());
        assert!(normalize_url("ftp://x").is_err());
        assert!(normalize_url("https://user:pw@x.com").is_err());
        assert!(normalize_url("https://x.com/v1").is_err());
        assert!(normalize_url("https://").is_err());
    }

    #[test]
    fn tailnet_urls_may_be_plain_http() {
        for ok in [
            "http://pons-cloud.tail1a2b3.ts.net:7878",
            "http://Pons-Cloud.Tail1A2B3.TS.NET:7878/",
            "http://pons-cloud.tail1a2b3.ts.net",
            "http://100.101.102.103:7878",
            "http://[fd7a:115c:a1e0::9]:7878",
            "http://[::1]:7878",
            "http://localhost:7878",
        ] {
            assert!(normalize_url(ok).is_ok(), "{ok}");
        }
        assert_eq!(
            normalize_url("http://pons-cloud.tail1a2b3.ts.net:7878/").unwrap(),
            "http://pons-cloud.tail1a2b3.ts.net:7878"
        );
        for bad in [
            "http://ts.net:7878",
            "http://tail1a2b3.ts.net.evil.com:7878",
            "http://evil-ts.net:7878",
            "http://.ts.net",
            "http://192.168.1.5:7878",
            "http://100.128.0.1:7878",
            "http://[2001:db8::1]:7878",
            "http://pons-cloud:7878",
            "http://pons-cloud.tail1a2b3.ts.net:7878/v1",
        ] {
            assert!(normalize_url(bad).is_err(), "{bad}");
        }
    }
}
