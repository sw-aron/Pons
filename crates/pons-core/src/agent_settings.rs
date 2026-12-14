//! Agent settings: which subscriptions (Claude Code via claude.ai, Codex via
//! ChatGPT) Pons may start agents on, which roles each may serve, their
//! models, defaults and limits (#90).
//!
//! The settings describe what's **available**; whoever starts an agent (the
//! main chat, a coordinator, a person) picks the subscription, model and
//! effort for each job. When a start leaves something out, [`resolve`] fills
//! it in from the defaults and, without a subscription, balances across the
//! allowed ones (the least busy, avoiding one that recently hit a usage
//! limit).
//!
//! Stored in `~/.pons/agents.toml` (or `$PONS_HOME/agents.toml`), with an
//! optional per-repo override in `<repo>/.pons/agents.toml`: each file is
//! merged over the built-in defaults, table by table, so a file only needs
//! the keys it changes.
//!
//! ```toml
//! soft_cap = 8            # warn (or slow down) above 8 running agents; 0 = off
//! soft_cap_mode = "warn"  # or "slow"
//! max_attempts = 2        # attempts per problem in a task tree (attempt B on failure)
//! approval_mode = "auto"  # ask, auto or full (#144); global file only
//! sandbox = false         # agents run in a sandbox (macOS); global file only
//!
//! [orchestrator]          # the main chat
//! subscription = "claude"
//! model = "opus"
//! effort = "high"
//!
//! [subscriptions.codex]
//! enabled = true
//! roles = ["coordinator", "worker"]
//! models = ["gpt-6-astra", "gpt-6-sol", "gpt-6-luna"]
//! default_model = "gpt-6-sol"
//! default_effort = "medium"
//! max_concurrent = 4
//!
//! [presets.quick]         # optional named shortcuts
//! subscription = "claude"
//! model = "haiku"
//! effort = "low"
//! ```

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::registry::pons_home;

/// The subscriptions Pons knows how to start agents on, in preference order.
pub const SUBSCRIPTIONS: [&str; 2] = ["claude", "codex"];
/// The roles an agent can play.
pub const ROLES: [&str; 3] = ["orchestrator", "coordinator", "worker"];
/// Effort levels. Claude Code takes them as `--effort`; Codex as
/// `-c model_reasoning_effort=...`. Both accept all five (Dec 2026).
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// Soft cap behaviours.
pub const SOFT_CAP_MODES: [&str; 2] = ["warn", "slow"];

/// How much the main chat and lane agents may do without asking the owner
/// (#144). Pons's own approvals (landing protected paths, waiving what look
/// like secrets) ask in every mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// Anything the rules don't allow asks the owner (Claude Code's
    /// `default` permission mode).
    Ask,
    /// Claude Code's `auto` permission mode: its classifier lets safe actions
    /// run and sends risky ones to the owner as approval cards.
    #[default]
    Auto,
    /// Everything runs without asking (`bypassPermissions`); deny rules and
    /// Pons's own approvals still apply. Never the default.
    Full,
}

/// The approval modes, as written in settings and on the command line.
pub const APPROVAL_MODES: [&str; 3] = ["ask", "auto", "full"];

impl ApprovalMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalMode::Ask => "ask",
            ApprovalMode::Auto => "auto",
            ApprovalMode::Full => "full",
        }
    }

    /// Claude Code's `--permission-mode` for it.
    pub fn claude_permission_mode(self) -> &'static str {
        match self {
            ApprovalMode::Ask => "default",
            ApprovalMode::Auto => "auto",
            ApprovalMode::Full => "bypassPermissions",
        }
    }
}

impl std::fmt::Display for ApprovalMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ApprovalMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ask" => Ok(ApprovalMode::Ask),
            "auto" => Ok(ApprovalMode::Auto),
            "full" | "full_access" | "full-access" => Ok(ApprovalMode::Full),
            other => Err(format!(
                "unknown approval mode {other:?} (use {})",
                APPROVAL_MODES.join(", ")
            )),
        }
    }
}

/// Progress is computed locally, never by asking a model. Global, owner-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProgressSettings {
    pub show_after_secs: u32,
    pub refresh_secs: u32,
    pub stalled_after_secs: u32,
    pub notify: ProgressNotify,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressNotify {
    #[default]
    Stalled,
    Changes,
    Off,
}

impl Default for ProgressSettings {
    fn default() -> Self {
        Self {
            show_after_secs: 120,
            refresh_secs: 30,
            stalled_after_secs: 600,
            notify: ProgressNotify::Stalled,
        }
    }
}

impl ProgressSettings {
    pub fn validate(&self) -> Result<(), String> {
        if self.refresh_secs == 0 || self.refresh_secs > 3600 {
            return Err("progress.refresh_secs must be between 1 and 3600".into());
        }
        if self.stalled_after_secs < self.refresh_secs || self.stalled_after_secs == 0 {
            return Err(
                "progress.stalled_after_secs must be at least progress.refresh_secs".into(),
            );
        }
        if self.show_after_secs > self.stalled_after_secs {
            return Err(
                "progress.show_after_secs must not exceed progress.stalled_after_secs".into(),
            );
        }
        Ok(())
    }
}

/// Everything in `agents.toml`, after merging over the defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentSettings {
    #[serde(default)]
    pub progress: ProgressSettings,
    /// Running agents (across Pons) above which starts warn or slow down;
    /// 0 is off. Never refuses a start.
    #[serde(default)]
    pub soft_cap: u32,
    /// "warn" (the start succeeds with a warning) or "slow" (it waits a
    /// little first, longer the further over the cap).
    #[serde(default = "warn")]
    pub soft_cap_mode: String,
    /// Attempts per problem in a task tree (attempt B, C, ... on failure)
    /// unless the task sets its own; at least 1.
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    /// The default approval mode for the main chat and lane agents (#144);
    /// a chat may choose its own. Read from the global file only: a repo's
    /// `.pons/agents.toml` can't loosen it.
    #[serde(default)]
    pub approval_mode: ApprovalMode,
    /// Whether the runs Pons starts for agents (chats, lane agents, checks,
    /// previews) run in a sandbox (macOS only). Off by default. Read from the
    /// global file only, and only the owner changes it.
    #[serde(default)]
    pub sandbox: bool,
    /// The main chat's subscription, model and effort.
    #[serde(default)]
    pub orchestrator: OrchestratorDefault,
    #[serde(default)]
    pub subscriptions: BTreeMap<String, Subscription>,
    /// Optional named choices (name → subscription, model, effort).
    #[serde(default)]
    pub presets: BTreeMap<String, Preset>,
}

fn warn() -> String {
    "warn".to_owned()
}

/// Attempts per problem by default (#82): the first try and attempt B.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 2;

fn default_max_attempts() -> u32 {
    DEFAULT_MAX_ATTEMPTS
}

/// The main chat's defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchestratorDefault {
    pub subscription: String,
    /// None: the CLI's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl Default for OrchestratorDefault {
    fn default() -> Self {
        Self {
            subscription: "claude".to_owned(),
            model: None,
            effort: None,
        }
    }
}

/// One subscription's settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subscription {
    pub enabled: bool,
    /// Which roles it may serve (orchestrator, coordinator, worker).
    pub roles: Vec<String>,
    /// Models agents may use on it; empty means any.
    pub models: Vec<String>,
    /// None: the CLI's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    /// At most this many running at once before balancing prefers another
    /// subscription (and starts warn); 0 is no limit.
    #[serde(default)]
    pub max_concurrent: u32,
}

/// A named choice of subscription, model and effort.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Preset {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// What it's for, shown to the orchestrator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// The built-in models for a subscription: Claude Code's aliases (always the
/// latest of each family), and Codex's listed GPT models.
pub fn default_models(subscription: &str) -> Vec<String> {
    let models: &[&str] = match subscription {
        "claude" => &["opus", "sonnet", "haiku"],
        "codex" => &["gpt-6-astra", "gpt-6-sol", "gpt-6-luna"],
        _ => &[],
    };
    models.iter().map(|m| (*m).to_owned()).collect()
}

impl Default for AgentSettings {
    fn default() -> Self {
        let subscriptions = SUBSCRIPTIONS
            .iter()
            .map(|s| {
                let roles: &[&str] = &ROLES;
                (
                    (*s).to_owned(),
                    Subscription {
                        enabled: true,
                        roles: roles.iter().map(|r| (*r).to_owned()).collect(),
                        models: default_models(s),
                        default_model: None,
                        default_effort: None,
                        max_concurrent: 0,
                    },
                )
            })
            .collect();
        Self {
            soft_cap: 0,
            soft_cap_mode: warn(),
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            approval_mode: ApprovalMode::default(),
            sandbox: false,
            progress: ProgressSettings::default(),
            orchestrator: OrchestratorDefault::default(),
            subscriptions,
            presets: BTreeMap::new(),
        }
    }
}

fn one_of(what: &str, value: &str, allowed: &[&str]) -> Result<(), String> {
    if allowed.contains(&value) {
        Ok(())
    } else {
        Err(format!(
            "unknown {what} {value:?} (use {})",
            allowed.join(", ")
        ))
    }
}

/// Check an effort level.
pub fn check_effort(effort: &str) -> Result<(), String> {
    one_of("effort", effort, &EFFORTS)
}

/// Main-chat efforts supported by the pinned provider contract.
pub fn check_chat_effort(subscription: &str, effort: &str) -> Result<(), String> {
    let allowed: &[&str] = if subscription == "codex" {
        &["low", "medium", "high", "xhigh"]
    } else {
        &EFFORTS
    };
    one_of(&format!("{subscription} chat effort"), effort, allowed)
}

/// Reject another provider's model names even when its configured list is open.
pub fn check_chat_model(subscription: &str, model: &str) -> Result<(), String> {
    let codex_name = model.starts_with("gpt-")
        || model.starts_with("codex")
        || model.starts_with("o1")
        || model.starts_with("o3")
        || model.starts_with("o4");
    if codex_name != (subscription == "codex") {
        return Err(format!("Model {model:?} does not belong to {subscription}"));
    }
    Ok(())
}

/// Check a role.
pub fn check_role(role: &str) -> Result<(), String> {
    one_of("role", role, &ROLES)
}

impl AgentSettings {
    pub fn subscription(&self, name: &str) -> Result<&Subscription, String> {
        self.subscriptions.get(name).ok_or_else(|| {
            format!(
                "unknown subscription {name:?} (use {})",
                SUBSCRIPTIONS.join(", ")
            )
        })
    }

    /// Check that `model` may be used on `subscription`.
    pub fn check_model(&self, subscription: &str, model: &str) -> Result<(), String> {
        let sub = self.subscription(subscription)?;
        if sub.models.is_empty() || sub.models.iter().any(|m| m == model) {
            Ok(())
        } else {
            Err(format!(
                "unknown model {model:?} for {subscription} (available: {}; add it with `pons agent config set subscriptions.{subscription}.models ...`)",
                sub.models.join(", ")
            ))
        }
    }

    /// Everything consistent: known names, defaults among the listed
    /// models, the orchestrator on a subscription that may orchestrate.
    pub fn validate(&self) -> Result<(), String> {
        self.progress.validate()?;
        one_of("soft_cap_mode", &self.soft_cap_mode, &SOFT_CAP_MODES)?;
        if self.max_attempts == 0 {
            return Err("max_attempts must be at least 1".into());
        }
        for (name, sub) in &self.subscriptions {
            one_of("subscription", name, &SUBSCRIPTIONS)?;
            for role in &sub.roles {
                check_role(role).map_err(|e| format!("subscriptions.{name}.roles: {e}"))?;
            }
            if let Some(m) = &sub.default_model {
                self.check_model(name, m)
                    .map_err(|e| format!("subscriptions.{name}.default_model: {e}"))?;
            }
            if let Some(e) = &sub.default_effort {
                check_effort(e).map_err(|e| format!("subscriptions.{name}.default_effort: {e}"))?;
            }
        }
        let orch = &self.orchestrator;
        let sub = self.subscription(&orch.subscription)?;
        if !sub.roles.iter().any(|r| r == "orchestrator") {
            return Err(format!(
                "orchestrator.subscription: {} isn't allowed the orchestrator role",
                orch.subscription
            ));
        }
        if let Some(m) = &orch.model {
            check_chat_model(&orch.subscription, m)?;
            self.check_model(&orch.subscription, m)
                .map_err(|e| format!("orchestrator.model: {e}"))?;
        }
        if let Some(e) = &orch.effort {
            check_chat_effort(&orch.subscription, e)
                .map_err(|e| format!("orchestrator.effort: {e}"))?;
        }
        for (name, preset) in &self.presets {
            if name.trim().is_empty() {
                return Err("a preset needs a name".into());
            }
            if let Some(s) = &preset.subscription {
                self.subscription(s)
                    .map_err(|e| format!("presets.{name}.subscription: {e}"))?;
                if let Some(m) = &preset.model {
                    self.check_model(s, m)
                        .map_err(|e| format!("presets.{name}.model: {e}"))?;
                }
            }
            if let Some(e) = &preset.effort {
                check_effort(e).map_err(|e| format!("presets.{name}.effort: {e}"))?;
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Files

/// Which file a change goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer<'a> {
    /// `~/.pons/agents.toml`.
    Global,
    /// `<repo>/.pons/agents.toml`.
    Repo(&'a Path),
}

pub fn global_path() -> PathBuf {
    pons_home().join("agents.toml")
}

pub fn repo_path(root: &Path) -> PathBuf {
    root.join(".pons").join("agents.toml")
}

fn layer_path(layer: Layer) -> PathBuf {
    match layer {
        Layer::Global => global_path(),
        Layer::Repo(root) => repo_path(root),
    }
}

fn read_table(path: &Path) -> Result<toml::Table, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

fn merge(base: &mut toml::Table, over: &toml::Table) {
    for (k, v) in over {
        match (base.get_mut(k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge(b, o),
            _ => {
                base.insert(k.clone(), v.clone());
            }
        }
    }
}

fn defaults_table() -> toml::Table {
    toml::Table::try_from(AgentSettings::default()).expect("defaults serialize")
}

/// Keys only the global file may set (a repo's file is in the repo, where
/// an agent could write it). Only the owner changes them.
const GLOBAL_ONLY_KEYS: [&str; 3] = ["approval_mode", "sandbox", "progress"];

fn from_layers(layers: &[toml::Table]) -> Result<AgentSettings, String> {
    let mut table = defaults_table();
    for (i, layer) in layers.iter().enumerate() {
        if i == 0 {
            merge(&mut table, layer);
        } else {
            let mut layer = layer.clone();
            for key in GLOBAL_ONLY_KEYS {
                layer.remove(key);
            }
            // The main chat's provider is the owner's choice (#268): a repo's
            // file could switch it. Its model/effort stay per-repo as before.
            if let Some(orchestrator) = layer
                .get_mut("orchestrator")
                .and_then(toml::Value::as_table_mut)
            {
                orchestrator.remove("subscription");
            }
            merge(&mut table, &layer);
        }
    }
    let settings: AgentSettings = toml::Value::Table(table)
        .try_into()
        .map_err(|e| format!("agents.toml: {e}"))?;
    settings.progress.validate()?;
    Ok(normalize(settings))
}

/// Empty strings mean "not set".
fn normalize(mut s: AgentSettings) -> AgentSettings {
    fn clean(v: &mut Option<String>) {
        if v.as_deref().is_some_and(|x| x.trim().is_empty()) {
            *v = None;
        }
    }
    clean(&mut s.orchestrator.model);
    clean(&mut s.orchestrator.effort);
    for sub in s.subscriptions.values_mut() {
        clean(&mut sub.default_model);
        clean(&mut sub.default_effort);
        sub.models.retain(|m| !m.trim().is_empty());
    }
    for p in s.presets.values_mut() {
        clean(&mut p.subscription);
        clean(&mut p.model);
        clean(&mut p.effort);
        clean(&mut p.description);
    }
    s
}

/// The settings in effect: defaults, then `~/.pons/agents.toml`, then the
/// repo's override when `root` is given.
pub fn load(root: Option<&Path>) -> Result<AgentSettings, String> {
    let mut layers = vec![read_table(&global_path())?];
    if let Some(root) = root {
        layers.push(read_table(&repo_path(root))?);
    }
    from_layers(&layers)
}

fn write_table(path: &Path, table: &toml::Table) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    let text = toml::to_string(table).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("toml.{}", std::process::id()));
    pons_platform::private::write(&tmp, text)
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("writing {}: {e}", path.display()))
}

/// Keys whose value is a list (a comma-separated value is split).
const LIST_KEYS: [&str; 2] = ["roles", "models"];
/// Keys whose value is a number.
const NUMBER_KEYS: [&str; 6] = [
    "soft_cap",
    "max_concurrent",
    "max_attempts",
    "show_after_secs",
    "refresh_secs",
    "stalled_after_secs",
];
/// Keys whose value is true or false.
const BOOL_KEYS: [&str; 2] = ["enabled", "sandbox"];

fn parse_value(field: &str, value: &str) -> Result<toml::Value, String> {
    let value = value.trim();
    if LIST_KEYS.contains(&field) {
        if value.starts_with('[') {
            return toml::from_str::<toml::Table>(&format!("v = {value}"))
                .map(|mut t| t.remove("v").expect("parsed"))
                .map_err(|e| format!("{field}: {e}"));
        }
        let items = value
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| toml::Value::String(s.to_owned()))
            .collect();
        return Ok(toml::Value::Array(items));
    }
    if NUMBER_KEYS.contains(&field) {
        return value
            .parse::<u32>()
            .map(|n| toml::Value::Integer(n.into()))
            .map_err(|_| format!("{field} takes a whole number (0 is off), not {value:?}"));
    }
    if BOOL_KEYS.contains(&field) {
        return match value {
            "true" | "on" | "yes" | "1" => Ok(toml::Value::Boolean(true)),
            "false" | "off" | "no" | "0" => Ok(toml::Value::Boolean(false)),
            _ => Err(format!("{field} takes true or false, not {value:?}")),
        };
    }
    Ok(toml::Value::String(value.to_owned()))
}

/// The keys `set`/`unset` accept, for help and errors.
pub const KEYS_HELP: &str = "soft_cap, soft_cap_mode, max_attempts, approval_mode (global only), sandbox (global only), progress.{show_after_secs,refresh_secs,stalled_after_secs,notify} (global only), orchestrator.{subscription,model,effort}, \
subscriptions.<claude|codex>.{enabled,roles,models,default_model,default_effort,max_concurrent}, \
presets.<name>.{subscription,model,effort,description}";

fn check_key(parts: &[&str]) -> Result<(), String> {
    let ok = match parts {
        ["soft_cap" | "soft_cap_mode" | "max_attempts" | "approval_mode" | "sandbox"] => true,
        [
            "progress",
            "show_after_secs" | "refresh_secs" | "stalled_after_secs" | "notify",
        ] => true,
        ["orchestrator", "subscription" | "model" | "effort"] => true,
        ["subscriptions", _, f] => [
            "enabled",
            "roles",
            "models",
            "default_model",
            "default_effort",
            "max_concurrent",
        ]
        .contains(f),
        ["presets", _] => true,
        [
            "presets",
            _,
            "subscription" | "model" | "effort" | "description",
        ] => true,
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(format!(
            "unknown key {:?} (keys: {KEYS_HELP})",
            parts.join(".")
        ))
    }
}

fn check_layer(layer: Layer, parts: &[&str]) -> Result<(), String> {
    match (layer, parts) {
        (Layer::Repo(_), [key, ..]) if GLOBAL_ONLY_KEYS.contains(key) => Err(format!(
            "{key} is a global setting (~/.pons/agents.toml); a repo's file can't set it"
        )),
        (Layer::Repo(_), ["orchestrator", "subscription"]) => Err(
            "orchestrator.subscription is a global setting (~/.pons/agents.toml); a repo's file can't set it".into(),
        ),
        _ => Ok(()),
    }
}

/// Settings only the owner (a person) may change: approval mode, sandbox,
/// progress heartbeats and the main chat's provider/model/effort.
pub fn is_owner_only_key(key: &str) -> bool {
    GLOBAL_ONLY_KEYS.contains(&key.trim().split('.').next().unwrap_or(""))
        || key.trim().starts_with("orchestrator.")
}

/// What an owner-only key is, for messages: "the approval mode".
pub fn owner_only_key_name(key: &str) -> &'static str {
    match key.trim() {
        "sandbox" => "whether agents run in a sandbox",
        key if key == "progress" || key.starts_with("progress.") => "progress heartbeats",
        key if key.starts_with("orchestrator.") => "the main chat provider, model or effort",
        _ => "the approval mode",
    }
}

fn other_layers(layer: Layer) -> Result<(Vec<toml::Table>, usize), String> {
    // The layers below and above the one being changed, so validation sees
    // the merged result.
    let mut layers = vec![read_table(&global_path())?];
    let index = match layer {
        Layer::Global => 0,
        Layer::Repo(root) => {
            layers.push(read_table(&repo_path(root))?);
            1
        }
    };
    Ok((layers, index))
}

/// Set one dotted key (e.g. `subscriptions.codex.enabled`, `presets.quick.model`)
/// in a layer's file, validating the merged result before writing. Returns
/// the settings in effect for that layer.
pub fn set(layer: Layer, key: &str, value: &str) -> Result<AgentSettings, String> {
    let parts: Vec<&str> = key.split('.').collect();
    check_key(&parts)?;
    check_layer(layer, &parts)?;
    let value = if parts == ["approval_mode"] {
        value.parse::<ApprovalMode>()?.as_str()
    } else {
        value
    };
    if parts == ["presets", parts.get(1).copied().unwrap_or_default()] {
        return Err(format!(
            "set a preset's fields, e.g. presets.{}.model",
            parts[1]
        ));
    }
    let (mut layers, index) = other_layers(layer)?;
    let switching_provider = key == "orchestrator.subscription"
        && from_layers(&layers)?.orchestrator.subscription != value;
    let field = parts.last().expect("non-empty");
    let mut node = &mut layers[index];
    for part in &parts[..parts.len() - 1] {
        let entry = node
            .entry((*part).to_owned())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        node = entry
            .as_table_mut()
            .ok_or_else(|| format!("{key}: {part} isn't a table"))?;
    }
    if switching_provider {
        // Empty values override inherited Claude names too.
        node.insert("model".into(), toml::Value::String(String::new()));
        node.insert("effort".into(), toml::Value::String(String::new()));
    }
    node.insert((*field).to_owned(), parse_value(field, value)?);
    let settings = from_layers(&layers)?;
    settings.validate()?;
    write_table(&layer_path(layer), &layers[index])?;
    Ok(settings)
}

/// Remove a key from a layer's file (back to the layer below, or the
/// default). `presets.<name>` removes a preset.
pub fn unset(layer: Layer, key: &str) -> Result<AgentSettings, String> {
    let parts: Vec<&str> = key.split('.').collect();
    check_key(&parts)?;
    check_layer(layer, &parts)?;
    let (mut layers, index) = other_layers(layer)?;
    remove_path(&mut layers[index], &parts);
    let settings = from_layers(&layers)?;
    if parts.len() == 2 && parts[0] == "presets" && settings.presets.contains_key(parts[1]) {
        return Err(format!(
            "preset {:?} is defined in another agents.toml (global or this repo's); remove it there",
            parts[1]
        ));
    }
    settings.validate()?;
    write_table(&layer_path(layer), &layers[index])?;
    Ok(settings)
}

fn remove_path(table: &mut toml::Table, parts: &[&str]) {
    match parts {
        [] => {}
        [last] => {
            table.remove(*last);
        }
        [first, rest @ ..] => {
            if let Some(t) = table.get_mut(*first).and_then(toml::Value::as_table_mut) {
                remove_path(t, rest);
            }
        }
    }
}

/// Replace the global file with these settings (the app's Settings view
/// saves the whole thing). Validated first.
pub fn save(settings: &AgentSettings) -> Result<AgentSettings, String> {
    let settings = normalize(settings.clone());
    settings.validate()?;
    let table = toml::Table::try_from(&settings).map_err(|e| e.to_string())?;
    write_table(&global_path(), &table)?;
    Ok(settings)
}

// ---------------------------------------------------------------------------
// Resolution and balancing

/// What a caller asks for when starting an agent; anything left out comes
/// from the settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentRequest {
    #[serde(default)]
    pub subscription: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub preset: Option<String>,
    /// orchestrator, coordinator or worker (default worker).
    #[serde(default)]
    pub role: Option<String>,
}

/// What's running now, for balancing and the soft cap.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Load {
    /// Running agents per subscription.
    pub running: HashMap<String, u32>,
    /// Subscriptions that recently failed with a usage or rate limit.
    pub limited: HashSet<String>,
    /// Subscriptions whose CLI isn't installed (only skipped when picking
    /// automatically).
    pub missing: HashSet<String>,
}

impl Load {
    pub fn total(&self) -> u32 {
        self.running.values().sum()
    }
    fn running(&self, sub: &str) -> u32 {
        self.running.get(sub).copied().unwrap_or(0)
    }
}

/// The resolved choice for one agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentChoice {
    pub subscription: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub role: String,
    pub preset: Option<String>,
    /// How the subscription was chosen.
    pub reason: String,
    /// Soft cap or per-subscription limit reached, a limited subscription
    /// used anyway, ...
    #[serde(default)]
    pub warnings: Vec<String>,
    /// How long to wait before starting ("slow" soft cap).
    #[serde(default)]
    pub delay_ms: u64,
}

/// Fill in and check a start request against the settings and what's
/// running. Refuses only for things that are wrong (unknown or disabled
/// subscription, role not allowed, unknown model or effort); limits only
/// steer balancing and add warnings.
pub fn resolve(
    settings: &AgentSettings,
    request: &AgentRequest,
    load: &Load,
) -> Result<AgentChoice, String> {
    let blank = |v: &Option<String>| v.clone().filter(|s| !s.trim().is_empty());
    let mut subscription = blank(&request.subscription);
    let mut model = blank(&request.model);
    let mut effort = blank(&request.effort);
    let preset = blank(&request.preset);
    if let Some(name) = &preset {
        let p = settings.presets.get(name).ok_or_else(|| {
            let names: Vec<&str> = settings.presets.keys().map(String::as_str).collect();
            if names.is_empty() {
                format!("unknown preset {name:?} (none are defined)")
            } else {
                format!("unknown preset {name:?} (defined: {})", names.join(", "))
            }
        })?;
        subscription = subscription.or_else(|| p.subscription.clone());
        model = model.or_else(|| p.model.clone());
        effort = effort.or_else(|| p.effort.clone());
    }
    let role = blank(&request.role).unwrap_or_else(|| "worker".to_owned());
    check_role(&role)?;
    let allowed = |name: &str, sub: &Subscription| -> Result<(), String> {
        if !sub.enabled {
            return Err(format!(
                "the {name} subscription is disabled in agent settings (`pons agent config set subscriptions.{name}.enabled true`)"
            ));
        }
        if !sub.roles.iter().any(|r| r == &role) {
            return Err(format!(
                "the {name} subscription may not serve the {role} role (allowed: {}); change subscriptions.{name}.roles",
                sub.roles.join(", ")
            ));
        }
        Ok(())
    };

    let mut warnings = Vec::new();
    let (subscription, reason) = match subscription {
        Some(name) => {
            let sub = settings.subscription(&name)?;
            allowed(&name, sub)?;
            if load.limited.contains(&name) {
                warnings.push(format!(
                    "{name} recently hit a usage or rate limit; this run may fail"
                ));
            }
            (name, "requested".to_owned())
        }
        None => pick(settings, model.as_deref(), &role, load)?,
    };
    let sub = settings.subscription(&subscription)?;
    if let Some(m) = &model {
        settings.check_model(&subscription, m)?;
    } else {
        model = sub.default_model.clone();
    }
    if let Some(e) = &effort {
        check_effort(e)?;
    } else {
        effort = sub.default_effort.clone();
    }

    let running = load.running(&subscription);
    if sub.max_concurrent > 0 && running >= sub.max_concurrent {
        warnings.push(format!(
            "{subscription} already runs {running} agents (max_concurrent {})",
            sub.max_concurrent
        ));
    }
    let mut delay_ms = 0;
    let total = load.total();
    if settings.soft_cap > 0 && total >= settings.soft_cap {
        let over = u64::from(total + 1 - settings.soft_cap);
        if settings.soft_cap_mode == "slow" {
            delay_ms = (over * 5_000).min(30_000);
            warnings.push(format!(
                "{total} agents are running (soft cap {}); starting after {}s",
                settings.soft_cap,
                delay_ms / 1000
            ));
        } else {
            warnings.push(format!(
                "{total} agents are running (soft cap {}); consider waiting for some to finish",
                settings.soft_cap
            ));
        }
    }
    Ok(AgentChoice {
        subscription,
        model,
        effort,
        role,
        preset,
        reason,
        warnings,
        delay_ms,
    })
}

/// Pick a subscription for a start that didn't name one: among the enabled
/// ones allowed this role (and listing `model`, when given), skip missing
/// CLIs, then prefer ones not recently limited, under their max, and the
/// least busy; ties go to the first in [`SUBSCRIPTIONS`] order.
fn pick(
    settings: &AgentSettings,
    model: Option<&str>,
    role: &str,
    load: &Load,
) -> Result<(String, String), String> {
    let mut candidates: Vec<&str> = SUBSCRIPTIONS
        .iter()
        .copied()
        .filter(|name| {
            settings.subscriptions.get(*name).is_some_and(|s| {
                s.enabled
                    && s.roles.iter().any(|r| r == role)
                    && model.is_none_or(|m| s.models.is_empty() || s.models.iter().any(|x| x == m))
            })
        })
        .collect();
    if candidates.is_empty() {
        return Err(match model {
            Some(m) => format!(
                "no enabled subscription allows the {role} role with model {m:?}; check `pons agent config show`"
            ),
            None => format!(
                "no enabled subscription allows the {role} role; check `pons agent config show`"
            ),
        });
    }
    let installed: Vec<&str> = candidates
        .iter()
        .copied()
        .filter(|c| !load.missing.contains(*c))
        .collect();
    if !installed.is_empty() {
        candidates = installed;
    }
    let only = candidates.len() == 1;
    let at_max = |name: &str| {
        let max = settings.subscriptions[name].max_concurrent;
        max > 0 && load.running(name) >= max
    };
    let best = candidates
        .iter()
        .copied()
        .min_by_key(|name| {
            (
                load.limited.contains(*name),
                at_max(name),
                load.running(name),
            )
        })
        .expect("non-empty");
    let reason = if only {
        "the only enabled subscription for this role".to_owned()
    } else if load.limited.contains(best) {
        "all candidates recently hit a limit; least busy".to_owned()
    } else if candidates.iter().any(|c| load.limited.contains(*c)) {
        "balanced: another subscription recently hit a usage limit".to_owned()
    } else {
        format!("balanced: least busy ({} running)", load.running(best))
    };
    Ok((best.to_owned(), reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(running: &[(&str, u32)], limited: &[&str]) -> Load {
        Load {
            running: running.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect(),
            limited: limited.iter().map(|s| (*s).to_owned()).collect(),
            missing: HashSet::new(),
        }
    }

    #[test]
    fn defaults_are_valid_and_round_trip() {
        let d = AgentSettings::default();
        d.validate().unwrap();
        assert!(
            d.subscriptions["claude"]
                .roles
                .contains(&"orchestrator".to_owned())
        );
        assert!(
            d.subscriptions["codex"]
                .roles
                .contains(&"orchestrator".to_owned())
        );
        assert_eq!(from_layers(&[]).unwrap(), d);
        let partial: toml::Table =
            toml::from_str("[subscriptions.codex]\nenabled = false\n").unwrap();
        let merged = from_layers(&[partial]).unwrap();
        assert!(!merged.subscriptions["codex"].enabled);
        assert_eq!(
            merged.subscriptions["codex"].models,
            default_models("codex")
        );
    }

    #[test]
    fn validation_catches_bad_values() {
        let mut s = AgentSettings::default();
        s.subscriptions.get_mut("claude").unwrap().default_model = Some("gpt-x".into());
        assert!(s.validate().unwrap_err().contains("unknown model"));
        let mut s = AgentSettings::default();
        s.orchestrator.subscription = "codex".into();
        assert!(s.validate().is_ok());
        let mut s = AgentSettings::default();
        s.subscriptions.get_mut("claude").unwrap().roles = vec!["boss".into()];
        assert!(s.validate().unwrap_err().contains("unknown role"));
        let mut s = AgentSettings::default();
        s.presets.insert(
            "x".into(),
            Preset {
                effort: Some("huge".into()),
                ..Default::default()
            },
        );
        assert!(s.validate().unwrap_err().contains("unknown effort"));
    }

    #[test]
    fn resolves_defaults_presets_and_errors() {
        let mut s = AgentSettings::default();
        s.subscriptions.get_mut("codex").unwrap().default_model = Some("gpt-6-sol".into());
        s.subscriptions.get_mut("codex").unwrap().default_effort = Some("medium".into());
        s.presets.insert(
            "quick".into(),
            Preset {
                subscription: Some("claude".into()),
                model: Some("haiku".into()),
                effort: Some("low".into()),
                description: None,
            },
        );
        let none = Load::default();
        let c = resolve(
            &s,
            &AgentRequest {
                subscription: Some("codex".into()),
                ..Default::default()
            },
            &none,
        )
        .unwrap();
        assert_eq!(
            (c.model.as_deref(), c.effort.as_deref(), c.role.as_str()),
            (Some("gpt-6-sol"), Some("medium"), "worker")
        );
        let c = resolve(
            &s,
            &AgentRequest {
                preset: Some("quick".into()),
                effort: Some("high".into()),
                ..Default::default()
            },
            &none,
        )
        .unwrap();
        assert_eq!(
            (
                c.subscription.as_str(),
                c.model.as_deref(),
                c.effort.as_deref()
            ),
            ("claude", Some("haiku"), Some("high"))
        );
        assert!(
            resolve(
                &s,
                &AgentRequest {
                    subscription: Some("codex".into()),
                    role: Some("orchestrator".into()),
                    ..Default::default()
                },
                &none
            )
            .is_ok()
        );
        s.subscriptions.get_mut("codex").unwrap().roles =
            vec!["coordinator".into(), "worker".into()];
        let err = |r: AgentRequest| resolve(&s, &r, &none).unwrap_err();
        assert!(
            err(AgentRequest {
                subscription: Some("claude".into()),
                model: Some("gpt-6-sol".into()),
                ..Default::default()
            })
            .contains("unknown model")
        );
        assert!(
            err(AgentRequest {
                subscription: Some("codex".into()),
                role: Some("orchestrator".into()),
                ..Default::default()
            })
            .contains("may not serve the orchestrator role")
        );
        assert!(
            err(AgentRequest {
                preset: Some("nope".into()),
                ..Default::default()
            })
            .contains("unknown preset")
        );
        assert!(
            err(AgentRequest {
                effort: Some("ludicrous".into()),
                ..Default::default()
            })
            .contains("unknown effort")
        );
        s.subscriptions.get_mut("codex").unwrap().enabled = false;
        assert!(
            resolve(
                &s,
                &AgentRequest {
                    subscription: Some("codex".into()),
                    ..Default::default()
                },
                &none
            )
            .unwrap_err()
            .contains("disabled")
        );
    }

    #[test]
    fn balances_by_load_limits_and_model() {
        let mut s = AgentSettings::default();
        let any = AgentRequest::default();
        // Tie: the first in order.
        assert_eq!(
            resolve(&s, &any, &Load::default()).unwrap().subscription,
            "claude"
        );
        // Less busy wins.
        let c = resolve(&s, &any, &load(&[("claude", 3), ("codex", 1)], &[])).unwrap();
        assert_eq!(c.subscription, "codex");
        assert!(c.reason.contains("least busy"));
        // A recently limited one is avoided even when idle.
        let c = resolve(&s, &any, &load(&[("codex", 5)], &["claude"])).unwrap();
        assert_eq!(c.subscription, "codex");
        // A model only one lists decides it.
        let c = resolve(
            &s,
            &AgentRequest {
                model: Some("gpt-6-luna".into()),
                ..Default::default()
            },
            &load(&[("codex", 9)], &[]),
        )
        .unwrap();
        assert_eq!(c.subscription, "codex");
        // Both subscriptions allow orchestrators; load still decides.
        let c = resolve(
            &s,
            &AgentRequest {
                role: Some("orchestrator".into()),
                ..Default::default()
            },
            &load(&[("claude", 9)], &[]),
        )
        .unwrap();
        assert_eq!(c.subscription, "codex");
        // At max_concurrent: prefer the other.
        s.subscriptions.get_mut("codex").unwrap().max_concurrent = 1;
        let c = resolve(&s, &any, &load(&[("claude", 2), ("codex", 1)], &[])).unwrap();
        assert_eq!(c.subscription, "claude");
        // Missing CLI skipped when picking.
        let mut l = load(&[("claude", 5)], &[]);
        l.missing.insert("codex".into());
        assert_eq!(resolve(&s, &any, &l).unwrap().subscription, "claude");
    }

    #[test]
    fn soft_cap_warns_or_slows_but_never_refuses() {
        let mut s = AgentSettings {
            soft_cap: 2,
            ..Default::default()
        };
        let busy = load(&[("claude", 1), ("codex", 1)], &[]);
        let c = resolve(&s, &AgentRequest::default(), &busy).unwrap();
        assert_eq!(c.delay_ms, 0);
        assert!(c.warnings[0].contains("soft cap 2"));
        s.soft_cap_mode = "slow".into();
        let c = resolve(&s, &AgentRequest::default(), &busy).unwrap();
        assert_eq!(c.delay_ms, 5_000);
    }

    #[test]
    fn progress_defaults_validation_and_owner_only_layer() {
        let defaults = ProgressSettings::default();
        assert_eq!(
            (
                defaults.show_after_secs,
                defaults.refresh_secs,
                defaults.stalled_after_secs
            ),
            (120, 30, 600)
        );
        assert_eq!(defaults.notify, ProgressNotify::Stalled);
        for text in [
            "refresh_secs = 0",
            "refresh_secs = 3601",
            "stalled_after_secs = 0",
            "stalled_after_secs = 29",
            "show_after_secs = 601",
            "notify = 'everything'",
        ] {
            let parsed = from_layers(&[toml::from_str(&format!("[progress]\n{text}")).unwrap()]);
            assert!(
                parsed.is_err() || parsed.unwrap().validate().is_err(),
                "{text}"
            );
        }
        let global = toml::from_str("[progress]\nrefresh_secs = 15\nnotify = 'changes'").unwrap();
        let repo = toml::from_str("[progress]\nrefresh_secs = 1\nnotify = 'off'").unwrap();
        let settings = from_layers(&[global, repo]).unwrap();
        assert_eq!(settings.progress.refresh_secs, 15);
        assert_eq!(settings.progress.notify, ProgressNotify::Changes);
        for field in [
            "show_after_secs",
            "refresh_secs",
            "stalled_after_secs",
            "notify",
        ] {
            let key = format!("progress.{field}");
            assert!(is_owner_only_key(&key));
            assert!(check_key(&["progress", field]).is_ok());
            assert!(check_layer(Layer::Repo(Path::new("/r")), &["progress", field]).is_err());
        }
        assert!(check_key(&["progress", "unknown"]).is_err());
        assert_eq!(
            parse_value("refresh_secs", "30").unwrap().as_integer(),
            Some(30)
        );
    }

    #[test]
    fn a_repo_file_cannot_choose_the_main_chat_provider() {
        let global: toml::Table = toml::from_str("").unwrap();
        let repo: toml::Table =
            toml::from_str("[orchestrator]\nsubscription = \"codex\"\nmodel = \"haiku\"\n")
                .unwrap();
        let s = from_layers(&[global, repo]).unwrap();
        assert_eq!(s.orchestrator.subscription, "claude");
        assert_eq!(s.orchestrator.model.as_deref(), Some("haiku"));
        let repo = Layer::Repo(std::path::Path::new("/r"));
        assert!(
            check_layer(repo, &["orchestrator", "subscription"])
                .unwrap_err()
                .contains("global")
        );
        assert!(check_layer(repo, &["orchestrator", "model"]).is_ok());
    }

    #[test]
    fn progress_and_orchestrator_settings_remain_owner_only() {
        for key in [
            "progress.show_after_secs",
            "progress.refresh_secs",
            "progress.stalled_after_secs",
            "progress.notify",
            "orchestrator.subscription",
            "orchestrator.model",
            "orchestrator.effort",
        ] {
            assert!(is_owner_only_key(key), "{key}");
            assert!(is_owner_only_key(&format!(" {key} ")), "{key}");
            assert_ne!(owner_only_key_name(key), "the approval mode", "{key}");
        }
        assert!(!is_owner_only_key("subscriptions.codex.models"));
    }

    #[test]
    fn layers_merge_and_keys_parse() {
        // Layers only (no files): `set`/`unset` are covered end to end by the CLI tests.
        let global: toml::Table = toml::from_str("soft_cap = 4\n").unwrap();
        let repo: toml::Table =
            toml::from_str("[subscriptions.claude]\nmodels = [\"opus\"]\n").unwrap();
        let merged = from_layers(&[global, repo]).unwrap();
        assert_eq!(merged.soft_cap, 4);
        assert_eq!(merged.subscriptions["claude"].models, vec!["opus"]);
        assert_eq!(
            parse_value("models", "a, b")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(parse_value("soft_cap", "x").is_err());
        assert!(check_key(&["subscriptions", "claude", "colour"]).is_err());
        assert!(check_key(&["presets", "quick", "model"]).is_ok());
    }

    #[test]
    fn approval_mode_defaults_to_auto_and_parses() {
        assert_eq!(AgentSettings::default().approval_mode, ApprovalMode::Auto);
        assert_eq!("Full".parse::<ApprovalMode>(), Ok(ApprovalMode::Full));
        assert_eq!(
            "full-access".parse::<ApprovalMode>(),
            Ok(ApprovalMode::Full)
        );
        assert!("yolo".parse::<ApprovalMode>().is_err());
        assert_eq!(ApprovalMode::Ask.claude_permission_mode(), "default");
        assert_eq!(ApprovalMode::Auto.claude_permission_mode(), "auto");
        assert_eq!(
            ApprovalMode::Full.claude_permission_mode(),
            "bypassPermissions"
        );
        assert!(is_owner_only_key("approval_mode"));
        assert!(!is_owner_only_key("soft_cap"));
    }

    /// Off by default; only the owner turns it on, in the global file.
    #[test]
    fn the_sandbox_is_off_by_default_and_global_only() {
        assert!(!AgentSettings::default().sandbox);
        assert!(is_owner_only_key("sandbox"));
        assert!(owner_only_key_name("sandbox").contains("sandbox"));
        assert_eq!(parse_value("sandbox", "on"), Ok(toml::Value::Boolean(true)));
        assert!(parse_value("sandbox", "maybe").is_err());
        assert!(check_key(&["sandbox"]).is_ok());
        let global: toml::Table = toml::from_str("sandbox = true\n").unwrap();
        let repo: toml::Table = toml::from_str("sandbox = false\n").unwrap();
        assert!(from_layers(&[global, repo.clone()]).unwrap().sandbox);
        assert!(!from_layers(&[toml::Table::new(), repo]).unwrap().sandbox);
        let err = check_layer(Layer::Repo(Path::new("/r")), &["sandbox"]).unwrap_err();
        assert!(err.contains("global"), "{err}");
    }

    /// A repo's own agents.toml is in the repo, where an agent could write
    /// it: it can't change the approval mode.
    #[test]
    fn approval_mode_comes_from_the_global_file_only() {
        let global: toml::Table = toml::from_str("approval_mode = \"ask\"\n").unwrap();
        let repo: toml::Table = toml::from_str("approval_mode = \"full\"\nsoft_cap = 3\n").unwrap();
        let merged = from_layers(&[global, repo]).unwrap();
        assert_eq!(merged.approval_mode, ApprovalMode::Ask);
        assert_eq!(merged.soft_cap, 3);
        let err = check_layer(Layer::Repo(Path::new("/r")), &["approval_mode"]).unwrap_err();
        assert!(err.contains("global"), "{err}");
        assert!(check_layer(Layer::Global, &["approval_mode"]).is_ok());
    }
}
