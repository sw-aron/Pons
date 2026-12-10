//! SSH machines (#134): devices the host reaches with the system `ssh`
//! instead of a paired ponsd (not every machine is on the tailnet).
//!
//! - Authentication is the owner's: `ssh -o BatchMode=yes` uses their ssh
//!   agent and `~/.ssh/config` (aliases, keys, ports, jump hosts). Pons never
//!   stores a password or a private key, and never answers a prompt; a host
//!   key the owner hasn't accepted yet fails until they `ssh` in once.
//! - The remote side needs only `git` and a shell: POSIX `sh` (macOS, Linux,
//!   Git Bash), or PowerShell on Windows' OpenSSH server (cmd or PowerShell
//!   as the default shell: scripts go as `powershell -EncodedCommand`, so
//!   neither shell's quoting matters).
//! - The lane's exact commit travels as a `git bundle` on ssh's stdin into a
//!   scratch repo per host repo (`~/.pons/device-work/<repo key>/checkout`
//!   on the machine), incremental against what it already has. The machine
//!   never fetches from anywhere.
//! - Checks run in that checkout (same path every time, so ignored build
//!   output such as `target/` stays as a cache); output streams back over
//!   ssh as it's printed.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pons_core::CheckStatus;
use pons_core::devices::{self, Device, DeviceInfo};
use pons_core::project::CheckSpec;

use crate::devices::{DeviceCheckResult, LogSink};

/// How much output is kept per check.
const OUTPUT_TAIL: usize = 8 * 1024;
/// Directories put ahead of PATH on POSIX machines: a non-interactive ssh
/// session's PATH is short (no Homebrew, no rustup).
const POSIX_PATH: &str = "$HOME/.cargo/bin:$HOME/.bun/bin:/opt/homebrew/bin:/usr/local/bin";
/// The same for PowerShell: rustup puts cargo in `%USERPROFILE%\.cargo\bin`,
/// which a non-interactive OpenSSH session may not have on Path.
const PS_PATH: &str = "$env:Path = (Join-Path $env:USERPROFILE '.cargo\\bin') + ';' + $env:Path";
const TOOLS: &[&str] = &[
    "cargo", "node", "npm", "pnpm", "bun", "deno", "go", "python3", "docker", "swift", "java",
    "git",
];

/// `sh` or `powershell`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    Sh,
    PowerShell,
}

impl Shell {
    pub fn as_str(self) -> &'static str {
        match self {
            Shell::Sh => "sh",
            Shell::PowerShell => "powershell",
        }
    }

    pub fn of(device: &Device) -> Shell {
        match device.shell.as_deref() {
            Some("powershell") => Shell::PowerShell,
            _ => Shell::Sh,
        }
    }
}

fn ssh_program() -> String {
    std::env::var("PONS_SSH")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "ssh".to_owned())
}

/// `ssh` for a target, non-interactive, ready for the remote command.
fn ssh(target: &str, connect_timeout: u64) -> Command {
    let (dest, port) = devices::split_ssh_port(target);
    let mut cmd = Command::new(ssh_program());
    cmd.args([
        "-o",
        "BatchMode=yes",
        "-o",
        &format!("ConnectTimeout={connect_timeout}"),
        "-o",
        "ServerAliveInterval=15",
        "-T",
    ]);
    if let Some(port) = port {
        cmd.args(["-p", &port.to_string()]);
    }
    cmd.arg("--").arg(dest);
    cmd
}

/// The host an ssh target means: the target's own, and the one the owner's
/// ssh config says it stands for (`ssh -G`, which connects to nothing).
pub fn hosts(target: &str) -> Vec<String> {
    let (dest, port) = devices::split_ssh_port(target);
    let host = dest.rsplit('@').next().unwrap_or("");
    let mut out = vec![host.trim_matches(['[', ']']).to_owned()];
    if let Some(host) = configured_host(&dest, port)
        && !out.contains(&host)
    {
        out.push(host);
    }
    out.retain(|h| !h.is_empty());
    out
}

fn configured_host(dest: &str, port: Option<u16>) -> Option<String> {
    let mut cmd = Command::new(ssh_program());
    cmd.args(["-G", "-o", "BatchMode=yes"]);
    if let Some(port) = port {
        cmd.args(["-p", &port.to_string()]);
    }
    let mut child = cmd
        .arg("--")
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let text = reader.join().ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("hostname "))
        .map(|h| h.trim().to_owned())
}

/// Quote for POSIX sh.
pub fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Quote for PowerShell (single-quoted string).
pub fn psq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |acc, b| (acc << 8) | *b as u32) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The remote command line for a script in `shell`.
pub fn remote_command(shell: Shell, script: &str) -> String {
    match shell {
        Shell::Sh => format!("sh -c {}", sq(script)),
        Shell::PowerShell => {
            let script = format!("{PS_PATH}\n{script}");
            let utf16: Vec<u8> = script
                .encode_utf16()
                .flat_map(|u| u.to_le_bytes())
                .collect();
            format!(
                "powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {}",
                base64(&utf16)
            )
        }
    }
}

/// What a finished remote command gave back.
struct Finished {
    /// Exit code; None when killed or timed out.
    code: Option<i32>,
    timed_out: bool,
    stdout: String,
    /// stdout and stderr interleaved, last [`OUTPUT_TAIL`] bytes.
    tail: String,
    stderr: String,
}

/// Run a script on the machine, feeding `stdin` (a file) if given, passing
/// output to `sink` as it arrives, stopping at `timeout`.
fn run(
    target: &str,
    shell: Shell,
    script: &str,
    stdin: Option<&Path>,
    timeout: Duration,
    sink: Option<&LogSink>,
    connect_timeout: u64,
) -> Result<Finished, String> {
    let mut cmd = ssh(target, connect_timeout);
    cmd.arg(remote_command(shell, script))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match stdin {
        Some(path) => {
            let file = std::fs::File::open(path)
                .map_err(|e| format!("opening {}: {e}", path.display()))?;
            cmd.stdin(Stdio::from(file));
        }
        None => {
            cmd.stdin(Stdio::null());
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start ssh ({}): {e}", ssh_program()))?;
    let all = Arc::new(Mutex::new(Vec::<u8>::new()));
    let out_only = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err_only = Arc::new(Mutex::new(Vec::<u8>::new()));
    let pump = |mut r: Box<dyn Read + Send>, own: Arc<Mutex<Vec<u8>>>| {
        let all = all.clone();
        let sink = sink.cloned();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match r.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        own.lock().expect("ssh output").extend_from_slice(chunk);
                        let mut a = all.lock().expect("ssh output");
                        a.extend_from_slice(chunk);
                        if a.len() > 4 * OUTPUT_TAIL {
                            let cut = a.len() - 2 * OUTPUT_TAIL;
                            a.drain(..cut);
                        }
                        drop(a);
                        if let Some(sink) = &sink {
                            sink(&String::from_utf8_lossy(chunk));
                        }
                    }
                }
            }
        })
    };
    let t_out = pump(
        Box::new(child.stdout.take().expect("piped stdout")),
        out_only.clone(),
    );
    let t_err = pump(
        Box::new(child.stderr.take().expect("piped stderr")),
        err_only.clone(),
    );
    let deadline = Instant::now() + timeout;
    let (code, timed_out) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (status.code(), false),
            Ok(None) if Instant::now() >= deadline => {
                // Closing the session ends the remote command (SIGHUP).
                let _ = child.kill();
                let _ = child.wait();
                break (None, true);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                let _ = child.kill();
                return Err(format!("waiting for ssh: {e}"));
            }
        }
    };
    let _ = t_out.join();
    let _ = t_err.join();
    let text = |b: &Arc<Mutex<Vec<u8>>>| {
        String::from_utf8_lossy(&b.lock().expect("ssh output")).into_owned()
    };
    let all_text = text(&all);
    let tail = if all_text.len() > OUTPUT_TAIL {
        let mut cut = all_text.len() - OUTPUT_TAIL;
        while !all_text.is_char_boundary(cut) {
            cut += 1;
        }
        format!("[... earlier output cut ...]\n{}", &all_text[cut..])
    } else {
        all_text
    };
    Ok(Finished {
        code,
        timed_out,
        stdout: text(&out_only),
        tail,
        stderr: text(&err_only),
    })
}

fn ssh_error(f: &Finished) -> String {
    let err = f.stderr.trim();
    let line = err.lines().last().unwrap_or("");
    if line.is_empty() {
        format!(
            "ssh exited {}",
            f.code.map_or("by a signal".into(), |c| c.to_string())
        )
    } else {
        line.to_owned()
    }
}

/// The POSIX detection script: `key=value` lines.
fn posix_detect_script() -> String {
    let tools = TOOLS.join(" ");
    format!(
        r#"export PATH="{POSIX_PATH}:$PATH"
echo "os=$(uname -s)"
echo "arch=$(uname -m)"
echo "cpus=$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 0)"
echo "mem=$(sysctl -n hw.memsize 2>/dev/null || awk '/MemTotal/ {{print $2 * 1024}}' /proc/meminfo 2>/dev/null || echo 0)"
echo "host=$(hostname -s 2>/dev/null || hostname)"
for t in {tools}; do command -v "$t" >/dev/null 2>&1 && echo "tool=$t"; done
[ -d /Applications/Xcode.app ] && echo "tool=xcode"
exit 0"#
    )
}

/// The PowerShell detection script: one JSON object.
fn powershell_detect_script() -> String {
    let tools = TOOLS.iter().map(|t| psq(t)).collect::<Vec<_>>().join(",");
    format!(
        r#"$ErrorActionPreference = 'SilentlyContinue'
$mem = (Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory
$tools = @({tools}) | Where-Object {{ Get-Command $_ -ErrorAction SilentlyContinue }}
@{{ os = 'windows'; arch = $env:PROCESSOR_ARCHITECTURE; cpus = [Environment]::ProcessorCount; mem = [int64]$mem; host = $env:COMPUTERNAME; tools = @($tools) }} | ConvertTo-Json -Compress"#
    )
}

fn map_arch(arch: &str) -> String {
    match arch.trim().to_ascii_lowercase().as_str() {
        "arm64" | "aarch64" => "arm64".into(),
        "x86_64" | "amd64" | "x64" => "x86_64".into(),
        other => other.to_owned(),
    }
}

/// Parse the POSIX script's output.
pub fn parse_posix_detect(out: &str) -> Option<DeviceInfo> {
    let mut info = DeviceInfo::default();
    let mut saw_os = false;
    for line in out.lines() {
        let Some((k, v)) = line.trim().split_once('=') else {
            continue;
        };
        match k {
            "os" => {
                saw_os = true;
                let u = v.trim();
                info.os = if u == "Darwin" {
                    "macos".into()
                } else if u == "Linux" {
                    "linux".into()
                } else if u.starts_with("MINGW") || u.starts_with("MSYS") || u.starts_with("CYGWIN")
                {
                    "windows".into()
                } else {
                    u.to_ascii_lowercase()
                };
            }
            "arch" => info.arch = map_arch(v),
            "cpus" => info.cpus = v.trim().parse().unwrap_or(0),
            "mem" => info.memory_bytes = v.trim().parse().unwrap_or(0),
            "host" => info.hostname = v.trim().split('.').next().unwrap_or("").to_owned(),
            "tool" => {
                let t = v.trim().to_owned();
                if !t.is_empty() && !info.tools.contains(&t) {
                    info.tools.push(t);
                }
            }
            _ => {}
        }
    }
    saw_os.then_some(info)
}

/// Parse the PowerShell script's JSON.
pub fn parse_powershell_detect(out: &str) -> Option<DeviceInfo> {
    let line = out
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with('{'))?;
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let tools = match &v["tools"] {
        serde_json::Value::Array(a) => a
            .iter()
            .filter_map(|t| t.as_str().map(str::to_owned))
            .collect(),
        serde_json::Value::String(s) => vec![s.clone()],
        _ => Vec::new(),
    };
    Some(DeviceInfo {
        hostname: v["host"].as_str().unwrap_or("").to_owned(),
        os: "windows".into(),
        arch: map_arch(v["arch"].as_str().unwrap_or("")),
        cpus: v["cpus"].as_u64().unwrap_or(0) as u32,
        memory_bytes: v["mem"].as_u64().unwrap_or(0),
        tools,
        version: String::new(),
    })
}

/// Connect and find out what the machine is: POSIX first, then PowerShell.
pub fn detect(target: &str) -> Result<(DeviceInfo, Shell), String> {
    devices::validate_ssh_target(target).map_err(|e| e.to_string())?;
    let posix = run(
        target,
        Shell::Sh,
        &posix_detect_script(),
        None,
        Duration::from_secs(40),
        None,
        10,
    )?;
    if posix.code == Some(255) {
        return Err(format!(
            "ssh {target} failed: {} (Pons uses your ssh keys and config with BatchMode: check `ssh {target}` works without a password prompt)",
            ssh_error(&posix)
        ));
    }
    if posix.code == Some(0)
        && let Some(info) = parse_posix_detect(&posix.stdout)
    {
        return Ok((info, Shell::Sh));
    }
    let ps = run(
        target,
        Shell::PowerShell,
        &powershell_detect_script(),
        None,
        Duration::from_secs(60),
        None,
        10,
    )?;
    if ps.code == Some(0)
        && let Some(info) = parse_powershell_detect(&ps.stdout)
    {
        return Ok((info, Shell::PowerShell));
    }
    Err(format!(
        "connected to {target}, but found neither sh nor PowerShell there ({})",
        ssh_error(&ps)
    ))
}

/// A quick reachability check (`echo` works in sh, cmd and PowerShell).
pub fn ping(target: &str) -> Result<(), String> {
    let mut cmd = ssh(target, 5);
    let out = cmd
        .arg("echo pons-ok")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not start ssh: {e}"))?;
    if out.status.success() && String::from_utf8_lossy(&out.stdout).contains("pons-ok") {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err.trim().lines().last().unwrap_or("ssh failed").to_owned())
    }
}

fn work_sh(key: &str) -> String {
    format!("\"$HOME/.pons/device-work/{key}\"")
}

fn work_ps(key: &str) -> String {
    format!("(Join-Path $env:USERPROFILE '.pons\\device-work\\{key}')")
}

fn git_local(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = pons_platform::git::command()
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("running git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(format!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Send the commit into the machine's scratch repo for this host repo:
/// a bundle of what it doesn't have yet, fetched there from ssh's stdin.
pub fn ship(device: &Device, root: &Path, key: &str, commit: &str) -> Result<(), String> {
    let target = device.ssh.as_deref().unwrap_or_default();
    let shell = Shell::of(device);
    if !devices::valid_repo_key(key) {
        return Err(format!("bad repo key {key:?}"));
    }
    // What the machine has from last time, to send only what's new.
    let base_script = match shell {
        Shell::Sh => format!(
            "cd {}/checkout 2>/dev/null && git rev-parse -q --verify 'refs/pons/check^{{commit}}'; exit 0",
            work_sh(key)
        ),
        Shell::PowerShell => format!(
            "$c = Join-Path {} 'checkout'; if (Test-Path (Join-Path $c '.git')) {{ Set-Location $c; git rev-parse -q --verify 'refs/pons/check^{{commit}}' }}; exit 0",
            work_ps(key)
        ),
    };
    let base = run(
        target,
        shell,
        &base_script,
        None,
        Duration::from_secs(60),
        None,
        10,
    )?;
    if base.code == Some(255) {
        return Err(format!("ssh {target} failed: {}", ssh_error(&base)));
    }
    let base = base
        .stdout
        .lines()
        .map(str::trim)
        .find(|l| l.len() == 40 && l.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_owned);
    if base.as_deref() == Some(commit) {
        return Ok(());
    }
    let id = devices::new_id();
    let ship_ref = format!("refs/pons/ship/{id}");
    git_local(root, &["update-ref", &ship_ref, commit])?;
    let bundle = std::env::temp_dir().join(format!("pons-ship-{id}.bundle"));
    let bundle_str = bundle.to_string_lossy().into_owned();
    let made = {
        let mut args = vec![
            "bundle",
            "create",
            "--quiet",
            bundle_str.as_str(),
            ship_ref.as_str(),
        ];
        let exclude;
        if let Some(b) = &base
            && git_local(root, &["cat-file", "-e", &format!("{b}^{{commit}}")]).is_ok()
        {
            exclude = format!("^{b}");
            args.push(&exclude);
        }
        git_local(root, &args).or_else(|_| {
            // Nothing new against the base (or no base): send it all.
            git_local(
                root,
                &["bundle", "create", "--quiet", &bundle_str, &ship_ref],
            )
        })
    };
    let _ = git_local(root, &["update-ref", "-d", &ship_ref]);
    made?;
    let script = match shell {
        Shell::Sh => format!(
            r#"set -e
export PATH="{POSIX_PATH}:$PATH"
W={w}
mkdir -p "$W/checkout"
cd "$W/checkout"
[ -d .git ] || {{ git init -q; git config gc.auto 0; }}
cat > "$W/incoming.bundle"
git fetch -q --force "$W/incoming.bundle" {r}
rm -f "$W/incoming.bundle""#,
            w = work_sh(key),
            r = sq(&format!("{ship_ref}:refs/pons/check")),
        ),
        Shell::PowerShell => format!(
            r#"$ErrorActionPreference = 'Stop'
$W = {w}
$c = Join-Path $W 'checkout'
New-Item -ItemType Directory -Force $c | Out-Null
Set-Location $c
if (-not (Test-Path '.git')) {{ git init -q; git config gc.auto 0 }}
$b = Join-Path $W 'incoming.bundle'
$in = [Console]::OpenStandardInput()
$f = [IO.File]::Create($b)
$in.CopyTo($f)
$f.Close()
git fetch -q --force $b {r}
$code = $LASTEXITCODE
Remove-Item -Force $b
exit $code"#,
            w = work_ps(key),
            r = psq(&format!("{ship_ref}:refs/pons/check")),
        ),
    };
    let result = run(
        target,
        shell,
        &script,
        Some(&bundle),
        Duration::from_secs(1800),
        None,
        10,
    );
    let _ = std::fs::remove_file(&bundle);
    let result = result?;
    if result.code == Some(0) {
        Ok(())
    } else {
        Err(format!(
            "sending the change to {} over ssh failed: {}",
            device.name,
            ssh_error(&result)
        ))
    }
}

/// What the checks get in their environment.
pub struct RunEnv<'a> {
    pub lane: &'a str,
    pub change_id: &'a str,
    pub intent: &'a str,
}

/// Check out the commit on the machine and run each check there.
/// `Err` means nothing could run (the checkout failed).
pub fn run_checks(
    device: &Device,
    key: &str,
    commit: &str,
    checks: &[CheckSpec],
    env: &RunEnv,
    sink: Option<&LogSink>,
) -> Result<Vec<DeviceCheckResult>, String> {
    let target = device.ssh.as_deref().unwrap_or_default();
    let shell = Shell::of(device);
    let prepare = match shell {
        Shell::Sh => format!(
            r#"export PATH="{POSIX_PATH}:$PATH"
W={w}
cd "$W/checkout" || exit 125
git checkout -q --force --detach {c} || exit 125
git clean -ffdq
mkdir -p "$W/cache""#,
            w = work_sh(key),
            c = sq(commit)
        ),
        Shell::PowerShell => format!(
            r#"$W = {w}
Set-Location (Join-Path $W 'checkout')
git checkout -q --force --detach {c}
if ($LASTEXITCODE -ne 0) {{ exit 125 }}
git clean -ffdq
New-Item -ItemType Directory -Force (Join-Path $W 'cache') | Out-Null
exit 0"#,
            w = work_ps(key),
            c = psq(commit)
        ),
    };
    let short = &commit[..12.min(commit.len())];
    if let Some(s) = sink {
        s(&format!("pons: checking out {short} on {}\n", device.name));
    }
    let prepared = run(
        target,
        shell,
        &prepare,
        None,
        Duration::from_secs(600),
        sink,
        10,
    )?;
    if prepared.code != Some(0) {
        return Err(format!(
            "checking out the change on {} failed: {}",
            device.name,
            ssh_error(&prepared)
        ));
    }
    let mut results = Vec::new();
    for spec in checks {
        let Some(cmd) = &spec.run else { continue };
        if let Some(s) = sink {
            s(&format!("\npons: ── {} ──\n", spec.name));
        }
        let vars = [
            ("PONS_CHECK", spec.name.as_str()),
            ("PONS_LANE", env.lane),
            ("PONS_CHANGE", env.change_id),
            ("PONS_INTENT", env.intent),
            ("PONS_DEVICE", "1"),
        ];
        let script = match shell {
            Shell::Sh => {
                let exports: String = vars
                    .iter()
                    .map(|(k, v)| format!("export {k}={}\n", sq(v)))
                    .collect();
                format!(
                    "export PATH=\"{POSIX_PATH}:$PATH\"\nW={w}\ncd \"$W/checkout\" || exit 125\n{exports}export PONS_DEVICE_CACHE=\"$W/cache\"\nexec sh -c {c} < /dev/null",
                    w = work_sh(key),
                    c = sq(cmd)
                )
            }
            Shell::PowerShell => {
                let exports: String = vars
                    .iter()
                    .map(|(k, v)| format!("$env:{k} = {}\n", psq(v)))
                    .collect();
                format!(
                    "$W = {w}\nSet-Location (Join-Path $W 'checkout')\n{exports}$env:PONS_DEVICE_CACHE = (Join-Path $W 'cache')\n$f = Join-Path $W 'check.cmd'\nSet-Content -Path $f -Value {c} -Encoding ASCII\n& cmd.exe /d /c $f\nexit $LASTEXITCODE",
                    w = work_ps(key),
                    c = psq(&format!("@echo off\r\n{cmd}"))
                )
            }
        };
        let started = Instant::now();
        let f = run(target, shell, &script, None, spec.timeout(), sink, 10);
        let (status, summary, output) = match f {
            Err(e) => (CheckStatus::Error, e, String::new()),
            Ok(f) if f.timed_out => (
                CheckStatus::Error,
                format!("timed out after {}s", spec.timeout().as_secs()),
                f.tail,
            ),
            Ok(f) => match f.code {
                Some(0) => (CheckStatus::Pass, "exit 0".into(), f.tail),
                Some(255) => (
                    CheckStatus::Error,
                    format!("ssh failed: {}", ssh_error(&f)),
                    f.tail,
                ),
                Some(125) => (
                    CheckStatus::Error,
                    "the machine's checkout went missing".into(),
                    f.tail,
                ),
                Some(code) => (CheckStatus::Fail, format!("exit {code}"), f.tail),
                None => (CheckStatus::Fail, "killed by a signal".into(), f.tail),
            },
        };
        if let Some(s) = sink {
            s(&format!(
                "pons: {} {} ({summary})\n",
                spec.name,
                status.as_str()
            ));
        }
        results.push(DeviceCheckResult {
            name: spec.name.clone(),
            status,
            summary,
            output,
            duration_ms: started.elapsed().as_millis() as u64,
        });
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(sq("it's"), "'it'\\''s'");
        assert_eq!(psq("it's"), "'it''s'");
        assert_eq!(base64(b"hi"), "aGk=");
        assert_eq!(base64(b"abc"), "YWJj");
        assert_eq!(base64(b"a"), "YQ==");
        assert!(remote_command(Shell::PowerShell, "ab").contains("-EncodedCommand "));
        assert_eq!(
            remote_command(Shell::Sh, "echo 'x'"),
            "sh -c 'echo '\\''x'\\'''"
        );
    }

    #[test]
    fn detection_output() {
        let info = parse_posix_detect(
            "os=Darwin\narch=arm64\ncpus=14\nmem=38654705664\nhost=studio.local\ntool=node\ntool=git\ntool=xcode\n",
        )
        .unwrap();
        assert_eq!(info.os, "macos");
        assert_eq!(info.arch, "arm64");
        assert_eq!(info.cpus, 14);
        assert_eq!(info.hostname, "studio");
        assert_eq!(
            info.auto_labels(),
            [
                "macos", "arm64", "cpus:14", "mem:36g", "node", "git", "xcode"
            ]
        );
        assert_eq!(
            parse_posix_detect("os=MINGW64_NT-10.0\n").unwrap().os,
            "windows"
        );
        assert!(parse_posix_detect("'sh' is not recognized").is_none());
        let win = parse_powershell_detect(
            "{\"os\":\"windows\",\"arch\":\"AMD64\",\"cpus\":8,\"mem\":17179869184,\"host\":\"LAPTOP\",\"tools\":[\"node\",\"git\"]}",
        )
        .unwrap();
        assert_eq!(win.arch, "x86_64");
        assert_eq!(
            win.auto_labels(),
            ["windows", "x86_64", "cpus:8", "mem:16g", "node", "git"]
        );
        let one = parse_powershell_detect("{\"arch\":\"ARM64\",\"tools\":\"git\"}").unwrap();
        assert_eq!(one.tools, ["git"]);
    }
}
