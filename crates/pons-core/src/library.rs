//! The shared-assets library (M6): one personal library of MCP servers,
//! skills, agent definitions and rules, bundled into profiles, that repos
//! inherit with per-repo overrides.
//!
//! Layout, under `~/.pons/library/` (or `$PONS_HOME/library/`), a plain
//! directory you can keep in git yourself:
//!
//! ```text
//! mcp/<name>.toml          command/args/env, or url/type/headers
//! skills/<name>/SKILL.md   plus any other files of the skill
//! agents/<name>.md         agent definitions (Claude Code subagents)
//! rules/<name>.md          instructions, inserted into AGENTS.md
//! profiles/<name>.toml     description + include = ["mcp:github", "profile:base", ...]
//! ```
//!
//! Secrets are never stored: MCP env values, headers and args hold
//! references (`pons-secret:NAME`, resolved by the secrets broker,
//! [`crate::broker`]). Importing
//! turns `${NAME}` into a reference and replaces secret-looking literals with
//! one (and refuses a secret-looking argument).
//!
//! A repo opts in with `.pons/assets.toml` (untracked, like the rest of
//! `.pons/`): `inherit = [...]` plus `[override."<kind>:<name>"]` entries.
//! [`apply`] materializes the result into the files Claude Code and Codex
//! read, never writing a secret value: references become `${NAME}` in
//! `.mcp.json` (Claude Code expands them from its environment) and
//! `env_vars` / `bearer_token_env_var` / `env_http_headers` in Codex's
//! config, so the value comes from the environment of the agent process
//! (the broker injects it there for agents Pons starts, or run the agent
//! under `pons secret run`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::registry::pons_home;

pub type Result<T> = std::result::Result<T, String>;

/// Prefix of a secret reference in library files: `pons-secret:NAME`, the
/// same form `pons secret import-env --replace` writes.
pub const SECRET_PREFIX: &str = "pons-secret:";
pub const RULES_BEGIN: &str = "<!-- pons:rules begin -->";
pub const RULES_END: &str = "<!-- pons:rules end -->";
const RULES_NOTE: &str =
    "<!-- Managed by `pons assets apply` from the Pons library; edits here are overwritten. -->";
const CODEX_BEGIN: &str = "# pons:mcp begin";
const CODEX_END: &str = "# pons:mcp end";
/// The per-repo inheritance file, in `.pons/`.
pub const REPO_CONFIG: &str = "assets.toml";
/// What the last `apply` wrote, in `.pons/`, so the next one can remove what
/// is no longer inherited without touching the user's own entries.
const MANIFEST: &str = "assets-applied.json";

// ---------------------------------------------------------------------------
// Kinds, references, names

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibKind {
    Mcp,
    Skill,
    Agent,
    Rule,
    Profile,
}

impl LibKind {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s.trim().to_ascii_lowercase().as_str() {
            "mcp" | "mcps" | "mcp_server" | "mcp-server" => Self::Mcp,
            "skill" | "skills" => Self::Skill,
            "agent" | "agents" => Self::Agent,
            "rule" | "rules" => Self::Rule,
            "profile" | "profiles" => Self::Profile,
            other => {
                return Err(format!(
                    "unknown asset kind {other:?}: use mcp, skill, agent, rule or profile"
                ));
            }
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Skill => "skill",
            Self::Agent => "agent",
            Self::Rule => "rule",
            Self::Profile => "profile",
        }
    }

    fn dir(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Skill => "skills",
            Self::Agent => "agents",
            Self::Rule => "rules",
            Self::Profile => "profiles",
        }
    }

    const ALL: [LibKind; 5] = [
        Self::Mcp,
        Self::Skill,
        Self::Agent,
        Self::Rule,
        Self::Profile,
    ];
}

/// `kind:name`, e.g. `mcp:github` or `profile:rust`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetRef {
    pub kind: LibKind,
    pub name: String,
}

impl AssetRef {
    pub fn parse(s: &str) -> Result<Self> {
        let (kind, name) = s
            .split_once(':')
            .ok_or_else(|| format!("{s:?} is not kind:name (e.g. mcp:github, profile:rust)"))?;
        let kind = LibKind::parse(kind)?;
        check_name(name)?;
        Ok(Self {
            kind,
            name: name.to_owned(),
        })
    }

    pub fn new(kind: LibKind, name: &str) -> Self {
        Self {
            kind,
            name: name.to_owned(),
        }
    }
}

impl std::fmt::Display for AssetRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.kind.as_str(), self.name)
    }
}

fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid asset name {name:?}: use letters, digits, '-', '_' or '.'"
        ))
    }
}

/// `~/.pons/library` (or `$PONS_HOME/library`).
pub fn library_dir() -> PathBuf {
    pons_home().join("library")
}

fn asset_path(r: &AssetRef) -> PathBuf {
    let dir = library_dir().join(r.kind.dir());
    match r.kind {
        LibKind::Mcp | LibKind::Profile => dir.join(format!("{}.toml", r.name)),
        LibKind::Skill => dir.join(&r.name),
        LibKind::Agent | LibKind::Rule => dir.join(format!("{}.md", r.name)),
    }
}

fn exists(r: &AssetRef) -> bool {
    let p = asset_path(r);
    match r.kind {
        LibKind::Skill => p.join("SKILL.md").is_file(),
        _ => p.is_file(),
    }
}

// ---------------------------------------------------------------------------
// Library file formats

/// An MCP server in the library. Secret values appear only as
/// `pons-secret:NAME` references.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpDef {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// For url servers: "http" (default) or "sse".
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

impl McpDef {
    /// Every secret name referenced.
    pub fn secret_refs(&self) -> Vec<String> {
        let mut out = BTreeSet::new();
        let all = self
            .command
            .iter()
            .chain(self.url.iter())
            .chain(self.args.iter())
            .chain(self.env.values())
            .chain(self.headers.values());
        for s in all {
            out.extend(refs_in(s));
        }
        out.into_iter().collect()
    }

    fn same_server(&self, other: &McpDef) -> bool {
        let strip = |d: &McpDef| McpDef {
            description: String::new(),
            transport: d.transport.clone().filter(|t| t != "http"),
            ..d.clone()
        };
        strip(self) == strip(other)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Asset references, including other profiles.
    #[serde(default)]
    pub include: Vec<String>,
}

fn read_mcp(name: &str) -> Result<McpDef> {
    let path = asset_path(&AssetRef::new(LibKind::Mcp, name));
    let text = read_text(&path)?;
    toml::from_str(&text).map_err(|e| format!("invalid {}: {e}", path.display()))
}

fn read_profile(name: &str) -> Result<Profile> {
    let path = asset_path(&AssetRef::new(LibKind::Profile, name));
    let text = read_text(&path)?;
    toml::from_str(&text).map_err(|e| format!("invalid {}: {e}", path.display()))
}

fn write_toml<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = toml::to_string(value).map_err(|e| e.to_string())?;
    write_file(path, text.as_bytes())
}

// ---------------------------------------------------------------------------
// Listing and showing

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibEntry {
    pub kind: LibKind,
    pub name: String,
    /// `kind:name`, what `inherit` and profiles use.
    pub reference: String,
    pub description: String,
    pub path: String,
}

fn entry(r: &AssetRef) -> LibEntry {
    let path = asset_path(r);
    let description = match r.kind {
        LibKind::Mcp => read_mcp(&r.name)
            .map(|d| {
                if d.description.is_empty() {
                    describe(&d)
                } else {
                    d.description
                }
            })
            .unwrap_or_else(|e| e),
        LibKind::Profile => read_profile(&r.name)
            .map(|p| {
                if p.description.is_empty() {
                    p.include.join(", ")
                } else {
                    p.description
                }
            })
            .unwrap_or_else(|e| e),
        LibKind::Skill => front_matter(&path.join("SKILL.md"), "description").unwrap_or_default(),
        LibKind::Agent => front_matter(&path, "description").unwrap_or_default(),
        LibKind::Rule => std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| {
                t.lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(|l| l.trim_start_matches('#').trim().to_owned())
            })
            .unwrap_or_default(),
    };
    LibEntry {
        kind: r.kind,
        name: r.name.clone(),
        reference: r.to_string(),
        description,
        path: path.to_string_lossy().into_owned(),
    }
}

fn describe(d: &McpDef) -> String {
    if let Some(url) = &d.url {
        let host = url
            .split("://")
            .nth(1)
            .unwrap_or(url)
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("");
        return format!("{}: {host}", d.transport.as_deref().unwrap_or("http"));
    }
    match &d.command {
        Some(c) => format!("stdio: {c}"),
        None => "unknown transport".to_owned(),
    }
}

/// Everything in the library, optionally of one kind, sorted by kind and name.
pub fn list(kind: Option<LibKind>) -> Vec<LibEntry> {
    let mut out = Vec::new();
    for k in LibKind::ALL {
        if kind.is_some_and(|want| want != k) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(library_dir().join(k.dir())) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let file = e.file_name().to_string_lossy().into_owned();
                let name = match k {
                    LibKind::Skill => file.clone(),
                    LibKind::Mcp | LibKind::Profile => file.strip_suffix(".toml")?.to_owned(),
                    LibKind::Agent | LibKind::Rule => file.strip_suffix(".md")?.to_owned(),
                };
                let r = AssetRef::new(k, &name);
                (check_name(&name).is_ok() && exists(&r)).then_some(name)
            })
            .collect();
        names.sort();
        out.extend(names.iter().map(|n| entry(&AssetRef::new(k, n))));
    }
    out
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LibShow {
    #[serde(flatten)]
    pub entry: LibEntry,
    /// The main file: the MCP or profile TOML, SKILL.md, the agent or rule.
    pub content: String,
    /// Skills: every file, relative to the skill directory.
    pub files: Vec<String>,
    /// MCP servers: secret names referenced (store them with `pons secret set`).
    pub secret_refs: Vec<String>,
    /// Profiles: the assets it expands to.
    pub resolved: Vec<String>,
}

pub fn show(reference: &str) -> Result<LibShow> {
    let r = AssetRef::parse(reference)?;
    if !exists(&r) {
        return Err(format!("{r} is not in the library"));
    }
    let path = asset_path(&r);
    let main = if r.kind == LibKind::Skill {
        path.join("SKILL.md")
    } else {
        path.clone()
    };
    Ok(LibShow {
        entry: entry(&r),
        content: read_text(&main)?,
        files: if r.kind == LibKind::Skill {
            tree_files(&path)?.into_keys().collect()
        } else {
            Vec::new()
        },
        secret_refs: if r.kind == LibKind::Mcp {
            read_mcp(&r.name)?.secret_refs()
        } else {
            Vec::new()
        },
        resolved: if r.kind == LibKind::Profile {
            resolve(&[r.to_string()], &BTreeSet::new())?
                .iter()
                .map(ToString::to_string)
                .collect()
        } else {
            Vec::new()
        },
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoveOutcome {
    pub removed: bool,
    /// Profiles that still include it (they will fail to resolve until edited).
    pub used_by: Vec<String>,
}

pub fn remove(reference: &str) -> Result<RemoveOutcome> {
    let r = AssetRef::parse(reference)?;
    let path = asset_path(&r);
    let removed = if r.kind == LibKind::Skill {
        if path.is_dir() {
            std::fs::remove_dir_all(&path).map_err(|e| format!("removing {r}: {e}"))?;
            true
        } else {
            false
        }
    } else if path.is_file() {
        std::fs::remove_file(&path).map_err(|e| format!("removing {r}: {e}"))?;
        true
    } else {
        false
    };
    let key = r.to_string();
    let used_by = list(Some(LibKind::Profile))
        .into_iter()
        .filter(|p| {
            read_profile(&p.name)
                .map(|prof| prof.include.iter().any(|i| i.trim() == key))
                .unwrap_or(false)
        })
        .map(|p| p.reference)
        .collect();
    Ok(RemoveOutcome { removed, used_by })
}

// ---------------------------------------------------------------------------
// Importing

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddOutcome {
    #[serde(flatten)]
    pub entry: LibEntry,
    /// MCP servers: secret names it references. Store each with
    /// `pons secret set NAME` before using the server.
    pub secret_refs: Vec<String>,
    /// What import changed, e.g. literals replaced by references.
    pub notes: Vec<String>,
}

/// Import an asset into the library.
///
/// `from` is a file or directory: for `mcp`, a `.mcp.json`, `~/.claude.json`
/// or Codex `config.toml` (or a repo holding `.mcp.json` / `.codex/config.toml`);
/// for `skill`, a skill directory or a repo (looked up in `.claude/skills`,
/// `.agents/skills`, `.codex/skills`); for `agent`, a `.md` file or a repo
/// (`.claude/agents/<name>.md`); for `rule`, a markdown file or a repo
/// (`AGENTS.md`, else `CLAUDE.md`). `entry` names what to take from the
/// source when it differs from `name`: the server name, skill directory,
/// agent file stem, or for rules a section heading (default: the whole file).
pub fn add(
    kind: LibKind,
    name: &str,
    from: &Path,
    entry_name: Option<&str>,
    force: bool,
) -> Result<AddOutcome> {
    check_name(name)?;
    let r = AssetRef::new(kind, name);
    if exists(&r) && !force {
        return Err(format!(
            "{r} is already in the library (pass --force to replace it)"
        ));
    }
    let wanted = entry_name.unwrap_or(name);
    let mut notes = Vec::new();
    let mut secret_refs = Vec::new();
    match kind {
        LibKind::Mcp => {
            let def = import_mcp(from, wanted, &mut notes)?;
            secret_refs = def.secret_refs();
            write_toml(&asset_path(&r), &def)?;
        }
        LibKind::Skill => {
            let src = if from.join("SKILL.md").is_file() {
                from.to_owned()
            } else {
                [".claude/skills", ".agents/skills", ".codex/skills"]
                    .iter()
                    .map(|d| from.join(d).join(wanted))
                    .find(|p| p.join("SKILL.md").is_file())
                    .ok_or_else(|| {
                        format!(
                            "no skill {wanted:?} at {} (expected a directory with SKILL.md)",
                            from.display()
                        )
                    })?
            };
            let files = tree_files(&src)?;
            let dest = asset_path(&r);
            if dest.exists() {
                std::fs::remove_dir_all(&dest).map_err(|e| e.to_string())?;
            }
            for (rel, (bytes, exec)) in files_with_modes(&src, &files) {
                let p = dest.join(&rel);
                write_file(&p, &bytes)?;
                set_exec(&p, exec);
            }
            notes.push(format!(
                "copied {} files from {}",
                files.len(),
                src.display()
            ));
        }
        LibKind::Agent => {
            let src = if from.is_file() {
                from.to_owned()
            } else {
                from.join(".claude/agents").join(format!("{wanted}.md"))
            };
            let text = read_text(&src)?;
            write_file(&asset_path(&r), text.as_bytes())?;
        }
        LibKind::Rule => {
            let src = if from.is_file() {
                from.to_owned()
            } else if from.join("AGENTS.md").is_file() {
                from.join("AGENTS.md")
            } else {
                from.join("CLAUDE.md")
            };
            let text = strip_block(&read_text(&src)?, RULES_BEGIN, RULES_END);
            let body = match entry_name {
                Some(heading) => section(&text, heading)
                    .ok_or_else(|| format!("no section {heading:?} in {}", src.display()))?,
                None => text.trim().to_owned(),
            };
            if body.trim().is_empty() {
                return Err(format!("{} has no rule text to import", src.display()));
            }
            write_file(&asset_path(&r), format!("{}\n", body.trim_end()).as_bytes())?;
        }
        LibKind::Profile => {
            return Err("profiles are made with `pons library profile new`".to_owned());
        }
    }
    Ok(AddOutcome {
        entry: entry(&r),
        secret_refs,
        notes,
    })
}

fn import_mcp(from: &Path, server: &str, notes: &mut Vec<String>) -> Result<McpDef> {
    let file = if from.is_dir() {
        [".mcp.json", ".codex/config.toml"]
            .iter()
            .map(|f| from.join(f))
            .find(|p| p.is_file())
            .ok_or_else(|| format!("no .mcp.json or .codex/config.toml in {}", from.display()))?
    } else {
        from.to_owned()
    };
    let text = read_text(&file)?;
    let raw = if file.extension().is_some_and(|e| e == "toml") {
        let table: toml::Table = text
            .parse()
            .map_err(|e| format!("invalid {}: {e}", file.display()))?;
        let spec = table
            .get("mcp_servers")
            .and_then(|s| s.get(server))
            .ok_or_else(|| format!("no MCP server {server:?} in {}", file.display()))?;
        from_codex(spec)
    } else {
        let json: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("invalid {}: {e}", file.display()))?;
        let spec = json
            .get("mcpServers")
            .and_then(|s| s.get(server))
            .or_else(|| {
                json.get("projects")?
                    .as_object()?
                    .values()
                    .find_map(|p| p.get("mcpServers")?.get(server))
            })
            .ok_or_else(|| format!("no MCP server {server:?} in {}", file.display()))?;
        from_claude(spec)
    };
    secretize(server, raw, notes)
}

/// A Claude Code `.mcp.json` server spec, as-is (no secret handling yet).
fn from_claude(spec: &serde_json::Value) -> McpDef {
    let s = |k: &str| spec.get(k).and_then(|v| v.as_str()).map(str::to_owned);
    let map = |k: &str| -> BTreeMap<String, String> {
        spec.get(k)
            .and_then(|v| v.as_object())
            .map(|o| {
                o.iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            v.as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| v.to_string()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    McpDef {
        description: String::new(),
        command: s("command"),
        args: spec
            .get("args")
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        url: s("url"),
        transport: s("type").filter(|t| t != "stdio"),
        env: map("env"),
        headers: map("headers"),
    }
}

/// A Codex `[mcp_servers.<name>]` table, with its env-forwarding fields
/// turned into references.
fn from_codex(spec: &toml::Value) -> McpDef {
    let s = |k: &str| spec.get(k).and_then(|v| v.as_str()).map(str::to_owned);
    let strs = |k: &str| -> Vec<String> {
        spec.get(k)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let map = |k: &str| -> BTreeMap<String, String> {
        spec.get(k)
            .and_then(|v| v.as_table())
            .map(|t| {
                t.iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            v.as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| v.to_string()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut env = map("env");
    for var in strs("env_vars") {
        env.insert(var.clone(), format!("{SECRET_PREFIX}{var}"));
    }
    let mut headers = map("http_headers");
    for (h, var) in map("env_http_headers") {
        headers.insert(h, format!("{SECRET_PREFIX}{var}"));
    }
    if let Some(var) = s("bearer_token_env_var") {
        headers.insert(
            "Authorization".to_owned(),
            format!("Bearer {SECRET_PREFIX}{var}"),
        );
    }
    McpDef {
        description: String::new(),
        command: s("command"),
        args: strs("args"),
        url: s("url"),
        transport: None,
        env,
        headers,
    }
}

/// Turn `${VAR}` into references and secret-looking literals into
/// references named after their key; refuse secrets that can't be named.
fn secretize(server: &str, mut def: McpDef, notes: &mut Vec<String>) -> Result<McpDef> {
    let prefix = env_name(server);
    if let Some(c) = &def.command {
        def.command = Some(expand_to_refs(c));
    }
    for (i, arg) in def.args.iter_mut().enumerate() {
        *arg = expand_to_refs(arg);
        if refs_in(arg).is_empty() && looks_secret(arg) {
            return Err(format!(
                "argument {i} of MCP server {server:?} looks like a secret; replace it with ${{NAME}} \
                 in the source (and store it with `pons secret set NAME`), then import again"
            ));
        }
    }
    if let Some(url) = &def.url {
        let url = expand_to_refs(url);
        if url_has_secret(&url) {
            return Err(format!(
                "the URL of MCP server {server:?} carries credentials; move them to a header \
                 referencing ${{NAME}}, then import again"
            ));
        }
        def.url = Some(url);
    }
    for (key, value) in def.env.iter_mut() {
        *value = expand_to_refs(value);
        if refs_in(value).is_empty()
            && !value.is_empty()
            && (secret_key(key) || looks_secret(value))
        {
            *value = format!("{SECRET_PREFIX}{key}");
            notes.push(format!(
                "env {key}: literal replaced by {value}; store it with `pons secret set {key}`"
            ));
        }
    }
    for (header, value) in def.headers.iter_mut() {
        *value = expand_to_refs(value);
        if !refs_in(value).is_empty() || value.is_empty() {
            continue;
        }
        let lower = header.to_ascii_lowercase();
        let authish = lower.contains("auth")
            || lower.contains("key")
            || lower.contains("token")
            || lower.contains("secret");
        if !(authish || looks_secret(value)) {
            continue;
        }
        let name = if lower == "authorization" {
            format!("{prefix}_TOKEN")
        } else {
            format!("{prefix}_{}", env_name(header))
        };
        let scheme = value
            .split_once(' ')
            .filter(|(s, _)| {
                matches!(
                    s.to_ascii_lowercase().as_str(),
                    "bearer" | "basic" | "token"
                )
            })
            .map(|(s, _)| format!("{s} "))
            .unwrap_or_default();
        *value = format!("{scheme}{SECRET_PREFIX}{name}");
        notes.push(format!(
            "header {header}: literal replaced by {value}; store it with `pons secret set {name}`"
        ));
    }
    Ok(def)
}

/// `${VAR}`, `${VAR:-default}` and a whole-value `$VAR` become `pons-secret:VAR`.
fn expand_to_refs(s: &str) -> String {
    if let Some(var) = s.strip_prefix('$')
        && is_var(var)
    {
        return format!("{SECRET_PREFIX}{var}");
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("${") {
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        let inner = &rest[start + 2..start + end];
        let var = inner.split(":-").next().unwrap_or("");
        out.push_str(&rest[..start]);
        if is_var(var) {
            out.push_str(SECRET_PREFIX);
            out.push_str(var);
        } else {
            out.push_str(&rest[start..=start + end]);
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

fn is_var(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Secret names referenced in a string, in order.
pub fn refs_in(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    map_refs(s, |name| {
        out.push(name.to_owned());
        String::new()
    });
    out
}

/// Replace every `pons-secret:NAME` in `s` with `f(NAME)`.
fn map_refs(s: &str, mut f: impl FnMut(&str) -> String) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(SECRET_PREFIX) {
        out.push_str(&rest[..i]);
        let after = &rest[i + SECRET_PREFIX.len()..];
        let len = after
            .char_indices()
            .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_'))
            .map(|(i, _)| i)
            .unwrap_or(after.len());
        let name = &after[..len];
        if is_var(name) {
            out.push_str(&f(name));
        } else {
            out.push_str(SECRET_PREFIX);
            out.push_str(name);
        }
        rest = &after[len..];
    }
    out.push_str(rest);
    out
}

fn env_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn secret_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|seg| {
            matches!(
                seg,
                "KEY"
                    | "APIKEY"
                    | "TOKEN"
                    | "SECRET"
                    | "PASSWORD"
                    | "PASSWD"
                    | "PASS"
                    | "PAT"
                    | "CREDENTIAL"
                    | "CREDENTIALS"
                    | "AUTH"
                    | "PRIVATE"
            )
        })
        || upper.ends_with("KEY")
        || upper.ends_with("TOKEN")
        || upper.ends_with("SECRET")
}

fn looks_secret(value: &str) -> bool {
    const PREFIXES: [&str; 8] = [
        "ghp_",
        "gho_",
        "ghs_",
        "github_pat_",
        "sk-",
        "xoxb-",
        "xoxp-",
        "AKIA",
    ];
    if PREFIXES.iter().any(|p| value.starts_with(p)) && value.len() >= 12 {
        return true;
    }
    value.len() >= 20
        && !value.contains(char::is_whitespace)
        && !value.contains("://")
        && !value.starts_with(['/', '.', '~', '-'])
        && value.chars().any(|c| c.is_ascii_digit())
        && value.chars().any(|c| c.is_ascii_alphabetic())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '/' | '='))
}

fn url_has_secret(url: &str) -> bool {
    let after = url.split("://").nth(1).unwrap_or(url);
    let authority = after.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') && refs_in(authority).is_empty() {
        return true;
    }
    url.split_once('?').is_some_and(|(_, q)| {
        q.split('&').any(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            refs_in(v).is_empty() && (secret_key(k) || looks_secret(v))
        })
    })
}

// ---------------------------------------------------------------------------
// Profiles

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProfileView {
    pub name: String,
    pub description: String,
    pub include: Vec<String>,
    /// What it expands to, or the error if it doesn't resolve.
    pub resolved: Vec<String>,
    pub error: Option<String>,
}

fn profile_view(name: &str, p: Profile) -> ProfileView {
    let (resolved, error) = match resolve(&[format!("profile:{name}")], &BTreeSet::new()) {
        Ok(refs) => (refs.iter().map(ToString::to_string).collect(), None),
        Err(e) => (Vec::new(), Some(e)),
    };
    ProfileView {
        name: name.to_owned(),
        description: p.description,
        include: p.include,
        resolved,
        error,
    }
}

fn check_includes(include: &[String]) -> Result<Vec<String>> {
    include
        .iter()
        .map(|i| {
            let r = AssetRef::parse(i.trim())?;
            if !exists(&r) {
                return Err(format!("{r} is not in the library"));
            }
            Ok(r.to_string())
        })
        .collect()
}

pub fn profile_new(
    name: &str,
    include: &[String],
    description: Option<&str>,
    force: bool,
) -> Result<ProfileView> {
    check_name(name)?;
    let r = AssetRef::new(LibKind::Profile, name);
    if exists(&r) && !force {
        return Err(format!("{r} already exists (pass --force to replace it)"));
    }
    let profile = Profile {
        description: description.unwrap_or_default().to_owned(),
        include: check_includes(include)?,
    };
    write_toml(&asset_path(&r), &profile)?;
    let view = profile_view(name, profile);
    if let Some(e) = &view.error {
        let _ = std::fs::remove_file(asset_path(&r));
        return Err(e.clone());
    }
    Ok(view)
}

pub fn profile_edit(
    name: &str,
    add: &[String],
    remove: &[String],
    description: Option<&str>,
) -> Result<ProfileView> {
    let r = AssetRef::new(LibKind::Profile, name);
    let before = read_profile(name).map_err(|_| format!("{r} is not in the library"))?;
    let mut profile = before.clone();
    let remove: Vec<String> = remove
        .iter()
        .map(|x| AssetRef::parse(x.trim()).map(|r| r.to_string()))
        .collect::<Result<_>>()?;
    profile
        .include
        .retain(|i| !remove.contains(&i.trim().to_owned()));
    for i in check_includes(add)? {
        if !profile.include.contains(&i) {
            profile.include.push(i);
        }
    }
    if let Some(d) = description {
        profile.description = d.to_owned();
    }
    write_toml(&asset_path(&r), &profile)?;
    let view = profile_view(name, profile);
    if let Some(e) = &view.error {
        write_toml(&asset_path(&r), &before)?;
        return Err(e.clone());
    }
    Ok(view)
}

pub fn profile_list() -> Vec<ProfileView> {
    list(Some(LibKind::Profile))
        .into_iter()
        .map(|e| match read_profile(&e.name) {
            Ok(p) => profile_view(&e.name, p),
            Err(err) => ProfileView {
                name: e.name,
                description: String::new(),
                include: Vec::new(),
                resolved: Vec::new(),
                error: Some(err),
            },
        })
        .collect()
}

/// Expand references (profiles recursively) into the assets they name, in
/// order, without duplicates, skipping `disabled` ones.
pub fn resolve(refs: &[String], disabled: &BTreeSet<String>) -> Result<Vec<AssetRef>> {
    fn walk(
        r: AssetRef,
        disabled: &BTreeSet<String>,
        stack: &mut Vec<String>,
        out: &mut Vec<AssetRef>,
    ) -> Result<()> {
        let key = r.to_string();
        if disabled.contains(&key) {
            return Ok(());
        }
        if !exists(&r) {
            return Err(format!("{key} is not in the library"));
        }
        if r.kind != LibKind::Profile {
            if !out.contains(&r) {
                out.push(r);
            }
            return Ok(());
        }
        if stack.contains(&key) {
            return Err(format!("profile cycle: {} -> {key}", stack.join(" -> ")));
        }
        stack.push(key);
        for inc in read_profile(&r.name)?.include {
            walk(AssetRef::parse(inc.trim())?, disabled, stack, out)?;
        }
        stack.pop();
        Ok(())
    }
    let mut out = Vec::new();
    for r in refs {
        walk(
            AssetRef::parse(r.trim())?,
            disabled,
            &mut Vec::new(),
            &mut out,
        )?;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Per-repo inheritance

/// `.pons/assets.toml` in a repo.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoAssets {
    /// Library references, e.g. `["profile:rust", "mcp:github"]`.
    #[serde(default)]
    pub inherit: Vec<String>,
    /// Default tools for `apply`: "claude", "codex" (default: both).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Per-asset changes, keyed by `kind:name`.
    #[serde(
        default,
        rename = "override",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub overrides: BTreeMap<String, Override>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Override {
    /// Leave this asset (or every asset of this profile) out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// MCP servers: replace the command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// MCP servers: replace the arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// MCP servers: replace the URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// MCP servers: env entries merged over the library's (`""` removes one).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// MCP servers: headers merged over the library's (`""` removes one).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

fn repo_config_path(root: &Path) -> PathBuf {
    root.join(crate::PONS_DIR).join(REPO_CONFIG)
}

pub fn read_repo_config(root: &Path) -> Result<Option<RepoAssets>> {
    let path = repo_config_path(root);
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text)
            .map(Some)
            .map_err(|e| format!("invalid {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

/// Change a repo's `.pons/assets.toml`: inherit or stop inheriting
/// references, disable or re-enable inherited assets.
pub fn inherit_edit(
    root: &Path,
    add: &[String],
    remove: &[String],
    disable: &[String],
    enable: &[String],
) -> Result<RepoAssets> {
    let mut cfg = read_repo_config(root)?.unwrap_or_default();
    let norm = |v: &[String]| -> Result<Vec<String>> {
        v.iter()
            .map(|x| AssetRef::parse(x.trim()).map(|r| r.to_string()))
            .collect()
    };
    let remove = norm(remove)?;
    cfg.inherit
        .retain(|i| !remove.contains(&i.trim().to_owned()));
    for r in norm(add)? {
        if !exists(&AssetRef::parse(&r)?) {
            return Err(format!("{r} is not in the library"));
        }
        if !cfg.inherit.contains(&r) {
            cfg.inherit.push(r);
        }
    }
    for r in norm(disable)? {
        cfg.overrides.entry(r).or_default().disabled = true;
    }
    for r in norm(enable)? {
        if let Some(o) = cfg.overrides.get_mut(&r) {
            o.disabled = false;
            if *o == Override::default() {
                cfg.overrides.remove(&r);
            }
        }
    }
    write_toml(&repo_config_path(root), &cfg)?;
    Ok(cfg)
}

// ---------------------------------------------------------------------------
// Materializing

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tools {
    pub claude: bool,
    pub codex: bool,
}

impl Tools {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s.trim().to_ascii_lowercase().as_str() {
            "claude" => Self {
                claude: true,
                codex: false,
            },
            "codex" => Self {
                claude: false,
                codex: true,
            },
            "all" | "both" | "" => Self::ALL,
            other => return Err(format!("unknown tool {other:?}: use claude, codex or all")),
        })
    }

    const ALL: Self = Self {
        claude: true,
        codex: true,
    };

    fn from_list(list: &[String]) -> Result<Self> {
        if list.is_empty() {
            return Ok(Self::ALL);
        }
        let mut t = Self {
            claude: false,
            codex: false,
        };
        for s in list {
            let one = Self::parse(s)?;
            t.claude |= one.claude;
            t.codex |= one.codex;
        }
        Ok(t)
    }

    fn names(self) -> Vec<String> {
        let mut v = Vec::new();
        if self.claude {
            v.push("claude".to_owned());
        }
        if self.codex {
            v.push("codex".to_owned());
        }
        v
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Manifest {
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    mcp_claude: Vec<String>,
    #[serde(default)]
    mcp_codex: Vec<String>,
    /// Files Pons wrote (relative path → sha256 of what it wrote).
    #[serde(default)]
    files: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    /// Relative to the repo root.
    pub path: String,
    /// "create", "update" or "delete".
    pub action: String,
    /// Changed lines, `-` old and `+` new.
    pub diff: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApplyOutcome {
    pub repo: String,
    pub tools: Vec<String>,
    pub dry_run: bool,
    /// The assets the repo's inheritance resolves to.
    pub assets: Vec<String>,
    /// Files written (or that would be, with dry_run). Empty: nothing to do.
    pub changes: Vec<FileChange>,
    /// Things left alone because the user has their own version (`--force` replaces).
    pub conflicts: Vec<String>,
    pub warnings: Vec<String>,
    /// Secret names the materialized MCP servers expect in their environment.
    pub secret_refs: Vec<String>,
    /// Of those, the ones the secrets broker has no secret for in this repo
    /// (store them with `pons secret set NAME`).
    pub missing_secrets: Vec<String>,
}

struct Plan {
    tools: Tools,
    assets: Vec<String>,
    /// Relative path → new content (None: delete), with the executable bit.
    writes: BTreeMap<String, Option<(Vec<u8>, bool)>>,
    manifest: Manifest,
    conflicts: Vec<String>,
    warnings: Vec<String>,
    secret_refs: BTreeSet<String>,
}

fn read_manifest(root: &Path) -> Manifest {
    std::fs::read_to_string(root.join(crate::PONS_DIR).join(MANIFEST))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn mcp_with_override(name: &str, ov: Option<&Override>) -> Result<McpDef> {
    let mut def = read_mcp(name)?;
    if let Some(o) = ov {
        if let Some(c) = &o.command {
            def.command = Some(c.clone());
        }
        if let Some(a) = &o.args {
            def.args = a.clone();
        }
        if let Some(u) = &o.url {
            def.url = Some(u.clone());
        }
        for (k, v) in &o.env {
            if v.is_empty() {
                def.env.remove(k);
            } else {
                def.env.insert(k.clone(), v.clone());
            }
        }
        for (k, v) in &o.headers {
            if v.is_empty() {
                def.headers.remove(k);
            } else {
                def.headers.insert(k.clone(), v.clone());
            }
        }
    }
    Ok(def)
}

/// Claude Code's `.mcp.json` form: references become `${NAME}`, which
/// Claude Code expands from its environment.
pub fn render_claude(def: &McpDef) -> serde_json::Value {
    let sub = |s: &str| map_refs(s, |n| format!("${{{n}}}"));
    let map = |m: &BTreeMap<String, String>| {
        serde_json::Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(sub(v))))
                .collect(),
        )
    };
    let mut o = serde_json::Map::new();
    if let Some(url) = &def.url {
        o.insert(
            "type".into(),
            def.transport
                .clone()
                .unwrap_or_else(|| "http".into())
                .into(),
        );
        o.insert("url".into(), sub(url).into());
        if !def.headers.is_empty() {
            o.insert("headers".into(), map(&def.headers));
        }
    } else {
        o.insert(
            "command".into(),
            sub(def.command.as_deref().unwrap_or_default()).into(),
        );
        if !def.args.is_empty() {
            o.insert(
                "args".into(),
                def.args.iter().map(|a| sub(a)).collect::<Vec<_>>().into(),
            );
        }
    }
    if !def.env.is_empty() {
        o.insert("env".into(), map(&def.env));
    }
    serde_json::Value::Object(o)
}

/// Codex's `[mcp_servers.<name>]` form. Codex doesn't expand variables, so
/// a reference must be a whole env value named like its key (`env_vars`),
/// a whole header (`env_http_headers`) or a bearer token
/// (`bearer_token_env_var`); anything else can't be expressed.
pub fn render_codex(def: &McpDef) -> std::result::Result<toml::Table, String> {
    let whole = |s: &str| -> Option<String> {
        s.strip_prefix(SECRET_PREFIX)
            .filter(|n| is_var(n))
            .map(str::to_owned)
    };
    let mut t = toml::Table::new();
    if let Some(url) = &def.url {
        if def.transport.as_deref() == Some("sse") {
            return Err("Codex doesn't support SSE servers".into());
        }
        if !refs_in(url).is_empty() {
            return Err("its URL references a secret".into());
        }
        t.insert("url".into(), url.clone().into());
        let mut plain = toml::Table::new();
        let mut from_env = toml::Table::new();
        for (h, v) in &def.headers {
            if refs_in(v).is_empty() {
                plain.insert(h.clone(), v.clone().into());
            } else if let Some(var) = whole(v) {
                from_env.insert(h.clone(), var.into());
            } else if let Some(var) = h
                .eq_ignore_ascii_case("authorization")
                .then(|| v.strip_prefix("Bearer ").and_then(whole))
                .flatten()
            {
                t.insert("bearer_token_env_var".into(), var.into());
            } else {
                return Err(format!("header {h} embeds a secret reference"));
            }
        }
        if !plain.is_empty() {
            t.insert("http_headers".into(), plain.into());
        }
        if !from_env.is_empty() {
            t.insert("env_http_headers".into(), from_env.into());
        }
    } else {
        let cmd = def.command.clone().unwrap_or_default();
        if !refs_in(&cmd).is_empty() || def.args.iter().any(|a| !refs_in(a).is_empty()) {
            return Err("its command or arguments reference a secret".into());
        }
        t.insert("command".into(), cmd.into());
        if !def.args.is_empty() {
            t.insert(
                "args".into(),
                toml::Value::Array(def.args.iter().map(|a| a.clone().into()).collect()),
            );
        }
    }
    let mut env = toml::Table::new();
    let mut env_vars = Vec::new();
    for (k, v) in &def.env {
        if refs_in(v).is_empty() {
            env.insert(k.clone(), v.clone().into());
        } else if whole(v).as_deref() == Some(k.as_str()) {
            env_vars.push(toml::Value::String(k.clone()));
        } else {
            return Err(format!(
                "env {k} references a secret under another name (Codex can only forward {k} as is)"
            ));
        }
    }
    if !env.is_empty() {
        t.insert("env".into(), env.into());
    }
    if !env_vars.is_empty() {
        t.insert("env_vars".into(), toml::Value::Array(env_vars));
    }
    Ok(t)
}

fn plan(root: &Path, tools: Option<Tools>, force: bool, extra: &[String]) -> Result<Plan> {
    let mut cfg = read_repo_config(root)?.unwrap_or_default();
    for r in extra {
        let r = AssetRef::parse(r.trim())?.to_string();
        if !cfg.inherit.contains(&r) {
            cfg.inherit.push(r);
        }
    }
    let old = read_manifest(root);
    let tools = match tools {
        Some(t) => t,
        None if !cfg.tools.is_empty() => Tools::from_list(&cfg.tools)?,
        None => Tools::from_list(&old.tools)?,
    };
    let disabled: BTreeSet<String> = cfg
        .overrides
        .iter()
        .filter(|(_, o)| o.disabled)
        .filter_map(|(k, _)| AssetRef::parse(k).ok().map(|r| r.to_string()))
        .collect();
    let refs = resolve(&cfg.inherit, &disabled)?;
    let override_for = |r: &AssetRef| {
        cfg.overrides
            .iter()
            .find(|(k, _)| AssetRef::parse(k).ok().as_ref() == Some(r))
            .map(|(_, o)| o)
    };

    let mut p = Plan {
        tools,
        assets: refs.iter().map(ToString::to_string).collect(),
        writes: BTreeMap::new(),
        manifest: Manifest {
            tools: tools.names(),
            ..old.clone()
        },
        conflicts: Vec::new(),
        warnings: Vec::new(),
        secret_refs: BTreeSet::new(),
    };

    let mut servers = Vec::new();
    for r in refs.iter().filter(|r| r.kind == LibKind::Mcp) {
        let def = mcp_with_override(&r.name, override_for(r))?;
        servers.push((r.name.clone(), def));
    }

    if tools.claude {
        plan_claude_mcp(root, &old, &servers, force, &mut p)?;
    }
    if tools.codex {
        plan_codex_mcp(root, &servers, &mut p)?;
    }

    // Skills and agents: plain files.
    let mut desired: BTreeMap<String, (Vec<u8>, bool)> = BTreeMap::new();
    for r in &refs {
        match r.kind {
            LibKind::Skill => {
                let src = asset_path(r);
                let files = tree_files(&src)?;
                let mut dests = Vec::new();
                if tools.claude {
                    dests.push(".claude/skills");
                }
                if tools.codex {
                    dests.push(".agents/skills");
                }
                for (rel, data) in files_with_modes(&src, &files) {
                    for d in &dests {
                        desired.insert(format!("{d}/{}/{rel}", r.name), data.clone());
                    }
                }
            }
            LibKind::Agent if tools.claude => {
                let bytes = std::fs::read(asset_path(r)).map_err(|e| e.to_string())?;
                desired.insert(format!(".claude/agents/{}.md", r.name), (bytes, false));
            }
            _ => {}
        }
    }
    let managed_here = |path: &str| {
        (tools.claude && path.starts_with(".claude/"))
            || (tools.codex && path.starts_with(".agents/"))
    };
    p.manifest.files.retain(|path, _| !managed_here(path));
    for (path, (bytes, exec)) in desired {
        let current = std::fs::read(root.join(&path)).ok();
        if current.as_deref() == Some(bytes.as_slice()) {
            p.manifest.files.insert(path, sha(&bytes));
            continue;
        }
        if current.is_some() && !old.files.contains_key(&path) && !force {
            p.conflicts.push(format!(
                "{path}: your own file differs from the library's (left alone; --force replaces it)"
            ));
            continue;
        }
        p.manifest.files.insert(path.clone(), sha(&bytes));
        p.writes.insert(path, Some((bytes, exec)));
    }
    for (path, hash) in &old.files {
        if !managed_here(path) || p.manifest.files.contains_key(path) || p.writes.contains_key(path)
        {
            continue;
        }
        match std::fs::read(root.join(path)) {
            Ok(cur) if sha(&cur) == *hash => {
                p.writes.insert(path.clone(), None);
            }
            Ok(_) => p.warnings.push(format!(
                "{path} is no longer inherited but was edited, so it was kept"
            )),
            Err(_) => {}
        }
    }

    // Rules: a marked block in AGENTS.md (and CLAUDE.md for Claude Code when
    // it doesn't already point at AGENTS.md).
    let mut rules = Vec::new();
    for r in refs.iter().filter(|r| r.kind == LibKind::Rule) {
        rules.push(read_text(&asset_path(r))?.trim().to_owned());
    }
    let block = (!rules.is_empty()).then(|| {
        format!(
            "{RULES_BEGIN}\n{RULES_NOTE}\n\n{}\n\n{RULES_END}\n",
            rules.join("\n\n")
        )
    });
    plan_block(root, "AGENTS.md", block.as_deref(), &mut p);
    if tools.claude {
        let claude_md = root.join("CLAUDE.md");
        match std::fs::read_to_string(&claude_md) {
            Ok(text) => {
                let has_block = text.contains(RULES_BEGIN);
                let points = strip_block(&text, RULES_BEGIN, RULES_END).contains("AGENTS.md");
                if has_block || !points {
                    let b = if points { None } else { block.as_deref() };
                    plan_block(root, "CLAUDE.md", b, &mut p);
                }
            }
            Err(_) if block.is_some() => {
                // Claude Code reads CLAUDE.md, not AGENTS.md: import it.
                p.writes
                    .insert("CLAUDE.md".into(), Some((b"@AGENTS.md\n".to_vec(), false)));
            }
            Err(_) => {}
        }
    }
    Ok(p)
}

fn plan_claude_mcp(
    root: &Path,
    old: &Manifest,
    servers: &[(String, McpDef)],
    force: bool,
    p: &mut Plan,
) -> Result<()> {
    let path = root.join(".mcp.json");
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => Some(
            serde_json::from_str::<serde_json::Value>(&text)
                .map_err(|e| format!("can't merge into {}: {e}", path.display()))?,
        ),
        Err(_) => None,
    };
    let mut doc = existing
        .clone()
        .unwrap_or_else(|| serde_json::json!({ "mcpServers": {} }));
    let obj = doc
        .as_object_mut()
        .ok_or_else(|| format!("{} is not a JSON object", path.display()))?;
    let ms = obj
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("mcpServers in {} is not an object", path.display()))?;
    let names: Vec<&String> = servers.iter().map(|(n, _)| n).collect();
    for stale in &old.mcp_claude {
        if !names.contains(&stale) {
            ms.remove(stale);
        }
    }
    p.manifest.mcp_claude.clear();
    for (name, def) in servers {
        let v = render_claude(def);
        if let Some(cur) = ms.get(name)
            && *cur != v
            && !old.mcp_claude.contains(name)
            && !force
        {
            p.conflicts.push(format!(
                ".mcp.json: your own MCP server {name:?} differs from the library's (left alone; --force replaces it)"
            ));
            continue;
        }
        p.secret_refs.extend(def.secret_refs());
        ms.insert(name.clone(), v);
        p.manifest.mcp_claude.push(name.clone());
    }
    let changed = match &existing {
        Some(e) => *e != doc,
        None => !servers.is_empty(),
    };
    if changed {
        let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())? + "\n";
        p.writes
            .insert(".mcp.json".into(), Some((text.into_bytes(), false)));
    }
    Ok(())
}

fn plan_codex_mcp(root: &Path, servers: &[(String, McpDef)], p: &mut Plan) -> Result<()> {
    let rel = ".codex/config.toml";
    let path = root.join(rel);
    let existing = std::fs::read_to_string(&path).ok();
    let user = strip_block(existing.as_deref().unwrap_or(""), CODEX_BEGIN, CODEX_END);
    let user_table: toml::Table = user
        .parse()
        .map_err(|e| format!("can't merge into {}: {e}", path.display()))?;
    let user_servers = user_table.get("mcp_servers").and_then(|s| s.as_table());
    let mut tables = toml::Table::new();
    p.manifest.mcp_codex.clear();
    for (name, def) in servers {
        if user_servers.is_some_and(|s| s.contains_key(name)) {
            p.conflicts.push(format!(
                "{rel}: your own MCP server {name:?} is defined there (left alone; remove it to use the library's)"
            ));
            continue;
        }
        match render_codex(def) {
            Ok(t) => {
                p.secret_refs.extend(def.secret_refs());
                tables.insert(name.clone(), t.into());
                p.manifest.mcp_codex.push(name.clone());
            }
            Err(why) => p
                .warnings
                .push(format!("MCP server {name:?} skipped for Codex: {why}")),
        }
    }
    let new = if tables.is_empty() {
        if existing.as_deref().is_some_and(|e| e.contains(CODEX_BEGIN)) {
            Some(tidy(&user))
        } else {
            None
        }
    } else {
        let mut doc = toml::Table::new();
        doc.insert("mcp_servers".into(), tables.into());
        let body = toml::to_string(&doc).map_err(|e| e.to_string())?;
        let head = tidy(&user);
        Some(format!(
            "{head}{}{CODEX_BEGIN}\n# Managed by `pons assets apply`; edit the Pons library instead. Keep this block last.\n{}{CODEX_END}\n",
            if head.is_empty() { "" } else { "\n" },
            body.trim_start()
        ))
    };
    if let Some(new) = new
        && Some(new.as_str()) != existing.as_deref()
    {
        if new.trim().is_empty() && existing.is_some() && user.trim().is_empty() {
            p.writes.insert(rel.into(), None);
        } else {
            p.writes.insert(rel.into(), Some((new.into_bytes(), false)));
        }
    }
    Ok(())
}

/// Trailing whitespace trimmed, one final newline (empty stays empty).
fn tidy(s: &str) -> String {
    let t = s.trim_end();
    if t.is_empty() {
        String::new()
    } else {
        format!("{t}\n")
    }
}

/// Put `block` (or nothing) between the rules markers of a file, leaving
/// everything outside them alone.
fn plan_block(root: &Path, rel: &str, block: Option<&str>, p: &mut Plan) {
    let existing = std::fs::read_to_string(root.join(rel)).ok();
    let new = replace_block(existing.as_deref(), block);
    if new.as_deref() != existing.as_deref()
        && let Some(new) = new
    {
        p.writes.insert(rel.into(), Some((new.into_bytes(), false)));
    }
}

fn replace_block(existing: Option<&str>, block: Option<&str>) -> Option<String> {
    let Some(text) = existing else {
        return block.map(str::to_owned);
    };
    if let (Some(b), Some(e)) = (text.find(RULES_BEGIN), text.find(RULES_END))
        && b < e
    {
        let mut end = e + RULES_END.len();
        if text[end..].starts_with('\n') {
            end += 1;
        }
        let before = &text[..b];
        let after = &text[end..];
        return Some(match block {
            Some(bl) => format!("{before}{bl}{after}"),
            None => {
                let before = before.trim_end_matches('\n');
                let joined = if after.is_empty() {
                    format!("{before}\n")
                } else if before.is_empty() {
                    after.to_owned()
                } else {
                    format!("{before}\n\n{}", after.trim_start_matches('\n'))
                };
                if joined.trim().is_empty() {
                    String::new()
                } else {
                    joined
                }
            }
        });
    }
    match block {
        Some(bl) => {
            let head = text.trim_end();
            Some(if head.is_empty() {
                bl.to_owned()
            } else {
                format!("{head}\n\n{bl}")
            })
        }
        None => Some(text.to_owned()),
    }
}

/// Text with the marked block (markers included) removed.
fn strip_block(text: &str, begin: &str, end: &str) -> String {
    match (text.find(begin), text.find(end)) {
        (Some(b), Some(e)) if b < e => {
            let mut stop = e + end.len();
            if text[stop..].starts_with('\n') {
                stop += 1;
            }
            format!("{}{}", &text[..b], &text[stop..])
        }
        _ => text.to_owned(),
    }
}

fn changes_of(root: &Path, p: &Plan) -> Vec<FileChange> {
    p.writes
        .iter()
        .map(|(path, new)| {
            let old = std::fs::read(root.join(path)).ok();
            let action = match (&old, new) {
                (None, _) => "create",
                (Some(_), None) => "delete",
                (Some(_), Some(_)) => "update",
            };
            let empty = Vec::new();
            FileChange {
                path: path.clone(),
                action: action.to_owned(),
                diff: line_diff(
                    old.as_ref().unwrap_or(&empty),
                    new.as_ref().map(|(b, _)| b).unwrap_or(&empty),
                ),
            }
        })
        .collect()
}

/// Materialize a repo's inheritance into the files Claude Code and Codex
/// read. `tools` defaults to the repo's `tools`, else what the last apply
/// used, else both. `extra` are references inherited on top of
/// `.pons/assets.toml` (for previews). Idempotent: a second run changes
/// nothing.
pub fn apply(
    root: &Path,
    tools: Option<Tools>,
    dry_run: bool,
    force: bool,
    extra: &[String],
) -> Result<ApplyOutcome> {
    let p = plan(root, tools, force, extra)?;
    let changes = changes_of(root, &p);
    if !dry_run {
        for (path, new) in &p.writes {
            let full = root.join(path);
            match new {
                Some((bytes, exec)) => {
                    write_file(&full, bytes)?;
                    set_exec(&full, *exec);
                }
                None => {
                    let _ = std::fs::remove_file(&full);
                    // Remove directories it leaves empty, up to the repo root.
                    let mut dir = full.parent();
                    while let Some(d) = dir {
                        if d == root || std::fs::remove_dir(d).is_err() {
                            break;
                        }
                        dir = d.parent();
                    }
                }
            }
        }
        let text = serde_json::to_string_pretty(&p.manifest).map_err(|e| e.to_string())?;
        write_file(&root.join(crate::PONS_DIR).join(MANIFEST), text.as_bytes())?;
    }
    // Only the broker's metadata is read; the keychain is never touched.
    let stored = crate::broker::list().unwrap_or_default();
    let missing_secrets = p
        .secret_refs
        .iter()
        .filter(|n| {
            !stored
                .iter()
                .any(|m| &m.name == *n && m.in_scope(Some(root)))
        })
        .cloned()
        .collect();
    Ok(ApplyOutcome {
        missing_secrets,
        repo: root.to_string_lossy().into_owned(),
        tools: p.tools.names(),
        dry_run,
        assets: p.assets,
        changes,
        conflicts: p.conflicts,
        warnings: p.warnings,
        secret_refs: p.secret_refs.into_iter().collect(),
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DriftReport {
    pub repo: String,
    /// Its materialized files differ from what its inheritance says.
    pub drifted: bool,
    /// What `pons assets apply` would change.
    pub changes: Vec<FileChange>,
    pub conflicts: Vec<String>,
    /// Set when the inheritance doesn't resolve (e.g. an asset left the library).
    pub error: Option<String>,
}

/// Check every repo that inherits assets (has `.pons/assets.toml` or was
/// applied before) against its inheritance, without writing anything.
pub fn drift(repos: &[PathBuf]) -> Vec<DriftReport> {
    repos
        .iter()
        .filter(|r| {
            repo_config_path(r).is_file() || r.join(crate::PONS_DIR).join(MANIFEST).is_file()
        })
        .map(|root| {
            let repo = root.to_string_lossy().into_owned();
            match plan(root, None, false, &[]) {
                Ok(p) => {
                    let changes = changes_of(root, &p);
                    DriftReport {
                        repo,
                        drifted: !changes.is_empty() || !p.conflicts.is_empty(),
                        changes,
                        conflicts: p.conflicts,
                        error: None,
                    }
                }
                Err(e) => DriftReport {
                    repo,
                    drifted: true,
                    changes: Vec::new(),
                    conflicts: Vec::new(),
                    error: Some(e),
                },
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Comparing found assets with the library (for `pons assets`)

/// "same", "differs" or "missing" for MCP servers, skills and agents found
/// by the inventory; None for kinds the library doesn't hold.
pub fn library_status(asset: &crate::assets::Asset) -> Option<String> {
    use crate::assets::AssetKind;
    let kind = match asset.kind {
        AssetKind::McpServer => LibKind::Mcp,
        AssetKind::Skill => LibKind::Skill,
        AssetKind::Agent => LibKind::Agent,
        _ => return None,
    };
    let r = AssetRef::new(kind, &asset.name);
    if check_name(&asset.name).is_err() || !exists(&r) {
        return Some("missing".into());
    }
    let source = Path::new(&asset.source);
    let same = match kind {
        LibKind::Mcp => found_mcp(asset)
            .zip(read_mcp(&asset.name).ok())
            .map(|(found, lib)| {
                let mut notes = Vec::new();
                let found = secretize(&asset.name, found.clone(), &mut notes).unwrap_or(found);
                found.same_server(&lib)
            }),
        LibKind::Skill => source.parent().map(|dir| {
            let a = tree_files(dir).ok();
            let b = tree_files(&asset_path(&r)).ok();
            a.is_some() && a == b
        }),
        _ => Some(std::fs::read(source).ok() == std::fs::read(asset_path(&r)).ok()),
    };
    Some(
        if same == Some(true) {
            "same"
        } else {
            "differs"
        }
        .into(),
    )
}

fn found_mcp(asset: &crate::assets::Asset) -> Option<McpDef> {
    let text = std::fs::read_to_string(&asset.source).ok()?;
    if asset.source.ends_with(".toml") {
        let t: toml::Table = text.parse().ok()?;
        return Some(from_codex(t.get("mcp_servers")?.get(&asset.name)?));
    }
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let spec = if asset.scope != "user" && asset.source.ends_with(".claude.json") {
        json.get("projects")?
            .get(&asset.scope)?
            .get("mcpServers")?
            .get(&asset.name)?
    } else {
        json.get("mcpServers")?.get(&asset.name)?
    };
    Some(from_claude(spec))
}

// ---------------------------------------------------------------------------
// Small helpers

fn read_text(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Every regular file under `dir` (relative path → content), skipping
/// symlinks and `.DS_Store`.
fn tree_files(dir: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) -> Result<()> {
        let entries =
            std::fs::read_dir(dir).map_err(|e| format!("reading {}: {e}", dir.display()))?;
        for e in entries.flatten() {
            let path = e.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                walk(base, &path, out)?;
            } else if meta.is_file() && e.file_name() != ".DS_Store" {
                let rel = path
                    .strip_prefix(base)
                    .unwrap_or(&path)
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                let bytes =
                    std::fs::read(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
                out.insert(rel, bytes);
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out)?;
    Ok(out)
}

fn files_with_modes(
    base: &Path,
    files: &BTreeMap<String, Vec<u8>>,
) -> Vec<(String, (Vec<u8>, bool))> {
    files
        .iter()
        .map(|(rel, bytes)| (rel.clone(), (bytes.clone(), is_exec(&base.join(rel)))))
        .collect()
}

#[cfg(unix)]
fn is_exec(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_exec(_: &Path) -> bool {
    false
}

#[cfg(unix)]
fn set_exec(path: &Path, exec: bool) {
    use std::os::unix::fs::PermissionsExt;
    if exec {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
    }
}

#[cfg(not(unix))]
fn set_exec(_: &Path, _: bool) {}

/// A markdown section: the heading line matching `heading` (case-insensitive,
/// without `#`s) through the line before the next heading of the same or a
/// higher level.
fn section(text: &str, heading: &str) -> Option<String> {
    let want = heading.trim().trim_start_matches('#').trim().to_lowercase();
    let level = |l: &str| {
        let n = l.chars().take_while(|c| *c == '#').count();
        (n > 0 && l[n..].starts_with(' ')).then_some(n)
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().position(|l| {
        level(l).is_some() && l.trim_start_matches('#').trim().to_lowercase() == want
    })?;
    let lvl = level(lines[start])?;
    let end = lines[start + 1..]
        .iter()
        .position(|l| level(l).is_some_and(|n| n <= lvl))
        .map(|i| start + 1 + i)
        .unwrap_or(lines.len());
    Some(lines[start..end].join("\n").trim().to_owned())
}

fn front_matter(file: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if let Some(value) = line.strip_prefix(key).and_then(|r| r.strip_prefix(':')) {
            return Some(value.trim().trim_matches('"').trim_matches('\'').to_owned());
        }
    }
    None
}

/// Changed lines between two texts (`-` old, `+` new), via an LCS on lines.
fn line_diff(old: &[u8], new: &[u8]) -> String {
    let (Ok(old), Ok(new)) = (std::str::from_utf8(old), std::str::from_utf8(new)) else {
        return "(binary file)".to_owned();
    };
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let mut out = String::new();
    if a.len() * b.len() > 4_000_000 {
        for l in &a {
            out.push_str(&format!("-{l}\n"));
        }
        for l in &b {
            out.push_str(&format!("+{l}\n"));
        }
        return out;
    }
    let (n, m) = (a.len(), b.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[i][j + 1] >= lcs[i + 1][j]) {
            out.push_str(&format!("+{}\n", b[j]));
            j += 1;
        } else {
            out.push_str(&format!("-{}\n", a[i]));
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_reference_form_as_the_broker() {
        assert_eq!(
            crate::broker::env_reference("X"),
            format!("{SECRET_PREFIX}X")
        );
    }

    #[test]
    fn refs_and_expansion() {
        assert_eq!(expand_to_refs("${GH_TOKEN}"), "pons-secret:GH_TOKEN");
        assert_eq!(expand_to_refs("$GH_TOKEN"), "pons-secret:GH_TOKEN");
        assert_eq!(
            expand_to_refs("Bearer ${API_KEY:-x}"),
            "Bearer pons-secret:API_KEY"
        );
        assert_eq!(refs_in("a pons-secret:X_1 b pons-secret:Y"), ["X_1", "Y"]);
        assert_eq!(
            map_refs("Bearer pons-secret:T!", |n| format!("${{{n}}}")),
            "Bearer ${T}!"
        );
        assert!(secret_key("GITHUB_TOKEN") && secret_key("OPENAI_API_KEY"));
        assert!(!secret_key("PATH") && !secret_key("LOG_LEVEL"));
        assert!(looks_secret("ghp_abcdefghijklmnop1234"));
        assert!(!looks_secret("--stdio") && !looks_secret("/usr/local/bin/server"));
    }

    #[test]
    fn rule_blocks_keep_user_text() {
        let block = format!("{RULES_BEGIN}\nnew\n{RULES_END}\n");
        let text = "# Mine\n\nkeep me\n";
        let with = replace_block(Some(text), Some(&block)).unwrap();
        assert!(with.starts_with("# Mine\n\nkeep me\n\n<!-- pons"));
        let again = replace_block(Some(&with), Some(&block)).unwrap();
        assert_eq!(with, again);
        let without = replace_block(Some(&with), None).unwrap();
        assert_eq!(without, text);
    }

    #[test]
    fn sections() {
        let md = "# Top\nintro\n## Rules\n- a\n### Sub\n- b\n## Other\nx\n";
        assert_eq!(section(md, "rules").unwrap(), "## Rules\n- a\n### Sub\n- b");
        assert!(section(md, "nope").is_none());
    }

    #[test]
    fn codex_render() {
        let def = McpDef {
            command: Some("npx".into()),
            args: vec!["-y".into(), "server".into()],
            env: BTreeMap::from([
                ("GITHUB_TOKEN".into(), "pons-secret:GITHUB_TOKEN".into()),
                ("MODE".into(), "ro".into()),
            ]),
            ..Default::default()
        };
        let t = render_codex(&def).unwrap();
        let text = toml::to_string(&t).unwrap();
        assert!(text.contains("env_vars = [\"GITHUB_TOKEN\"]"), "{text}");
        assert!(!text.contains("pons-secret"), "{text}");
        let bad = McpDef {
            env: BTreeMap::from([("TOKEN".into(), "pons-secret:OTHER".into())]),
            ..def
        };
        assert!(render_codex(&bad).is_err());
    }
}
