//! The build cache (stage 4 of lane storage): Cargo build output shared
//! between lanes, without a target folder they share.
//!
//! Cargo decides what's fresh by timestamps (and sizes), so a target folder
//! shared by lanes gives stale builds, and a copied one does too: cargo
//! reuses a target folder that moved to another checkout, and a source file
//! whose content differs but whose timestamp is older than the build passes
//! as built. What's shared is narrower:
//!
//! - **The seed.** When cleanup takes a finished lane's Cargo profile
//!   folders (`target/debug`, `target/<triple>/release`, ...) out of the
//!   lane, they're moved (one rename, never a copy) into the repo's seed,
//!   in `<lanes>/.pons-build-cache/seed`, instead of being deleted. A new
//!   lane, and each check's throwaway checkout, gets a copy-on-write clone
//!   of the seed's folders it doesn't have, after the build state of every
//!   package that isn't a registry or git package of its own `Cargo.lock`
//!   is removed from the clone: cargo builds those again (the workspace's
//!   crates, path dependencies, anything it can't vouch for) and reuses the
//!   rest, whose sources are the same files in every lane. A seed, and a
//!   clone of it, holds no links: they're dropped, never followed.
//! - **sccache**, when it's installed: agent runs, checks and previews get
//!   Pons's `RUSTC_WRAPPER`, which runs sccache with a config, cache folder,
//!   cap and server socket of Pons's own while the cache is on, reading the
//!   settings at each compile ([`compiler_cache_env_at`]). It's
//!   content-addressed, so it's safe across lanes.
//!
//! Both are off unless the owner turns the repo's build cache on, and both
//! stop while agents run in a sandbox ([`blocked`]): a sandboxed lane's
//! build output mustn't reach other lanes, nor its compiles run in a server
//! outside the sandbox. Cache folders are never a lane's build output: they
//! live beside the lanes, which cleanup never walks.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::File;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use pons_core::config::RepoConfig;
use pons_platform::fs::Dir;
use serde::{Deserialize, Serialize};

use crate::clean::{CleanItem, LaneRoot, Trash, git_ignored, protected};
use crate::error::{Error, Result};
use crate::repo::{PonsRepo, lanes_dir_of, now};

/// The build cache's folder, in the lanes folder (lane names can't start
/// with a dot, so it's never a lane).
pub const CACHE_DIR: &str = ".pons-build-cache";
/// The seed's folder in it.
const SEED: &str = "seed";
/// What the seed holds, in the seed's folder.
const MANIFEST: &str = "seed.json";
/// sccache's cache folder in it.
const SCCACHE_DIR: &str = "sccache";
/// The socket of Pons's own sccache server, in it.
const SCCACHE_SOCKET: &str = "sccache.sock";
/// Pons's sccache config, in it (`SCCACHE_CONF`): the disk cache's folder
/// and cap, nothing else. Runs' compiles go through sccache while it's
/// there.
const SCCACHE_CONF: &str = "sccache.toml";
/// The config Pons gives sccache to stop its server, in it: the same local
/// disk cache, so stopping never reads the user's sccache config (sccache
/// reads one before every command, and a config it can't use would fail
/// the stop and leave the server running with the old settings).
const SCCACHE_CONTROL: &str = "sccache-control.toml";
/// The sccache binary runs' wrapper uses, in it: what stops the server,
/// even when the binary was given to the run (`PONS_SCCACHE`) and a later
/// settings change wouldn't find it.
const SCCACHE_BIN: &str = "sccache-bin";
/// A capture in progress, in it (`incoming-<stamp>`).
const INCOMING: &str = "incoming-";
/// A file being written, in it (`tmp-<stamp>`).
const TMP: &str = "tmp-";
/// The rustc wrapper runs get, in the repo's `.pons` folder: outside the
/// cache's folder, so it outlives turning the cache off for runs still
/// going.
const WRAPPER: &str = "rustc-wrapper";
/// The oldest sccache with `SCCACHE_SERVER_UDS` (a server of Pons's own,
/// on a socket in an owner-only folder instead of a shared TCP port).
const SCCACHE_MIN: (u64, u64) = (0, 10);
/// A capture under half the seed's size doesn't replace a seed younger
/// than this (a lane that only ran `cargo check` keeps a full build's seed).
const SEED_FRESH_SECS: i64 = 7 * 24 * 60 * 60;
/// Longest socket path that fits `sun_path` everywhere (104 bytes with
/// its NUL on macOS).
const SOCKET_MAX: usize = 103;

/// The repo's seed: Cargo profile folders from the last finished lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seed {
    /// The lane they came from.
    pub lane: String,
    /// When they were kept (unix seconds).
    pub captured_at: i64,
    pub entries: Vec<SeedEntry>,
}

impl Seed {
    /// Total size of its folders when they were kept.
    pub fn bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.bytes).sum()
    }
}

/// One Cargo profile folder in the seed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedEntry {
    /// Where it was in the lane, `/`-separated: `target/debug`.
    pub path: String,
    /// Its folder in the seed.
    pub dir: String,
    pub bytes: u64,
    /// The path packages (no `source`) in the lane's `Cargo.lock` beside
    /// it: never trusted in another checkout, even where that checkout's
    /// lock says otherwise.
    #[serde(default)]
    pub local: Vec<String>,
}

/// A seed folder a checkout didn't get, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedSkipped {
    pub path: String,
    pub reason: String,
}

/// What [`seed_checkout`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seeded {
    /// Folders cloned from the seed, relative to the checkout.
    pub entries: Vec<String>,
    pub skipped: Vec<SeedSkipped>,
}

/// sccache, as this repo's runs would use it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SccacheStatus {
    /// Where it's installed (Pons never installs it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Agent runs, checks and previews in this repo use it.
    pub used: bool,
    /// Why they don't, when they don't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Its cache folder.
    pub dir: String,
    /// What the folder holds.
    pub bytes: u64,
}

/// Result of `pons build-cache`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildCacheStatus {
    /// The owner turned it on for this repo.
    pub enabled: bool,
    /// The most each part (the seed, sccache's folder) may hold, in GB.
    pub max_gb: u64,
    /// The cache's folder, beside the lanes.
    pub dir: String,
    /// Why nothing is shared although it's on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<Seed>,
    /// The seed's size.
    pub seed_bytes: u64,
    /// What interrupted captures left, counted against the seed's part
    /// until the next sweep, settings change or capture deletes it.
    #[serde(default)]
    pub leftover_bytes: u64,
    pub sccache: SccacheStatus,
    /// What went wrong applying a settings change that still applies, such
    /// as Pons's sccache server not stopping (its socket is gone, so the
    /// next compile starts a new one with the new settings).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// Everything the cache holds: `seed_bytes`, `leftover_bytes` and
    /// sccache's.
    pub bytes: u64,
}

/// Why the build cache can't share anything here, if it can't: agents run
/// in a sandbox (or whether they do can't be told), and one lane's build
/// output must not reach another lane, nor its compiles a server outside
/// the sandbox.
pub fn blocked() -> Option<String> {
    if !pons_platform::confine::SUPPORTED {
        return None;
    }
    match pons_core::agent_settings::load(None) {
        Ok(settings) if settings.sandbox => Some(
            "agents run in a sandbox here, and a lane's build output must not reach other lanes"
                .into(),
        ),
        Ok(_) => None,
        Err(e) => Some(format!("can't tell whether agents run in a sandbox: {e}")),
    }
}

fn active(config: &RepoConfig) -> bool {
    config.build_cache && blocked().is_none()
}

/// The cache's folder for a repo with `config`.
pub fn cache_dir(config: &RepoConfig) -> PathBuf {
    lanes_dir_of(config).join(CACHE_DIR)
}

/// The repo's config, read from its root (for callers without a
/// [`PonsRepo`]).
fn config_at(root: &Path) -> Option<RepoConfig> {
    RepoConfig::load(&root.join(".pons").join("config.toml")).ok()
}

/// One capture or settings change at a time, and seeding waits for them:
/// `<root>/.pons/build-cache.lock`, shared to seed. `None` if it can't be
/// had (then nothing is shared).
fn lock(root: &Path, shared: bool) -> Option<File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(".pons").join("build-cache.lock"))
        .ok()?;
    let locked = if shared {
        file.lock_shared()
    } else {
        file.lock()
    };
    locked.ok().map(|()| file)
}

fn stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

// ---------- Cargo ----------

/// Whether a lane-relative build output path is a Cargo profile folder:
/// `target/debug` or `target/release`, or one of those under a target
/// triple (`target/aarch64-apple-darwin/debug`), in any folder.
pub fn cargo_profile(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let n = parts.len();
    let profile = |s: &str| s == "debug" || s == "release";
    (n >= 2 && parts[n - 2] == "target" && profile(parts[n - 1]))
        || (n >= 3
            && parts[n - 3] == "target"
            && parts[n - 2].contains('-')
            && profile(parts[n - 1]))
}

/// The project folder a profile path belongs to (where its `Cargo.lock`
/// is): everything before its `target`, `""` for the checkout itself.
fn project_of(path: &str) -> &str {
    let parts: Vec<&str> = path.split('/').collect();
    let at = parts.iter().rposition(|p| *p == "target").unwrap_or(0);
    let len: usize = parts[..at].iter().map(|p| p.len() + 1).sum();
    path[..len].trim_end_matches('/')
}

/// The packages of a `Cargo.lock`: from a registry or git (`source`), and
/// the rest (path packages: the workspace's own, path dependencies).
#[derive(Debug, Default, PartialEq, Eq)]
struct Lock {
    sourced: BTreeSet<String>,
    local: BTreeSet<String>,
}

fn read_lock(project: &Path) -> Option<Lock> {
    let text = std::fs::read_to_string(project.join("Cargo.lock")).ok()?;
    let value: toml::Value = toml::from_str(&text).ok()?;
    let mut lock = Lock::default();
    for package in value.get("package")?.as_array()? {
        let name = package.get("name")?.as_str()?.to_owned();
        if package.get("source").is_some() {
            lock.sourced.insert(name);
        } else {
            lock.local.insert(name);
        }
    }
    Some(lock)
}

/// Whether a profile folder's build state entry (`build/<package>` in
/// cargo's current layout, `.fingerprint/<package>-<hash>` and
/// `build/<package>-<hash>` in the older one) is a package in `keep` and
/// not in `local`. Anything else, unrecognised names included, goes.
fn kept_package(name: &OsStr, keep: &BTreeSet<String>, local: &BTreeSet<String>) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    if local.contains(name) {
        return false;
    }
    if keep.contains(name) {
        return true;
    }
    match name.rsplit_once('-') {
        Some((package, hash))
            if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            keep.contains(package) && !local.contains(package)
        }
        _ => false,
    }
}

/// Make a cloned profile folder safe for another checkout: drop every
/// link in it (a link could share another lane's build state, or lead
/// stripping out of the clone; cargo rebuilds what one stood for), then
/// remove the build state (fingerprints and outputs) of every package but
/// those in `keep`, so cargo builds them again instead of trusting
/// timestamps from another lane. rustc's incremental caches stay: rustc
/// checks those by content. All through held folders, never following a
/// link.
fn strip(profile: &Dir, keep: &BTreeSet<String>, local: &BTreeSet<String>) -> std::io::Result<()> {
    profile.prune()?;
    for sub in [".fingerprint", "build"] {
        let dir = match profile.open_child(OsStr::new(sub)) {
            Ok(dir) => dir,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for name in dir.names()? {
            if !kept_package(&name, keep, local) {
                dir.remove(&name, None, &|_| None)?;
            }
        }
    }
    Ok(())
}

// ---------- the seed ----------

fn read_seed(cache: &Path) -> Option<Seed> {
    let text = std::fs::read(cache.join(SEED).join(MANIFEST)).ok()?;
    serde_json::from_slice(&text).ok()
}

/// A relative path of plain names: no `..`, no root.
fn plain_rel(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

impl PonsRepo {
    /// Keep a finished lane's Cargo profile folders, which cleanup moved
    /// to the lane's trash ([`crate::lane_clean_take_out`]), as the repo's
    /// seed instead of deleting them, when the build cache is on. Returns
    /// what's still to delete, and what became the seed (out of the lane
    /// all the same).
    pub fn keep_build_seed(
        &self,
        lane: &LaneRoot,
        taken: Vec<CleanItem>,
    ) -> (Vec<CleanItem>, Vec<CleanItem>) {
        let config = self.config();
        if !active(&config) {
            return (taken, Vec::new());
        }
        capture(self.root(), lane, &config, taken)
    }

    /// The build cache as it is: settings, the seed, sccache and sizes.
    pub fn build_cache_status(&self) -> BuildCacheStatus {
        status(&self.config())
    }

    /// Turn the build cache on or off and/or set its cap (GB per part).
    /// Turning it off deletes what it holds; a lower cap drops a seed
    /// that no longer fits, and an interrupted capture's leftovers go
    /// either way. Runs already going follow: their wrapper reads Pons's
    /// sccache config at each compile, which a new cap rewrites and off
    /// deletes, and Pons's sccache server stops so the next compile starts
    /// one with the new settings (or none). A server that won't stop has
    /// its socket taken away instead (said in the status's `warning`); one
    /// whose socket can't be either fails this, the settings saved.
    pub fn set_build_cache(
        &self,
        enabled: Option<bool>,
        max_gb: Option<u64>,
    ) -> Result<BuildCacheStatus> {
        if max_gb == Some(0) {
            return Err(Error::Invalid(
                "the build cache's cap must be at least 1 GB".into(),
            ));
        }
        // Held before the change, so a run reading the settings (shared)
        // sees them either before or after, all of it.
        let _lock = lock(self.root(), false);
        self.update_config(|c| {
            if let Some(enabled) = enabled {
                c.build_cache = enabled;
            }
            if let Some(max_gb) = max_gb {
                c.build_cache_max_gb = Some(max_gb);
            }
        })?;
        let config = self.config();
        let cache = cache_dir(&config);
        let still_running = |message: String| Error::Io {
            context: "the build cache's settings are saved, but Pons's sccache server still \
                      runs with the old ones until it's idle"
                .into(),
            source: std::io::Error::other(message),
        };
        if !config.build_cache {
            let warning = shut_off(&config).map_err(still_running)?;
            clear(&config, |_| true);
            return Ok(BuildCacheStatus {
                warning,
                ..status(&config)
            });
        }
        // Only where runs use sccache already (the first run that does
        // writes it).
        if cache.join(SCCACHE_CONF).exists() {
            write_sccache_conf(&config).map_err(|e| Error::Io {
                context: "writing Pons's sccache config".into(),
                source: e,
            })?;
        }
        let warning = stop_server(&config).map_err(still_running)?;
        clear(&config, leftover);
        if read_seed(&cache).is_some_and(|s| s.bytes() > config.build_cache_max_bytes()) {
            clear(&config, |name| name == SEED);
        }
        Ok(BuildCacheStatus {
            warning,
            ..status(&config)
        })
    }
}

/// The daemon's sweep: delete what the build cache holds when it's off (a
/// cache left behind by an edited config) and, when it's on, what an
/// interrupted capture left; stop runs' sccache while it can't be used
/// (agents run in a sandbox).
pub fn sweep(root: &Path, config: &RepoConfig) {
    if !cache_dir(config).exists() {
        return;
    }
    let _lock = lock(root, false);
    if !config.build_cache {
        // Clearing takes a server's socket away whether it stopped or not.
        let _ = shut_off(config);
        clear(config, |_| true);
        return;
    }
    // Nothing captures while the lock is held: these are left over.
    clear(config, leftover);
    let cache = cache_dir(config);
    // A server that didn't stop last time (its socket still there) is
    // tried again.
    if (cache.join(SCCACHE_CONF).exists() || cache.join(SCCACHE_SOCKET).exists())
        && blocked().is_some()
    {
        let _ = shut_off(config);
    }
}

/// Runs' compiles stop using sccache: their wrapper finds no config from
/// the next compile on, and the server stops (see [`stop_server`]).
fn shut_off(config: &RepoConfig) -> std::result::Result<Option<String>, String> {
    clear(config, |name| name == SCCACHE_CONF);
    stop_server(config)
}

/// What an interrupted capture (or config write) leaves in the cache's
/// folder.
fn leftover(name: &str) -> bool {
    name.starts_with(INCOMING) || name.starts_with(TMP)
}

/// Delete the entries in the cache's folder whose names `which` picks
/// (all of them: the folder too), through folders held open, never
/// following a link.
fn clear(config: &RepoConfig, which: impl Fn(&str) -> bool) {
    let Ok(lanes) = pons_platform::paths::canonicalize(lanes_dir_of(config)) else {
        return;
    };
    let Ok(top) = Dir::open(&lanes) else {
        return;
    };
    let Ok(cache) = top.open_child(OsStr::new(CACHE_DIR)) else {
        return;
    };
    if !cache.is_mine() {
        return;
    }
    let keep =
        |name: &OsStr| protected(name).then(|| format!("it holds {}", name.to_string_lossy()));
    for name in cache.names().unwrap_or_default() {
        if name.to_str().is_some_and(&which) {
            let _ = cache.remove(&name, None, &keep);
        }
    }
    drop(cache);
    // Gone if it's empty now.
    let _ = top.remove_empty(OsStr::new(CACHE_DIR));
}

/// [`PonsRepo::keep_build_seed`] once it's known to be on.
fn capture(
    repo_root: &Path,
    lane: &LaneRoot,
    config: &RepoConfig,
    taken: Vec<CleanItem>,
) -> (Vec<CleanItem>, Vec<CleanItem>) {
    let max = config.build_cache_max_bytes();
    let mut picked = Vec::new();
    let mut rest = Vec::new();
    let mut total = 0u64;
    for item in taken {
        // Only a profile folder with a Cargo.lock beside its target, whose
        // path packages can be told.
        let lock = (cargo_profile(&item.path) && item.trash.is_some() && item.id.is_some())
            .then(|| read_lock(&lane.path().join(project_of(&item.path))))
            .flatten();
        match lock {
            Some(lock) if total.saturating_add(item.bytes) <= max => {
                total += item.bytes;
                picked.push((item, lock.local.into_iter().collect::<Vec<_>>()));
            }
            _ => rest.push(item),
        }
    }
    if picked.is_empty() {
        return (rest, Vec::new());
    }
    let Some(_lock) = lock(repo_root, false) else {
        rest.extend(picked.into_iter().map(|(item, _)| item));
        return (rest, Vec::new());
    };
    let (kept, not) = move_into_seed(lane, picked, total);
    rest.extend(not);
    (rest, kept)
}

/// Move the picked items from the lane's trash into a new seed and put it
/// in place of the old one. Returns what's in the seed now, and what
/// stayed in the trash.
fn move_into_seed(
    lane: &LaneRoot,
    picked: Vec<(CleanItem, Vec<String>)>,
    total: u64,
) -> (Vec<CleanItem>, Vec<CleanItem>) {
    let back = |picked: Vec<(CleanItem, Vec<String>)>| {
        (
            Vec::new(),
            picked.into_iter().map(|(item, _)| item).collect(),
        )
    };
    let Ok(lanes) = Dir::open(&lane.lanes) else {
        return back(picked);
    };
    if lanes.id() != lane.lanes_id {
        return back(picked);
    }
    let cache = match lanes.make_child(OsStr::new(CACHE_DIR)) {
        Ok(cache) if cache.is_mine() => cache,
        _ => return back(picked),
    };
    let keep =
        |name: &OsStr| protected(name).then(|| format!("it holds {}", name.to_string_lossy()));
    // A capture cut short left its incoming folder; nothing else captures
    // now (the lock), so it goes.
    for name in cache.names().unwrap_or_default() {
        if name.to_str().is_some_and(leftover) {
            let _ = cache.remove(&name, None, &keep);
        }
    }
    let cache_path = lane.lanes.join(CACHE_DIR);
    if let Some(old) = read_seed(&cache_path)
        && total.saturating_mul(2) < old.bytes()
        && now() - old.captured_at < SEED_FRESH_SECS
    {
        return back(picked);
    }
    let incoming_name = format!("{INCOMING}{}", stamp());
    let Ok(incoming) = cache.make_child(OsStr::new(&incoming_name)) else {
        return back(picked);
    };
    let Ok(Some(trash)) = Trash::open(&lane.lanes, Some(lane.lanes_id), &lane.name, false) else {
        let _ = cache.remove_empty(OsStr::new(&incoming_name));
        return back(picked);
    };
    let mut seed = Seed {
        lane: lane.name.clone(),
        captured_at: now(),
        entries: Vec::new(),
    };
    let mut kept = Vec::new();
    let mut not = Vec::new();
    for (i, (item, local)) in picked.into_iter().enumerate() {
        let (Some(name), Some(id)) = (item.trash.clone(), item.id) else {
            not.push(item);
            continue;
        };
        let dir = i.to_string();
        match trash
            .dir
            .move_out(&[OsStr::new(&name)], id, &incoming, OsStr::new(&dir))
        {
            Ok(()) => {
                seed.entries.push(SeedEntry {
                    path: item.path.clone(),
                    dir,
                    bytes: item.bytes,
                    local,
                });
                kept.push(item);
            }
            Err(_) => not.push(item),
        }
    }
    // Its folder goes once empty (what's left there is deleted next).
    trash.tidy();
    if kept.is_empty() {
        let _ = cache.remove_empty(OsStr::new(&incoming_name));
        return (kept, not);
    }
    // No links in a seed: one could lead to another lane's build state, or
    // out of the seed (cleanup allows them inside what it takes, since
    // deleting a link is safe). Cargo rebuilds what they stood for.
    let pruned = incoming.prune().is_ok();
    let written = pruned
        && serde_json::to_vec_pretty(&seed)
            .ok()
            .and_then(|json| {
                std::fs::write(cache_path.join(&incoming_name).join(MANIFEST), json).ok()
            })
            .is_some();
    if !(written && replace_seed(lane, &cache, &incoming, &incoming_name)) {
        // They were on their way to deletion anyway.
        let _ = cache.remove(OsStr::new(&incoming_name), Some(incoming.id()), &keep);
    }
    (kept, not)
}

/// Put the incoming folder in the seed's place, the old seed deleted.
fn replace_seed(lane: &LaneRoot, cache: &Dir, incoming: &Dir, incoming_name: &str) -> bool {
    let old = match cache.open_child(OsStr::new(SEED)) {
        Ok(old) => Some(old.id()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return false,
    };
    let mut retired = None;
    if let Some(old_id) = old {
        let Ok(Some(trash)) = Trash::open(&lane.lanes, Some(lane.lanes_id), CACHE_DIR, true) else {
            return false;
        };
        let name = format!("seed-{}", stamp());
        if cache
            .move_out(&[OsStr::new(SEED)], old_id, &trash.dir, OsStr::new(&name))
            .is_err()
        {
            return false;
        }
        retired = Some((trash, name, old_id));
    }
    let placed = cache
        .move_out(
            &[OsStr::new(incoming_name)],
            incoming.id(),
            cache,
            OsStr::new(SEED),
        )
        .is_ok();
    if let Some((trash, name, id)) = retired {
        // What deleting keeps, the sweep's trash collection tries again.
        let _ = trash.remove(OsStr::new(&name), Some(id));
        trash.tidy();
    }
    placed
}

/// Fill `checkout`'s missing Cargo profile folders from the repo's seed
/// (see the module docs), when the build cache is on. Never fails: what
/// can't be seeded is built.
pub fn seed_checkout(repo_root: &Path, config: &RepoConfig, checkout: &Path) -> Seeded {
    if !active(config) {
        return Seeded::default();
    }
    let Ok(lanes) = pons_platform::paths::canonicalize(lanes_dir_of(config)) else {
        return Seeded::default();
    };
    let Some(_lock) = lock(repo_root, true) else {
        return Seeded::default();
    };
    seed_from(&lanes.join(CACHE_DIR), checkout)
}

fn seed_from(cache: &Path, checkout: &Path) -> Seeded {
    let mut out = Seeded::default();
    let Some(seed) = read_seed(cache) else {
        return out;
    };
    // The seed's folder: the owner's real folder, reached without links.
    let seed_dir = cache.join(SEED);
    match Dir::open(&seed_dir) {
        Ok(dir) if dir.is_mine() => {}
        _ => return out,
    }
    let paths: Vec<String> = seed.entries.iter().map(|e| e.path.clone()).collect();
    let ignored = git_ignored(checkout, &paths).unwrap_or_default();
    for (i, entry) in seed.entries.iter().enumerate() {
        match seed_entry(&seed_dir, entry, checkout, &ignored, i) {
            Ok(()) => out.entries.push(entry.path.clone()),
            Err(reason) => out.skipped.push(SeedSkipped {
                path: entry.path.clone(),
                reason,
            }),
        }
    }
    out
}

fn seed_entry(
    seed_dir: &Path,
    entry: &SeedEntry,
    checkout: &Path,
    ignored: &std::collections::HashSet<String>,
    i: usize,
) -> std::result::Result<(), String> {
    if !cargo_profile(&entry.path) || !plain_rel(&entry.path) || !plain_rel(&entry.dir) {
        return Err("it isn't a Cargo profile folder".into());
    }
    let dest = checkout.join(&entry.path);
    if std::fs::symlink_metadata(&dest).is_ok() {
        return Err("the checkout has its own".into());
    }
    if !ignored.contains(&entry.path) {
        return Err("git doesn't ignore it here".into());
    }
    let lock = read_lock(&checkout.join(project_of(&entry.path)))
        .ok_or("there's no Cargo.lock beside it here")?;
    let parent = dest.parent().ok_or("it has no folder")?;
    real_folders(checkout, parent)?;
    // Held folders need a path without links (the checkout's own path may
    // have some above it).
    let parent = pons_platform::paths::canonicalize(parent).map_err(|e| e.to_string())?;
    // The seed's folder itself: a real folder, never a link.
    let from = seed_dir.join(&entry.dir);
    Dir::open(&from).map_err(|e| format!("the seed's folder can't be held ({e})"))?;
    let tmp = parent.join(format!(".pons-seed-{}-{i}", stamp()));
    let remove = |path: &Path| {
        let _ = std::fs::remove_dir_all(path);
    };
    if let Err(e) = crate::cow::clone_tree(&from, &tmp) {
        remove(&tmp);
        return Err(format!("it can't be cloned here ({e})"));
    }
    let mut local = lock.local;
    local.extend(entry.local.iter().cloned());
    if let Err(e) = Dir::open(&tmp).and_then(|clone| strip(&clone, &lock.sourced, &local)) {
        remove(&tmp);
        return Err(format!("it couldn't be prepared ({e})"));
    }
    if std::fs::symlink_metadata(&dest).is_ok() {
        remove(&tmp);
        return Err("the checkout made its own meanwhile".into());
    }
    std::fs::rename(&tmp, &dest).map_err(|e| {
        remove(&tmp);
        format!("it couldn't be put in place ({e})")
    })
}

/// Make sure every folder from `checkout` down to `dir` is a real folder
/// (made when missing), never a link or a file.
fn real_folders(checkout: &Path, dir: &Path) -> std::result::Result<(), String> {
    let rel = dir
        .strip_prefix(checkout)
        .map_err(|_| "it's outside the checkout")?;
    let mut at = checkout.to_path_buf();
    for part in rel.components() {
        let Component::Normal(name) = part else {
            return Err("its path isn't plain".into());
        };
        at.push(name);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(format!("{} isn't a real folder here", at.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&at).map_err(|e| format!("making {}: {e}", at.display()))?;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

// ---------- checks ----------

/// Get a check's throwaway checkout ready: its Cargo profile folders from
/// the seed, and the compiler cache's environment for its commands.
pub fn prepare_checks(plan: &mut crate::CheckPlan) {
    let Some(config) = config_at(&plan.root) else {
        return;
    };
    seed_checkout(&plan.root, &config, &plan.workdir);
    plan.cache_env = compiler_cache_env_at(&plan.root);
}

// ---------- sccache ----------

/// The environment for a run in the repo at `root` that builds, when the
/// build cache is on and sccache is installed (and new enough for a server
/// of Pons's own): `RUSTC_WRAPPER`, Pons's wrapper for the repo. Empty
/// otherwise, and when `RUSTC_WRAPPER` is already set.
///
/// The wrapper reads the settings at each compile, so a run already going
/// follows later changes: while Pons's sccache config is in the cache's
/// folder it runs sccache with that config alone (`SCCACHE_CONF`, the
/// cache's folder and cap) and Pons's server socket, every other
/// `SCCACHE_*` setting dropped, so neither the user's sccache config nor
/// the run's environment can send compiles to remote storage or
/// distributed compilation. Without the config (the cache turned off, or
/// sccache unusable for now), it runs the compiler alone.
pub fn compiler_cache_env_at(root: &Path) -> Vec<(String, String)> {
    // Shared: a settings change is all before this or all after.
    let Some(_lock) = lock(root, true) else {
        return Vec::new();
    };
    let Some(config) = config_at(root) else {
        return Vec::new();
    };
    let (_, Some(bin)) = sccache_for(&config) else {
        return Vec::new();
    };
    if write_sccache_conf(&config).is_err() || record_sccache(&config, &bin).is_err() {
        return Vec::new();
    }
    match write_wrapper(root, &bin, &config) {
        Ok(wrapper) => vec![("RUSTC_WRAPPER".to_owned(), wrapper)],
        Err(_) => Vec::new(),
    }
}

/// Put `env` (from [`compiler_cache_env_at`]) on `command`, without any
/// sccache settings it would inherit or was given (the wrapper drops them
/// too, for what the run sets itself).
pub fn apply_compiler_cache(command: &mut Command, env: &[(String, String)]) {
    if env.is_empty() {
        return;
    }
    clear_sccache_vars(command);
    for (key, value) in env {
        command.env(key, value);
    }
}

/// Remove every `SCCACHE_*` variable from `command`'s environment.
fn clear_sccache_vars(command: &mut Command) {
    let sccache = |key: &OsStr| key.to_str().is_some_and(|k| k.starts_with("SCCACHE_"));
    let mut keys: Vec<std::ffi::OsString> = std::env::vars_os()
        .map(|(k, _)| k)
        .filter(|k| sccache(k))
        .collect();
    keys.extend(
        command
            .get_envs()
            .map(|(k, _)| k.to_owned())
            .filter(|k| sccache(k)),
    );
    for key in keys {
        command.env_remove(key);
    }
}

/// Where sccache is: `PONS_SCCACHE` (a path, or `off`), else `sccache` on
/// `PATH` or in the usual places.
fn find_sccache() -> Option<PathBuf> {
    if let Some(given) = std::env::var_os("PONS_SCCACHE") {
        let given = PathBuf::from(given);
        if matches!(
            given.to_str().map(str::trim),
            Some("off" | "0" | "false" | "no" | "")
        ) {
            return None;
        }
        // A relative override would break for a build run from another
        // folder, so only an absolute path counts.
        return (given.is_absolute() && given.is_file()).then_some(given);
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(home) = pons_platform::home_dir() {
        dirs.push(home.join(".cargo").join("bin"));
    }
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    let name = if cfg!(windows) {
        "sccache.exe"
    } else {
        "sccache"
    };
    dirs.into_iter()
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// `sccache --version`'s version, remembered for each binary and its
/// timestamp.
fn sccache_version(path: &Path) -> Option<String> {
    type Seen = Vec<(PathBuf, Option<std::time::SystemTime>, Option<String>)>;
    static SEEN: std::sync::Mutex<Seen> = std::sync::Mutex::new(Vec::new());
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, version)) = seen.iter().find(|(p, m, _)| p == path && *m == modified) {
        return version.clone();
    }
    let version = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .nth(1)
                .map(str::to_owned)
        });
    seen.retain(|(p, _, _)| p != path);
    seen.push((path.to_owned(), modified, version.clone()));
    version
}

fn new_enough(version: &str) -> bool {
    let mut parts = version
        .trim_start_matches('v')
        .split(['.', '-'])
        .map(|p| p.parse::<u64>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(major), Some(minor)) => (major, minor) >= SCCACHE_MIN,
        _ => false,
    }
}

/// sccache as `config`'s runs would use it, and its binary when they do.
fn sccache_for(config: &RepoConfig) -> (SccacheStatus, Option<PathBuf>) {
    let cache = cache_dir(config);
    let mut status = SccacheStatus {
        dir: cache.join(SCCACHE_DIR).to_string_lossy().into_owned(),
        ..Default::default()
    };
    let path = find_sccache();
    status.path = path.as_ref().map(|p| p.to_string_lossy().into_owned());
    status.version = path.as_deref().and_then(sccache_version);
    let socket = cache.join(SCCACHE_SOCKET);
    let wrapper_set = ["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|s| !s.is_empty()));
    let reason = match (&path, &status.version) {
        _ if !cfg!(unix) => Some(
            "Pons uses sccache on macOS and Linux only (its server needs a Unix socket)".into(),
        ),
        (None, _) => Some("sccache isn't installed (Pons doesn't install it)".to_owned()),
        (Some(_), None) => Some("sccache doesn't say its version".to_owned()),
        (Some(_), Some(v)) if !new_enough(v) => Some(format!(
            "sccache {v} is older than {}.{}, which Pons needs for a server of its own",
            SCCACHE_MIN.0, SCCACHE_MIN.1
        )),
        _ if !config.build_cache => Some("the build cache is off".to_owned()),
        _ => blocked()
            .or_else(|| {
                wrapper_set.then(|| "RUSTC_WRAPPER is already set, and Pons leaves it alone".into())
            })
            .or_else(|| {
                (socket.as_os_str().len() > SOCKET_MAX)
                    .then(|| "the lanes folder's path is too long for sccache's socket".into())
            }),
    };
    if let Some(reason) = reason {
        status.reason = Some(reason);
        return (status, None);
    }
    status.used = true;
    (status, path)
}

/// The cache's folder, made the owner's own without following links in
/// the lanes folder, by its path without links.
fn made_cache_dir(config: &RepoConfig) -> std::io::Result<PathBuf> {
    let lanes = pons_platform::paths::canonicalize(lanes_dir_of(config))?;
    let dir = Dir::open(&lanes)?.make_child(OsStr::new(CACHE_DIR))?;
    if !dir.is_mine() {
        return Err(std::io::Error::other(
            "the build cache's folder isn't yours",
        ));
    }
    Ok(lanes.join(CACHE_DIR))
}

/// Pons's sccache config for `config`: a local disk cache in the cache's
/// folder, capped in bytes (sccache's `G` would be GiB, not the GB Pons
/// shows).
fn sccache_conf_text(cache: &Path, max_bytes: u64) -> Option<String> {
    let mut disk = toml::map::Map::new();
    let dir = cache.join(SCCACHE_DIR);
    disk.insert("dir".into(), toml::Value::String(dir.to_str()?.to_owned()));
    let size = i64::try_from(max_bytes).unwrap_or(i64::MAX);
    disk.insert("size".into(), toml::Value::Integer(size));
    let mut caches = toml::map::Map::new();
    caches.insert("disk".into(), toml::Value::Table(disk));
    let mut top = toml::map::Map::new();
    top.insert("cache".into(), toml::Value::Table(caches));
    toml::to_string(&toml::Value::Table(top)).ok()
}

/// Write Pons's sccache config into the cache's folder (made if missing).
fn write_sccache_conf(config: &RepoConfig) -> std::io::Result<()> {
    let cache = made_cache_dir(config)?;
    let text = sccache_conf_text(&cache, config.build_cache_max_bytes())
        .ok_or_else(|| std::io::Error::other("the cache's path isn't UTF-8"))?;
    write_file(&cache, SCCACHE_CONF, &text, false)
}

/// Write `name` in `dir` with `text`, owner-only (and runnable by them
/// when `executable`), unless it holds that already: written beside it
/// (as a leftover, should it be interrupted) and renamed in, so a reader
/// never sees half of it.
fn write_file(dir: &Path, name: &str, text: &str, executable: bool) -> std::io::Result<()> {
    let tmp = dir.join(format!("{TMP}{name}-{}", stamp()));
    pons_platform::fs::replace_private(&dir.join(name), &tmp, text.as_bytes(), executable)
}

/// Remember `bin` as the sccache runs' wrapper uses (see [`SCCACHE_BIN`]).
fn record_sccache(config: &RepoConfig, bin: &Path) -> std::io::Result<()> {
    let cache = made_cache_dir(config)?;
    let bin = bin
        .to_str()
        .ok_or_else(|| std::io::Error::other("sccache's path isn't UTF-8"))?;
    write_file(&cache, SCCACHE_BIN, bin, false)
}

/// The sccache recorded by [`record_sccache`], if it's still there.
fn recorded_sccache(cache: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(cache.join(SCCACHE_BIN)).ok()?;
    let bin = PathBuf::from(text);
    (bin.is_absolute() && bin.is_file()).then_some(bin)
}

/// Write the repo's wrapper for sccache at `bin` (in `<root>/.pons`) and
/// return its path.
fn write_wrapper(root: &Path, bin: &Path, config: &RepoConfig) -> std::io::Result<String> {
    let cache = made_cache_dir(config)?;
    let utf8 = |p: &Path| {
        p.to_str()
            .map(str::to_owned)
            .ok_or_else(|| std::io::Error::other("a path isn't UTF-8"))
    };
    let text = pons_platform::shell::sccache_wrapper_script(
        &utf8(bin)?,
        &utf8(&cache.join(SCCACHE_CONF))?,
        &utf8(&cache.join(SCCACHE_SOCKET))?,
    );
    let dir = pons_platform::paths::canonicalize(root.join(".pons"))?;
    write_file(&dir, WRAPPER, &text, true)?;
    utf8(&dir.join(WRAPPER))
}

/// Stop Pons's own sccache server for `config`'s cache, if one runs, so
/// the next compile starts it with the current settings (or none starts).
/// It's stopped by the binary runs use, with Pons's own control config
/// (never the user's). When it won't stop, its socket is taken away, so no
/// compile reaches it again and the next one starts a new server; it exits
/// once it's idle. `Ok(Some(_))` says that happened; an error, that even
/// the socket couldn't go and the server may still be used.
fn stop_server(config: &RepoConfig) -> std::result::Result<Option<String>, String> {
    let cache = cache_dir(config);
    let socket = cache.join(SCCACHE_SOCKET);
    if std::fs::symlink_metadata(&socket).is_err() {
        return Ok(None);
    }
    let failed = match ask_server_to_stop(config, &cache, &socket) {
        Ok(()) if std::fs::symlink_metadata(&socket).is_err() => return Ok(None),
        // Stopped, but it left its socket: nothing serves it.
        Ok(()) => None,
        // Nothing serves the socket: a server that's gone already.
        Err(_) if !pons_platform::local::unix_socket_serving(&socket) => None,
        Err(why) => Some(why),
    };
    clear(config, |name| name == SCCACHE_SOCKET);
    let gone = std::fs::symlink_metadata(&socket).is_err();
    match (failed, gone) {
        (None, true) => Ok(None),
        (Some(why), true) => Ok(Some(format!(
            "Pons's sccache server didn't stop ({why}); its socket is gone, so the next \
             compile starts a new one with the current settings, and the old one exits \
             when it's idle"
        ))),
        (failed, false) => Err(format!(
            "{}, and its socket {} couldn't be removed",
            failed.unwrap_or_else(|| "it stopped".into()),
            socket.display()
        )),
    }
}

/// Run `sccache --stop-server` for the server on `socket`.
fn ask_server_to_stop(
    config: &RepoConfig,
    cache: &Path,
    socket: &Path,
) -> std::result::Result<(), String> {
    let bin = recorded_sccache(cache)
        .or_else(find_sccache)
        .ok_or("sccache isn't there any more")?;
    // Older ones would stop the shared server on the default port instead.
    if !sccache_version(&bin).is_some_and(|v| new_enough(&v)) {
        return Err(format!(
            "{} isn't sccache {}.{} or newer",
            bin.display(),
            SCCACHE_MIN.0,
            SCCACHE_MIN.1
        ));
    }
    let text = sccache_conf_text(cache, config.build_cache_max_bytes())
        .ok_or("the cache's path isn't UTF-8")?;
    write_file(cache, SCCACHE_CONTROL, &text, false)
        .map_err(|e| format!("writing its control config: {e}"))?;
    let mut command = Command::new(&bin);
    clear_sccache_vars(&mut command);
    let out = command
        .arg("--stop-server")
        .env("SCCACHE_CONF", cache.join(SCCACHE_CONTROL))
        .env("SCCACHE_SERVER_UDS", socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("running {}: {e}", bin.display()))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stderr = stderr.trim();
    Err(if stderr.is_empty() {
        format!("`sccache --stop-server` failed ({})", out.status)
    } else {
        format!("`sccache --stop-server` failed: {stderr}")
    })
}

// ---------- status ----------

/// Total size of the files in a tree, never following links.
fn tree_bytes(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return if meta.is_file() { meta.len() } else { 0 };
    }
    std::fs::read_dir(path)
        .map(|entries| entries.flatten().map(|e| tree_bytes(&e.path())).sum())
        .unwrap_or(0)
}

fn status(config: &RepoConfig) -> BuildCacheStatus {
    let cache = cache_dir(config);
    let seed = read_seed(&cache);
    let seed_bytes = seed.as_ref().map(Seed::bytes).unwrap_or(0);
    let leftover_bytes = std::fs::read_dir(&cache)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.file_name().to_str().is_some_and(leftover))
                .map(|e| tree_bytes(&e.path()))
                .sum()
        })
        .unwrap_or(0);
    let (mut sccache, _) = sccache_for(config);
    sccache.bytes = tree_bytes(&cache.join(SCCACHE_DIR));
    BuildCacheStatus {
        enabled: config.build_cache,
        max_gb: config.build_cache_max_bytes() / 1_000_000_000,
        dir: cache.to_string_lossy().into_owned(),
        blocked: config.build_cache.then(blocked).flatten(),
        seed,
        seed_bytes,
        leftover_bytes,
        bytes: seed_bytes + leftover_bytes + sccache.bytes,
        sccache,
        warning: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = pons_platform::git::command()
            .args(args)
            .current_dir(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    const LOCK: &str = r#"
version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = ["serde"]

[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "forked"
version = "0.2.0"
source = "git+https://example.com/forked#abc"
"#;

    #[test]
    fn profile_folders_are_told_apart() {
        for yes in [
            "target/debug",
            "target/release",
            "target/aarch64-apple-darwin/debug",
            "apps/x/target/release",
        ] {
            assert!(cargo_profile(yes), "{yes}");
        }
        for no in [
            "target",
            "target/doc",
            "target/tmp",
            "target/debug/incremental",
            "target/native/debug",
            "node_modules/debug",
            "debug",
        ] {
            assert!(!cargo_profile(no), "{no}");
        }
        assert_eq!(project_of("target/debug"), "");
        assert_eq!(project_of("apps/x/target/release"), "apps/x");
        assert_eq!(project_of("apps/x/target/a-b/release"), "apps/x");
    }

    #[test]
    fn locks_split_path_packages_from_sourced_ones() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.lock"), LOCK).unwrap();
        let lock = read_lock(dir.path()).unwrap();
        assert_eq!(lock.local, set(&["app"]));
        assert_eq!(lock.sourced, set(&["forked", "serde"]));
        assert!(read_lock(&dir.path().join("missing")).is_none());
    }

    #[test]
    fn only_sourced_packages_keep_their_build_state() {
        let keep = set(&["serde", "serde-json"]);
        let local = set(&["app", "both"]);
        let ok = |n: &str| kept_package(OsStr::new(n), &keep, &local);
        // Cargo's current layout: build/<package>.
        assert!(ok("serde"));
        assert!(ok("serde-json"));
        assert!(!ok("app"));
        // The older one: <package>-<16 hex>.
        assert!(ok("serde-0123456789abcdef"));
        assert!(ok("serde-json-0123456789abcdef"));
        assert!(!ok("app-0123456789abcdef"));
        // Unrecognised or ambiguous: rebuilt.
        assert!(!ok("serde-xyz"));
        assert!(!ok("unknown"));
        assert!(!ok("unknown-0123456789abcdef"));
        let keep = set(&["both"]);
        assert!(!kept_package(OsStr::new("both"), &keep, &local));
    }

    // Folders can only be held open on Unix (see `pons_platform::fs`).
    #[cfg(unix)]
    #[test]
    fn strip_removes_what_cargo_could_trust_wrongly() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        for p in [
            "build/serde/aaaa/fingerprint/lib-serde.json",
            "build/serde/aaaa/out/libserde.rlib",
            "build/app/bbbb/fingerprint/lib-app.json",
            "build/app/bbbb/out/libapp.rlib",
            ".fingerprint/serde-0123456789abcdef/lib-serde",
            ".fingerprint/app-0123456789abcdef/lib-app",
            "incremental/app-xyz/s-1/dep-graph.bin",
            "deps/libserde-0123456789abcdef.rlib",
        ] {
            let path = profile.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let held = Dir::open(&pons_platform::paths::canonicalize(profile).unwrap()).unwrap();
        strip(&held, &set(&["serde"]), &set(&["app"])).unwrap();
        assert!(profile.join("build/serde/aaaa/fingerprint").exists());
        assert!(!profile.join("build/app").exists());
        assert!(profile.join(".fingerprint/serde-0123456789abcdef").exists());
        assert!(!profile.join(".fingerprint/app-0123456789abcdef").exists());
        // rustc checks its incremental caches by content.
        assert!(profile.join("incremental/app-xyz").exists());
        assert!(profile.join("deps/libserde-0123456789abcdef.rlib").exists());
    }

    /// A checkout (a git repo ignoring `target/`) and a seed with one
    /// `target/debug` holding a registry package and the app's own.
    fn checkout_and_seed() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let base = pons_platform::paths::canonicalize(tmp.path()).unwrap();
        let checkout = base.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        git(&checkout, &["init", "--quiet"]);
        std::fs::write(checkout.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(checkout.join("Cargo.lock"), LOCK).unwrap();
        let cache = base.join("lanes").join(CACHE_DIR);
        let profile = cache.join(SEED).join("0");
        for p in [
            "build/serde/aaaa/fingerprint/lib-serde.json",
            "build/app/bbbb/fingerprint/lib-app.json",
            "build/gone/cccc/fingerprint/lib-gone.json",
        ] {
            let path = profile.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let seed = Seed {
            lane: "done".into(),
            captured_at: now(),
            entries: vec![SeedEntry {
                path: "target/debug".into(),
                dir: "0".into(),
                bytes: 3,
                local: vec!["gone".into()],
            }],
        };
        std::fs::write(
            cache.join(SEED).join(MANIFEST),
            serde_json::to_vec(&seed).unwrap(),
        )
        .unwrap();
        (tmp, checkout, cache)
    }

    // Folders can only be held open on Unix (see `pons_platform::fs`).
    #[cfg(unix)]
    #[test]
    fn a_checkout_gets_the_seed_without_its_own_packages_build_state() {
        let (_tmp, checkout, cache) = checkout_and_seed();
        let seeded = seed_from(&cache, &checkout);
        if seeded.entries.is_empty() {
            // No copy-on-write here (ext4, tmpfs): nothing is copied.
            assert!(
                seeded.skipped[0].reason.contains("can't be cloned"),
                "{seeded:?}"
            );
            assert!(!checkout.join("target/debug").exists());
            return;
        }
        assert_eq!(seeded.entries, ["target/debug"]);
        let debug = checkout.join("target/debug/build");
        assert!(debug.join("serde/aaaa/fingerprint").exists());
        assert!(!debug.join("app").exists(), "the checkout's own package");
        assert!(!debug.join("gone").exists(), "local where it was built");
        // The seed itself is untouched, and no temporary folder is left.
        assert!(cache.join("seed/0/build/app").exists());
        let names: Vec<_> = std::fs::read_dir(checkout.join("target"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, [OsStr::new("debug")]);
        // A second time, it has its own.
        let again = seed_from(&cache, &checkout);
        assert!(again.entries.is_empty());
        assert_eq!(again.skipped[0].reason, "the checkout has its own");
    }

    // Folders can only be held open on Unix (see `pons_platform::fs`).
    #[cfg(unix)]
    #[test]
    fn a_checkout_that_wont_have_it_gets_nothing() {
        // git doesn't ignore target/ there.
        let (_tmp, checkout, cache) = checkout_and_seed();
        std::fs::write(checkout.join(".gitignore"), "").unwrap();
        let seeded = seed_from(&cache, &checkout);
        assert!(seeded.entries.is_empty());
        assert_eq!(seeded.skipped[0].reason, "git doesn't ignore it here");
        assert!(!checkout.join("target").exists());

        // No Cargo.lock to tell its own packages by.
        let (_tmp, checkout, cache) = checkout_and_seed();
        std::fs::remove_file(checkout.join("Cargo.lock")).unwrap();
        let seeded = seed_from(&cache, &checkout);
        assert!(seeded.entries.is_empty());
        assert!(seeded.skipped[0].reason.contains("no Cargo.lock"));

        // Its target is a link: never followed.
        #[cfg(unix)]
        {
            let (tmp, checkout, cache) = checkout_and_seed();
            let elsewhere = tmp.path().join("elsewhere");
            std::fs::create_dir_all(&elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, checkout.join("target")).unwrap();
            let seeded = seed_from(&cache, &checkout);
            // (git doesn't count a link as the ignored folder either.)
            assert!(seeded.entries.is_empty(), "{seeded:?}");
            assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        }

        // A manifest naming a path outside the checkout.
        let (_tmp, checkout, cache) = checkout_and_seed();
        let mut seed = read_seed(&cache).unwrap();
        seed.entries[0].path = "../target/debug".into();
        std::fs::write(
            cache.join(SEED).join(MANIFEST),
            serde_json::to_vec(&seed).unwrap(),
        )
        .unwrap();
        let seeded = seed_from(&cache, &checkout);
        assert!(seeded.entries.is_empty());
    }

    /// Every link at any depth under `dir` (never following one).
    #[cfg(unix)]
    fn links_under(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let kind = entry.file_type().unwrap();
            if kind.is_symlink() {
                out.push(entry.path());
            } else if kind.is_dir() {
                out.extend(links_under(&entry.path()));
            }
        }
        out
    }

    /// Links in a seed (to folders outside it, in place of a kept
    /// package's build state, of the folders `strip` walks) are never
    /// followed, and never reach the checkout: a lane's build state is its
    /// own.
    #[cfg(unix)]
    #[test]
    fn links_in_a_seed_are_never_followed_or_kept() {
        use std::os::unix::fs::symlink;
        let (tmp, checkout, cache) = checkout_and_seed();
        let outside = tmp.path().join("outside");
        for p in [
            "app-0123456789abcdef/lib-app",
            "serde/aaaa/fingerprint/lib-serde.json",
            "app/x",
        ] {
            let path = outside.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "precious").unwrap();
        }
        std::fs::write(outside.join("file"), "precious").unwrap();
        let profile = cache.join(SEED).join("0");
        // strip walks `.fingerprint`: a link to a folder elsewhere.
        symlink(&outside, profile.join(".fingerprint")).unwrap();
        // A registry package's state that's really a link elsewhere.
        std::fs::remove_dir_all(profile.join("build/serde")).unwrap();
        symlink(outside.join("serde"), profile.join("build/serde")).unwrap();
        // Links deeper down, to a folder and to a file.
        std::fs::create_dir_all(profile.join("deps")).unwrap();
        symlink(&outside, profile.join("deps/shared")).unwrap();
        symlink(outside.join("file"), profile.join("deps/file")).unwrap();
        symlink("../deps", profile.join("build/inside")).unwrap();

        let seeded = seed_from(&cache, &checkout);
        // Nothing outside the seed was touched.
        for p in [
            "app-0123456789abcdef/lib-app",
            "serde/aaaa/fingerprint/lib-serde.json",
            "app/x",
            "file",
        ] {
            assert_eq!(
                std::fs::read_to_string(outside.join(p)).unwrap(),
                "precious",
                "{p}"
            );
        }
        if seeded.entries.is_empty() {
            assert!(
                seeded.skipped[0].reason.contains("can't be cloned"),
                "{seeded:?}"
            );
            return;
        }
        let debug = checkout.join("target/debug");
        assert_eq!(links_under(&debug), Vec::<PathBuf>::new());
        assert!(!debug.join("build/serde").exists(), "a link isn't state");
        assert!(!debug.join("build/app").exists());
    }

    /// The daemon's regular sweep: an interrupted capture's leftovers go
    /// while the cache is on (and count until then), everything once off.
    #[cfg(unix)]
    #[test]
    fn the_sweep_clears_leftovers_and_a_cache_turned_off() {
        let tmp = tempfile::tempdir().unwrap();
        let base = pons_platform::paths::canonicalize(tmp.path()).unwrap();
        let root = base.join("repo");
        std::fs::create_dir_all(root.join(".pons")).unwrap();
        let mut config = RepoConfig::new("id".into(), "main".into());
        config.lanes_dir = Some(base.join("lanes").to_string_lossy().into_owned());
        config.build_cache = true;
        let cache = cache_dir(&config);
        for (p, size) in [
            ("incoming-1/0/build/serde/big", 3000),
            ("tmp-sccache.toml-1", 10),
            ("seed/0/build/serde/out", 7),
        ] {
            let path = cache.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x".repeat(size)).unwrap();
        }
        let shown = status(&config);
        assert_eq!(shown.leftover_bytes, 3010);
        assert_eq!(shown.bytes, 3010);

        sweep(&root, &config);
        assert!(!cache.join("incoming-1").exists());
        assert!(!cache.join("tmp-sccache.toml-1").exists());
        assert!(
            cache.join("seed/0/build/serde/out").exists(),
            "the seed stays"
        );
        assert_eq!(status(&config).leftover_bytes, 0);

        config.build_cache = false;
        sweep(&root, &config);
        assert!(!cache.exists());
    }

    /// On Windows, where folders can't be held open, nothing is shared or
    /// deleted: a checkout gets nothing from a seed, and the sweep leaves
    /// the cache as it is.
    #[cfg(windows)]
    #[test]
    fn windows_shares_nothing_and_deletes_nothing() {
        let (_tmp, checkout, cache) = checkout_and_seed();
        assert_eq!(seed_from(&cache, &checkout), Seeded::default());
        assert!(!checkout.join("target").exists());

        let base = cache.parent().unwrap().parent().unwrap();
        let root = base.join("repo");
        std::fs::create_dir_all(root.join(".pons")).unwrap();
        let mut config = RepoConfig::new("id".into(), "main".into());
        config.lanes_dir = Some(base.join("lanes").to_string_lossy().into_owned());
        config.build_cache = false;
        sweep(&root, &config);
        assert!(cache.join("seed/0/build/serde").exists());
    }

    /// Stopping Pons's sccache server: by the binary the wrapper recorded,
    /// with Pons's own control config (never the user's); a server that
    /// won't stop loses its socket and the failure is said; one that's
    /// gone already is no failure.
    #[cfg(unix)]
    #[test]
    fn the_server_is_stopped_with_pons_own_config_or_its_socket_goes() {
        use std::os::unix::net::UnixListener;
        // Short enough for a socket's path wherever TMPDIR points.
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        let base = pons_platform::paths::canonicalize(tmp.path()).unwrap();
        let mut config = RepoConfig::new("id".into(), "main".into());
        config.lanes_dir = Some(base.join("lanes").to_string_lossy().into_owned());
        config.build_cache = true;
        std::fs::create_dir_all(base.join("lanes")).unwrap();
        let cache = made_cache_dir(&config).unwrap();
        let socket = cache.join(SCCACHE_SOCKET);
        let seen = base.join("seen");
        let code = base.join("code");
        // A binary no later lookup would find (not on PATH, no
        // PONS_SCCACHE): only the record names it.
        let fake = base.join("given").join("sccache");
        std::fs::create_dir_all(fake.parent().unwrap()).unwrap();
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh
                 if [ \"$1\" = --version ]; then echo 'sccache 0.10.0'; exit 0; fi
                 printf '%s|%s|%s\\n' \"$SCCACHE_CONF\" \"$SCCACHE_SERVER_UDS\" \"$*\" > '{seen}'
                 cat \"$SCCACHE_CONF\" >> '{seen}'
                 echo 'bad user config' >&2
                 exit $(cat '{code}')
",
                seen = seen.display(),
                code = code.display(),
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
        record_sccache(&config, &fake).unwrap();

        // No socket: nothing to stop, nothing run.
        assert_eq!(stop_server(&config), Ok(None));
        assert!(!seen.exists());

        // It stops.
        std::fs::write(&code, "0").unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        assert_eq!(stop_server(&config), Ok(None));
        let text = std::fs::read_to_string(&seen).unwrap();
        let control = cache.join(SCCACHE_CONTROL);
        assert!(
            text.starts_with(&format!(
                "{}|{}|--stop-server\n",
                control.display(),
                socket.display()
            )),
            "{text}"
        );
        let conf: toml::Value = toml::from_str(text.split_once('\n').unwrap().1).unwrap();
        assert_eq!(
            conf["cache"]["disk"]["size"].as_integer(),
            Some(i64::try_from(config.build_cache_max_bytes()).unwrap())
        );
        assert!(!socket.exists(), "a socket it left is removed");
        drop(listener);

        // It won't stop while serving: the socket goes, and that's said.
        std::fs::write(&code, "2").unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        let warning = stop_server(&config).unwrap().unwrap();
        assert!(warning.contains("bad user config"), "{warning}");
        assert!(!socket.exists());
        drop(listener);

        // A socket nobody serves (a server that's gone): no failure.
        let listener = UnixListener::bind(&socket).unwrap();
        drop(listener);
        assert_eq!(stop_server(&config), Ok(None));
        assert!(!socket.exists());
    }

    /// The wrapper runs sccache with Pons's config and socket, whatever
    /// its paths hold, and the compiler alone without the config.
    #[cfg(unix)]
    #[test]
    fn the_wrapper_follows_the_config_whatever_its_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("it's a \"dir\" $HOME");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("out");
        let exe = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let sccache = exe(
            "sccache",
            "#!/bin/sh\nprintf 'sccache %s|%s|%s|%s\\n' \"$SCCACHE_CONF\" \"$SCCACHE_SERVER_UDS\" \"$SCCACHE_BUCKET\" \"$*\" > \"$OUT\"\n",
        );
        let rustc = exe(
            "rustc",
            "#!/bin/sh\nprintf 'rustc %s\\n' \"$*\" > \"$OUT\"\n",
        );
        let conf = dir.join("sccache.toml");
        let socket = dir.join("s.sock");
        let wrapper = exe(
            "wrapper",
            &pons_platform::shell::sccache_wrapper_script(
                sccache.to_str().unwrap(),
                conf.to_str().unwrap(),
                socket.to_str().unwrap(),
            ),
        );
        let run = || {
            let ok = Command::new(&wrapper)
                .arg(&rustc)
                .arg("-vV")
                .env("OUT", &out)
                .env("SCCACHE_BUCKET", "theirs")
                .status()
                .unwrap()
                .success();
            assert!(ok);
            std::fs::read_to_string(&out).unwrap()
        };
        assert_eq!(run(), "rustc -vV\n");
        std::fs::write(&conf, "").unwrap();
        assert_eq!(
            run(),
            format!(
                "sccache {}|{}||{} -vV\n",
                conf.display(),
                socket.display(),
                rustc.display()
            )
        );
    }

    #[test]
    fn the_sccache_config_is_a_local_disk_cache_in_bytes() {
        let text = sccache_conf_text(Path::new("/lanes/.pons-build-cache"), 3_000_000_000).unwrap();
        let value: toml::Value = toml::from_str(&text).unwrap();
        let top = value.as_table().unwrap();
        assert_eq!(top.keys().collect::<Vec<_>>(), ["cache"]);
        let cache = top["cache"].as_table().unwrap();
        assert_eq!(cache.keys().collect::<Vec<_>>(), ["disk"]);
        let dir = Path::new("/lanes/.pons-build-cache").join("sccache");
        assert_eq!(cache["disk"]["dir"].as_str(), dir.to_str());
        assert_eq!(cache["disk"]["size"].as_integer(), Some(3_000_000_000));
    }

    #[test]
    fn sccache_versions_are_compared() {
        assert!(new_enough("0.10.0"));
        assert!(new_enough("0.15.2"));
        assert!(new_enough("1.0.0"));
        assert!(!new_enough("0.9.1"));
        assert!(!new_enough("garbage"));
    }
}
