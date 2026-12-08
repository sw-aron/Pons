//! Devices (#134): the owner's other machines, paired with this one so work
//! (lane checks first) can run on them.
//!
//! - `~/.pons/devices.toml` (0600): the paired devices (name, URL, the
//!   owner's labels, what the device reported about itself), per-repo
//!   routing rules, and on a machine that joined a host, which host.
//! - `~/.pons/device-joins.toml` (0600): one-time join codes this host
//!   handed out (hash, expiry). A code works once, for [`JOIN_TTL_SECS`].
//! - The token a host uses to call a device lives in the keychain as a raw
//!   item (`device:<id>:token`), outside the secrets broker, like cloud host
//!   tokens: never listed, granted or injected into agents.
//! - `~/.pons/devices-state.json`: the last health poll (online, last seen).
//! - `~/.pons/device-runs.json`: recent check runs on devices.
//!
//! On the device, the host's token is an ordinary remote token with scope
//! `admin` and purpose [`crate::remote::PURPOSE_DEVICE_RUNNER`]: ponsd
//! accepts it only on `/v1/device/*`, and accepts nothing else there.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::broker;
use crate::registry::pons_home;
use crate::remote::{RemoteError, hash_token, hex, random_bytes, read_toml, write_private};

/// How long a join code works.
pub const JOIN_TTL_SECS: i64 = 10 * 60;
/// Prefix of a join token (inside a join code), distinct from device tokens.
pub const JOIN_PREFIX: &str = "ponsjoin_";
/// How many device runs `device-runs.json` keeps.
const RUNS_KEPT: usize = 50;

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// What a device says about itself; its automatic labels come from this.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    #[serde(default)]
    pub hostname: String,
    /// `macos`, `linux` or `windows`.
    #[serde(default)]
    pub os: String,
    /// `arm64` or `x86_64`.
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub cpus: u32,
    #[serde(default)]
    pub memory_bytes: u64,
    /// Build tools found on the device (`cargo`, `node`, `xcode`, ...).
    #[serde(default)]
    pub tools: Vec<String>,
    /// The device's Pons version.
    #[serde(default)]
    pub version: String,
}

/// Tools looked for on PATH (presence only; nothing is run).
const TOOLS: &[&str] = &[
    "cargo", "node", "npm", "pnpm", "bun", "deno", "go", "python3", "docker", "swift", "java",
];

impl DeviceInfo {
    /// This machine.
    pub fn detect() -> DeviceInfo {
        let os = match std::env::consts::OS {
            "macos" => "macos",
            "windows" => "windows",
            "linux" => "linux",
            other => other,
        }
        .to_owned();
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            other => other,
        }
        .to_owned();
        let mut tools: Vec<String> = TOOLS
            .iter()
            .filter(|t| on_path(t))
            .map(|t| t.to_string())
            .collect();
        if os == "macos" && has_xcode() {
            tools.push("xcode".into());
        }
        DeviceInfo {
            hostname: hostname(),
            os,
            arch,
            cpus: std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(1),
            memory_bytes: memory_bytes(),
            tools,
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }

    /// Labels derived from the device: os, arch, `cpus:N`, `mem:NG` and
    /// each tool.
    pub fn auto_labels(&self) -> Vec<String> {
        let mut labels = Vec::new();
        for l in [&self.os, &self.arch] {
            if !l.is_empty() {
                labels.push(l.clone());
            }
        }
        if self.cpus > 0 {
            labels.push(format!("cpus:{}", self.cpus));
        }
        if self.memory_bytes > 0 {
            labels.push(format!(
                "mem:{}g",
                (self.memory_bytes + (1 << 29)) / (1 << 30)
            ));
        }
        labels.extend(self.tools.iter().cloned());
        labels
    }
}

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    // A background service's PATH is short; look where tools usually are.
    if let Some(home) = pons_platform::home_dir() {
        dirs.push(home.join(".cargo/bin"));
        dirs.push(home.join(".bun/bin"));
        dirs.push(home.join(".deno/bin"));
    }
    for d in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        dirs.push(PathBuf::from(d));
    }
    dirs
}

fn on_path(tool: &str) -> bool {
    search_dirs().iter().any(|d| {
        let p = d.join(tool);
        p.is_file()
            || (cfg!(windows)
                && ["exe", "cmd", "bat"]
                    .iter()
                    .any(|ext| d.join(format!("{tool}.{ext}")).is_file()))
    })
}

fn has_xcode() -> bool {
    if Path::new("/Applications/Xcode.app").is_dir() {
        return true;
    }
    std::process::Command::new("xcode-select")
        .arg("-p")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains("Xcode"))
}

fn hostname() -> String {
    let from_cmd = std::process::Command::new("hostname")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();
    let name = if from_cmd.is_empty() {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    } else {
        from_cmd
    };
    name.split('.').next().unwrap_or("").to_owned()
}

#[cfg(windows)]
fn memory_bytes() -> u64 {
    pons_platform::memory_bytes().unwrap_or(0)
}

#[cfg(not(windows))]
fn memory_bytes() -> u64 {
    if cfg!(target_os = "macos") {
        return std::process::Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
            .unwrap_or(0);
    }
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|l| l.starts_with("MemTotal:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|kb| kb.parse::<u64>().ok())
        })
        .map(|kb| kb * 1024)
        .unwrap_or(0)
}

/// How the host reaches a device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Connection {
    /// The device runs ponsd on the tailnet and was paired with a join code.
    #[default]
    Ponsd,
    /// The host runs commands on it with the system `ssh` (key auth through
    /// the owner's ssh agent and config; Pons stores no keys or passwords).
    Ssh,
}

impl Connection {
    pub fn as_str(self) -> &'static str {
        match self {
            Connection::Ponsd => "ponsd",
            Connection::Ssh => "ssh",
        }
    }
}

/// A paired device, as stored on the host (no secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// Short random id; keys the keychain item.
    pub id: String,
    /// The owner's name for it, e.g. `studio`. Routing rules use it.
    pub name: String,
    #[serde(default)]
    pub connection: Connection,
    /// The device's ponsd, e.g. `http://studio.tailnet.ts.net:7878`; empty
    /// for an SSH machine.
    #[serde(default)]
    pub url: String,
    /// An SSH machine's target: an alias from `~/.ssh/config` or
    /// `user@host[:port]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<String>,
    /// An SSH machine's shell: `sh` or `powershell` (Windows), detected
    /// when it was added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Labels the owner added (`fast`, `builds`).
    #[serde(default)]
    pub labels: Vec<String>,
    /// What the device reported when it joined (refreshed by health polls).
    #[serde(default)]
    pub info: DeviceInfo,
    #[serde(default)]
    pub added_at: i64,
}

impl Device {
    /// Automatic labels, then the owner's.
    pub fn all_labels(&self) -> Vec<String> {
        let mut labels = self.info.auto_labels();
        for l in &self.labels {
            if !labels.contains(l) {
                labels.push(l.clone());
            }
        }
        labels
    }
}

/// Where kinds of work run for one repo: ordered preferences, each a device
/// name, `label:<label>` (any device with it) or `local`. The first online
/// match wins; with none, work runs here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Routes {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
}

/// The kinds of work routing knows (checks first; agents, builds and
/// previews later).
pub const ROUTE_KINDS: &[&str] = &["checks"];

impl Routes {
    pub fn get(&self, kind: &str) -> &[String] {
        match kind {
            "checks" => &self.checks,
            _ => &[],
        }
    }

    fn set(&mut self, kind: &str, targets: Vec<String>) -> Result<(), RemoteError> {
        match kind {
            "checks" => self.checks = targets,
            other => {
                return Err(RemoteError::Invalid(format!(
                    "unknown kind of work {other:?} (devices route: {})",
                    ROUTE_KINDS.join(", ")
                )));
            }
        }
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.checks.is_empty()
    }
}

/// On a machine that joined a host: which host, and the id of the token
/// the host uses here (revoked when the host removes this device).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinedHost {
    pub host: String,
    pub url: String,
    pub token_id: String,
    #[serde(default)]
    pub joined_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DevicesFile {
    #[serde(default, rename = "device")]
    devices: Vec<Device>,
    /// Keyed by repo root.
    #[serde(default, rename = "route")]
    routes: BTreeMap<String, Routes>,
    #[serde(default, rename = "joined")]
    joined: Vec<JoinedHost>,
}

pub fn devices_path() -> PathBuf {
    pons_home().join("devices.toml")
}

fn read_file() -> Result<DevicesFile, RemoteError> {
    read_toml(&devices_path())
}

fn write_file(file: &DevicesFile) -> Result<(), RemoteError> {
    let text = toml::to_string(file).expect("devices file serializes");
    write_private(&devices_path(), &text)
}

/// Every paired device, in the order they were added.
pub fn devices() -> Result<Vec<Device>, RemoteError> {
    Ok(read_file()?.devices)
}

/// A device by name.
pub fn device(name: &str) -> Result<Device, RemoteError> {
    devices()?
        .into_iter()
        .find(|d| d.name == name)
        .ok_or_else(|| {
            RemoteError::Invalid(format!("no device named {name:?} (see `pons device list`)"))
        })
}

pub fn validate_device_name(name: &str) -> Result<(), RemoteError> {
    crate::remote::validate_name(name).map_err(|_| {
        RemoteError::Invalid(format!(
            "device name {name:?} must be 1-64 letters, digits, '-', '_' or '.'"
        ))
    })?;
    if name == "local" || name.starts_with("label") {
        return Err(RemoteError::Invalid(format!(
            "{name:?} is reserved in routing rules; pick another device name"
        )));
    }
    Ok(())
}

pub fn validate_label(label: &str) -> Result<(), RemoteError> {
    let ok = !label.is_empty()
        && label.len() <= 40
        && label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'));
    if ok {
        Ok(())
    } else {
        Err(RemoteError::Invalid(format!(
            "label {label:?} must be 1-40 letters, digits, '-', '_', '.' or ':'"
        )))
    }
}

/// A device URL must be on loopback or the tailnet: devices are only ever
/// reached over WireGuard (or on this machine, in tests).
pub fn normalize_device_url(url: &str) -> Result<String, RemoteError> {
    let url = url.trim().trim_end_matches('/');
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or_else(|| {
            RemoteError::Invalid(format!("{url:?} isn't a device URL (http://<host>:<port>)"))
        })?;
    if rest.is_empty() || rest.contains(['/', '?', '#', '@', ' ']) {
        return Err(RemoteError::Invalid(format!(
            "{url:?} isn't a device URL: give only http://<host>:<port>"
        )));
    }
    if !crate::cloud::plain_http_ok(crate::cloud::url_host(rest)) {
        return Err(RemoteError::Invalid(format!(
            "{url:?} isn't on the tailnet: devices are reached only at a .ts.net name, a Tailscale address or localhost"
        )));
    }
    Ok(url.to_owned())
}

/// Whether a connection may use the device endpoints: a tailnet peer or
/// loopback, and not relayed by a proxy (a tunnel on this machine connects
/// from loopback, so a forwarding header means the caller is elsewhere).
pub fn device_peer_allowed(ip: IpAddr, forwarded: bool) -> bool {
    !forwarded && crate::tailscale::peer_allowed(ip)
}

/// The host in a device's URL.
pub fn device_url_host(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    Some(crate::cloud::url_host(rest)).filter(|h| !h.is_empty())
}

fn token_account(id: &str) -> String {
    format!("device:{id}:token")
}

/// Check an SSH target: an alias from `~/.ssh/config`, `host`,
/// `user@host` or `user@host:port`. Nothing that `ssh` could read as an
/// option or a command.
pub fn validate_ssh_target(target: &str) -> Result<(), RemoteError> {
    let ok = !target.is_empty()
        && target.len() <= 255
        && !target.starts_with('-')
        && target.matches('@').count() <= 1
        && target.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-' | ':' | '[' | ']')
        });
    if ok {
        Ok(())
    } else {
        Err(RemoteError::Invalid(format!(
            "{target:?} isn't an ssh target: use an alias from ~/.ssh/config or user@host[:port]"
        )))
    }
}

/// `user@host:port` → (`user@host`, Some(port)); anything else as is.
pub fn split_ssh_port(target: &str) -> (String, Option<u16>) {
    if let Some((dest, port)) = target.rsplit_once(':')
        && (!dest.contains(':') || dest.ends_with(']'))
        && let Ok(port) = port.parse::<u16>()
    {
        return (dest.to_owned(), Some(port));
    }
    (target.to_owned(), None)
}

/// Save a newly paired device, and for a ponsd device the token for calling
/// it, under a name no other device has (`studio`, else `studio-2`, ...).
pub fn add_device(mut device: Device, token: Option<&str>) -> Result<Device, RemoteError> {
    validate_device_name(&device.name)?;
    match device.connection {
        Connection::Ponsd => {
            device.url = normalize_device_url(&device.url)?;
            if token.is_none_or(|t| t.trim().is_empty()) {
                return Err(RemoteError::Invalid("a paired device needs a token".into()));
            }
        }
        Connection::Ssh => {
            let target = device.ssh.clone().unwrap_or_default();
            validate_ssh_target(&target)?;
            device.url = String::new();
        }
    }
    let mut file = read_file()?;
    if device.connection == Connection::Ssh
        && let Some(existing) = file.devices.iter().find(|d| d.ssh == device.ssh)
    {
        return Err(RemoteError::Invalid(format!(
            "{} is already added as {:?}",
            device.ssh.as_deref().unwrap_or(""),
            existing.name
        )));
    }
    let base = device.name.clone();
    let mut n = 2;
    while file.devices.iter().any(|d| d.name == device.name) {
        device.name = format!("{base}-{n}");
        n += 1;
    }
    let id = loop {
        let id = hex(&random_bytes(4)?);
        if !file.devices.iter().any(|d| d.id == id) {
            break id;
        }
    };
    device.id = id;
    if let Some(token) = token {
        broker::raw_store(&token_account(&device.id), token.trim())
            .map_err(RemoteError::Invalid)?;
    }
    file.devices.push(device.clone());
    write_file(&file)?;
    Ok(device)
}

/// Forget a device and delete its token. Returns it.
pub fn remove_device(name: &str) -> Result<Device, RemoteError> {
    let mut file = read_file()?;
    let index = file
        .devices
        .iter()
        .position(|d| d.name == name)
        .ok_or_else(|| RemoteError::Invalid(format!("no device named {name:?}")))?;
    let device = file.devices.remove(index);
    let _ = broker::raw_delete(&token_account(&device.id));
    write_file(&file)?;
    Ok(device)
}

pub fn rename_device(name: &str, new_name: &str) -> Result<Device, RemoteError> {
    validate_device_name(new_name)?;
    let mut file = read_file()?;
    if name != new_name && file.devices.iter().any(|d| d.name == new_name) {
        return Err(RemoteError::Invalid(format!(
            "a device is already named {new_name:?}"
        )));
    }
    let device = file
        .devices
        .iter_mut()
        .find(|d| d.name == name)
        .ok_or_else(|| RemoteError::Invalid(format!("no device named {name:?}")))?;
    device.name = new_name.to_owned();
    let device = device.clone();
    // Rules naming the device follow it.
    for routes in file.routes.values_mut() {
        for target in routes.checks.iter_mut() {
            if target == name {
                *target = new_name.to_owned();
            }
        }
    }
    write_file(&file)?;
    Ok(device)
}

/// Add and remove the owner's labels.
pub fn label_device(name: &str, add: &[String], remove: &[String]) -> Result<Device, RemoteError> {
    for l in add {
        validate_label(l)?;
    }
    let mut file = read_file()?;
    let device = file
        .devices
        .iter_mut()
        .find(|d| d.name == name)
        .ok_or_else(|| RemoteError::Invalid(format!("no device named {name:?}")))?;
    device.labels.retain(|l| !remove.contains(l));
    for l in add {
        if !device.labels.contains(l) {
            device.labels.push(l.clone());
        }
    }
    let device = device.clone();
    write_file(&file)?;
    Ok(device)
}

/// Refresh what a device reported about itself.
pub fn update_info(id: &str, info: &DeviceInfo) -> Result<(), RemoteError> {
    let mut file = read_file()?;
    if let Some(d) = file.devices.iter_mut().find(|d| d.id == id)
        && &d.info != info
    {
        d.info = info.clone();
        write_file(&file)?;
    }
    Ok(())
}

/// The token for calling a device. Stays inside Pons (no `Debug`).
pub struct DeviceToken(pub String);

pub fn device_token(device: &Device) -> Result<DeviceToken, RemoteError> {
    broker::raw_fetch(&token_account(&device.id))
        .map_err(RemoteError::Invalid)?
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .map(DeviceToken)
        .ok_or_else(|| {
            RemoteError::Invalid(format!(
                "no token for device {:?} in the keychain; remove it and pair it again",
                device.name
            ))
        })
}

fn root_key(root: &Path) -> String {
    root.to_string_lossy().into_owned()
}

/// A repo's routing rules.
pub fn routes(root: &Path) -> Result<Routes, RemoteError> {
    Ok(read_file()?
        .routes
        .get(&root_key(root))
        .cloned()
        .unwrap_or_default())
}

/// Every repo's routing rules, keyed by repo root.
pub fn all_routes() -> Result<BTreeMap<String, Routes>, RemoteError> {
    Ok(read_file()?.routes)
}

/// A routing target: `local`, `label:<label>` or a device name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Local,
    Label(String),
    Device(String),
}

impl Target {
    pub fn parse(s: &str) -> Result<Target, RemoteError> {
        let s = s.trim();
        if s == "local" {
            return Ok(Target::Local);
        }
        if let Some(label) = s.strip_prefix("label:") {
            validate_label(label)?;
            return Ok(Target::Label(label.to_owned()));
        }
        validate_device_name(s)?;
        Ok(Target::Device(s.to_owned()))
    }
}

/// Replace a repo's targets for one kind of work (empty clears it).
/// Device names must be paired already.
pub fn set_routes(root: &Path, kind: &str, targets: &[String]) -> Result<Routes, RemoteError> {
    let mut file = read_file()?;
    for t in targets {
        if let Target::Device(name) = Target::parse(t)?
            && !file.devices.iter().any(|d| d.name == name)
        {
            return Err(RemoteError::Invalid(format!(
                "no device named {name:?} (see `pons device list`)"
            )));
        }
    }
    let key = root_key(root);
    let mut routes = file.routes.get(&key).cloned().unwrap_or_default();
    routes.set(kind, targets.iter().map(|t| t.trim().to_owned()).collect())?;
    if routes.is_empty() {
        file.routes.remove(&key);
    } else {
        file.routes.insert(key, routes.clone());
    }
    write_file(&file)?;
    Ok(routes)
}

/// The device the targets pick, given who's online: the first target with
/// an online match. `None` means run locally (a `local` target, nothing
/// matched, or every match is offline); the string says why.
pub fn select<'a>(
    targets: &[String],
    devices: &'a [Device],
    online: &dyn Fn(&Device) -> bool,
) -> (Option<&'a Device>, String) {
    if targets.is_empty() {
        return (None, "no routing rule".into());
    }
    let mut skipped = Vec::new();
    for raw in targets {
        match Target::parse(raw) {
            Ok(Target::Local) => return (None, "the rule says local".into()),
            Ok(Target::Device(name)) => match devices.iter().find(|d| d.name == name) {
                Some(d) if online(d) => return (Some(d), format!("rule {raw}")),
                Some(_) => skipped.push(format!("{name} is offline")),
                None => skipped.push(format!("{name} isn't paired")),
            },
            Ok(Target::Label(label)) => {
                let matching: Vec<&Device> = devices
                    .iter()
                    .filter(|d| d.all_labels().contains(&label))
                    .collect();
                if let Some(d) = matching.iter().find(|d| online(d)) {
                    return (Some(d), format!("rule {raw}"));
                }
                skipped.push(if matching.is_empty() {
                    format!("no device has label {label}")
                } else {
                    format!("every {label} device is offline")
                });
            }
            Err(e) => skipped.push(e.to_string()),
        }
    }
    (None, format!("fell back to local: {}", skipped.join("; ")))
}

// ---------------------------------------------------------------------------
// Join codes (on the host).

#[derive(Clone, Debug, Serialize, Deserialize)]
struct JoinRecord {
    hash: String,
    created_at: i64,
    expires_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct JoinFile {
    #[serde(default, rename = "join")]
    joins: Vec<JoinRecord>,
}

fn joins_path() -> PathBuf {
    pons_home().join("device-joins.toml")
}

/// Make a one-time join token, valid for [`JOIN_TTL_SECS`]. Returns the
/// token and when it expires; only its hash is stored.
pub fn create_join() -> Result<(String, i64), RemoteError> {
    let token = format!("{JOIN_PREFIX}{}", hex(&random_bytes(24)?));
    let now = now();
    let mut file: JoinFile = read_toml(&joins_path())?;
    file.joins.retain(|j| j.expires_at > now);
    let expires_at = now + JOIN_TTL_SECS;
    file.joins.push(JoinRecord {
        hash: hash_token(&token),
        created_at: now,
        expires_at,
    });
    write_private(
        &joins_path(),
        &toml::to_string(&file).expect("join file serializes"),
    )?;
    Ok((token, expires_at))
}

/// Use up a join token: fine once, before it expires. Expired and used
/// tokens are refused with the same message.
pub fn consume_join(token: &str, now: i64) -> Result<(), RemoteError> {
    let mut file: JoinFile = read_toml(&joins_path())?;
    let hash = hash_token(token.trim());
    let found = file
        .joins
        .iter()
        .position(|j| crate::remote::constant_time_eq(j.hash.as_bytes(), hash.as_bytes()));
    let valid = found.is_some_and(|i| file.joins[i].expires_at > now);
    if let Some(i) = found {
        file.joins.remove(i);
    }
    file.joins.retain(|j| j.expires_at > now);
    write_private(
        &joins_path(),
        &toml::to_string(&file).expect("join file serializes"),
    )?;
    if valid {
        Ok(())
    } else {
        Err(RemoteError::Invalid(
            "this join code is expired or was already used; make a new one on the host".into(),
        ))
    }
}

/// What a join code carries: the host's URL, the one-time token and the
/// host's name. Written as `pons://device?url=...&token=...&host=...`.
#[derive(Clone, PartialEq, Eq)]
pub struct JoinCode {
    pub url: String,
    pub token: String,
    pub host: String,
}

impl JoinCode {
    pub fn encode(&self) -> String {
        format!(
            "pons://device?url={}&token={}&host={}",
            pct_encode(&self.url),
            pct_encode(&self.token),
            pct_encode(&self.host)
        )
    }

    pub fn parse(code: &str) -> Result<JoinCode, RemoteError> {
        let code = code.trim();
        let query = code.strip_prefix("pons://device?").ok_or_else(|| {
            RemoteError::Invalid(
                "a join code starts with pons://device? (make one on the host with `pons device code`)"
                    .into(),
            )
        })?;
        let mut url = None;
        let mut token = None;
        let mut host = String::new();
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let v = pct_decode(v);
            match k {
                "url" => url = Some(v),
                "token" => token = Some(v),
                "host" => host = v,
                _ => {}
            }
        }
        let url = normalize_device_url(
            &url.ok_or_else(|| RemoteError::Invalid("the join code has no url".into()))?,
        )?;
        let token = token
            .filter(|t| t.starts_with(JOIN_PREFIX))
            .ok_or_else(|| RemoteError::Invalid("the join code has no join token".into()))?;
        Ok(JoinCode { url, token, host })
    }
}

fn pct_encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex_pair = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        if bytes[i] == b'%'
            && let Some(b) = hex_pair
        {
            out.push(b);
            i += 3;
        } else {
            out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// On a device: the hosts it joined.

pub fn joined_hosts() -> Result<Vec<JoinedHost>, RemoteError> {
    Ok(read_file()?.joined)
}

pub fn record_joined(host: JoinedHost) -> Result<(), RemoteError> {
    let mut file = read_file()?;
    file.joined
        .retain(|h| h.host != host.host || h.url != host.url);
    file.joined.push(host);
    write_file(&file)
}

/// Forget a host whose token was revoked (by id).
pub fn forget_joined(token_id: &str) -> Result<(), RemoteError> {
    let mut file = read_file()?;
    let before = file.joined.len();
    file.joined.retain(|h| h.token_id != token_id);
    if file.joined.len() != before {
        write_file(&file)?;
    }
    Ok(())
}

/// Where a device keeps one host repo's scratch checkout and caches: a
/// directory per repo key under `~/.pons/device-work/`.
pub fn work_dir(repo_key: &str) -> PathBuf {
    pons_home().join("device-work").join(repo_key)
}

/// Repo keys are made by the host; on the device they name directories.
pub fn valid_repo_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 100
        && !key.starts_with('.')
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && pons_platform::paths::usable_name(key)
}

/// The key a host uses for one of its repos on devices:
/// `<host>-<repo folder>-<hash of the root>`.
pub fn repo_key(host: &str, root: &Path) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .take(30)
            .collect()
    };
    let folder = root
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    let hash = hash_token(&root.to_string_lossy());
    format!("{}-{}-{}", clean(host), clean(&folder), &hash[..12])
}

// ---------------------------------------------------------------------------
// Health state and recent runs (on the host).

/// The last health poll of one device.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceState {
    pub online: bool,
    /// When it was polled (unix seconds).
    pub checked_at: i64,
    /// When it last answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn state_path() -> PathBuf {
    pons_home().join("devices-state.json")
}

/// The last poll of every device, by device id.
pub fn read_state() -> BTreeMap<String, DeviceState> {
    std::fs::read_to_string(state_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn write_state(state: &BTreeMap<String, DeviceState>) -> Result<(), RemoteError> {
    write_json(
        &state_path(),
        &serde_json::to_string_pretty(state).unwrap_or_default(),
    )
}

fn write_json(path: &Path, text: &str) -> Result<(), RemoteError> {
    write_private(path, text)
}

/// One check run on a device, for the devices list ("running tests on
/// studio", "last: pass 2m ago").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRun {
    pub id: String,
    pub device: String,
    pub repo: String,
    pub lane: String,
    pub commit_id: String,
    /// `running`, `pass`, `fail` or `error`.
    pub state: String,
    #[serde(default)]
    pub summary: String,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
}

fn runs_path() -> PathBuf {
    pons_home().join("device-runs.json")
}

/// Recent device runs, newest first.
pub fn runs() -> Vec<DeviceRun> {
    std::fs::read_to_string(runs_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Add or update a run (by id), keeping the newest [`RUNS_KEPT`].
pub fn record_run(run: &DeviceRun) -> Result<(), RemoteError> {
    let mut all = runs();
    all.retain(|r| r.id != run.id);
    all.insert(0, run.clone());
    all.truncate(RUNS_KEPT);
    write_json(
        &runs_path(),
        &serde_json::to_string_pretty(&all).unwrap_or_default(),
    )
}

/// A fresh id for a run or job.
pub fn new_id() -> String {
    random_bytes(8)
        .map(|b| hex(&b))
        .unwrap_or_else(|_| format!("{}", now()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str, labels: &[&str], os: &str) -> Device {
        Device {
            id: name.into(),
            name: name.into(),
            connection: Connection::Ponsd,
            url: "http://127.0.0.1:1".into(),
            ssh: None,
            shell: None,
            labels: labels.iter().map(|s| s.to_string()).collect(),
            info: DeviceInfo {
                os: os.into(),
                ..Default::default()
            },
            added_at: 0,
        }
    }

    #[test]
    fn selection_prefers_in_order_and_falls_back() {
        let devices = vec![
            dev("studio", &["fast"], "macos"),
            dev("win", &[], "windows"),
        ];
        let all_online = |_: &Device| true;
        let studio_off = |d: &Device| d.name != "studio";
        let rule = vec!["studio".to_owned(), "label:macos".to_owned()];
        assert_eq!(
            select(&rule, &devices, &all_online).0.unwrap().name,
            "studio"
        );
        let (picked, why) = select(&rule, &devices, &studio_off);
        assert!(picked.is_none());
        assert!(why.contains("studio is offline"), "{why}");
        let rule = vec!["label:fast".to_owned()];
        assert_eq!(
            select(&rule, &devices, &all_online).0.unwrap().name,
            "studio"
        );
        let rule = vec!["local".to_owned(), "studio".to_owned()];
        assert!(select(&rule, &devices, &all_online).0.is_none());
        assert!(select(&[], &devices, &all_online).0.is_none());
        let rule = vec!["label:windows".to_owned()];
        assert_eq!(select(&rule, &devices, &all_online).0.unwrap().name, "win");
    }

    #[test]
    fn join_codes_round_trip() {
        let code = JoinCode {
            url: "http://mini.tail1234.ts.net:7878".into(),
            token: format!("{JOIN_PREFIX}abc123"),
            host: "mac mini".into(),
        };
        let text = code.encode();
        assert!(
            text.starts_with("pons://device?url=http%3A%2F%2Fmini"),
            "{text}"
        );
        let back = JoinCode::parse(&text).unwrap();
        assert!(back == code);
        assert!(JoinCode::parse("pons://pair?url=x").is_err());
        let public = JoinCode {
            url: "http://example.com:7878".into(),
            ..code
        };
        assert!(JoinCode::parse(&public.encode()).is_err());
    }

    #[test]
    fn device_urls_stay_on_the_tailnet() {
        assert!(normalize_device_url("http://studio.tail1234.ts.net:7878/").is_ok());
        assert!(normalize_device_url("http://100.101.102.103:7878").is_ok());
        assert!(normalize_device_url("http://127.0.0.1:7878").is_ok());
        assert!(normalize_device_url("https://pons.example.com").is_err());
        assert!(normalize_device_url("http://192.168.1.4:7878").is_err());
        assert!(normalize_device_url("http://127.0.0.1:7878/v1").is_err());
    }

    #[test]
    fn peers() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(device_peer_allowed(ip("127.0.0.1"), false));
        assert!(device_peer_allowed(ip("100.100.1.2"), false));
        assert!(!device_peer_allowed(ip("8.8.8.8"), false));
        assert!(!device_peer_allowed(ip("192.168.1.4"), false));
        // Relayed by a tunnel on this machine: the caller is elsewhere.
        assert!(!device_peer_allowed(ip("127.0.0.1"), true));
    }

    #[test]
    fn labels_and_names() {
        let info = DeviceInfo {
            os: "macos".into(),
            arch: "arm64".into(),
            cpus: 12,
            memory_bytes: 64 << 30,
            tools: vec!["cargo".into(), "xcode".into()],
            ..Default::default()
        };
        assert_eq!(
            info.auto_labels(),
            ["macos", "arm64", "cpus:12", "mem:64g", "cargo", "xcode"]
        );
        assert!(validate_device_name("studio").is_ok());
        assert!(validate_device_name("local").is_err());
        assert!(validate_device_name("label:x").is_err());
        assert!(validate_label("fast").is_ok());
        assert!(validate_label("a b").is_err());
        assert!(valid_repo_key(&repo_key(
            "mac mini",
            Path::new("/Users/me/src/app")
        )));
        assert!(!valid_repo_key("../x"));
        assert!(!valid_repo_key(".git"));
    }

    #[test]
    fn ssh_targets() {
        assert!(validate_ssh_target("flowform-lab-server-agent").is_ok());
        assert!(validate_ssh_target("aronmiguel@172.16.0.74").is_ok());
        assert!(validate_ssh_target("aronmiguel@laptop-nlfs6uil.tailfa0550.ts.net").is_ok());
        assert!(validate_ssh_target("me@host:2222").is_ok());
        assert!(validate_ssh_target("-oProxyCommand=x").is_err());
        assert!(validate_ssh_target("a b").is_err());
        assert!(validate_ssh_target("host;rm").is_err());
        assert_eq!(
            split_ssh_port("me@host:2222"),
            ("me@host".into(), Some(2222))
        );
        assert_eq!(split_ssh_port("alias"), ("alias".into(), None));
        assert_eq!(
            split_ssh_port("me@[fe80::1]"),
            ("me@[fe80::1]".into(), None)
        );
        assert_eq!(
            split_ssh_port("me@[fe80::1]:22"),
            ("me@[fe80::1]".into(), Some(22))
        );
    }
}
