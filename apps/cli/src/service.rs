//! `pons daemon install|uninstall|status`: run ponsd as a per-user
//! background service (launchd on macOS, systemd --user on Linux).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use pons_api::{Client, Request, socket_path};
use serde::Serialize;

const LABEL: &str = "dev.pons.ponsd";

#[derive(Debug, Serialize)]
pub struct DaemonStatus {
    pub running: bool,
    pub socket: PathBuf,
    pub version: Option<String>,
    pub repos: Vec<String>,
    pub service_file: Option<PathBuf>,
}

/// Find `ponsd` next to the running `pons` binary, else on PATH.
fn ponsd_path() -> Result<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join("ponsd");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    let out = Command::new("which")
        .arg("ponsd")
        .output()
        .context("looking for ponsd")?;
    if out.status.success() {
        let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !path.is_empty() {
            return Ok(PathBuf::from(path));
        }
    }
    bail!(
        "couldn't find the ponsd binary next to pons or on PATH; build it with `cargo build --release`"
    )
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn service_file() -> PathBuf {
    if cfg!(target_os = "macos") {
        home()
            .join("Library/LaunchAgents")
            .join(format!("{LABEL}.plist"))
    } else {
        home().join(".config/systemd/user/ponsd.service")
    }
}

fn log_file() -> PathBuf {
    home().join(".pons").join("ponsd.log")
}

/// Whether `pons daemon install` has set up the background service.
pub fn is_installed() -> bool {
    service_file().exists()
}

pub fn install() -> Result<String> {
    let ponsd = ponsd_path()?;
    let file = service_file();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    std::fs::create_dir_all(home().join(".pons")).context("creating ~/.pons")?;
    if cfg!(target_os = "macos") {
        std::fs::write(&file, launchd_plist(&ponsd, &log_file()))
            .with_context(|| format!("writing {}", file.display()))?;
        // Reinstalling: unload the old definition first; ignore "not loaded".
        let _ = Command::new("launchctl").arg("unload").arg(&file).output();
        run("launchctl", &["load", "-w", &file.to_string_lossy()])?;
    } else {
        std::fs::write(&file, systemd_unit(&ponsd))
            .with_context(|| format!("writing {}", file.display()))?;
        run("systemctl", &["--user", "daemon-reload"])?;
        run("systemctl", &["--user", "enable", "--now", "ponsd.service"])?;
    }
    Ok(format!(
        "Installed ponsd as a background service\n  binary:  {}\n  service: {}\n  socket:  {}\n  log:     {}",
        ponsd.display(),
        file.display(),
        socket_path().display(),
        log_file().display()
    ))
}

pub fn uninstall() -> Result<String> {
    let file = service_file();
    if cfg!(target_os = "macos") {
        if file.exists() {
            let _ = Command::new("launchctl").arg("unload").arg(&file).output();
        }
    } else {
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", "ponsd.service"])
            .output();
    }
    if file.exists() {
        std::fs::remove_file(&file).with_context(|| format!("removing {}", file.display()))?;
    }
    if !cfg!(target_os = "macos") {
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output();
    }
    Ok("Stopped ponsd and removed the background service".to_owned())
}

pub async fn status() -> DaemonStatus {
    let socket = socket_path();
    let file = service_file();
    let service_file = file.exists().then_some(file);
    let ping = match Client::connect(&socket).await {
        Ok(mut client) => client.call(Path::new("/"), Request::Ping).await.ok(),
        Err(_) => None,
    };
    match ping {
        Some(info) => DaemonStatus {
            running: true,
            socket,
            version: info["version"].as_str().map(str::to_owned),
            repos: info["repos"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            service_file,
        },
        None => DaemonStatus {
            running: false,
            socket,
            version: None,
            repos: Vec::new(),
            service_file,
        },
    }
}

pub fn render_status(s: &DaemonStatus) -> String {
    let mut out = if s.running {
        format!(
            "ponsd is running (v{}) on {}",
            s.version.as_deref().unwrap_or("?"),
            s.socket.display()
        )
    } else {
        format!(
            "ponsd is not running (socket {}); pons runs commands in-process instead",
            s.socket.display()
        )
    };
    match &s.service_file {
        Some(f) => out.push_str(&format!("\n  service: {}", f.display())),
        None => out.push_str("\n  service: not installed (`pons daemon install`)"),
    }
    if s.running {
        if s.repos.is_empty() {
            out.push_str("\n  repos:   none yet (repos load on first use)");
        } else {
            for repo in &s.repos {
                out.push_str(&format!("\n  repo:    {repo}"));
            }
        }
    }
    out
}

fn run(program: &str, args: &[&str]) -> Result<()> {
    let out = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("running {program}"))?;
    if !out.status.success() {
        bail!(
            "`{program} {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn launchd_plist(ponsd: &Path, log: &Path) -> String {
    let ponsd = xml_escape(&ponsd.to_string_lossy());
    let log = xml_escape(&log.to_string_lossy());
    // launchd starts services with a minimal PATH; ponsd runs `git`.
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{ponsd}</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin</string>
  </dict>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#
    )
}

fn systemd_unit(ponsd: &Path) -> String {
    format!(
        "[Unit]\nDescription=Pons daemon\n\n[Service]\nExecStart={}\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
        ponsd.display()
    )
}
