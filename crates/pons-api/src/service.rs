//! ponsd as a per-user background service (launchd on macOS, systemd --user
//! on Linux): `pons daemon install|uninstall|restart|status`, the matching MCP
//! tools, and the app's "Command line tools" card all go through here.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::{Client, socket_path};

pub const LABEL: &str = "dev.pons.ponsd";

#[derive(Debug, Serialize)]
pub struct DaemonStatus {
    pub running: bool,
    pub socket: PathBuf,
    pub version: Option<String>,
    pub repos: Vec<String>,
    pub service_file: Option<PathBuf>,
    /// The ponsd binary the installed service runs (from the service file).
    pub binary: Option<PathBuf>,
    /// The running daemon's own executable, from the `version` handshake
    /// (None from daemons older than 0.2.2, or when it isn't running).
    pub running_binary: Option<PathBuf>,
    /// Where the running daemon serves remote clients, once bound.
    pub http: Option<String>,
    /// The running daemon's remote listener (see
    /// `remote_access::RemoteStatus::listener`), when remote access is on.
    pub remote: Option<serde_json::Value>,
}

/// The running executable with symlinks resolved, so `/usr/local/bin/pons`
/// linked into `Pons.app` finds the `ponsd` next to the real binary.
fn current_exe_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    exe.parent().map(Path::to_path_buf)
}

/// Find `ponsd` next to the running `pons` binary, else on PATH.
pub fn ponsd_path() -> Result<PathBuf, String> {
    if let Some(dir) = current_exe_dir() {
        let candidate = dir.join("ponsd");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    if let Some(found) = crate::cli_tools::which("ponsd", std::env::var_os("PATH").as_deref()) {
        return Ok(found);
    }
    Err(
        "couldn't find the ponsd binary next to pons or on PATH; build it with `cargo build --release`, \
or install the command line tools from the Pons app"
            .to_owned(),
    )
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn service_file() -> PathBuf {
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

/// The ponsd binary the installed service runs, read from its service file.
pub fn service_binary() -> Option<PathBuf> {
    let text = std::fs::read_to_string(service_file()).ok()?;
    if cfg!(target_os = "macos") {
        binary_from_plist(&text)
    } else {
        binary_from_unit(&text)
    }
}

/// Install (or reinstall) and start the service. `ponsd` picks the binary
/// explicitly (the app passes the one inside Pons.app); otherwise the one
/// next to this `pons`, else on PATH.
pub fn install(ponsd: Option<&Path>) -> Result<String, String> {
    let ponsd = match ponsd {
        Some(path) => {
            let path = std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))?;
            if !path.is_file() {
                return Err(format!("no ponsd binary at {}", path.display()));
            }
            path
        }
        None => ponsd_path()?,
    };
    let file = service_file();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    std::fs::create_dir_all(home().join(".pons")).map_err(|e| format!("creating ~/.pons: {e}"))?;
    if cfg!(target_os = "macos") {
        std::fs::write(&file, launchd_plist(&ponsd, &log_file()))
            .map_err(|e| format!("writing {}: {e}", file.display()))?;
        // Reinstalling: unload the old definition first; ignore "not loaded".
        let _ = Command::new("launchctl").arg("unload").arg(&file).output();
        run("launchctl", &["load", "-w", &file.to_string_lossy()])?;
    } else {
        std::fs::write(&file, systemd_unit(&ponsd))
            .map_err(|e| format!("writing {}: {e}", file.display()))?;
        run("systemctl", &["--user", "daemon-reload"])?;
        run("systemctl", &["--user", "enable", "--now", "ponsd.service"])?;
        // `enable --now` leaves an already running ponsd alone.
        run("systemctl", &["--user", "restart", "ponsd.service"])?;
    }
    Ok(format!(
        "Installed ponsd as a background service\n  binary:  {}\n  service: {}\n  socket:  {}\n  log:     {}",
        ponsd.display(),
        file.display(),
        socket_path().display(),
        log_file().display()
    ))
}

/// Restart the installed service with the binary it already points at, so a
/// replaced binary (an app update) takes over.
pub fn restart() -> Result<String, String> {
    let file = service_file();
    if !file.exists() {
        return Err("ponsd isn't installed as a background service (`pons daemon install`)".into());
    }
    if cfg!(target_os = "macos") {
        let _ = Command::new("launchctl").arg("unload").arg(&file).output();
        run("launchctl", &["load", "-w", &file.to_string_lossy()])?;
    } else {
        run("systemctl", &["--user", "restart", "ponsd.service"])?;
    }
    let binary = service_binary()
        .map(|b| b.display().to_string())
        .unwrap_or_else(|| "?".into());
    Ok(format!("Restarted ponsd ({binary})"))
}

pub fn uninstall() -> Result<String, String> {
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
        std::fs::remove_file(&file).map_err(|e| format!("removing {}: {e}", file.display()))?;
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
    let binary = service_binary();
    let handshake = match Client::connect(&socket).await {
        Ok(mut client) => client.daemon_version().await.ok(),
        Err(_) => None,
    };
    match handshake {
        Some(daemon) => DaemonStatus {
            running: true,
            socket,
            repos: daemon.info["repos"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            version: daemon.version,
            running_binary: daemon.binary,
            service_file,
            binary,
            http: daemon.info["http"].as_str().map(str::to_owned),
            remote: Some(daemon.info["remote"].clone()).filter(|r| !r.is_null()),
        },
        None => DaemonStatus {
            running: false,
            socket,
            version: None,
            repos: Vec::new(),
            service_file,
            binary,
            running_binary: None,
            http: None,
            remote: None,
        },
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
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
    if let Some(b) = &s.binary {
        out.push_str(&format!("\n  binary:  {}", b.display()));
    }
    if let Some(running) = &s.running_binary
        && s.binary.as_ref().is_none_or(|b| !same_file(b, running))
    {
        out.push_str(&format!("\n  running: {}", running.display()));
    }
    let ours = env!("CARGO_PKG_VERSION");
    if let Some(v) = s.version.as_deref().filter(|v| *v != ours) {
        out.push_str(&format!(
            "\n  note:    ponsd is v{v} but this pons is v{ours}; run `{}` to use the matching ponsd",
            crate::DAEMON_FIX_COMMAND
        ));
    }
    if s.running
        && let Some(line) =
            crate::remote_access::render_listener(s.remote.as_ref(), s.http.as_deref())
    {
        out.push_str(&format!("\n  remote:  {line}"));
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

fn run(program: &str, args: &[&str]) -> Result<(), String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("running {program}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`{program} {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub fn launchd_plist(ponsd: &Path, log: &Path) -> String {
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

/// The first `ProgramArguments` string of a plist we wrote.
pub fn binary_from_plist(text: &str) -> Option<PathBuf> {
    let after = &text[text.find("<key>ProgramArguments</key>")?..];
    let start = after.find("<string>")? + "<string>".len();
    let end = after[start..].find("</string>")? + start;
    Some(PathBuf::from(xml_unescape(&after[start..end])))
}

pub fn systemd_unit(ponsd: &Path) -> String {
    format!(
        "[Unit]\nDescription=Pons daemon\n\n[Service]\nExecStart={}\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
        ponsd.display()
    )
}

pub fn binary_from_unit(text: &str) -> Option<PathBuf> {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("ExecStart="))
        .map(|cmd| PathBuf::from(cmd.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_runs_the_explicit_binary() {
        let ponsd = Path::new("/Applications/Pons & Co.app/Contents/MacOS/ponsd");
        let plist = launchd_plist(ponsd, Path::new("/Users/me/.pons/ponsd.log"));
        assert!(plist.contains(
            "<key>ProgramArguments</key><array><string>/Applications/Pons &amp; Co.app/Contents/MacOS/ponsd</string></array>"
        ));
        assert!(plist.contains(&format!("<string>{LABEL}</string>")));
        assert_eq!(binary_from_plist(&plist).as_deref(), Some(ponsd));
    }

    #[test]
    fn unit_runs_the_explicit_binary() {
        let ponsd = Path::new("/opt/pons/ponsd");
        let unit = systemd_unit(ponsd);
        assert!(unit.contains("ExecStart=/opt/pons/ponsd\n"));
        assert_eq!(binary_from_unit(&unit).as_deref(), Some(ponsd));
    }

    #[test]
    fn install_rejects_a_missing_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let err = install(Some(&tmp.path().join("nope"))).unwrap_err();
        assert!(err.contains("no ponsd binary"), "{err}");
    }
}
