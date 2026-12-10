//! Lane previews: run a lane's dev server on its own port, to try a change
//! before landing it.
//!
//! Like agent runs, previews are ordinary background processes (their own
//! process group, not children of the CLI, the app or the daemon), tracked
//! as files in `~/.pons/previews/`: `<key>.json` (state), `<key>.log`
//! (output) and `<key>.exit` (written by the `sh` wrapper when the server
//! exits). Liveness is read from those files and the pid, so any process can
//! list, stop or tail a preview another one started.
//!
//! The command comes from `--cmd`, else `[preview] run` in the lane's
//! `pons.toml`, else a `dev` script in the lane's `package.json`. It runs
//! with `sh -c` (Windows: [`pons_core::shell`]) in the lane directory with the port in `$PORT` (or
//! `[preview] port_env`) and `$PONS_PREVIEW_PORT`. Ports are stable per lane
//! when free (a hash of repo and lane picks the first port to try, and a
//! restarted preview keeps its previous port).

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use pons_core::broker::{self, Injection, SecretRef};
use pons_core::project::{PROJECT_FILE, PreviewPolicy, ProjectConfig};
use pons_core::shell::Shell;
use pons_platform::process::{self, Background, Run, pid_alive};
use serde::{Deserialize, Serialize};

use crate::agents::key;
use crate::{Request, dispatch};

/// First port previews use, and how many after it.
const PORT_BASE: u16 = 4300;
const PORT_SPAN: u16 = 700;
const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// A lane's dev server, as recorded when it started plus its live state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Preview {
    /// The repo root.
    pub repo: String,
    pub lane: String,
    pub lane_path: String,
    /// The shell command (`sh -c`).
    pub command: String,
    /// Where the command came from: "cmd" (given), "pons.toml" or
    /// "package.json" (detected).
    pub source: String,
    pub port: u16,
    /// The variable that carried the port.
    pub port_env: String,
    /// `http://localhost:<port>/`.
    pub url: String,
    /// The wrapper's pid, which is also the process group.
    pub pid: u32,
    /// The server's output.
    pub log: String,
    /// Unix seconds.
    pub started_at: i64,
    #[serde(default)]
    pub running: bool,
    /// Whether it passed the readiness check when it started.
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// Unix seconds; set once it has exited.
    #[serde(default)]
    pub ended_at: Option<i64>,
    /// Secrets injected as environment variables (names and versions).
    #[serde(default)]
    pub secrets: Vec<SecretRef>,
    /// Whether it runs in the sandbox (Settings › Agents).
    #[serde(default)]
    pub sandboxed: bool,
}

/// What `pons preview start` runs in a lane.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreviewOptions {
    pub lane: String,
    /// Run this instead of the configured or detected command.
    #[serde(default)]
    pub command: Option<String>,
    /// Seconds to wait for readiness (default: `[preview] timeout_secs`, else 60).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// The command a lane's preview would run, without starting it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PreviewPlan {
    pub command: String,
    /// "pons.toml" or "package.json".
    pub source: String,
    pub port_env: String,
    pub ready_path: Option<String>,
}

/// `pons preview status`: the lane's preview if it has one, and what would
/// run (or why nothing can) either way.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewStatus {
    pub lane: String,
    pub preview: Option<Preview>,
    pub plan: Option<PreviewPlan>,
    /// Why there's no plan (no command configured or detected, bad pons.toml).
    pub plan_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewLog {
    #[serde(flatten)]
    pub preview: Preview,
    pub output: String,
    pub truncated: bool,
}

fn previews_dir() -> PathBuf {
    pons_core::registry::pons_home().join("previews")
}

/// Where preview logs live, for scrubbing rotated or removed secrets.
pub(crate) fn logs_dir() -> PathBuf {
    previews_dir()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn root_string(repo: &Path) -> Result<String, String> {
    Ok(pons_engine::find_root(repo)
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .into_owned())
}

fn state_path(repo: &str, lane: &str) -> PathBuf {
    previews_dir().join(format!("{}.json", key(repo, lane)))
}

fn read_state(path: &Path) -> Option<Preview> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn write_state(preview: &Preview) -> Result<(), String> {
    let path = state_path(&preview.repo, &preview.lane);
    let tmp = path.with_extension("json.tmp");
    pons_platform::private::write(&tmp, serde_json::to_string_pretty(preview).unwrap())
        .and_then(|_| std::fs::rename(&tmp, &path))
        .map_err(|e| format!("writing {}: {e}", path.display()))
}

fn exit_file(preview: &Preview) -> PathBuf {
    Path::new(&preview.log).with_extension("exit")
}

/// Fill in whether the server is still running (exit file, else the pid).
fn with_live_state(mut p: Preview) -> Preview {
    let read_exit = |p: &Preview| {
        std::fs::read_to_string(exit_file(p))
            .ok()
            .filter(|c| !c.trim().is_empty())
    };
    let code = match read_exit(&p) {
        Some(code) => Some(code),
        None if pid_alive(p.pid) => {
            p.running = true;
            return p;
        }
        // The wrapper may have written the file between the two looks.
        None => read_exit(&p),
    };
    p.running = false;
    p.exit_code = code.and_then(|c| c.trim().parse().ok());
    if p.ended_at.is_none() {
        p.ended_at = std::fs::metadata(exit_file(&p))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64);
    }
    p
}

fn all_states() -> Vec<Preview> {
    let Ok(entries) = std::fs::read_dir(previews_dir()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| read_state(&p))
        .collect()
}

/// Previews, newest first; only one repo's if given. Dead servers show as
/// not running, with their exit code when the wrapper recorded one.
pub fn preview_list(repo: Option<&Path>) -> Result<Vec<Preview>, String> {
    let root = repo.map(root_string).transpose()?;
    let mut list: Vec<Preview> = all_states()
        .into_iter()
        .filter(|p| root.as_ref().is_none_or(|r| &p.repo == r))
        .map(with_live_state)
        .collect();
    list.sort_by_key(|p| std::cmp::Reverse(p.started_at));
    Ok(list)
}

fn find(repo: &Path, lane: &str) -> Result<Preview, String> {
    let root = root_string(repo)?;
    read_state(&state_path(&root, lane))
        .map(with_live_state)
        .ok_or_else(|| format!("no preview was started in lane {lane:?}"))
}

/// What would run in this lane directory: `[preview] run` in its pons.toml,
/// else its package.json's `dev` script.
pub fn preview_plan(lane_path: &Path) -> Result<PreviewPlan, String> {
    let policy = lane_policy(lane_path)?;
    let port_env = policy.port_env.clone().unwrap_or_else(|| "PORT".to_owned());
    if let Some(run) = policy.run.as_ref().filter(|r| !r.trim().is_empty()) {
        return Ok(PreviewPlan {
            command: run.clone(),
            source: PROJECT_FILE.to_owned(),
            port_env,
            ready_path: policy.ready_path.clone(),
        });
    }
    match detect(lane_path, pons_core::shell::configured()?) {
        Some(command) => Ok(PreviewPlan {
            command,
            source: "package.json".to_owned(),
            port_env,
            ready_path: policy.ready_path.clone(),
        }),
        None => Err(format!(
            "no preview command for this lane: add `[preview] run = \"...\"` to {PROJECT_FILE} \
             (the port is in $PORT), or pass one with --cmd"
        )),
    }
}

fn lane_policy(lane_path: &Path) -> Result<PreviewPolicy, String> {
    match std::fs::read_to_string(lane_path.join(PROJECT_FILE)) {
        Ok(text) => Ok(ProjectConfig::parse(&text).map_err(|e| e.0)?.preview),
        Err(_) => Ok(PreviewPolicy::default()),
    }
}

/// A sensible default from package.json: its `dev` script, run with the
/// package manager its lockfile names. Vite ignores `$PORT`, so it gets
/// `--port $PORT --strictPort` (as `shell` writes it).
fn detect(dir: &Path, shell: Shell) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let dev = json.get("scripts")?.get("dev")?.as_str()?;
    let pm = if dir.join("pnpm-lock.yaml").exists() {
        "pnpm"
    } else if dir.join("yarn.lock").exists() {
        "yarn"
    } else if dir.join("bun.lockb").exists() || dir.join("bun.lock").exists() {
        "bun"
    } else {
        "npm"
    };
    let mut command = format!("{pm} run dev");
    if dev.contains("vite") {
        if pm == "npm" {
            command.push_str(" --");
        }
        command.push_str(&format!(" --port {} --strictPort", shell.var("PORT")));
    }
    Some(command)
}

/// Whether something already answers on `port` (IPv4 or IPv6 loopback), or
/// it can't be bound.
fn port_busy(port: u16) -> bool {
    let answers = [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ]
    .iter()
    .any(|a| TcpStream::connect_timeout(a, Duration::from_millis(150)).is_ok());
    answers || TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err()
}

/// A free port for the lane: its last one if free, else the first free port
/// from a per-lane starting point, skipping ports other previews hold.
fn pick_port(repo: &str, lane: &str, previous: Option<u16>) -> Result<u16, String> {
    let taken: Vec<u16> = all_states()
        .into_iter()
        .filter(|p| !(p.repo == repo && p.lane == lane))
        .map(with_live_state)
        .filter(|p| p.running)
        .map(|p| p.port)
        .collect();
    let usable = |port: u16| !taken.contains(&port) && !port_busy(port);
    if let Some(port) = previous.filter(|&p| usable(p)) {
        return Ok(port);
    }
    let start = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (repo, lane).hash(&mut h);
        (h.finish() % PORT_SPAN as u64) as u16
    };
    (0..PORT_SPAN)
        .map(|i| PORT_BASE + (start + i) % PORT_SPAN)
        .find(|&p| usable(p))
        .ok_or_else(|| format!("no free port in {PORT_BASE}-{}", PORT_BASE + PORT_SPAN - 1))
}

/// Secrets a preview gets: the names trunk's `pons.toml` says the project
/// needs (as command checks get) plus anything granted to `lane:<name>`.
fn preview_injection(root: &Path, lane: &str, needs: &[String]) -> Result<Injection, String> {
    let lane_grant = format!("lane:{lane}");
    let secrets: Vec<_> = broker::select_in_scope(Some(root))?
        .into_iter()
        .filter(|s| needs.contains(&s.name) || s.grants.contains(&lane_grant))
        .collect();
    Injection::load(&secrets)
}

/// Start a lane's dev server in the background and wait until it's ready.
/// On a timeout or an early exit the server is stopped and the error carries
/// the end of its output.
pub async fn preview_start(repo: &Path, options: &PreviewOptions) -> Result<Preview, String> {
    let lane = options.lane.as_str();
    let view: pons_engine::LaneView = crate::decode(
        dispatch(
            repo,
            Request::Status {
                lane: lane.to_owned(),
            },
        )
        .await?,
    )?;
    let lane_path = PathBuf::from(&view.lane.path);
    let root = pons_engine::find_root(&lane_path).map_err(|e| e.to_string())?;
    let repo_str = root.to_string_lossy().into_owned();

    let previous = read_state(&state_path(&repo_str, lane)).map(with_live_state);
    if let Some(p) = previous.as_ref().filter(|p| p.running) {
        return Err(format!(
            "a preview is already running in lane {lane:?} at {} (stop it with `pons preview stop {lane}`)",
            p.url
        ));
    }

    let policy = lane_policy(&lane_path)?;
    let shell = pons_core::shell::configured()?;
    let (command, source, port_env) =
        match options.command.as_ref().filter(|c| !c.trim().is_empty()) {
            Some(cmd) => (
                cmd.clone(),
                "cmd".to_owned(),
                policy.port_env.clone().unwrap_or_else(|| "PORT".to_owned()),
            ),
            None => {
                let plan = preview_plan(&lane_path)?;
                (plan.command, plan.source, plan.port_env)
            }
        };
    let timeout = Duration::from_secs(
        options
            .timeout_secs
            .or(policy.timeout_secs)
            .unwrap_or(DEFAULT_TIMEOUT_SECS),
    );
    let port = pick_port(&repo_str, lane, previous.as_ref().map(|p| p.port))?;
    let needs = crate::fix::trunk_project(repo).await.secrets.needs;
    let injection = preview_injection(&root, lane, &needs)?;

    let dir = previews_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let key = key(&repo_str, lane);
    let log = dir.join(format!("{key}.log"));
    let exit = dir.join(format!("{key}.exit"));
    let _ = std::fs::remove_file(&exit);
    let log_file =
        pons_platform::private::create(&log).map_err(|e| format!("creating log: {e}"))?;
    let log_err = log_file.try_clone().map_err(|e| e.to_string())?;

    // It runs the lane's code: in the sandbox, when agents' runs are.
    let sandbox = crate::sandbox::for_program(crate::sandbox::Work::Lane(&lane_path))?;
    let in_shell = match &sandbox {
        Some(_) => Some(shell.command(&command)?),
        None => None,
    };
    let args: Vec<std::ffi::OsString> = in_shell
        .iter()
        .flat_map(|c| c.get_args())
        .map(ToOwned::to_owned)
        .collect();
    let run = match (&sandbox, &in_shell) {
        (Some(sandbox), Some(in_shell)) => Run::Sandboxed(sandbox, in_shell.get_program(), &args),
        _ => Run::Shell(shell, &command),
    };
    let mut cmd = Background {
        run,
        exit: &exit,
        exit_var: "PONS_PREVIEW_EXIT",
        stdin: None,
    }
    .command(&crate::chat::pons_bin())?;
    cmd.current_dir(&lane_path)
        .envs(&policy.env)
        // Again, after the policy's own variables.
        .env("PONS_PREVIEW_EXIT", &exit)
        .env("PONS_PREVIEW", "1")
        .env("PONS_PREVIEW_PORT", port.to_string())
        .env(&port_env, port.to_string())
        .env("PONS_LANE", lane)
        .stdin(Stdio::null())
        .stdout(log_file)
        .stderr(log_err);
    injection.apply(&mut cmd);
    pons_platform::run_env::clear(&mut cmd);
    if sandbox.is_none() {
        // sccache, when the repo's build cache is on (never in a sandbox).
        pons_engine::build_cache::apply_compiler_cache(
            &mut cmd,
            &pons_engine::build_cache::compiler_cache_env_at(&root),
        );
    }
    // From here until it's recorded as running (no requests in between): a
    // cleanup of the lane's build output either sees it or has finished
    // moving things out.
    let hold = crate::lane_clean::hold(&root, lane)?;
    let mut child = process::spawn_detached(&mut cmd)
        .map_err(|e| format!("could not start the preview: {e}"))?;
    let pid = child.id();
    // Reap the wrapper when it exits, so in a long-lived process (ponsd, the
    // app, `pons mcp`) it doesn't linger as a zombie that still looks alive.
    std::thread::spawn(move || {
        let _ = child.wait();
    });

    let mut preview = Preview {
        repo: repo_str,
        lane: lane.to_owned(),
        lane_path: view.lane.path.clone(),
        command,
        source,
        port,
        port_env,
        url: format!("http://localhost:{port}/"),
        pid,
        log: log.to_string_lossy().into_owned(),
        started_at: now(),
        running: true,
        ready: false,
        exit_code: None,
        ended_at: None,
        secrets: injection.refs(),
        sandboxed: sandbox.is_some(),
    };
    write_state(&preview)?;
    drop(hold);

    let deadline = std::time::Instant::now() + timeout;
    let ready_path = policy.ready_path.clone();
    loop {
        let live = with_live_state(preview.clone());
        if !live.running {
            write_state(&live)?;
            return Err(format!(
                "the preview exited before it was ready ({}):\n{}",
                live.exit_code
                    .map(|c| format!("exit {c}"))
                    .unwrap_or_else(|| "no exit code".into()),
                tail(&live, &injection, 4096)
            ));
        }
        let path = ready_path.clone();
        let ok = tokio::task::spawn_blocking(move || is_ready(port, path.as_deref()))
            .await
            .unwrap_or(false);
        if ok {
            preview.ready = true;
            write_state(&preview)?;
            return Ok(preview);
        }
        if std::time::Instant::now() >= deadline {
            let stopped = stop(preview, end_tree).map_err(|e| {
                format!(
                    "the preview wasn't ready on port {port} after {} s, and {e}",
                    timeout.as_secs()
                )
            })?;
            let _ = write_state(&stopped);
            return Err(format!(
                "the preview wasn't ready on port {port} after {} s, so it was stopped. \
                 Does the command use ${}? Output:\n{}",
                timeout.as_secs(),
                stopped.port_env,
                tail(&stopped, &injection, 4096)
            ));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Port open (and, with a path, an HTTP 2xx/3xx answer) on IPv4 or IPv6
/// loopback: dev servers bound to `localhost` may listen on only one.
fn is_ready(port: u16, path: Option<&str>) -> bool {
    [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ]
    .iter()
    .any(|addr| {
        let Ok(mut stream) = TcpStream::connect_timeout(addr, Duration::from_millis(300)) else {
            return false;
        };
        let Some(path) = path else {
            return true;
        };
        let path = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("/{path}")
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let request =
            format!("GET {path} HTTP/1.0\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n");
        if stream.write_all(request.as_bytes()).is_err() {
            return false;
        }
        let mut head = [0u8; 32];
        let n = stream.read(&mut head).unwrap_or(0);
        let line = String::from_utf8_lossy(&head[..n]);
        // "HTTP/1.1 200 OK"
        line.split_whitespace()
            .nth(1)
            .and_then(|code| code.parse::<u16>().ok())
            .is_some_and(|code| (200..400).contains(&code))
    })
}

/// Kill a preview's process group: TERM, then KILL after 3 s.
fn end_tree(pid: u32) -> std::io::Result<()> {
    process::terminate(pid)?;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while pid_alive(pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    // Children that ignored TERM (or the group, once the wrapper is gone).
    process::kill(pid)
}

/// Stop a running preview with `end` ([`end_tree`]). If that fails it still
/// counts as running.
fn stop(preview: Preview, end: impl FnOnce(u32) -> std::io::Result<()>) -> Result<Preview, String> {
    crate::stopping::stop(
        &format!("the preview in lane {:?}", preview.lane),
        preview.pid,
        &exit_file(&preview),
        end,
    )?;
    Ok(with_live_state(preview))
}

/// Stop a lane's preview (the whole process group). The lane is untouched.
pub fn preview_stop(repo: &Path, lane: &str) -> Result<Preview, String> {
    let preview = find(repo, lane)?;
    let stopped = if preview.running {
        stop(preview, end_tree)?
    } else {
        preview
    };
    write_state(&stopped)?;
    Ok(stopped)
}

/// A lane's preview and what would run there.
pub async fn preview_status(repo: &Path, lane: &str) -> Result<PreviewStatus, String> {
    let view: pons_engine::LaneView = crate::decode(
        dispatch(
            repo,
            Request::Status {
                lane: lane.to_owned(),
            },
        )
        .await?,
    )?;
    let preview = find(repo, lane).ok();
    let (plan, plan_error) = match preview_plan(Path::new(&view.lane.path)) {
        Ok(plan) => (Some(plan), None),
        Err(e) => (None, Some(e)),
    };
    Ok(PreviewStatus {
        lane: lane.to_owned(),
        preview,
        plan,
        plan_error,
    })
}

fn injection_for(preview: &Preview) -> Injection {
    if preview.secrets.is_empty() {
        return Injection::default();
    }
    let names: Vec<String> = preview.secrets.iter().map(|s| s.name.clone()).collect();
    broker::list()
        .ok()
        .map(|all| {
            all.into_iter()
                .filter(|s| names.contains(&s.name))
                .collect::<Vec<_>>()
        })
        .and_then(|metas| Injection::load(&metas).ok())
        .unwrap_or_default()
}

fn tail_bytes(path: &str, max: usize) -> (String, bool) {
    let bytes = std::fs::read(path).unwrap_or_default();
    let start = bytes.len().saturating_sub(max);
    let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    (text, start > 0)
}

fn tail(preview: &Preview, injection: &Injection, max: usize) -> String {
    injection.redact(&tail_bytes(&preview.log, max).0)
}

/// The end of a preview's output (up to `max_bytes`), with injected secret
/// values replaced by `[secret:NAME]`.
pub fn preview_logs(repo: &Path, lane: &str, max_bytes: usize) -> Result<PreviewLog, String> {
    let preview = find(repo, lane)?;
    let (text, truncated) = tail_bytes(&preview.log, max_bytes);
    let output = injection_for(&preview).redact(&text);
    Ok(PreviewLog {
        preview,
        output,
        truncated,
    })
}

/// Stop a lane's preview and forget it; called before the lane is removed. An
/// error if the preview can't be stopped.
pub(crate) fn forget_lane(root: &Path, lane: &str) -> Result<(), String> {
    let repo = root.to_string_lossy();
    let path = state_path(&repo, lane);
    let Some(preview) = read_state(&path) else {
        return Ok(());
    };
    let preview = with_live_state(preview);
    if preview.running {
        stop(preview.clone(), end_tree)?;
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&preview.log);
    let _ = std::fs::remove_file(exit_file(&preview));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A preview that couldn't be stopped still counts as running.
    #[cfg(unix)]
    #[test]
    fn a_stop_that_fails_leaves_the_preview_running() {
        let dir = tempfile::tempdir().unwrap();
        let mut sleep = std::process::Command::new("sleep");
        let mut child = process::spawn_detached(sleep.arg("30")).unwrap();
        let preview: Preview = serde_json::from_value(serde_json::json!({
            "repo": "/r", "lane": "l", "lane_path": "/r", "command": "c", "source": "cmd",
            "port": 1, "port_env": "PORT", "url": "", "pid": child.id(),
            "log": dir.path().join("p.log"), "started_at": 1, "running": true, "ready": true,
            "exit_code": null, "ended_at": null, "secrets": [],
        }))
        .unwrap();
        crate::chat::tests::temp_home();
        std::fs::create_dir_all(previews_dir()).unwrap();
        write_state(&preview).unwrap();
        crate::chat::tests::assert_private(&state_path(&preview.repo, &preview.lane));
        let err = stop(preview.clone(), crate::stopping::tests::denied).unwrap_err();
        assert!(err.contains("the preview in lane \"l\""), "{err}");
        assert!(!exit_file(&preview).exists());
        assert!(with_live_state(preview.clone()).running);

        // Reaped as it ends, or it would look alive.
        let reaper = std::thread::spawn(move || child.wait());
        let stopped = stop(preview, end_tree).unwrap();
        assert!(!stopped.running);
        assert_eq!(stopped.exit_code, Some(143));
        reaper.join().unwrap().unwrap();
    }

    #[test]
    fn detects_dev_scripts() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(detect(dir.path(), Shell::Sh), None);
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"dev":"vite"}}"#,
        )
        .unwrap();
        assert_eq!(
            detect(dir.path(), Shell::Sh).as_deref(),
            Some("npm run dev -- --port $PORT --strictPort")
        );
        std::fs::write(dir.path().join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"dev":"next dev"}}"#,
        )
        .unwrap();
        assert_eq!(
            detect(dir.path(), Shell::Sh).as_deref(),
            Some("pnpm run dev")
        );
    }

    #[test]
    fn plan_prefers_pons_toml() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"dev":"next dev"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join(PROJECT_FILE),
            "[preview]\nrun = \"serve -p $APP_PORT\"\nport_env = \"APP_PORT\"\nready_path = \"/health\"\n",
        )
        .unwrap();
        let plan = preview_plan(dir.path()).unwrap();
        assert_eq!(plan.command, "serve -p $APP_PORT");
        assert_eq!(plan.source, "pons.toml");
        assert_eq!(plan.port_env, "APP_PORT");
        assert_eq!(plan.ready_path.as_deref(), Some("/health"));
    }
}
