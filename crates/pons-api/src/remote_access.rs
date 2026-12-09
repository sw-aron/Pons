//! Remote access settings and status: `pons remote status`, `pons daemon
//! serve-remote`, the matching MCP tools and the app's Remote access card
//! all go through here. Tokens and permissions stay in the CLI (host-only
//! management); the config and token files are `pons_core::remote`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use pons_core::remote::{self, CfAccess, RemoteConfig, TokenRecord};
use pons_core::tailscale;
use serde::Serialize;
use serde_json::Value;

use crate::{Client, Request, socket_path};

/// The default address for Cloudflare Tunnel.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:7878";

/// How remote access is set up, from the config.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Off,
    /// On the Tailscale address, tailnet peers only.
    Tailscale,
    /// On a loopback address, for Cloudflare Tunnel.
    Cloudflare,
    /// On some other address given with `--listen`.
    Listen,
}

impl Mode {
    pub fn of(config: &RemoteConfig) -> Mode {
        if config.tailscale {
            return Mode::Tailscale;
        }
        match &config.listen {
            None => Mode::Off,
            Some(l) if is_loopback(l) => Mode::Cloudflare,
            Some(_) => Mode::Listen,
        }
    }
}

fn is_loopback(listen: &str) -> bool {
    listen
        .parse::<SocketAddr>()
        .map(|a| a.ip().is_loopback())
        .unwrap_or_else(|_| listen.starts_with("localhost:"))
}

#[derive(Debug, Serialize)]
pub struct RemoteStatus {
    pub mode: Mode,
    /// `listen` from the config: where ponsd serves HTTP after a restart.
    pub listen: Option<String>,
    /// `tailscale` from the config.
    pub tailscale: bool,
    /// The port Tailscale mode uses (set when `tailscale` is).
    pub port: Option<u16>,
    pub cf_access: Option<CfAccess>,
    /// Where the running daemon actually serves HTTP (None: off, not
    /// running, or not bound yet).
    pub serving: Option<String>,
    pub daemon_running: bool,
    /// The running daemon's listener: `{mode, state, detail, addrs, url,
    /// ip_url, magicdns_url, retry_in_secs}`; state is `starting`,
    /// `listening`, `waiting` (for Tailscale), `retrying` or `error`.
    pub listener: Option<Value>,
    /// The URL to give clients: the MagicDNS one when known, else the IP
    /// one. From the daemon when it's listening, else (Tailscale mode)
    /// from what Tailscale reports now.
    pub url: Option<String>,
    pub ip_url: Option<String>,
    pub magicdns_url: Option<String>,
    pub tokens: Vec<TokenRecord>,
    pub config_path: PathBuf,
    pub tokens_path: PathBuf,
}

pub async fn status() -> Result<RemoteStatus, String> {
    let config = remote::read_config().map_err(|e| e.to_string())?;
    let tokens = remote::list_tokens().map_err(|e| e.to_string())?;
    let ping = match Client::connect(&socket_path()).await {
        Ok(mut client) => client.call(Path::new("/"), Request::Ping).await.ok(),
        Err(_) => None,
    };
    let serving = ping
        .as_ref()
        .and_then(|p| p["http"].as_str().map(str::to_owned));
    let listener = ping
        .as_ref()
        .map(|p| p["remote"].clone())
        .filter(|r| !r.is_null());
    let text = |key: &str| {
        listener
            .as_ref()
            .filter(|l| l["state"] == "listening")
            .and_then(|l| l[key].as_str().map(str::to_owned))
    };
    let (mut url, mut ip_url, mut magicdns_url) =
        (text("url"), text("ip_url"), text("magicdns_url"));
    if url.is_none()
        && let Some(addr) = &serving
    {
        url = Some(format!("http://{addr}"));
        ip_url = url.clone();
    }
    if url.is_none() && config.tailscale {
        let port = config.tailscale_port();
        if let Ok(Some(info)) = tokio::task::spawn_blocking(tailscale::discover).await {
            magicdns_url = info.magicdns_url(port);
            ip_url = info.ip_url(port);
            url = magicdns_url.clone().or_else(|| ip_url.clone());
        }
    }
    Ok(RemoteStatus {
        mode: Mode::of(&config),
        port: config.tailscale.then(|| config.tailscale_port()),
        listen: config.listen,
        tailscale: config.tailscale,
        cf_access: config.cf_access,
        serving,
        daemon_running: ping.is_some(),
        listener,
        url,
        ip_url,
        magicdns_url,
        tokens,
        config_path: remote::config_path(),
        tokens_path: remote::tokens_path(),
    })
}

/// Where Tailscale stands on this machine (installed, signed in, running;
/// device and tailnet), for the app's guided phone setup. Read-only.
pub async fn tailscale_state() -> Result<tailscale::MachineState, String> {
    tokio::task::spawn_blocking(tailscale::machine_state)
        .await
        .map_err(|e| e.to_string())
}

/// One line about the running daemon's listener, for `pons remote status`
/// and `pons daemon status`.
pub fn render_listener(listener: Option<&Value>, serving: Option<&str>) -> Option<String> {
    let Some(l) = listener else {
        return serving.map(|addr| format!("serving remote clients on http://{addr}"));
    };
    let detail = l["detail"].as_str().unwrap_or("");
    let retry = l["retry_in_secs"]
        .as_u64()
        .map(|s| format!(", next try in {s}s"))
        .unwrap_or_default();
    Some(match l["state"].as_str().unwrap_or("") {
        "listening" => {
            let url = l["url"].as_str().unwrap_or("?");
            let mut line = format!("serving remote clients on {url}");
            if let Some(ip) = l["ip_url"].as_str().filter(|ip| *ip != url) {
                line.push_str(&format!(" (also {ip})"));
            }
            if l["mode"] == "tailscale" {
                line.push_str("; tailnet peers only");
            }
            line
        }
        "waiting" => format!("waiting for Tailscale{retry}"),
        "retrying" => format!("remote listener not up yet: {detail} (retrying{retry})"),
        "error" => format!("remote listener off: {detail}"),
        _ => "remote listener starting".to_owned(),
    })
}

pub fn render_status(s: &RemoteStatus) -> String {
    let mut out = if !s.daemon_running {
        "ponsd is not running".to_owned()
    } else {
        match render_listener(s.listener.as_ref(), s.serving.as_deref()) {
            Some(line) => format!("ponsd: {line}"),
            None => "ponsd is running without the HTTP listener".to_owned(),
        }
    };
    match s.mode {
        Mode::Off => out.push_str(
            "\n  config:  remote access off (pons daemon serve-remote --tailscale, or --listen 127.0.0.1:7878 for Cloudflare Tunnel)",
        ),
        Mode::Tailscale => out.push_str(&format!(
            "\n  config:  tailscale = true, port {}",
            s.port.unwrap_or(tailscale::DEFAULT_PORT)
        )),
        Mode::Cloudflare | Mode::Listen => {
            if let Some(listen) = &s.listen {
                out.push_str(&format!("\n  config:  listen = {listen}"));
            }
        }
    }
    if let Some(url) = &s.magicdns_url {
        out.push_str(&format!("\n  MagicDNS: {url}"));
    }
    if let Some(url) = &s.ip_url {
        out.push_str(&format!("\n  IP URL:  {url}"));
    }
    if let Some(cf) = &s.cf_access {
        out.push_str(&format!(
            "\n  Cloudflare Access: team {} (aud {})",
            cf.team_domain, cf.aud
        ));
        if s.mode == Mode::Tailscale {
            out.push_str(
                "\n  note:    Cloudflare Access is still required, and requests over Tailscale don't carry it (--no-cf-access turns it off)",
            );
        }
    }
    out.push_str(&format!("\n  tokens:  {}", s.tokens.len()));
    for t in &s.tokens {
        out.push_str(&format!("\n    {}  {:<5}  {}", t.id, t.scope, t.name));
    }
    out
}

/// What to change with `pons daemon serve-remote`.
#[derive(Debug, Default)]
pub struct ServeRemoteOptions {
    /// Serve on this address (turns Tailscale mode off).
    pub listen: Option<String>,
    /// Serve on the Tailscale address, tailnet peers only (clears `listen`).
    pub tailscale: bool,
    /// Port for Tailscale mode. Only with `tailscale`.
    pub port: Option<u16>,
    /// Turn remote access off.
    pub off: bool,
    pub cf_access: Option<CfAccess>,
    pub no_cf_access: bool,
}

/// What `pons daemon serve-remote` changed.
#[derive(Debug, Serialize)]
pub struct ServeRemote {
    pub config: RemoteConfig,
    pub mode: Mode,
    pub config_path: PathBuf,
    /// Whether the background service was restarted to apply it.
    pub restarted: bool,
    pub message: String,
}

/// The config `options` make from `config`.
pub fn apply(
    mut config: RemoteConfig,
    options: ServeRemoteOptions,
) -> Result<RemoteConfig, String> {
    let ServeRemoteOptions {
        listen,
        tailscale,
        port,
        off,
        cf_access,
        no_cf_access,
    } = options;
    if port.is_some() && !tailscale {
        return Err("--port goes with --tailscale (use --listen <addr:port> otherwise)".into());
    }
    if [off, tailscale, listen.is_some()]
        .iter()
        .filter(|b| **b)
        .count()
        > 1
    {
        return Err("choose one of --off, --tailscale and --listen".into());
    }
    if off {
        config.off = true;
        config.listen = None;
        config.tailscale = false;
        config.port = None;
    } else if tailscale {
        config.tailscale = true;
        config.listen = None;
        if port.is_some() {
            config.port = port;
        }
    } else if let Some(listen) = listen {
        listen
            .parse::<SocketAddr>()
            .map_err(|e| format!("--listen {listen:?}: {e} (expected e.g. 127.0.0.1:7878)"))?;
        config.listen = Some(listen);
        config.tailscale = false;
        config.port = None;
    } else if !config.enabled() && cf_access.is_none() && !no_cf_access {
        config.listen = Some(DEFAULT_LISTEN.to_owned());
    }
    if config.enabled() {
        config.off = false;
    }
    if no_cf_access {
        config.cf_access = None;
    } else if cf_access.is_some() {
        config.cf_access = cf_access;
    }
    Ok(config)
}

/// Change `~/.pons/remote.toml` and restart the background service if it's
/// installed; a ponsd started by hand needs a restart.
pub fn serve_remote(options: ServeRemoteOptions) -> Result<ServeRemote, String> {
    let config = apply(remote::read_config().map_err(|e| e.to_string())?, options)?;
    remote::write_config(&config).map_err(|e| e.to_string())?;
    let restarted = crate::service::is_installed() && crate::service::restart().is_ok();
    let mode = Mode::of(&config);
    let state = match (mode, &config.listen) {
        (Mode::Off, _) => "remote access is off".to_owned(),
        (Mode::Tailscale, _) => format!(
            "ponsd will serve remote clients on this machine's Tailscale address, port {} (tailnet peers only; it waits for Tailscale if it isn't up)",
            config.tailscale_port()
        ),
        (_, Some(l)) => format!("ponsd will serve remote clients on http://{l}"),
        (_, None) => unreachable!("listen modes have an address"),
    };
    let message = if restarted {
        format!("{state} (restarted the background service)")
    } else {
        format!("{state} once ponsd restarts")
    };
    Ok(ServeRemote {
        config,
        mode,
        config_path: remote::config_path(),
        restarted,
        message,
    })
}

/// The app's Remote access card: `off`, `tailscale` or `cloudflare` (keeps a
/// loopback `listen` already set, else 127.0.0.1:7878).
pub fn set_mode(mode: &str) -> Result<ServeRemote, String> {
    let options = match mode {
        "off" => ServeRemoteOptions {
            off: true,
            ..Default::default()
        },
        "tailscale" => ServeRemoteOptions {
            tailscale: true,
            ..Default::default()
        },
        "cloudflare" => {
            let current = remote::read_config().map_err(|e| e.to_string())?;
            let listen = current
                .listen
                .filter(|l| is_loopback(l))
                .unwrap_or_else(|| DEFAULT_LISTEN.to_owned());
            ServeRemoteOptions {
                listen: Some(listen),
                ..Default::default()
            }
        }
        other => {
            return Err(format!(
                "unknown remote access mode {other:?} (expected off, tailscale or cloudflare)"
            ));
        }
    };
    serve_remote(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> ServeRemoteOptions {
        ServeRemoteOptions::default()
    }

    #[test]
    fn modes_switch_cleanly() {
        let on = apply(RemoteConfig::default(), opts()).unwrap();
        assert_eq!(on.listen.as_deref(), Some(DEFAULT_LISTEN));
        assert_eq!(Mode::of(&on), Mode::Cloudflare);

        let ts = apply(
            on,
            ServeRemoteOptions {
                tailscale: true,
                port: Some(9000),
                ..opts()
            },
        )
        .unwrap();
        assert!(ts.tailscale);
        assert_eq!(ts.listen, None);
        assert_eq!(ts.tailscale_port(), 9000);
        assert_eq!(Mode::of(&ts), Mode::Tailscale);
        // Already on: a bare serve-remote changes nothing.
        let same = apply(ts.clone(), opts()).unwrap();
        assert_eq!(same, ts);

        let listen = apply(
            ts,
            ServeRemoteOptions {
                listen: Some("100.101.102.103:7878".into()),
                ..opts()
            },
        )
        .unwrap();
        assert!(!listen.tailscale);
        assert_eq!(listen.port, None);
        assert_eq!(Mode::of(&listen), Mode::Listen);

        let off = apply(
            listen,
            ServeRemoteOptions {
                off: true,
                ..opts()
            },
        )
        .unwrap();
        assert_eq!(Mode::of(&off), Mode::Off);
        assert!(!off.enabled());
        // Off is written down, so nothing turns it on by itself (L117).
        assert!(off.off);
        let on = apply(
            off,
            ServeRemoteOptions {
                tailscale: true,
                ..opts()
            },
        )
        .unwrap();
        assert!(!on.off);
    }

    #[test]
    fn bad_combinations() {
        assert!(
            apply(
                RemoteConfig::default(),
                ServeRemoteOptions {
                    port: Some(1),
                    ..opts()
                }
            )
            .is_err()
        );
        assert!(
            apply(
                RemoteConfig::default(),
                ServeRemoteOptions {
                    tailscale: true,
                    listen: Some(DEFAULT_LISTEN.into()),
                    ..opts()
                }
            )
            .is_err()
        );
        assert!(
            apply(
                RemoteConfig::default(),
                ServeRemoteOptions {
                    listen: Some("nope".into()),
                    ..opts()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn listener_lines() {
        let l = serde_json::json!({
            "mode": "tailscale", "state": "listening",
            "url": "http://mac.tail1.ts.net:7878", "ip_url": "http://100.83.1.2:7878",
        });
        assert_eq!(
            render_listener(Some(&l), None).unwrap(),
            "serving remote clients on http://mac.tail1.ts.net:7878 (also http://100.83.1.2:7878); tailnet peers only"
        );
        let w = serde_json::json!({"mode": "tailscale", "state": "waiting", "retry_in_secs": 8});
        assert_eq!(
            render_listener(Some(&w), None).unwrap(),
            "waiting for Tailscale, next try in 8s"
        );
        assert_eq!(render_listener(None, None), None);
        assert_eq!(
            render_listener(None, Some("127.0.0.1:7878")).unwrap(),
            "serving remote clients on http://127.0.0.1:7878"
        );
    }
}
