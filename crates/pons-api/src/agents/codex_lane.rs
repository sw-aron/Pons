//! Constrain inherited tools on the built-in Codex lane launch. Keep the
//! owner's config loaded so their sandbox and tool restrictions still apply.
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

const INVALID: &str =
    "Cannot establish Codex lane MCP settings. Check the local Codex configuration.";
const LIMIT: u64 = 2 * 1024 * 1024;

fn settings(home: &Path) -> Result<toml::Table, String> {
    use std::io::{ErrorKind, Read};
    let file = match std::fs::File::open(home.join("config.toml")) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Default::default()),
        Err(_) => return Err(INVALID.into()),
        Ok(file) => file,
    };
    let mut text = String::new();
    if !file.metadata().is_ok_and(|m| m.is_file())
        || file
            .take(LIMIT + 1)
            .read_to_string(&mut text)
            .map_err(|_| INVALID)?
            > LIMIT as usize
    {
        return Err(INVALID.into());
    }
    // Parser errors can include lines containing authentication values.
    toml::from_str(&text).map_err(|_| INVALID.into())
}

pub(super) fn inventory() -> Result<toml::Table, String> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| pons_platform::home_dir().map(|p| p.join(".codex")))
        .filter(|p| p.is_absolute())
        .ok_or(INVALID)?;
    settings(&home)
}

pub(super) fn args(
    config: &toml::Table,
    lane: &Path,
    root: &Path,
    door: Option<(PathBuf, Vec<String>)>,
) -> Result<Vec<String>, String> {
    let mut servers = Map::new();
    if let Some(table) = config.get("mcp_servers") {
        for (name, entry) in table.as_table().ok_or(INVALID)? {
            let entry = entry.as_table().ok_or(INVALID)?;
            if name != "pons" {
                if entry.get("required").and_then(toml::Value::as_bool) == Some(true) {
                    return Err("A required MCP server cannot be used by a Codex lane".into());
                }
                servers.insert(name.clone(), json!({"enabled":false}));
                continue;
            }
            if entry.get("enabled").and_then(toml::Value::as_bool) == Some(false) {
                if door.is_some() {
                    return Err("The sandbox needs Pons MCP but the owner disabled it".into());
                }
                servers.insert(name.clone(), json!({"enabled":false}));
                continue;
            }
            // Never merge an inherited transport, environment or alternate
            // working directory into the agent's own connection.
            if entry.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "command"
                        | "args"
                        | "enabled"
                        | "required"
                        | "enabled_tools"
                        | "disabled_tools"
                        | "startup_timeout_sec"
                        | "startup_timeout_ms"
                        | "tool_timeout_sec"
                        | "default_tools_approval_mode"
                        | "tools"
                )
            }) || entry
                .get("args")
                .and_then(toml::Value::as_array)
                .is_none_or(|a| a.len() != 1 || a[0].as_str() != Some("mcp"))
            {
                return Err(INVALID.into());
            }
            let command = entry
                .get("command")
                .and_then(toml::Value::as_str)
                .ok_or(INVALID)?;
            let bin = crate::chat::pons_bin();
            if command != "pons" && Path::new(command) != bin {
                return Err(INVALID.into());
            }
            servers.insert(name.clone(), json!({"command":bin,"args":["mcp"]}));
        }
    }
    if let Some((command, args)) = door {
        servers.insert("pons".into(), json!({"command":command,"args":args}));
    }
    let mut projects = Map::new();
    for path in [lane, root] {
        let real = pons_platform::paths::canonicalize(path).map_err(|_| INVALID)?;
        for p in [path, real.as_path()] {
            projects.insert(
                p.to_str().ok_or(INVALID)?.to_owned(),
                json!({"trust_level":"untrusted"}),
            );
        }
    }
    let features = json!({"apps":false,"connectors":false,"plugins":false,
        "plugin_hooks":false,"remote_plugin":false,"enable_mcp_apps":false,
        "skill_mcp_dependency_install":false,"multi_agent":false,"multi_agent_v2":false});
    let mut args = Vec::new();
    for (key, value) in [
        ("features", features),
        ("projects", Value::Object(projects)),
        ("mcp_servers", Value::Object(servers)),
    ] {
        // A single TOML map per top-level key keeps dotted server names
        // literal and avoids order-dependent merges.
        let value = toml::Value::try_from(value).map_err(|_| INVALID)?;
        args.push("-c".to_owned());
        args.push(format!("{key}={value}"));
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(input: &str, sandbox: bool) -> Result<toml::Table, String> {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("config.toml"), input).unwrap();
        let door = sandbox.then(|| {
            (
                "pons".into(),
                vec!["mcp".into(), "--door".into(), "test".into()],
            )
        });
        let argv = args(&settings(tmp.path())?, tmp.path(), tmp.path(), door)?;
        assert!(!argv.join(" ").contains("private-value"));
        let values = argv
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                assert_eq!(pair[0], "-c");
                pair[1].as_str()
            })
            .collect::<Vec<_>>()
            .join("\n");
        Ok(toml::from_str(&values).unwrap())
    }

    #[test]
    fn suppresses_inherited_tools_without_copying_credentials_or_granting_pons() {
        let config = r#"[mcp_servers."team.private"]
url = "private-value"
[features]
apps = true
plugins = true"#;
        let v = flags(config, false).unwrap();
        let servers = v["mcp_servers"].as_table().unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers["team.private"]["enabled"].as_bool(), Some(false));
        assert!(flags("[mcp_servers.extra]\nrequired=true", false).is_err());
        assert_eq!(v["features"]["apps"].as_bool(), Some(false));
        assert_eq!(v["features"]["plugins"].as_bool(), Some(false));
        assert!(
            v["projects"]
                .as_table()
                .unwrap()
                .values()
                .all(|p| p["trust_level"].as_str() == Some("untrusted"))
        );
        let door = flags(config, true).unwrap();
        assert_eq!(
            door["mcp_servers"]["pons"]["args"][1].as_str(),
            Some("--door")
        );
    }

    #[test]
    fn respects_disabled_pons_and_refuses_ambiguous_transports() {
        let disabled = "[mcp_servers.pons]\nenabled=false";
        assert_eq!(
            flags(disabled, false).unwrap()["mcp_servers"]["pons"]["enabled"].as_bool(),
            Some(false)
        );
        assert!(flags(disabled, true).is_err());
        let local = "[mcp_servers.pons]\ncommand='pons'\nargs=['mcp']";
        assert!(flags(local, false).is_ok());
        for input in [
            format!("{local}\nenv={{TOKEN='private-value'}}"),
            "[mcp_servers.pons]\nurl='private-value'".into(),
            "invalid=private-value".into(),
        ] {
            assert_eq!(flags(&input, false).unwrap_err(), INVALID);
        }
    }
}
