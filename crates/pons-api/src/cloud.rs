//! The client side of the cloud tier (#15): connect this machine to an
//! always-on Pons host (`apps/cloud`, or any `ponsd` serving remote
//! clients), see its repos, have it clone one, and clone a repo from it so
//! this machine's Pons works on a local copy whose source of truth is the
//! host (see "Cloud tier" in docs/SPEC.md).
//!
//! Hosts and their URLs are in `~/.pons/cloud.toml`; the device token and
//! the Cloudflare Access client secret are in the OS keychain
//! (`pons_core::cloud`). Nothing here returns them: results carry the
//! host's name, URL, reachability and who the token is, never a secret.

use std::path::Path;
use std::time::Duration;

use pons_core::cloud::{self, CloudHost, Credentials};
use serde::Serialize;
use serde_json::{Value, json};

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .http_status_as_error(false)
        .build()
        .into()
}

/// One HTTP call to a host. Returns the status and the JSON body.
fn call(
    url: &str,
    creds: Option<&Credentials>,
    path: &str,
    body: Option<&Value>,
) -> Result<(u16, Value), String> {
    let agent = agent();
    let full = format!("{url}{path}");
    let headers = creds.map(Credentials::headers).unwrap_or_default();
    let result = match body {
        Some(body) => {
            let mut req = agent.post(&full).header("Content-Type", "application/json");
            for (k, v) in &headers {
                req = req.header(k, v);
            }
            req.send(body.to_string())
        }
        None => {
            let mut req = agent.get(&full);
            for (k, v) in &headers {
                req = req.header(k, v);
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
    let value = serde_json::from_str(&text).unwrap_or_else(|_| {
        // Cloudflare Access answers an unauthenticated request with its
        // sign-in page (HTML), not JSON.
        let hint = if text.contains("cloudflareaccess") || text.contains("Cloudflare Access") {
            "Cloudflare Access refused the request: check the service token's client id and secret"
        } else {
            "the host didn't answer with JSON (is this a Pons host?)"
        };
        json!({ "error": hint })
    });
    Ok((status, value))
}

fn http_error(url: &str, status: u16, body: &Value) -> String {
    let detail = body["error"].as_str().unwrap_or("no detail");
    match status {
        401 => format!("{url} refused the device token (401): {detail}"),
        403 => format!("{url} doesn't allow this (403): {detail}"),
        429 => format!("{url} is rate limiting failed sign-ins (429); wait a minute"),
        _ => format!("{url} answered {status}: {detail}"),
    }
}

/// A connected host and what it says about itself and the token.
#[derive(Debug, Clone, Serialize)]
pub struct HostStatus {
    pub name: String,
    pub url: String,
    /// Whether requests carry a Cloudflare Access service token.
    pub cf_access: bool,
    pub added_at: i64,
    /// `GET /v1/health` answered.
    pub reachable: bool,
    /// ponsd's version and protocol on the host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<u64>,
    /// `GET /v1/whoami`: the token's id, name and scope, the principal and
    /// its role (never the token itself).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whoami: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn probe(host: &CloudHost, creds: Option<&Credentials>) -> HostStatus {
    let mut status = HostStatus {
        name: host.name.clone(),
        url: host.url.clone(),
        cf_access: host.cf_client_id.is_some(),
        added_at: host.added_at,
        reachable: false,
        version: None,
        protocol: None,
        whoami: None,
        error: None,
    };
    // Health is unauthenticated at ponsd, but Access still wants the
    // service token at Cloudflare's edge, so send the headers anyway.
    match call(&host.url, creds, "/v1/health", None) {
        Ok((200, body)) if body["ok"] == true => {
            status.reachable = true;
            status.version = body["version"].as_str().map(str::to_owned);
            status.protocol = body["protocol"].as_u64();
        }
        Ok((code, body)) => {
            status.error = Some(http_error(&host.url, code, &body));
            return status;
        }
        Err(e) => {
            status.error = Some(e);
            return status;
        }
    }
    let Some(creds) = creds else {
        return status;
    };
    match call(&host.url, Some(creds), "/v1/whoami", None) {
        Ok((200, body)) => status.whoami = Some(body),
        Ok((code, body)) => status.error = Some(http_error(&host.url, code, &body)),
        Err(e) => status.error = Some(e),
    }
    status
}

/// What `connect` needs. The secrets are only used to test the connection
/// and are then stored in the keychain.
pub struct ConnectOptions {
    /// Host name (default `cloud`).
    pub name: Option<String>,
    pub url: String,
    pub token: String,
    pub cf_client_id: Option<String>,
    pub cf_secret: Option<String>,
}

/// Test a host with the given token (health and whoami must both answer),
/// then save it: URL in `~/.pons/cloud.toml`, secrets in the keychain.
/// Nothing is saved if the test fails.
pub fn cloud_connect(options: ConnectOptions) -> Result<HostStatus, String> {
    let name = options
        .name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| cloud::DEFAULT_HOST.to_owned());
    cloud::validate_host_name(&name).map_err(|e| e.to_string())?;
    let url = cloud::normalize_url(&options.url).map_err(|e| e.to_string())?;
    let token = options.token.trim().to_owned();
    if token.is_empty() {
        return Err("give the host's device token (see apps/cloud/README.md)".into());
    }
    let cf_client_id = options
        .cf_client_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let cf_secret = options
        .cf_secret
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if cf_client_id.is_some() != cf_secret.is_some() {
        return Err(
            "a Cloudflare Access service token needs both the client id and the client secret"
                .into(),
        );
    }
    let host = CloudHost {
        name,
        url,
        cf_client_id: cf_client_id.clone(),
        added_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    };
    let creds = Credentials {
        token: token.clone(),
        cf: cf_client_id.zip(cf_secret.clone()),
    };
    let status = probe(&host, Some(&creds));
    if let Some(error) = &status.error {
        return Err(format!("not connected: {error}"));
    }
    cloud::save_host(host, &token, cf_secret.as_deref()).map_err(|e| e.to_string())?;
    Ok(status)
}

/// Every connected host (or one), tested now.
pub fn cloud_status(name: Option<&str>) -> Result<Vec<HostStatus>, String> {
    let hosts = match name {
        Some(_) => vec![cloud::host(name).map_err(|e| e.to_string())?],
        None => cloud::hosts().map_err(|e| e.to_string())?,
    };
    Ok(hosts
        .iter()
        .map(|host| match cloud::credentials(host) {
            Ok(creds) => probe(host, Some(&creds)),
            Err(e) => {
                let mut status = probe(host, None);
                status.error = Some(e.to_string());
                status
            }
        })
        .collect())
}

/// Forget a host and delete its secrets from the keychain.
pub fn cloud_disconnect(name: Option<&str>) -> Result<Value, String> {
    let host = cloud::host(name).map_err(|e| e.to_string())?;
    let removed = cloud::remove_host(&host.name).map_err(|e| e.to_string())?;
    Ok(json!({ "name": host.name, "url": host.url, "removed": removed }))
}

/// Run a `/v1/op/<name>` on a host.
fn op(host: &CloudHost, name: &str, args: Value) -> Result<Value, String> {
    let creds = cloud::credentials(host).map_err(|e| e.to_string())?;
    let (status, body) = call(
        &host.url,
        Some(&creds),
        &format!("/v1/op/{name}"),
        Some(&args),
    )?;
    if status != 200 {
        return Err(http_error(&host.url, status, &body));
    }
    if let Some(error) = body["error"].as_str() {
        return Err(error.to_owned());
    }
    Ok(body["result"].clone())
}

/// The repos registered on a host (its `pons repos list`).
pub fn cloud_repos(host: Option<&str>) -> Result<Value, String> {
    let host = cloud::host(host).map_err(|e| e.to_string())?;
    op(&host, "repos", json!({}))
}

/// Have the host clone a git URL (with its own git credentials), start
/// Pons there and register it. Needs the owner role on the host.
pub fn cloud_host_clone(
    host: Option<&str>,
    url: &str,
    name: Option<&str>,
) -> Result<Value, String> {
    let host = cloud::host(host).map_err(|e| e.to_string())?;
    let mut args = json!({ "url": url });
    if let Some(name) = name {
        args["name"] = name.into();
    }
    op(&host, "repo_clone", args)
}

/// A repo name as hosts serve it at `/v1/git/<name>`.
pub fn check_repo_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 100
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "{name:?} isn't a repo name a host serves: use letters, digits, '-', '_' or '.'"
        ))
    }
}

/// The remote name a cloud clone gets.
pub const CLOUD_REMOTE: &str = "cloud";

/// After cloning: check out the host's trunk as a local branch (the host
/// keeps its git HEAD detached, so `git clone` can't tell which branch is
/// trunk), so Pons picks it as trunk.
fn checkout_trunk(dest: &Path) -> Result<(), String> {
    let out = std::process::Command::new("git")
        .args([
            "for-each-ref",
            "--format=%(refname:strip=3)",
            &format!("refs/remotes/{CLOUD_REMOTE}/"),
        ])
        .current_dir(dest)
        .output()
        .map_err(|e| format!("running git: {e}"))?;
    let branches: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .filter(|b| b != "HEAD")
        .collect();
    let trunk = ["main", "master", "trunk"]
        .iter()
        .find(|c| branches.iter().any(|b| b == *c))
        .map(|c| (*c).to_owned())
        .or_else(|| (branches.len() == 1).then(|| branches[0].clone()));
    let Some(trunk) = trunk else {
        // An empty repo, or no way to tell: leave git's choice.
        return Ok(());
    };
    let out = std::process::Command::new("git")
        .args([
            "checkout",
            "--quiet",
            "-B",
            &trunk,
            &format!("{CLOUD_REMOTE}/{trunk}"),
        ])
        .current_dir(dest)
        .output()
        .map_err(|e| format!("running git: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "checking out {trunk}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Clone a repo from a host into `dest` over the host's git endpoint, start
/// Pons there and register it. The clone's remote is named `cloud` and
/// trunk follows the host's (git authority): the host is the source of
/// truth, landing here pushes there, and `pons fetch` brings in what landed
/// on the host. The token never goes into `.git/config`: Pons passes it to
/// git for each fetch, push and this clone.
pub async fn cloud_clone(host: Option<&str>, repo: &str, dest: &Path) -> Result<Value, String> {
    check_repo_name(repo)?;
    let host = cloud::host(host).map_err(|e| e.to_string())?;
    let env = cloud::git_env_for(&host).map_err(|e| e.to_string())?;
    let url = cloud::git_url(&host, repo);
    let mut info = crate::new_repo::repo_clone_with(
        &url,
        dest,
        &["--origin", CLOUD_REMOTE],
        env,
        Some(checkout_trunk),
    )
    .await?;
    // Trunk follows the host: git authority with `cloud` as the remote
    // (Pons only picks `origin` by itself).
    crate::run_local(
        dest.to_owned(),
        crate::Request::Authority {
            set: Some(pons_core::config::Authority::Git),
            remote: Some(CLOUD_REMOTE.to_owned()),
            land_via: None,
        },
    )
    .await
    .map_err(|e| {
        format!(
            "cloned into {}, but setting the remote failed: {e}",
            dest.display()
        )
    })?;
    info["cloud_host"] = host.name.into();
    info["remote"] = CLOUD_REMOTE.into();
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_names() {
        assert!(check_repo_name("pons").is_ok());
        assert!(check_repo_name("my-app_2.0").is_ok());
        assert!(check_repo_name("").is_err());
        assert!(check_repo_name("..").is_err());
        assert!(check_repo_name("a/b").is_err());
        assert!(check_repo_name("a b").is_err());
    }
}
