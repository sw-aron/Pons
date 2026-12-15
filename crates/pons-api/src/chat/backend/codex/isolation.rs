//! Pinned 0.159.2 host execution/export controls. See SPEC and design step 6.
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

/// One nested map, never dotted overrides. Enumerate effective AND reported
/// layers, including skipped project layers. Feature flags exclude built-ins.
pub(super) fn isolation_config(
    inventory: &Value,
    cwd: &Path,
    git_root: &Path,
    pons: Value,
) -> Result<Value, String> {
    let config = inventory["config"]
        .as_object()
        .ok_or("Codex config/read omitted config")?;
    let provider = &inventory["config"]["model_providers"]["openai"];
    if provider.get("env_key").is_some()
        || provider.get("experimental_bearer_token").is_some()
        || provider["requires_openai_auth"] == false
    {
        return Err("Codex main chat refuses API-key overrides for the OpenAI provider".into());
    }
    let mut servers = serde_json::Map::new();
    let mut disable = |config: &serde_json::Map<String, Value>,
                       own_launch: bool|
     -> Result<(), String> {
        if let Some(entries) = config.get("mcp_servers") {
            for (name, entry) in entries
                .as_object()
                .ok_or("Codex mcp_servers is not a table")?
            {
                // The effective config and our own sessionFlags layer now
                // contain the pinned Pons server from bootstrap. Original
                // owner/project layers are still checked without this exception.
                let pinned = own_launch && check_leaves(entry, &pons, "mcp_servers.pons").is_ok();
                if name == "pons"
                    && !pinned
                    && entry.as_object().is_none_or(|fields| {
                        fields
                            .keys()
                            .any(|key| !["command", "args", "enabled"].contains(&key.as_str()))
                    })
                {
                    return Err(
                        "Codex isolation refuses inherited pons fields; remove or rename that MCP entry".into(),
                    );
                }
                servers.insert(name.clone(), json!({"enabled":false}));
            }
        }
        Ok(())
    };
    let launched_pons = inventory["layers"].as_array().is_some_and(|layers| {
        layers.iter().any(|layer| {
            layer["name"]["type"] == "sessionFlags"
                && layer["config"]["mcp_servers"]["pons"] == pons
        })
    });
    disable(config, launched_pons)?;
    if let Some(layers) = inventory["layers"].as_array() {
        for layer in layers {
            if let Some(config) = layer["config"].as_object() {
                disable(
                    config,
                    launched_pons && layer["name"]["type"] == "sessionFlags",
                )?;
            }
        }
    }
    servers.insert("pons".into(), pons);
    // `projects` (cwd + git root untrusted) comes from the shared baseline.
    let mut map = baseline(cwd, git_root)?;
    map["mcp_servers"] = servers.into();
    Ok(map)
}

// Canonical flags and accepted aliases: aliases must not re-enable a capability.
// Structured feature tables are normalized by Codex's merge to {enabled:false}.
const DISABLED_FEATURES: &[&str] = &[
    "apps",
    "connectors",
    "plugins",
    "plugin_hooks",
    "hooks",
    "codex_hooks",
    "shell_snapshot",
    "shell_snapshot_v2",
    "shell_zsh_fork",
    "unified_exec_zsh_fork",
    "respect_system_proxy",
    "system_proxy_fallback",
    "network_proxy",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "in_app_browser",
    "computer_use",
    "realtime_conversation",
    "image_generation",
    "imagegenext",
    "multi_agent",
    "collab",
    "multi_agent_v2",
    "memories",
    "memory_tool",
    "chronicle",
    "telepathy",
    "external_agent_memory_import",
    "analytics_plan_history",
    "runtime_metrics",
    "remote_control",
    "remote_plugin",
    "plugin_sharing",
    "skill_mcp_dependency_install",
    "skill_env_var_dependency_prompt",
    "tool_suggest",
    "in_app_local_automation",
    "code_mode_only",
    "code_mode_prewarm",
    "non_prefixed_mcp_tool_names",
    "worktrees",
    "undo",
    "codex_git_commit",
    "external_migration",
    "daemon_auto_start",
    "in_app_chat",
    "in_app_updates",
    "in_app_dictation",
    "enable_mcp_apps",
    "deferred_executor",
    "executor_capability_discovery",
    "prefer_mxc",
    "js_repl",
    "js_repl_tools_only",
    "web_search",
    "web_search_cached",
    "web_search_request",
    "search_tool",
    "standalone_web_search",
];

pub(super) fn baseline(cwd: &Path, git_root: &Path) -> Result<Value, String> {
    let home = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| pons_platform::home_dir().map(|p| p.join(".codex")))
        .ok_or("Cannot determine the existing Codex home")?;
    // Paths must be absolute for Codex, without changing the owner's home.
    let home = pons_platform::paths::canonicalize(&home).unwrap_or(home);
    if !home.is_absolute() {
        return Err("Codex isolation requires an absolute CODEX_HOME".into());
    }
    let mut features: serde_json::Map<String, Value> = DISABLED_FEATURES
        .iter()
        .map(|name| ((*name).into(), false.into()))
        .collect();
    // 0.159.2 model metadata can select code-mode-only despite code_mode=false.
    // Its host is NOT in the native command sandbox. Expose only Pons directly
    // (including in code-mode-only), preserving the same MCP --enforce gate.
    // Pin namespace spelling and replace inherited direct/excluded lists.
    features.insert(
        "code_mode".into(),
        json!({"enabled":false,"direct_only_tool_namespaces":["mcp__pons"],
            "excluded_tool_namespaces":[]}),
    );
    // In this version ThreadManager selects the host if EITHER field is true.
    // The fallback flag is not an OS sandbox control; both must stay false.
    features.insert(
        "code_mode_host".into(),
        json!({"enabled":false,"disable_in_process_fallback":false}),
    );
    let mut projects = serde_json::Map::new();
    // Codex may match trust on the resolved path (/var vs /private/var), so
    // untrust both spellings.
    for root in [
        cwd.to_owned(),
        git_root.to_owned(),
        pons_platform::paths::canonicalize(cwd).unwrap_or_else(|_| cwd.into()),
        pons_platform::paths::canonicalize(git_root).unwrap_or_else(|_| git_root.into()),
    ] {
        projects.insert(
            root.to_string_lossy().into_owned(),
            json!({"trust_level":"untrusted"}),
        );
    }
    Ok(json!({
        "notify": [],
        "features": features,
        "projects": projects,
        "otel": {"exporter":"none", "trace_exporter":"none", "metrics_exporter":"none",
            "log_user_prompt":false, "log_agent_responses":false, "log_guardian_assessments":false,
            "tool_result":{"max_bytes":0}},
        "analytics":{"enabled":false}, "feedback":{"enabled":false},
        "history":{"persistence":"none"},
        "model_provider":"openai",
        // Empty means no inference endpoint override, preserving ChatGPT routing.
        "openai_base_url":"", "chatgpt_base_url":"https://chatgpt.com/backend-api/",
        "shell_environment_policy":{"inherit":"none", "experimental_use_profile":false,
            "ignore_default_excludes":false},
        "allow_login_shell":false,
        "tui":{"notifications":false}, "check_for_update_on_startup":false,
        "agents":{"enabled":false},
        "memories":{"generate_memories":false,"use_memories":false},
        "web_search":"disabled",
        "experimental_thread_store":{"type":"local"},
        "sqlite_home":home, "log_dir":home.join("log"),
        "sandbox_mode":"read-only", "approval_policy":"never"
    }))
}

/// Apply the same nested map before bootstrap (OTEL is process-scoped), using
/// top-level -c keys with TOML values. Never concatenate dotted config paths.
pub(super) fn configure_launch(command: &mut Command, map: &Value) -> Result<(), String> {
    for (key, value) in map.as_object().ok_or("Invalid Codex isolation map")? {
        let value = toml::Value::try_from(value).map_err(|e| e.to_string())?;
        command.arg("-c").arg(format!("{key}={value}"));
    }
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if (name.starts_with("CODEX_") && name != "CODEX_HOME")
            || name.starts_with("OPENAI_")
            || name.starts_with("OTEL_")
            || matches!(
                name.as_str(),
                "HTTP_PROXY"
                    | "HTTPS_PROXY"
                    | "ALL_PROXY"
                    | "NO_PROXY"
                    | "BASH_ENV"
                    | "ENV"
                    | "ZDOTDIR"
            )
        {
            command.env_remove(key);
        }
    }
    // Not a config key: a stdio app-server reads the owner's state DB for a
    // persisted remote-control enrollment (keyed by our clientInfo name) and
    // would connect to ChatGPT remote control, exporting the session and
    // accepting remote JSON-RPC outside Pons's method allowlist. 0.159.2's
    // only off switch is this internal marker (app-server-transport
    // remote_control/mod.rs); it selects DisabledEphemeral and writes nothing.
    command.env(REMOTE_CONTROL_DISABLED_ENV, "1");
    Ok(())
}

pub(super) const REMOTE_CONTROL_DISABLED_ENV: &str =
    "CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED";

fn refused(setting: &str) -> String {
    // Names only: endpoints, commands, headers and other values may be secrets.
    format!(
        "Codex isolation failed: {setting} is active or cannot be verified; no turn input was sent"
    )
}

/// Check every pinned leaf, allowing irrelevant siblings left by deep merge.
/// A missing leaf is not evidence of a safe default.
fn check_leaves(actual: &Value, expected: &Value, path: &str) -> Result<(), String> {
    if let Some(table) = expected.as_object() {
        for (key, value) in table {
            let path = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            check_leaves(&actual[key], value, &path)?;
        }
    } else if path == "mcp_servers.pons.env_vars"
        && expected.as_array().is_some_and(Vec::is_empty)
        && actual.is_null()
    {
        // 0.159.2 McpServerTransportConfig skips serializing an empty Vec.
        // Original layers still reject inherited env_vars, even an empty one.
        // This is NOT a missing-value exception for the required timeout.
    } else if actual != expected
        && !(path.starts_with("features.") && expected == false && actual["enabled"] == false)
    {
        return Err(refused(path));
    }
    Ok(())
}

fn check_unoverrideable(config: &Value) -> Result<(), String> {
    // Empty table overrides merge, not delete. Refuse execution/routing fields
    // that cannot be reliably cleared, including ones only reported in a layer.
    for key in [
        "model_catalog_json",
        "experimental_thread_store_endpoint",
        "zsh_path",
        "experimental_realtime_ws_base_url",
        "experimental_realtime_webrtc_call_base_url",
    ] {
        if config.get(key).is_some_and(|v| !v.is_null()) {
            return Err(refused(key));
        }
    }
    if let Some(policy) = config.get("shell_environment_policy")
        && policy
            .get("set")
            .is_some_and(|v| !v.is_null() && v.as_object().is_none_or(|v| !v.is_empty()))
    {
        return Err(refused("shell_environment_policy.set"));
    }
    if let Some(provider) = config["model_providers"].get("openai")
        && !provider.is_null()
        && provider.as_object().is_none_or(|v| !v.is_empty())
    {
        return Err(refused("model_providers.openai"));
    }
    Ok(())
}

pub(super) fn verify(inventory: &Value, expected: &Value) -> Result<(), String> {
    let config = inventory
        .get("config")
        .filter(|v| v.is_object())
        .ok_or_else(|| refused("config/read.config"))?;
    check_leaves(config, expected, "")?;
    check_unoverrideable(config)?;
    let layers = inventory["layers"]
        .as_array()
        .ok_or_else(|| refused("config/read.layers"))?;
    for layer in layers {
        let config = layer
            .get("config")
            .filter(|v| v.is_object())
            .ok_or_else(|| refused("config/read.layers.config"))?;
        let kind = layer["name"]["type"]
            .as_str()
            .ok_or_else(|| refused("config/read.layers.name"))?;
        // Overridden user values are expected (notify/hooks are the regression).
        // Managed/unknown layers have no accepted release contract, even if the
        // flattened config looks safe. Disabled layers cannot execute.
        if !layer["disabledReason"].is_null() {
            continue;
        }
        if !matches!(
            kind,
            "packagedDefaults" | "user" | "project" | "sessionFlags"
        ) && config.as_object().is_some_and(|v| !v.is_empty())
        {
            let key = config
                .as_object()
                .and_then(|v| v.keys().next())
                .map(String::as_str)
                .unwrap_or("config");
            return Err(refused(&format!("{key} (managed/unknown layer {kind})")));
        }
        check_unoverrideable(config)?;
    }
    Ok(())
}

pub(super) fn verify_requirements(response: &Value) -> Result<(), String> {
    match response.get("requirements") {
        Some(Value::Null) => Ok(()),
        Some(Value::Object(fields)) if fields.is_empty() => Ok(()),
        Some(Value::Object(fields)) => {
            let key = fields
                .iter()
                .find(|(_, v)| !v.is_null())
                .map(|(key, _)| key.as_str())
                .unwrap_or("requirements");
            Err(refused(&format!("{key} (managed requirements)")))
        }
        _ => Err(refused("configRequirements/read")),
    }
}
